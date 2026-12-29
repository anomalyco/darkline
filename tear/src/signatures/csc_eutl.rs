//! End-to-end CSC API v2 and EUTL/LOTL coverage for the signatures suite.
//!
//! In-process spec-shaped HTTP servers provide the CSC API v2 method surface and a local
//! RFC 3161 timestamp service over loopback. Real XMLDSig envelopes protect the mock LOTL and
//! national trusted lists with freshly generated test keys. The PDFs are signed through the real
//! core signing and verification paths.

#![allow(dead_code)]

use super::{Asn1, PAGE, form, hex_decode, last_contents_hex_range, write_cms_slot};
use crate::common::{ok, pdf};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use cms::{
    cert::{CertificateChoices, IssuerAndSerialNumber},
    content_info::{CmsVersion, ContentInfo},
    signed_data::{EncapsulatedContentInfo, SignedData, SignerIdentifier, SignerInfo},
};
use der::{
    Any, AnyRef, Decode, Encode, Sequence,
    asn1::{BitString, GeneralizedTime, Int, ObjectIdentifier, OctetString, PrintableString, Uint},
};
use reader_ops::Bytes;
use reader_ops::edit::{
    self,
    certificate::{
        self, Identity, LongTerm, Options, Placement, TimestampServer, Trust, csc, eutl,
    },
};
use rsa::pkcs1v15::{SigningKey as RsaPkcs1SigningKey, VerifyingKey as RsaPkcs1VerifyingKey};
use rsa::pss::{SigningKey as RsaPssSigningKey, VerifyingKey as RsaPssVerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256, Sha384};
use signature::{Keypair, SignatureEncoding, Signer, hazmat::{PrehashSigner, PrehashVerifier}};
use std::{
    collections::{HashMap, HashSet},
    fmt::Write as _,
    fs,
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::Path,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicI32, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tear_host::{Failure, expect_eq};
use x509_cert::{
    Certificate, TbsCertificate, Version,
    attr::{Attribute, Attributes},
    builder::{Builder, CertificateBuilder, Result as BuildResult, profile::BuilderProfile},
    crl::{CertificateList, RevokedCert, TbsCertList},
    ext::{
        Extension,
        pkix::{
            BasicConstraints, CertificatePolicies, ExtendedKeyUsage, KeyUsage, KeyUsages,
            crl::dp::IssuingDistributionPoint,
            name::{DistributionPointName, GeneralName},
        },
    },
    name::Name,
    serial_number::SerialNumber,
    spki::{AlgorithmIdentifierOwned, SubjectPublicKeyInfoOwned as SubjectPublicKeyInfo, SubjectPublicKeyInfoRef},
    time::{Time, Validity},
};
use zeroize::Zeroizing;

// ---- Planted bugs (read from ctx.bug / --bug-name) --------------------------------------------

pub const BUG_CLEARTEXT: &str = "csc-allows-cleartext-http";
pub const BUG_SENDS_PDF: &str = "csc-sends-pdf-bytes";
pub const BUG_SKIPS_PKCE: &str = "csc-skips-pkce-state";
pub const BUG_DUPLICATE_OTP_AUTHDATA: &str = "csc-duplicate-otp-authdata";
pub const BUG_PROMOTES_NON_QSCD: &str = "eutl-promotes-non-qscd-to-qes";
pub const BUG_IGNORES_WITHDRAWN: &str = "eutl-ignores-withdrawn-service";
pub const BUG_FETCHES_DISABLED: &str = "eutl-fetches-when-disabled";
pub const BUG_ACCEPTS_TAMPERED: &str = "eutl-accepts-tampered-xml";
pub const BUG_EIDAS_EKU_REJECTS_ACA: &str = "eidas-eku-rejects-aca";
pub const BUG_EKU_ACCEPTS_QWAC: &str = "eku-accepts-qwac";

pub const BUGS: [&str; 10] = [
    BUG_CLEARTEXT,
    BUG_SENDS_PDF,
    BUG_SKIPS_PKCE,
    BUG_DUPLICATE_OTP_AUTHDATA,
    BUG_PROMOTES_NON_QSCD,
    BUG_IGNORES_WITHDRAWN,
    BUG_FETCHES_DISABLED,
    BUG_ACCEPTS_TAMPERED,
    BUG_EIDAS_EKU_REJECTS_ACA,
    BUG_EKU_ACCEPTS_QWAC,
];

pub fn handles_bug(name: &str) -> bool {
    BUGS.contains(&name)
}

/// One generated step for the signatures host. The field is required so an untagged
/// deserialisation never collides with the structured sign request.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Scene {
    pub scenario: u8,
}

// ---- Protocol constants -----------------------------------------------------------------------

const OID_SHA256: &str = "2.16.840.1.101.3.4.2.1";
const OID_SHA384: &str = "2.16.840.1.101.3.4.2.2";
const OID_RSA_ENCRYPTION: &str = "1.2.840.113549.1.1.1";
const OID_RSASSA_PSS: &str = "1.2.840.113549.1.1.10";
const OID_SHA256_RSA: &str = "1.2.840.113549.1.1.11";
const OID_ECDSA_SHA256: &str = "1.2.840.10045.4.3.2";
const OID_ECDSA_SHA384: &str = "1.2.840.10045.4.3.3";
const OID_QC_STATEMENTS: &str = "1.3.6.1.5.5.7.1.3";
const OID_SERVER_AUTH: &str = "1.3.6.1.5.5.7.3.1";
const OID_CLIENT_AUTH: &str = "1.3.6.1.5.5.7.3.2";
const OID_EMAIL_PROTECTION: &str = "1.3.6.1.5.5.7.3.4";
const OID_DOCUMENT_SIGNING: &str = "1.3.6.1.5.5.7.3.36";
const OID_TIME_STAMPING: &str = "1.3.6.1.5.5.7.3.8";
const OID_CONTENT_TYPE: &str = "1.2.840.113549.1.9.3";
const OID_MESSAGE_DIGEST: &str = "1.2.840.113549.1.9.4";
const OID_SIGNING_CERT_V2: &str = "1.2.840.113549.1.9.16.2.47";
const OID_SIGNATURE_TIMESTAMP: &str = "1.2.840.113549.1.9.16.2.14";
const OID_TST_INFO: &str = "1.2.840.113549.1.9.16.1.4";
const OID_SIGNED_DATA: &str = "1.2.840.113549.1.7.2";
const DS_NS: &str = "http://www.w3.org/2000/09/xmldsig#";
const EU_LOTL_TYPE: &str = "http://uri.etsi.org/TrstSvc/TrustedList/TSLType/EUlistofthelists";

const T_2024: u64 = 1_704_067_200;
const T_2025_01_01: u64 = 1_735_689_600;
const T_2025_01_15: u64 = 1_736_899_200;
const T_2025_06_01: u64 = 1_748_736_000;
const T_2025_10_01: u64 = 1_759_276_800;
const T_2025_11_15: u64 = 1_763_164_800;
const T_2035: u64 = 2_051_222_400;
const TSA_HISTORICAL_TIME: u64 = T_2025_06_01;

// ---- Small DER and certificate helpers --------------------------------------------------------

fn b64(data: &[u8]) -> String {
    STANDARD.encode(data)
}

fn b64url_nopad(data: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(data)
}

fn b64_decode(text: &str) -> Result<Vec<u8>, String> {
    STANDARD.decode(text).map_err(|e| format!("invalid base64: {e}"))
}

fn cert_time(unix: u64) -> Result<Time, String> {
    (UNIX_EPOCH + Duration::from_secs(unix))
        .try_into()
        .map_err(|_| "invalid certificate time".to_string())
}

fn now_unix() -> Result<u64, String> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|e| e.to_string())
}

fn der_length(len: usize, out: &mut Vec<u8>) {
    if len < 0x80 {
        out.push(len as u8);
    } else {
        let bytes = len.to_be_bytes();
        let start = bytes.iter().position(|&b| b != 0).unwrap_or(bytes.len() - 1);
        out.push(0x80 | (bytes.len() - start) as u8);
        out.extend_from_slice(&bytes[start..]);
    }
}

fn der_tlv(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    der_length(body.len(), &mut out);
    out.extend_from_slice(body);
    out
}

fn der_sequence(items: &[Vec<u8>]) -> Vec<u8> {
    let mut body = Vec::new();
    for item in items {
        body.extend_from_slice(item);
    }
    der_tlv(0x30, &body)
}

fn der_oid(oid: &str) -> Result<Vec<u8>, String> {
    ObjectIdentifier::new_unwrap(oid)
        .to_der()
        .map_err(|e| e.to_string())
}

struct PlainProfile {
    issuer: Name,
    subject: Name,
}

impl BuilderProfile for PlainProfile {
    fn get_issuer(&self, _: &Name) -> Name {
        self.issuer.clone()
    }

    fn get_subject(&self) -> Name {
        self.subject.clone()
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

fn build_cert(
    issuer: &Name,
    subject: &Name,
    serial: u8,
    not_before: u64,
    not_after: u64,
    public: SubjectPublicKeyInfo,
    signer: &p256::ecdsa::SigningKey,
    extensions: Vec<Extension>,
) -> Result<(Certificate, Vec<u8>), String> {
    let validity = Validity::new(cert_time(not_before)?, cert_time(not_after)?);
    let serial = SerialNumber::new(&[serial]).map_err(|e| e.to_string())?;
    let mut builder = CertificateBuilder::new(
        PlainProfile { issuer: issuer.clone(), subject: subject.clone() },
        serial,
        validity,
        public,
    )
    .map_err(|e| e.to_string())?;
    for extension in extensions {
        builder.add_extension(extension).map_err(|e| e.to_string())?;
    }
    let cert = builder
        .build::<_, p256::ecdsa::DerSignature>(signer)
        .map_err(|e| e.to_string())?;
    let der = cert.to_der().map_err(|e| e.to_string())?;
    Ok((cert, der))
}

fn make_extension(oid: &str, critical: bool, value: &impl Encode) -> Result<Extension, String> {
    let encoded = value.to_der().map_err(|e| e.to_string())?;
    let extn_value = OctetString::new(encoded).map_err(|e| e.to_string())?;
    Ok(Extension {
        extn_id: ObjectIdentifier::new_unwrap(oid),
        critical,
        extn_value,
    })
}

fn basic_constraints(ca: bool) -> Result<Extension, String> {
    make_extension(
        "2.5.29.19",
        true,
        &BasicConstraints { ca, path_len_constraint: None },
    )
}

fn key_usage(usage: impl Into<der::flagset::FlagSet<KeyUsages>>) -> Result<Extension, String> {
    make_extension("2.5.29.15", true, &KeyUsage(usage.into()))
}

fn extended_key_usage(oids: &[&str], critical: bool) -> Result<Extension, String> {
    let list = oids
        .iter()
        .map(|oid| ObjectIdentifier::new_unwrap(oid))
        .collect::<Vec<_>>();
    make_extension("2.5.29.37", critical, &ExtendedKeyUsage(list))
}

#[derive(Clone, Copy)]
struct QcSpec {
    compliance: bool,
    sscd: bool,
    kind: Option<&'static str>,
    legislation: Option<&'static str>,
}

fn qc_statements_der(spec: QcSpec) -> Result<Vec<u8>, String> {
    let mut statements = Vec::new();
    if spec.compliance {
        statements.push(der_sequence(&[der_oid("0.4.0.1862.1.1")?]));
    }
    if spec.sscd {
        statements.push(der_sequence(&[der_oid("0.4.0.1862.1.4")?]));
    }
    if let Some(kind) = spec.kind {
        let type_oid = match kind {
            "esign" => "0.4.0.1862.1.6.1",
            "eseal" => "0.4.0.1862.1.6.2",
            "web" => "0.4.0.1862.1.6.3",
            "unknown" => "0.4.0.1862.1.6.99",
            _ => return Err("unknown QC type".into()),
        };
        let types = der_sequence(&[der_oid(type_oid)?]);
        statements.push(der_sequence(&[der_oid("0.4.0.1862.1.6")?, types]));
    }
    if let Some(legislation) = spec.legislation {
        let value = PrintableString::new(legislation)
            .map_err(|e| e.to_string())?
            .to_der()
            .map_err(|e| e.to_string())?;
        let values = der_sequence(&[value]);
        statements.push(der_sequence(&[der_oid("0.4.0.1862.1.7")?, values]));
    }
    Ok(der_sequence(&statements))
}

fn qc_extension(spec: QcSpec) -> Result<Extension, String> {
    let encoded = qc_statements_der(spec)?;
    Ok(Extension {
        extn_id: ObjectIdentifier::new_unwrap(OID_QC_STATEMENTS),
        critical: false,
        extn_value: OctetString::new(encoded).map_err(|e| e.to_string())?,
    })
}

struct Ca {
    key: p256::ecdsa::SigningKey,
    name: Name,
    cert: Certificate,
    der: Vec<u8>,
    b64: String,
    sha: [u8; 32],
}

fn make_ca(seed: u8, country: &str, cn: &str, serial: u8) -> Result<Ca, String> {
    let key = p256::ecdsa::SigningKey::from_slice(&[seed; 32]).map_err(|e| e.to_string())?;
    let name: Name = format!("C={country},CN={cn}").parse().map_err(|e: der::Error| e.to_string())?;
    let public = SubjectPublicKeyInfo::from_key(key.verifying_key()).map_err(|e| e.to_string())?;
    let extensions = vec![
        basic_constraints(true)?,
        key_usage(KeyUsages::KeyCertSign | KeyUsages::CRLSign)?,
    ];
    let (cert, der) = build_cert(&name, &name, serial, T_2024, T_2035, public, &key, extensions)?;
    let sha: [u8; 32] = Sha256::digest(&der).into();
    Ok(Ca {
        key,
        name,
        cert,
        b64: b64(&der),
        der,
        sha,
    })
}

struct EutlLeaf {
    key: p256::ecdsa::SigningKey,
    cert: Certificate,
    der: Vec<u8>,
    b64: String,
    issuer_der: Vec<u8>,
    serial: u8,
}

fn make_sub_ca(
    root: &Ca,
    seed: u8,
    country: &str,
    cn: &str,
    serial: u8,
) -> Result<Ca, String> {
    let key = p256::ecdsa::SigningKey::from_slice(&[seed; 32]).map_err(|e| e.to_string())?;
    let name: Name = format!("C={country},CN={cn}").parse().map_err(|e: der::Error| e.to_string())?;
    let public = SubjectPublicKeyInfo::from_key(key.verifying_key()).map_err(|e| e.to_string())?;
    let extensions = vec![
        basic_constraints(true)?,
        key_usage(KeyUsages::KeyCertSign | KeyUsages::CRLSign)?,
    ];
    let (cert, der) = build_cert(&root.name, &name, serial, T_2024, T_2035, public, &root.key, extensions)?;
    let sha: [u8; 32] = Sha256::digest(&der).into();
    Ok(Ca {
        key,
        name,
        cert,
        b64: b64(&der),
        der,
        sha,
    })
}

fn make_p256_leaf_with_policies(
    ca: &Ca,
    seed: u8,
    cn: &str,
    serial: u8,
    not_before: u64,
    qc: Option<QcSpec>,
    policies: &[&str],
) -> Result<EutlLeaf, String> {
    let key = p256::ecdsa::SigningKey::from_slice(&[seed; 32]).map_err(|e| e.to_string())?;
    let public = SubjectPublicKeyInfo::from_key(key.verifying_key()).map_err(|e| e.to_string())?;
    let subject: Name = format!("CN={cn}").parse().map_err(|e: der::Error| e.to_string())?;
    let mut extensions = vec![
        basic_constraints(false)?,
        key_usage(KeyUsages::DigitalSignature | KeyUsages::NonRepudiation)?,
        extended_key_usage(&[OID_DOCUMENT_SIGNING], false)?,
    ];
    if let Some(spec) = qc {
        extensions.push(qc_extension(spec)?);
    }
    if !policies.is_empty() {
        let mut entries = Vec::new();
        for policy in policies {
            entries.push(der_sequence(&[der_oid(policy)?]));
        }
        let encoded = der_sequence(&entries);
        let parsed = CertificatePolicies::from_der(&encoded).map_err(|e| e.to_string())?;
        extensions.push(make_extension("2.5.29.32", false, &parsed)?);
    }
    let (cert, der) = build_cert(&ca.name, &subject, serial, not_before, T_2035, public, &ca.key, extensions)?;
    Ok(EutlLeaf {
        key,
        cert,
        b64: b64(&der),
        der,
        issuer_der: ca.der.clone(),
        serial,
    })
}

fn make_p256_leaf(
    ca: &Ca,
    seed: u8,
    cn: &str,
    serial: u8,
    not_before: u64,
    qc: Option<QcSpec>,
) -> Result<EutlLeaf, String> {
    make_p256_leaf_with_policies(ca, seed, cn, serial, not_before, qc, &[])
}

#[allow(clippy::too_many_arguments)]
fn make_p256_leaf_with_eku(
    ca: &Ca,
    seed: u8,
    cn: &str,
    serial: u8,
    not_before: u64,
    ku: der::flagset::FlagSet<KeyUsages>,
    ekus: &[&str],
    qc: Option<QcSpec>,
) -> Result<EutlLeaf, String> {
    let key = p256::ecdsa::SigningKey::from_slice(&[seed; 32]).map_err(|e| e.to_string())?;
    let public = SubjectPublicKeyInfo::from_key(key.verifying_key()).map_err(|e| e.to_string())?;
    let subject: Name = format!("CN={cn}").parse().map_err(|e: der::Error| e.to_string())?;
    let mut extensions = vec![
        basic_constraints(false)?,
        key_usage(ku)?,
        extended_key_usage(ekus, false)?,
    ];
    if let Some(spec) = qc {
        extensions.push(qc_extension(spec)?);
    }
    let (cert, der) = build_cert(&ca.name, &subject, serial, not_before, T_2035, public, &ca.key, extensions)?;
    Ok(EutlLeaf {
        key,
        cert,
        b64: b64(&der),
        der,
        issuer_der: ca.der.clone(),
        serial,
    })
}

#[derive(Clone, Copy)]
enum CredKey {
    Rsa,
    P256,
    P384,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CscAuthSpec {
    PinOnly,
    PinAndOtp,
    OtpOnlyPassword,
}

#[derive(Clone)]
struct CscCredDef {
    id: &'static str,
    key: CredKey,
    chain_b64: Vec<String>,
    serial_hint: Option<String>,
    cert_status: &'static str,
    auth: CscAuthSpec,
    scal2: bool,
}

#[derive(Clone)]
struct SliceDef {
    status: &'static str,
    start: &'static str,
    qualifier: Option<&'static str>,
}

#[derive(Clone)]
struct ServiceDef {
    kind: &'static str,
    name: &'static str,
    cert_b64: String,
    slices: Vec<SliceDef>,
}

struct Fixture {
    csc_root: Ca,
    csc_rsa_key: rsa::PrivateKey,
    csc_p256_key: p256::ecdsa::SigningKey,
    csc_p384_key: p384::ecdsa::SigningKey,
    rsa_leaf_der: Vec<u8>,
    csc_creds: Vec<CscCredDef>,
    qes_ca: Ca,
    qes_esign: EutlLeaf,
    qeseal: EutlLeaf,
    no_qscd: EutlLeaf,
    web: EutlLeaf,
    non_eu: EutlLeaf,
    notq: EutlLeaf,
    withdrawn_hist: EutlLeaf,
    withdrawn_issuance: EutlLeaf,
    revoked_leaf: EutlLeaf,
    pt_leaf: EutlLeaf,
    tsa_root: Ca,
    tsa_leaf_key: p256::ecdsa::SigningKey,
    tsa_leaf_cert: Certificate,
    tsa_leaf_der: Vec<u8>,
    tsa_leaf_b64: String,
    lotl_signer: Ca,
    nat_signer: Ca,
    pt_signer: Ca,
    services: Vec<ServiceDef>,
}

static FIXTURE: OnceLock<Result<Fixture, String>> = OnceLock::new();

fn fixture() -> Result<&'static Fixture, Failure> {
    match FIXTURE.get_or_init(build_fixture) {
        Ok(fx) => Ok(fx),
        Err(error) => Err(Failure::assert("csc-eutl-fixture", error.clone())),
    }
}

fn build_fixture() -> Result<Fixture, String> {
    let csc_root = make_ca(11, "RO", "Test CSC CA", 1)?;

    let mut rng = getrandom::SysRng;
    let csc_rsa_key = rsa::PrivateKey::new(&mut rng, 2048)
        .map_err(|e| format!("RSA key generation failed: {e}"))?;
    let rsa_public = {
        let sk = RsaPkcs1SigningKey::<Sha256>::new(csc_rsa_key.clone());
        let vk = sk.verifying_key();
        SubjectPublicKeyInfo::from_key(&vk).map_err(|e| e.to_string())?
    };
    let rsa_subject: Name = "CN=Test RSA Signer".parse().map_err(|e: der::Error| e.to_string())?;
    let (_, rsa_leaf_der) = build_cert(
        &csc_root.name,
        &rsa_subject,
        2,
        T_2024,
        T_2035,
        rsa_public,
        &csc_root.key,
        vec![
            basic_constraints(false)?,
            key_usage(KeyUsages::DigitalSignature | KeyUsages::NonRepudiation)?,
            extended_key_usage(&[OID_DOCUMENT_SIGNING], false)?,
        ],
    )?;

    let csc_p256_key = p256::ecdsa::SigningKey::from_slice(&[41; 32]).map_err(|e| e.to_string())?;
    let p256_public = SubjectPublicKeyInfo::from_key(csc_p256_key.verifying_key()).map_err(|e| e.to_string())?;
    let p256_subject: Name = "CN=Test P-256 Signer".parse().map_err(|e: der::Error| e.to_string())?;
    let (_, p256_leaf_der) = build_cert(
        &csc_root.name,
        &p256_subject,
        3,
        T_2024,
        T_2035,
        p256_public,
        &csc_root.key,
        vec![
            basic_constraints(false)?,
            key_usage(KeyUsages::DigitalSignature | KeyUsages::NonRepudiation)?,
            extended_key_usage(&[OID_DOCUMENT_SIGNING], false)?,
        ],
    )?;

    let csc_p384_key = p384::ecdsa::SigningKey::from_slice(&[43; 32]).map_err(|e| e.to_string())?;
    let p384_public = SubjectPublicKeyInfo::from_key(csc_p384_key.verifying_key()).map_err(|e| e.to_string())?;
    let p384_subject: Name = "CN=Test P-384 Signer".parse().map_err(|e: der::Error| e.to_string())?;
    let (_, p384_leaf_der) = build_cert(
        &csc_root.name,
        &p384_subject,
        4,
        T_2024,
        T_2035,
        p384_public,
        &csc_root.key,
        vec![
            basic_constraints(false)?,
            key_usage(KeyUsages::DigitalSignature | KeyUsages::NonRepudiation)?,
            extended_key_usage(&[OID_DOCUMENT_SIGNING], false)?,
        ],
    )?;

    let rsa_b64 = b64(&rsa_leaf_der);
    let p256_b64 = b64(&p256_leaf_der);
    let p384_b64 = b64(&p384_leaf_der);
    let root_b64 = csc_root.b64.clone();
    let csc_creds = vec![
        CscCredDef {
            id: "cred-rsa-rootfirst",
            key: CredKey::Rsa,
            chain_b64: vec![root_b64.clone(), rsa_b64.clone()],
            serial_hint: None,
            cert_status: "valid",
            auth: CscAuthSpec::PinAndOtp,
            scal2: true,
        },
        CscCredDef {
            id: "cred-p256",
            key: CredKey::P256,
            chain_b64: vec![p256_b64.clone(), root_b64.clone()],
            serial_hint: Some("03".into()),
            cert_status: "valid",
            auth: CscAuthSpec::PinOnly,
            scal2: true,
        },
        CscCredDef {
            id: "cred-p384",
            key: CredKey::P384,
            chain_b64: vec![p384_b64.clone(), root_b64.clone()],
            serial_hint: Some("04".into()),
            cert_status: "valid",
            auth: CscAuthSpec::PinOnly,
            scal2: true,
        },
        CscCredDef {
            id: "cred-otp-password",
            key: CredKey::P256,
            chain_b64: vec![p256_b64.clone(), root_b64.clone()],
            serial_hint: Some("03".into()),
            cert_status: "valid",
            auth: CscAuthSpec::OtpOnlyPassword,
            scal2: true,
        },
        CscCredDef {
            id: "cred-expired",
            key: CredKey::P256,
            chain_b64: vec![p256_b64.clone(), root_b64.clone()],
            serial_hint: Some("03".into()),
            cert_status: "expired",
            auth: CscAuthSpec::PinOnly,
            scal2: true,
        },
        CscCredDef {
            id: "cred-revoked",
            key: CredKey::P256,
            chain_b64: vec![p256_b64, root_b64],
            serial_hint: Some("03".into()),
            cert_status: "revoked",
            auth: CscAuthSpec::PinOnly,
            scal2: true,
        },
    ];

    let qes_ca = make_ca(51, "RO", "Test QES CA", 2)?;
    let qeseal_ca = make_ca(52, "RO", "Test QESeal CA", 3)?;
    let no_qscd_ca = make_ca(53, "RO", "Test NoQSCD CA", 4)?;
    let web_ca = make_ca(54, "RO", "Test Web CA", 5)?;
    let non_eu_ca = make_ca(55, "RO", "Test NonEU CA", 6)?;
    let notq_ca = make_ca(56, "RO", "Test NotQualified CA", 7)?;
    let withdrawn_ca = make_ca(57, "RO", "Test Withdrawn CA", 8)?;
    let pt_ca = make_ca(58, "PT", "Test PT CA", 9)?;

    let esign_qc = Some(QcSpec { compliance: true, sscd: true, kind: Some("esign"), legislation: None });
    let qes_esign = make_p256_leaf(&qes_ca, 61, "Elena Popescu", 22, T_2025_01_15, esign_qc)?;
    let qeseal = make_p256_leaf(
        &qeseal_ca,
        62,
        "Nordic Archive SRL",
        23,
        T_2024,
        Some(QcSpec { compliance: true, sscd: true, kind: Some("eseal"), legislation: None }),
    )?;
    let no_qscd = make_p256_leaf(
        &no_qscd_ca,
        63,
        "Andrei Marin",
        24,
        T_2024,
        Some(QcSpec { compliance: true, sscd: false, kind: Some("esign"), legislation: None }),
    )?;
    let web = make_p256_leaf(
        &web_ca,
        64,
        "Web Leaf",
        25,
        T_2024,
        Some(QcSpec { compliance: true, sscd: true, kind: Some("web"), legislation: None }),
    )?;
    let non_eu = make_p256_leaf(
        &non_eu_ca,
        65,
        "Non EU Leaf",
        26,
        T_2024,
        Some(QcSpec { compliance: true, sscd: true, kind: Some("esign"), legislation: Some("US") }),
    )?;
    let notq = make_p256_leaf(
        &notq_ca,
        66,
        "Not Qualified Leaf",
        27,
        T_2024,
        esign_qc,
    )?;
    let withdrawn_hist = make_p256_leaf(&withdrawn_ca, 67, "Withdrawn History Leaf", 28, T_2025_01_15, esign_qc)?;
    let withdrawn_issuance = make_p256_leaf(
        &withdrawn_ca,
        68,
        "Withdrawn Issuance Leaf",
        29,
        T_2025_11_15,
        esign_qc,
    )?;
    let revoked_leaf = make_p256_leaf(&qes_ca, 69, "Revoked QES Leaf", 30, T_2024, esign_qc)?;
    let pt_leaf = make_p256_leaf(
        &pt_ca,
        70,
        "PT Leaf",
        32,
        T_2024,
        Some(QcSpec { compliance: true, sscd: true, kind: Some("esign"), legislation: None }),
    )?;

    let tsa_root = make_ca(21, "RO", "Test TSA Root", 10)?;
    let tsa_leaf_key = p256::ecdsa::SigningKey::from_slice(&[22; 32]).map_err(|e| e.to_string())?;
    let tsa_public = SubjectPublicKeyInfo::from_key(tsa_leaf_key.verifying_key()).map_err(|e| e.to_string())?;
    let tsa_subject: Name = "CN=Test TSA Signer".parse().map_err(|e: der::Error| e.to_string())?;
    let (tsa_leaf_cert, tsa_leaf_der) = build_cert(
        &tsa_root.name,
        &tsa_subject,
        2,
        T_2024,
        T_2035,
        tsa_public,
        &tsa_root.key,
        vec![
            basic_constraints(false)?,
            key_usage(KeyUsages::DigitalSignature)?,
            extended_key_usage(&[OID_TIME_STAMPING], true)?,
        ],
    )?;

    let lotl_signer = make_ca(31, "EU", "Test LOTL Signer", 12)?;
    let nat_signer = make_ca(32, "RO", "Test RO TSL Signer", 13)?;
    let pt_signer = make_ca(33, "PT", "Test PT TSL Signer", 14)?;

    let ca_qc = "http://uri.etsi.org/TrstSvc/Svctype/CA/QC";
    let tsa_kind = "http://uri.etsi.org/TrstSvc/Svctype/TSA/QTST";
    let granted = "2024-01-01T00:00:00Z";
    let services = vec![
        ServiceDef {
            kind: ca_qc,
            name: "QES CA",
            cert_b64: qes_ca.b64.clone(),
            slices: vec![SliceDef { status: "granted", start: granted, qualifier: Some("QCWithQSCD") }],
        },
        ServiceDef {
            kind: ca_qc,
            name: "QESeal CA",
            cert_b64: qeseal_ca.b64.clone(),
            slices: vec![SliceDef { status: "granted", start: granted, qualifier: Some("QCWithQSCD") }],
        },
        ServiceDef {
            kind: ca_qc,
            name: "NoQSCD CA",
            cert_b64: no_qscd_ca.b64.clone(),
            slices: vec![SliceDef { status: "granted", start: granted, qualifier: Some("QCNoQSCD") }],
        },
        ServiceDef {
            kind: ca_qc,
            name: "Web CA",
            cert_b64: web_ca.b64.clone(),
            slices: vec![SliceDef { status: "granted", start: granted, qualifier: Some("QCWithQSCD") }],
        },
        ServiceDef {
            kind: ca_qc,
            name: "NonEU CA",
            cert_b64: non_eu_ca.b64.clone(),
            slices: vec![SliceDef { status: "granted", start: granted, qualifier: Some("QCWithQSCD") }],
        },
        ServiceDef {
            kind: ca_qc,
            name: "NotQualified CA",
            cert_b64: notq_ca.b64.clone(),
            slices: vec![SliceDef { status: "granted", start: granted, qualifier: Some("NotQualified") }],
        },
        ServiceDef {
            kind: ca_qc,
            name: "Withdrawn CA",
            cert_b64: withdrawn_ca.b64.clone(),
            slices: vec![
                SliceDef {
                    status: "withdrawn",
                    start: "2025-10-01T00:00:00Z",
                    qualifier: Some("QCWithQSCD"),
                },
                SliceDef {
                    status: "granted",
                    start: "2025-01-01T00:00:00Z",
                    qualifier: Some("QCWithQSCD"),
                },
            ],
        },
        ServiceDef {
            kind: tsa_kind,
            name: "Timestamp Signer",
            cert_b64: b64(&tsa_leaf_der),
            slices: vec![SliceDef { status: "granted", start: granted, qualifier: None }],
        },
    ];

    Ok(Fixture {
        csc_root,
        csc_rsa_key,
        csc_p256_key,
        csc_p384_key,
        rsa_leaf_der,
        csc_creds,
        qes_ca,
        qes_esign,
        qeseal,
        no_qscd,
        web,
        non_eu,
        notq,
        withdrawn_hist,
        withdrawn_issuance,
        revoked_leaf,
        pt_leaf,
        tsa_root,
        tsa_leaf_key,
        tsa_leaf_cert,
        tsa_leaf_b64: b64(&tsa_leaf_der),
        tsa_leaf_der,
        lotl_signer,
        nat_signer,
        pt_signer,
        services,
    })
}

// ---- Loopback HTTP servers --------------------------------------------------------------------

#[derive(Clone, Debug)]
struct HttpReq {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    header_size: usize,
}

struct HttpResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl HttpResponse {
    fn json(status: u16, value: Value) -> Self {
        Self {
            status,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: serde_json::to_vec(&value).unwrap_or_default(),
        }
    }

    fn text(status: u16, content_type: &str, body: Vec<u8>) -> Self {
        Self {
            status,
            headers: vec![("Content-Type".into(), content_type.into())],
            body,
        }
    }
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        202 => "Accepted",
        204 => "No Content",
        302 => "Found",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        500 => "Internal Server Error",
        _ => "Status",
    }
}

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

fn read_http_request(stream: &mut impl Read) -> std::io::Result<Option<HttpReq>> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            return Ok(None);
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(position) = find_header_end(&buffer) {
            break position + 4;
        }
        if buffer.len() > 1 << 20 {
            return Ok(None);
        }
    };
    let head = String::from_utf8_lossy(&buffer[..head_end - 4]);
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_ascii_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let path = parts.next().unwrap_or_default().to_string();
    let mut headers = Vec::new();
    let mut content_length = 0usize;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else { continue };
        let name = name.trim().to_string();
        let value = value.trim().to_string();
        if name.eq_ignore_ascii_case("content-length") {
            content_length = value.parse().unwrap_or(0);
        }
        headers.push((name, value));
    }
    let mut body = buffer[head_end..].to_vec();
    while body.len() < content_length {
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }
    body.truncate(content_length);
    Ok(Some(HttpReq {
        method,
        path,
        headers,
        body,
        header_size: head_end,
    }))
}

fn write_http_response(stream: &mut impl Write, response: &HttpResponse) -> std::io::Result<()> {
    let mut out = format!(
        "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        response.status,
        reason_phrase(response.status),
        response.body.len()
    )
    .into_bytes();
    for (name, value) in &response.headers {
        out.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
    }
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(&response.body);
    stream.write_all(&out)
}

trait Transport: Read + Write {}
impl<S: Read + Write> Transport for S {}

pub(crate) struct MockHttp {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
    log: Arc<Mutex<Vec<HttpReq>>>,
}

impl MockHttp {
    fn start<F>(handler: F) -> std::io::Result<Self>
    where
        F: Fn(&HttpReq) -> HttpResponse + Send + Sync + 'static,
    {
        Self::serve(handler, None)
    }

    fn serve<F>(handler: F, tls: Option<Arc<rustls::ServerConfig>>) -> std::io::Result<Self>
    where
        F: Fn(&HttpReq) -> HttpResponse + Send + Sync + 'static,
    {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let log = Arc::new(Mutex::new(Vec::new()));
        let handler = Arc::new(handler);
        let thread_stop = stop.clone();
        let thread_log = log.clone();
        let join = std::thread::spawn(move || {
            loop {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        if thread_stop.load(Ordering::SeqCst) {
                            break;
                        }
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                        let mut tls_stream;
                        let mut stream: &mut dyn Transport = if let Some(config) = &tls {
                            let Ok(session) = rustls::ServerConnection::new(config.clone()) else { continue };
                            tls_stream = rustls::StreamOwned::new(session, stream);
                            &mut tls_stream
                        } else {
                            &mut stream
                        };
                        let Ok(Some(request)) = read_http_request(&mut stream) else {
                            continue;
                        };
                        thread_log
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .push(request.clone());
                        let response = handler(&request);
                        let _ = write_http_response(&mut stream, &response);
                    }
                    Err(_) => {
                        if thread_stop.load(Ordering::SeqCst) {
                            break;
                        }
                    }
                }
            }
        });
        Ok(Self {
            addr,
            stop,
            join: Some(join),
            log,
        })
    }

    fn addr(&self) -> SocketAddr {
        self.addr
    }

    fn count(&self) -> usize {
        self.log.lock().unwrap_or_else(|p| p.into_inner()).len()
    }

    fn requests(&self) -> Vec<HttpReq> {
        self.log.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

impl Drop for MockHttp {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn http_request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> std::io::Result<(u16, Vec<u8>)> {
    let mut stream = TcpStream::connect(addr)?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nContent-Length: {}\r\n",
        addr,
        body.len()
    );
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    if !body.is_empty() {
        stream.write_all(body)?;
    }
    let mut response = Vec::new();
    stream.read_to_end(&mut response)?;
    let Some(end) = find_header_end(&response) else {
        return Ok((0, Vec::new()));
    };
    let head = String::from_utf8_lossy(&response[..end - 4]);
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_ascii_whitespace().nth(1))
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    Ok((status, response[end..].to_vec()))
}

// ---- Mock CSC API v2 server -------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CscFault {
    Normal,
    MalformedInfo,
    OversizedInfo,
    OversizedList,
    RedirectInfo,
    RedirectSignHash,
    OversizedSignHash,
    MalformedSignHash,
    CorruptedSignature,
}

struct CscTokenState {
    strict: bool,
    rotate_refresh: bool,
    allowed_access: HashSet<String>,
    active_access: Option<String>,
    active_refresh: Option<String>,
    refresh_count: usize,
    transient_failures: usize,
    next_refresh: usize,
    next_access: usize,
}

impl CscTokenState {
    fn new(strict: bool) -> Self {
        let mut allowed_access = HashSet::new();
        allowed_access.insert("access-123".into());
        Self {
            strict,
            rotate_refresh: false,
            allowed_access,
            active_access: Some("access-123".into()),
            active_refresh: Some("refresh-123".into()),
            refresh_count: 0,
            transient_failures: 0,
            next_refresh: 0,
            next_access: 0,
        }
    }

    fn reset(&mut self) {
        self.allowed_access.clear();
        self.allowed_access.insert("access-123".into());
        self.active_access = Some("access-123".into());
        self.active_refresh = Some("refresh-123".into());
        self.next_refresh = 0;
        self.next_access = 0;
    }

    fn revoke(&mut self) {
        self.allowed_access.clear();
        self.active_access = None;
        self.active_refresh = None;
    }
}

struct CscState {
    base: String,
    fault: CscFault,
    ecdsa_raw: bool,
    async_authorize: bool,
    codes: HashMap<String, (String, String)>,
    pending: HashMap<String, String>,
    creds: Vec<CscCredDef>,
    tokens: CscTokenState,
}

struct MockCsc {
    http: MockHttp,
    base: String,
    state: Arc<Mutex<CscState>>,
}

fn csc_error(status: u16, code: &str, description: &str) -> HttpResponse {
    HttpResponse::json(
        status,
        json!({"error": code, "error_description": description}),
    )
}

fn require_bearer(st: &CscState, req: &HttpReq) -> Option<HttpResponse> {
    let auth = req
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
        .map(|(_, value)| value.as_str())
        .unwrap_or("");
    let Some(token) = auth.strip_prefix("Bearer ").filter(|token| !token.is_empty()) else {
        return Some(csc_error(401, "unauthorized", "Missing bearer token"));
    };
    if st.tokens.strict && !st.tokens.allowed_access.contains(token) {
        return Some(csc_error(401, "invalid_token", "token expired"));
    }
    None
}

fn credential_json(fx: &Fixture, cred: &CscCredDef) -> Value {
    let _ = fx;
    let (algos, len, curve) = match cred.key {
        CredKey::Rsa => (vec![OID_SHA256_RSA, OID_RSASSA_PSS], 2048, Value::Null),
        CredKey::P256 => (vec![OID_ECDSA_SHA256], 256, Value::String("P-256".into())),
        CredKey::P384 => (vec![OID_ECDSA_SHA384], 384, Value::String("P-384".into())),
    };
    let auth = match cred.auth {
        CscAuthSpec::PinOnly => json!({
            "mode": "explicit",
            "objects": [{"id": "PIN", "type": "pin", "label": "PIN"}],
        }),
        CscAuthSpec::PinAndOtp => json!({
            "mode": "explicit",
            "objects": [
                {"id": "PIN", "type": "pin", "label": "PIN"},
                {"id": "OTP", "type": "otp", "label": "OTP"},
            ],
        }),
        CscAuthSpec::OtpOnlyPassword => json!({
            "mode": "explicit",
            "expression": "OTP",
            "objects": [{
                "type": "Password",
                "id": "OTP",
                "label": "OTP",
                "format": "N",
                "generator": "totp",
            }],
        }),
    };
    json!({
        "credentialID": cred.id,
        "description": cred.id,
        "key": {"status": "enabled", "algo": algos, "len": len, "curve": curve},
        "cert": {
            "status": cred.cert_status,
            "certificates": cred.chain_b64,
            "serialNumber": cred.serial_hint,
        },
        "auth": auth,
        "SCAL": if cred.scal2 { "2" } else { "1" },
        "multisign": 1
    })
}

fn parse_form(body: &[u8]) -> HashMap<String, String> {
    fn percent_decode(value: &str) -> String {
        let bytes = value.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut index = 0;
        while index < bytes.len() {
            match bytes[index] {
                b'+' => {
                    out.push(b' ');
                    index += 1;
                }
                b'%' if index + 2 < bytes.len() => {
                    let hex = |b: u8| match b {
                        b'0'..=b'9' => Some(b - b'0'),
                        b'a'..=b'f' => Some(b - b'a' + 10),
                        b'A'..=b'F' => Some(b - b'A' + 10),
                        _ => None,
                    };
                    if let (Some(high), Some(low)) = (hex(bytes[index + 1]), hex(bytes[index + 2])) {
                        out.push((high << 4) | low);
                        index += 3;
                    } else {
                        out.push(bytes[index]);
                        index += 1;
                    }
                }
                byte => {
                    out.push(byte);
                    index += 1;
                }
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }
    let text = String::from_utf8_lossy(body);
    let mut form = HashMap::new();
    for pair in text.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        form.insert(percent_decode(key), percent_decode(value));
    }
    form
}

fn handle_csc_info(st: &mut CscState) -> HttpResponse {
    match st.fault {
        CscFault::MalformedInfo => HttpResponse::text(200, "application/json", b"{\"specs\":\"2.0".to_vec()),
        CscFault::OversizedInfo => {
            let mut body = b"{\"specs\":\"2.0.0.0\",\"name\":\"".to_vec();
            body.extend(std::iter::repeat_n(b'a', 300 * 1024));
            body.extend_from_slice(b"\"}");
            HttpResponse::text(200, "application/json", body)
        }
        CscFault::RedirectInfo => HttpResponse {
            status: 302,
            headers: vec![("Location".into(), "http://example.invalid/csc/v2/info".into())],
            body: Vec::new(),
        },
        _ => HttpResponse::json(
            200,
            json!({
                "specs": "2.0.0.0",
                "name": "Test CSC Service",
                "logo": "https://example.invalid/logo.png",
                "region": "RO",
                "lang": "en",
                "description": "Local CSC API v2 test service",
                "authType": ["oauth2code", "oauth2client", "external"],
                "oauth2": format!("{}/csc/v2", st.base),
                "asynchronousOperationMode": true,
                "methods": [
                    "credentials/list",
                    "credentials/info",
                    "credentials/getChallenge",
                    "credentials/sendOTP",
                    "credentials/authorize",
                    "credentials/authorizeCheck",
                    "signatures/signHash"
                ],
                "validationInfo": false,
                "signAlgorithms": {
                    "algos": [OID_SHA256_RSA, OID_RSASSA_PSS, OID_ECDSA_SHA256, OID_ECDSA_SHA384],
                    "algoParams": []
                }
            }),
        ),
    }
}

fn handle_csc_token(st: &mut CscState, req: &HttpReq) -> HttpResponse {
    let form = parse_form(&req.body);
    let grant = form.get("grant_type").map(String::as_str).unwrap_or("");
    if grant == "refresh_token" {
        st.tokens.refresh_count += 1;
    }
    if st.tokens.transient_failures > 0 {
        st.tokens.transient_failures -= 1;
        return HttpResponse::json(503, json!({"error": "temporarily_unavailable"}));
    }
    match grant {
        "authorization_code" => {
            let code = form.get("code").map(String::as_str).unwrap_or("");
            let Some((challenge, redirect)) = st.codes.get(code).cloned() else {
                return csc_error(400, "invalid_grant", "Unknown authorization code");
            };
            let verifier = form.get("code_verifier").map(String::as_str).unwrap_or("");
            let sent_redirect = form.get("redirect_uri").map(String::as_str).unwrap_or("");
            if sent_redirect != redirect {
                return csc_error(400, "invalid_grant", "redirect_uri does not match");
            }
            if verifier.is_empty()
                || b64url_nopad(&Sha256::digest(verifier.as_bytes())) != challenge
            {
                return csc_error(
                    400,
                    "invalid_grant",
                    "PKCE code_verifier does not match code_challenge",
                );
            }
            st.tokens.reset();
            HttpResponse::json(
                200,
                json!({
                    "access_token": "access-123",
                    "token_type": "Bearer",
                    "expires_in": 3600,
                    "refresh_token": "refresh-123"
                }),
            )
        }
        "client_credentials" => {
            if form.get("client_id").map(String::as_str) == Some("client-id")
                && form.get("client_secret").map(String::as_str) == Some("client-secret")
            {
                st.tokens.reset();
                HttpResponse::json(
                    200,
                    json!({
                        "access_token": "access-123",
                        "token_type": "Bearer",
                        "expires_in": 3600,
                        "refresh_token": "refresh-123"
                    }),
                )
            } else {
                csc_error(401, "invalid_client", "Client authentication failed")
            }
        }
        "refresh_token" => {
            if form.get("client_id").map(String::as_str) != Some("client-id") {
                return csc_error(400, "invalid_grant", "Refresh token rejected");
            }
            let presented = form.get("refresh_token").map(String::as_str).unwrap_or("");
            let Some(active_refresh) = st.tokens.active_refresh.clone() else {
                return csc_error(400, "invalid_grant", "refresh token revoked");
            };
            if presented != active_refresh {
                let description = if st.tokens.strict || st.tokens.rotate_refresh {
                    "refresh token revoked"
                } else {
                    "Refresh token rejected"
                };
                return csc_error(400, "invalid_grant", description);
            }
            if st.tokens.rotate_refresh {
                st.tokens.next_refresh += 1;
                st.tokens.next_access += 1;
                let refresh = format!("refresh-rot-{}", st.tokens.next_refresh);
                let access = format!("access-rot-{}", st.tokens.next_access);
                st.tokens.active_refresh = Some(refresh.clone());
                st.tokens.active_access = Some(access.clone());
                st.tokens.allowed_access.insert(access.clone());
                HttpResponse::json(
                    200,
                    json!({
                        "access_token": access,
                        "token_type": "Bearer",
                        "expires_in": 3600,
                        "refresh_token": refresh
                    }),
                )
            } else {
                let access = st
                    .tokens
                    .active_access
                    .clone()
                    .unwrap_or_else(|| "access-123".into());
                st.tokens.allowed_access.insert(access.clone());
                HttpResponse::json(
                    200,
                    json!({
                        "access_token": access,
                        "token_type": "Bearer",
                        "expires_in": 3600,
                        "refresh_token": active_refresh
                    }),
                )
            }
        }
        _ => csc_error(400, "unsupported_grant_type", "Unsupported grant type"),
    }
}

fn handle_csc_list(_fx: &Fixture, st: &mut CscState, req: &HttpReq) -> HttpResponse {
    if st.tokens.transient_failures > 0 {
        st.tokens.transient_failures -= 1;
        return HttpResponse::json(503, json!({"error": "temporarily_unavailable"}));
    }
    if let Some(error) = require_bearer(st, req) {
        return error;
    }
    if st.fault == CscFault::OversizedList {
        let mut body = b"{\"credentialIDs\":[\"x\"],\"credentialInfos\":[{\"credentialID\":\"x\",\"description\":\"".to_vec();
        body.extend(std::iter::repeat_n(b'a', (2 * 1024 * 1024) + 4096));
        body.extend_from_slice(b"\"}]}");
        return HttpResponse::text(200, "application/json", body);
    }
    let ids = st.creds.iter().map(|cred| cred.id).collect::<Vec<_>>();
    HttpResponse::json(200, json!({"credentialIDs": ids}))
}

fn handle_csc_info_endpoint(fx: &Fixture, st: &mut CscState, req: &HttpReq) -> HttpResponse {
    if let Some(error) = require_bearer(st, req) {
        return error;
    }
    let Ok(value) = serde_json::from_slice::<Value>(&req.body) else {
        return csc_error(400, "invalid_request", "Request body is not JSON");
    };
    let id = value.get("credentialID").and_then(Value::as_str).unwrap_or("");
    let Some(cred) = st.creds.iter().find(|cred| cred.id == id) else {
        return csc_error(404, "invalid_request", "Unknown credential");
    };
    let mut response = credential_json(fx, cred);
    if value.get("certificates").and_then(Value::as_str) != Some("chain")
        && let Some(cert) = response.pointer_mut("/cert/certificates").and_then(Value::as_array_mut)
    {
        cert.truncate(1);
    }
    HttpResponse::json(200, response)
}

fn handle_csc_challenge(st: &mut CscState, req: &HttpReq) -> HttpResponse {
    if let Some(error) = require_bearer(st, req) {
        return error;
    }
    HttpResponse::json(200, json!({"challenge": "challenge-123"}))
}

fn handle_csc_send_otp(st: &mut CscState, req: &HttpReq) -> HttpResponse {
    if let Some(error) = require_bearer(st, req) {
        return error;
    }
    HttpResponse {
        status: 204,
        headers: Vec::new(),
        body: Vec::new(),
    }
}

fn find_auth_value<'a>(value: &'a Value, id: &str) -> Option<&'a str> {
    value
        .get("authData")
        .and_then(Value::as_array)?
        .iter()
        .find(|entry| entry.get("id").and_then(Value::as_str) == Some(id))
        .and_then(|entry| entry.get("value").and_then(Value::as_str))
}

fn handle_csc_authorize(st: &mut CscState, req: &HttpReq) -> HttpResponse {
    if let Some(error) = require_bearer(st, req) {
        return error;
    }
    let Ok(value) = serde_json::from_slice::<Value>(&req.body) else {
        return csc_error(400, "invalid_request", "Request body is not JSON");
    };
    let credential_id = value.get("credentialID").and_then(Value::as_str).unwrap_or("");
    let Some(cred_index) = st.creds.iter().position(|cred| cred.id == credential_id) else {
        return csc_error(404, "invalid_request", "Unknown credential");
    };
    let cred = st.creds[cred_index].clone();
    let num_signatures = value.get("numSignatures").and_then(Value::as_u64).unwrap_or(0);
    let Some(hashes) = value.get("hashes").and_then(Value::as_array) else {
        return csc_error(400, "invalid_request", "Missing hashes");
    };
    let hash_oid = value.get("hashAlgorithmOID").and_then(Value::as_str).unwrap_or("");
    let expected_len = match hash_oid {
        OID_SHA256 => 32,
        OID_SHA384 => 48,
        _ => {
            return csc_error(400, "unsupported_algorithm", "Unsupported hash algorithm OID");
        }
    };
    if hashes.is_empty()
        || usize::try_from(num_signatures).ok() != Some(hashes.len())
    {
        return csc_error(400, "invalid_request", "numSignatures must match hashes");
    }
    for hash in hashes {
        let Some(text) = hash.as_str() else {
            return csc_error(400, "invalid_request", "Hash is not a string");
        };
        let Ok(raw) = b64_decode(text) else {
            return csc_error(400, "invalid_request", "Hash is not base64");
        };
        if raw.len() != expected_len {
            return csc_error(400, "invalid_request", "Hash length does not match hashAlgorithmOID");
        }
    }
    if let Some(entries) = value.get("authData").and_then(Value::as_array) {
        let mut seen = std::collections::HashSet::new();
        for entry in entries {
            let id = entry.get("id").and_then(Value::as_str).unwrap_or("");
            if !seen.insert(id) {
                return csc_error(400, "invalid_request", "Duplicate authData ID");
            }
        }
    }
    if matches!(cred.auth, CscAuthSpec::PinOnly | CscAuthSpec::PinAndOtp) {
        let pin = find_auth_value(&value, "PIN");
        if pin.is_none() {
            return csc_error(401, "invalid_authentication_data", "Missing PIN authentication data");
        }
        let pin = pin.unwrap_or("");
        if pin == "000000" {
            return csc_error(401, "invalid_pin", "Invalid PIN");
        }
        if pin == "LOCKED" {
            return csc_error(401, "pin_locked", "PIN locked");
        }
        if pin != "123456" {
            return csc_error(401, "invalid_pin", "Invalid PIN");
        }
    }
    if matches!(cred.auth, CscAuthSpec::PinAndOtp | CscAuthSpec::OtpOnlyPassword) {
        let otp = find_auth_value(&value, "OTP");
        if otp.is_none() {
            return csc_error(401, "invalid_authentication_data", "Missing OTP authentication data");
        }
        let otp = otp.unwrap_or("");
        if otp == "OTP-EXPIRED" {
            return csc_error(401, "otp_expired", "OTP expired");
        }
        if otp != "654321" {
            return csc_error(401, "invalid_otp", "Invalid one-time code");
        }
    }
    if cred.auth == CscAuthSpec::OtpOnlyPassword {
        let count = value
            .get("authData")
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(0);
        if count != 1 {
            return csc_error(400, "invalid_request", "Expected exactly one authData entry for OTP-only credential");
        }
    }
    if st.async_authorize {
        st.pending.insert("auth-handle-1".into(), "sad-valid".into());
        HttpResponse::json(202, json!({"handle": "auth-handle-1"}))
    } else {
        HttpResponse::json(200, json!({"SAD": "sad-valid", "expiresIn": 3600}))
    }
}

fn handle_csc_authorize_check(st: &mut CscState, req: &HttpReq) -> HttpResponse {
    if let Some(error) = require_bearer(st, req) {
        return error;
    }
    let Ok(value) = serde_json::from_slice::<Value>(&req.body) else {
        return csc_error(400, "invalid_request", "Request body is not JSON");
    };
    let handle = value.get("handle").and_then(Value::as_str).unwrap_or("");
    match st.pending.get(handle).cloned() {
        Some(sad) => HttpResponse::json(200, json!({"SAD": sad, "expiresIn": 3600})),
        None => csc_error(400, "invalid_sad", "Invalid or expired authorization handle"),
    }
}

fn sign_hash_with_credential(
    fx: &Fixture,
    cred: &CscCredDef,
    sign_algo: &str,
    digest: &[u8],
    ecdsa_raw: bool,
) -> Result<Vec<u8>, &'static str> {
    match (&cred.key, sign_algo) {
        (CredKey::Rsa, OID_SHA256_RSA | OID_RSA_ENCRYPTION) => {
            if digest.len() != 32 {
                return Err("Digest length does not match signing algorithm");
            }
            let key = RsaPkcs1SigningKey::<Sha256>::new(fx.csc_rsa_key.clone());
            let signature: rsa::pkcs1v15::Signature =
                key.sign_prehash(digest).map_err(|_| "RSA signing failed")?;
            Ok(signature.to_vec())
        }
        (CredKey::Rsa, OID_RSASSA_PSS) => {
            if digest.len() != 32 {
                return Err("Digest length does not match signing algorithm");
            }
            let key = RsaPssSigningKey::<Sha256>::new_with_salt_len(fx.csc_rsa_key.clone(), 32);
            let signature: rsa::pss::Signature =
                key.sign_prehash(digest).map_err(|_| "RSA-PSS signing failed")?;
            Ok(signature.to_vec())
        }
        (CredKey::P256, OID_ECDSA_SHA256) => {
            if digest.len() != 32 {
                return Err("Digest length does not match signing algorithm");
            }
            let signature: p256::ecdsa::Signature = fx
                .csc_p256_key
                .sign_prehash(digest)
                .map_err(|_| "P-256 signing failed")?;
            if ecdsa_raw {
                Ok(signature.to_bytes().as_slice().to_vec())
            } else {
                Ok(signature.to_der().as_bytes().to_vec())
            }
        }
        (CredKey::P384, OID_ECDSA_SHA384) => {
            if digest.len() != 48 {
                return Err("Digest length does not match signing algorithm");
            }
            let signature: p384::ecdsa::Signature = fx
                .csc_p384_key
                .sign_prehash(digest)
                .map_err(|_| "P-384 signing failed")?;
            if ecdsa_raw {
                Ok(signature.to_bytes().as_slice().to_vec())
            } else {
                Ok(signature.to_der().as_bytes().to_vec())
            }
        }
        _ => Err("Algorithm does not match the credential key"),
    }
}

fn handle_csc_sign_hash(fx: &Fixture, st: &mut CscState, req: &HttpReq) -> HttpResponse {
    if let Some(error) = require_bearer(st, req) {
        return error;
    }
    match st.fault {
        CscFault::RedirectSignHash => {
            return HttpResponse {
                status: 302,
                headers: vec![("Location".into(), "http://example.invalid/redirect".into())],
                body: Vec::new(),
            };
        }
        CscFault::OversizedSignHash => {
            let mut body = b"{\"signatures\":[\"".to_vec();
            body.extend(std::iter::repeat_n(b'A', 300 * 1024));
            body.extend_from_slice(b"\"]}");
            return HttpResponse::text(200, "application/json", body);
        }
        CscFault::MalformedSignHash => {
            return HttpResponse::text(200, "application/json", b"{\"signatures\":[\"".to_vec());
        }
        _ => {}
    }
    let Ok(value) = serde_json::from_slice::<Value>(&req.body) else {
        return csc_error(400, "invalid_request", "Request body is not JSON");
    };
    let credential_id = value.get("credentialID").and_then(Value::as_str).unwrap_or("");
    let Some(cred) = st.creds.iter().find(|cred| cred.id == credential_id).cloned() else {
        return csc_error(404, "invalid_request", "Unknown credential");
    };
    if value.get("SAD").and_then(Value::as_str) != Some("sad-valid") {
        return csc_error(401, "invalid_sad", "Invalid or expired SAD");
    }
    let Some(hashes) = value.get("hashes").and_then(Value::as_array) else {
        return csc_error(400, "invalid_request", "Missing hashes");
    };
    if hashes.len() != 1 {
        return csc_error(400, "invalid_request", "signHash requires one hash");
    }
    let Some(hash_text) = hashes[0].as_str() else {
        return csc_error(400, "invalid_request", "Hash is not a string");
    };
    let Ok(digest) = b64_decode(hash_text) else {
        return csc_error(400, "invalid_request", "Hash is not base64");
    };
    if !matches!(digest.len(), 32 | 48 | 64) {
        return csc_error(400, "invalid_request", "Digest must be 32, 48 or 64 bytes");
    }
    let sign_algo = value.get("signAlgo").and_then(Value::as_str).unwrap_or("");
    if sign_algo == OID_RSASSA_PSS {
        let Some(params_text) = value.get("signAlgoParams").and_then(Value::as_str) else {
            return csc_error(400, "unsupported_algorithm", "Missing PSS parameters");
        };
        let Ok(params) = b64_decode(params_text) else {
            return csc_error(400, "unsupported_algorithm", "PSS parameters are not base64");
        };
        if params.len() != 54 || AnyRef::from_der(&params).is_err() {
            return csc_error(
                400,
                "unsupported_algorithm",
                "PSS parameters must be 54-byte DER",
            );
        }
    }
    let expected_len = match sign_algo {
        OID_SHA256_RSA | OID_RSA_ENCRYPTION | OID_RSASSA_PSS | OID_ECDSA_SHA256 => 32,
        OID_ECDSA_SHA384 => 48,
        _ => return csc_error(400, "unsupported_algorithm", "Unsupported signing algorithm"),
    };
    if digest.len() != expected_len {
        return csc_error(400, "invalid_request", "Digest length does not match signing algorithm");
    }
    let mut signature = match sign_hash_with_credential(fx, &cred, sign_algo, &digest, st.ecdsa_raw) {
        Ok(signature) => signature,
        Err(message) => return csc_error(400, "unsupported_algorithm", message),
    };
    if st.fault == CscFault::CorruptedSignature
        && let Some(byte) = signature.last_mut()
    {
        *byte ^= 0x01;
    }
    HttpResponse::json(200, json!({"signatures": [b64(&signature)]}))
}

fn handle_csc(fx: &Fixture, state: &Arc<Mutex<CscState>>, req: &HttpReq) -> HttpResponse {
    let mut st = state.lock().unwrap_or_else(|p| p.into_inner());
    match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/csc/v2/info") => handle_csc_info(&mut st),
        ("POST", "/csc/v2/oauth2/token") => handle_csc_token(&mut st, req),
        ("POST", "/csc/v2/credentials/list") => handle_csc_list(fx, &mut st, req),
        ("POST", "/csc/v2/credentials/info") => handle_csc_info_endpoint(fx, &mut st, req),
        ("POST", "/csc/v2/credentials/getChallenge") => handle_csc_challenge(&mut st, req),
        ("POST", "/csc/v2/credentials/sendOTP") => handle_csc_send_otp(&mut st, req),
        ("POST", "/csc/v2/credentials/authorize") => handle_csc_authorize(&mut st, req),
        ("POST", "/csc/v2/credentials/authorizeCheck") => handle_csc_authorize_check(&mut st, req),
        ("POST", "/csc/v2/signatures/signHash") => handle_csc_sign_hash(fx, &mut st, req),
        _ => csc_error(404, "not_found", "Unknown CSC method"),
    }
}

// The desktop never permits cleartext, even for loopback. Give the trial its own CA
// and serve the same CSC endpoints through TLS, with the app's normal validation.
pub(crate) struct DesktopCscControl {
    state: Arc<Mutex<CscState>>,
}

impl DesktopCscControl {
    fn lock(&self) -> std::sync::MutexGuard<'_, CscState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(crate) fn register_code(&self, code: &str, challenge: &str, redirect_uri: &str) {
        self.lock()
            .codes
            .insert(code.to_string(), (challenge.to_string(), redirect_uri.to_string()));
    }

    pub(crate) fn set_rotate_refresh(&self, on: bool) {
        self.lock().tokens.rotate_refresh = on;
    }

    pub(crate) fn revoke_tokens(&self) {
        self.lock().tokens.revoke();
    }

    pub(crate) fn set_transient_failure(&self, count: usize) {
        self.lock().tokens.transient_failures = count;
    }

    pub(crate) fn reset_tokens(&self) {
        self.lock().tokens.reset();
    }

    pub(crate) fn refresh_count(&self) -> usize {
        self.lock().tokens.refresh_count
    }

    pub(crate) fn active_refresh_token(&self) -> Option<String> {
        self.lock().tokens.active_refresh.clone()
    }
}

fn desktop_provider_with(
    dir: &Path,
    cred_id: &str,
    strict_tokens: bool,
) -> Result<(MockHttp, String, std::path::PathBuf, DesktopCscControl), String> {
    use p256::pkcs8::EncodePrivateKey;
    use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
    let ca = make_ca(80, "RO", "Test signing service CA", 82)?;
    let ca_path = dir.join("service-ca.der");
    fs::write(&ca_path, &ca.der).map_err(|e| e.to_string())?;
    let key = p256::ecdsa::SigningKey::from_slice(&[81; 32]).map_err(|e| e.to_string())?;
    let public = SubjectPublicKeyInfo::from_key(key.verifying_key()).map_err(|e| e.to_string())?;
    let san = GeneralName::IpAddress(OctetString::new(vec![127,0,0,1]).map_err(|e|e.to_string())?);
    let (_, cert) = build_cert(&ca.name, &"CN=localhost".parse().map_err(|e: der::Error| e.to_string())?,
        83, T_2024, T_2035, public, &ca.key,
        vec![basic_constraints(false)?, make_extension("2.5.29.17",false,&vec![san])?])?;
    let private = key.to_pkcs8_der().map_err(|e|e.to_string())?;
    let config = rustls::ServerConfig::builder().with_no_client_auth()
        .with_single_cert(vec![CertificateDer::from(cert)],PrivatePkcs8KeyDer::from(private.as_bytes().to_vec()).into())
        .map_err(|e|e.to_string())?;
    let fx = fixture().map_err(|e|e.message)?;
    let cred = fx
        .csc_creds
        .iter()
        .find(|cred| cred.id == cred_id)
        .cloned()
        .ok_or_else(|| format!("missing desktop CSC fixture credential {cred_id}"))?;
    let state = Arc::new(Mutex::new(CscState {
        base: String::new(), fault: CscFault::Normal, ecdsa_raw: false, async_authorize: false,
        codes: HashMap::new(), pending: HashMap::new(), creds: vec![cred],
        tokens: CscTokenState::new(strict_tokens),
    }));
    let shared = state.clone();
    let http = MockHttp::serve(move |req| handle_csc(fx, &shared, req),Some(Arc::new(config)))
        .map_err(|e|e.to_string())?;
    let url = format!("https://{}",http.addr());
    state.lock().unwrap_or_else(|p|p.into_inner()).base = url.clone();
    let control = DesktopCscControl { state };
    Ok((http, url, ca_path, control))
}

fn desktop_provider_for(dir: &Path, cred_id: &str) -> Result<(impl Drop, String, std::path::PathBuf), String> {
    let (http, url, ca_path, _control) = desktop_provider_with(dir, cred_id, false)?;
    Ok((http, url, ca_path))
}

pub(crate) fn desktop_provider(dir: &Path) -> Result<(impl Drop, String, std::path::PathBuf), String> {
    desktop_provider_for(dir, "cred-rsa-rootfirst")
}

pub(crate) fn desktop_otp_only_provider(dir: &Path) -> Result<(impl Drop, String, std::path::PathBuf), String> {
    desktop_provider_for(dir, "cred-otp-password")
}

pub(crate) fn desktop_keychain_provider(
    dir: &Path,
) -> Result<(MockHttp, String, std::path::PathBuf, DesktopCscControl), String> {
    desktop_provider_with(dir, "cred-otp-password", true)
}

impl MockCsc {
    fn start(fx: &'static Fixture) -> Result<Self, Failure> {
        let state = Arc::new(Mutex::new(CscState {
            base: String::new(),
            fault: CscFault::Normal,
            ecdsa_raw: false,
            async_authorize: false,
            codes: HashMap::new(),
            pending: HashMap::new(),
            creds: fx.csc_creds.clone(),
            tokens: CscTokenState::new(false),
        }));
        let http = ok(
            "csc-server",
            MockHttp::start({
                let state = state.clone();
                move |req| handle_csc(fx, &state, req)
            }),
        )?;
        let base = format!("http://{}", http.addr());
        state.lock().unwrap_or_else(|p| p.into_inner()).base = base.clone();
        Ok(Self { http, base, state })
    }

    fn set_fault(&self, fault: CscFault) {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).fault = fault;
    }

    fn set_ecdsa_raw(&self, raw: bool) {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).ecdsa_raw = raw;
    }

    fn set_async_authorize(&self, value: bool) {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).async_authorize = value;
    }

    fn register_code(&self, code: &str, challenge: &str, redirect: &str) {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .codes
            .insert(code.to_string(), (challenge.to_string(), redirect.to_string()));
    }

    fn addr(&self) -> SocketAddr {
        self.http.addr()
    }

    fn requests(&self) -> Vec<HttpReq> {
        self.http.requests()
    }
}

// ---- TSA mock ---------------------------------------------------------------------------------

#[derive(Sequence)]
struct TsaRequestImprint {
    algorithm: AlgorithmIdentifierOwned,
    hash: OctetString,
}

#[derive(Sequence)]
struct TsaRequest {
    version: u8,
    imprint: TsaRequestImprint,
    nonce: Uint,
    cert_req: bool,
}

#[derive(Sequence)]
struct TstImprint {
    algorithm: AlgorithmIdentifierOwned,
    hash: OctetString,
}

#[derive(Sequence)]
struct TstInfo {
    version: u8,
    policy: ObjectIdentifier,
    imprint: TstImprint,
    serial: Int,
    time: Any,
    nonce: Option<Uint>,
}

#[derive(Sequence)]
struct EssCertIdV2 {
    cert_hash: OctetString,
}

#[derive(Sequence)]
struct SigningCertificateV2 {
    certs: Vec<EssCertIdV2>,
}

#[derive(Sequence)]
struct TsaResponse {
    status: Vec<Any>,
    token: Option<ContentInfo>,
}

fn issue_tsa_token(
    fx: &Fixture,
    imprint: &[u8],
    time_unix: u64,
    nonce: Option<Uint>,
    serial: i32,
) -> Result<Vec<u8>, String> {
    let gen_time = GeneralizedTime::from_unix_duration(Duration::from_secs(time_unix))
        .map_err(|e| e.to_string())?;
    let info = TstInfo {
        version: 1,
        policy: ObjectIdentifier::new_unwrap("1.2.3.4"),
        imprint: TstImprint {
            algorithm: AlgorithmIdentifierOwned {
                oid: ObjectIdentifier::new_unwrap(OID_SHA256),
                parameters: None,
            },
            hash: OctetString::new(imprint.to_vec()).map_err(|e| e.to_string())?,
        },
        serial: Int::try_from(serial).map_err(|e| e.to_string())?,
        time: Any::encode_from(&gen_time).map_err(|e| e.to_string())?,
        nonce,
    };
    let info_der = info.to_der().map_err(|e| e.to_string())?;
    let digest = OctetString::new(Sha256::digest(&info_der).to_vec()).map_err(|e| e.to_string())?;
    let binding = SigningCertificateV2 {
        certs: vec![EssCertIdV2 {
            cert_hash: OctetString::new(Sha256::digest(&fx.tsa_leaf_der).to_vec())
                .map_err(|e| e.to_string())?,
        }],
    };
    let attribute = |oid: &str, value: Any| -> Result<Attribute, String> {
        Ok(Attribute {
            oid: ObjectIdentifier::new_unwrap(oid),
            values: vec![value].try_into().map_err(|e| format!("attribute values: {e}"))?,
        })
    };
    let attrs = Attributes::try_from(vec![
        attribute(OID_CONTENT_TYPE, Any::encode_from(&ObjectIdentifier::new_unwrap(OID_TST_INFO)).map_err(|e| e.to_string())?)?,
        attribute(OID_MESSAGE_DIGEST, Any::encode_from(&digest).map_err(|e| e.to_string())?)?,
        attribute(OID_SIGNING_CERT_V2, Any::encode_from(&binding).map_err(|e| e.to_string())?)?,
    ])
    .map_err(|e: der::Error| e.to_string())?;
    let attrs_der = attrs.to_der().map_err(|e| e.to_string())?;
    let signature: p256::ecdsa::DerSignature = fx.tsa_leaf_key.sign(&attrs_der);
    let tbs = fx.tsa_leaf_cert.tbs_certificate();
    let digest_alg = AlgorithmIdentifierOwned {
        oid: ObjectIdentifier::new_unwrap(OID_SHA256),
        parameters: None,
    };
    let signer = SignerInfo {
        version: CmsVersion::V1,
        sid: SignerIdentifier::IssuerAndSerialNumber(IssuerAndSerialNumber {
            issuer: tbs.issuer().clone(),
            serial_number: tbs.serial_number().clone(),
        }),
        digest_alg: digest_alg.clone(),
        signed_attrs: Some(attrs),
        signature_algorithm: AlgorithmIdentifierOwned {
            oid: ObjectIdentifier::new_unwrap(OID_ECDSA_SHA256),
            parameters: None,
        },
        signature: OctetString::new(signature.as_bytes().to_vec()).map_err(|e| e.to_string())?,
        unsigned_attrs: None,
    };
    let signed = SignedData {
        version: CmsVersion::V1,
        digest_algorithms: vec![digest_alg].try_into().map_err(|e: der::Error| e.to_string())?,
        encap_content_info: EncapsulatedContentInfo {
            econtent_type: ObjectIdentifier::new_unwrap(OID_TST_INFO),
            econtent: Some(
                Any::encode_from(&OctetString::new(info_der).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?,
            ),
        },
        certificates: Some(
            vec![CertificateChoices::Certificate(fx.tsa_leaf_cert.clone())]
                .try_into()
                .map_err(|e: der::Error| e.to_string())?,
        ),
        crls: None,
        signer_infos: vec![signer].try_into().map_err(|e: der::Error| e.to_string())?,
    };
    let content_info = ContentInfo {
        content_type: ObjectIdentifier::new_unwrap(OID_SIGNED_DATA),
        content: Any::encode_from(&signed).map_err(|e| e.to_string())?,
    };
    content_info.to_der().map_err(|e| e.to_string())
}

struct MockTsa {
    http: MockHttp,
    url: String,
}

impl MockTsa {
    fn start(fx: &'static Fixture) -> Result<Self, Failure> {
        let serial = Arc::new(AtomicI32::new(1));
        let http = ok(
            "tsa-server",
            MockHttp::start(move |req| {
                let Ok(request) = TsaRequest::from_der(&req.body) else {
                    return HttpResponse::text(400, "text/plain", b"bad request".to_vec());
                };
                let time = now_unix().unwrap_or(TSA_HISTORICAL_TIME);
                let current_serial = serial.fetch_add(1, Ordering::SeqCst);
                let Ok(token_der) = issue_tsa_token(
                    fx,
                    request.imprint.hash.as_bytes(),
                    time,
                    Some(request.nonce),
                    current_serial,
                ) else {
                    return HttpResponse::text(500, "text/plain", b"token error".to_vec());
                };
                let Ok(token) = ContentInfo::from_der(&token_der) else {
                    return HttpResponse::text(500, "text/plain", b"token decode error".to_vec());
                };
                let Ok(status) = Any::encode_from(&0u8) else {
                    return HttpResponse::text(500, "text/plain", b"status error".to_vec());
                };
                let response = TsaResponse {
                    status: vec![status],
                    token: Some(token),
                };
                match response.to_der() {
                    Ok(body) => HttpResponse::text(200, "application/timestamp-reply", body),
                    Err(_) => HttpResponse::text(500, "text/plain", b"response error".to_vec()),
                }
            }),
        )?;
        let url = format!("http://{}/tsa", http.addr());
        Ok(Self { http, url })
    }

    fn url(&self) -> &str {
        &self.url
    }

    fn addr(&self) -> SocketAddr {
        self.http.addr()
    }
}

// ---- EUTL XML and cache helpers ---------------------------------------------------------------

fn sign_tsl_xml(body: &str, signer_b64: &str, signer_key: &p256::ecdsa::SigningKey) -> Result<String, String> {
    let template = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<TrustServiceStatusList xmlns="http://uri.etsi.org/02231/v2#" xmlns:add="http://uri.etsi.org/02231/v2/additionaltypes#" xmlns:ds="http://www.w3.org/2000/09/xmldsig#" xmlns:ecc="http://uri.etsi.org/TrstSvc/SvcInfoExt/eSigDir-1999-93-EC-TrustedList/#" xmlns:xades="http://uri.etsi.org/01903/v1.3.2#">
  <ds:Signature Id="sig1">
    <ds:SignedInfo>
      <ds:CanonicalizationMethod Algorithm="http://www.w3.org/2001/10/xml-exc-c14n#"/>
      <ds:SignatureMethod Algorithm="http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha256"/>
      <ds:Reference URI="">
        <ds:Transforms>
          <ds:Transform Algorithm="http://www.w3.org/2000/09/xmldsig#enveloped-signature"/>
          <ds:Transform Algorithm="http://www.w3.org/2001/10/xml-exc-c14n#"/>
        </ds:Transforms>
        <ds:DigestMethod Algorithm="http://www.w3.org/2001/04/xmlenc#sha256"/>
        <ds:DigestValue>DIGESTPLACEHOLDER</ds:DigestValue>
      </ds:Reference>
    </ds:SignedInfo>
    <ds:SignatureValue>SIGPLACEHOLDER</ds:SignatureValue>
    <ds:KeyInfo><ds:X509Data><ds:X509Certificate>{signer_b64}</ds:X509Certificate></ds:X509Data></ds:KeyInfo>
  </ds:Signature>
  {body}
</TrustServiceStatusList>"#
    );
    let document = roxmltree::Document::parse(&template).map_err(|e| e.to_string())?;
    let root = document.root_element();
    let signature = document
        .descendants()
        .find(|node| node.is_element() && node.has_tag_name((DS_NS, "Signature")))
        .ok_or_else(|| "missing ds:Signature".to_string())?;
    let digest_input = eutl::c14n::exc_c14n_bytes(root, Some(signature.id()), &[], 16 * 1024 * 1024)?;
    let digest_b64 = b64(&Sha256::digest(&digest_input));
    let with_digest = template.replacen("DIGESTPLACEHOLDER", &digest_b64, 1);
    let document = roxmltree::Document::parse(&with_digest).map_err(|e| e.to_string())?;
    let signed_info = document
        .descendants()
        .find(|node| node.is_element() && node.has_tag_name((DS_NS, "SignedInfo")))
        .ok_or_else(|| "missing ds:SignedInfo".to_string())?;
    let signed_info_bytes = eutl::c14n::exc_c14n_bytes(signed_info, None, &[], 1 << 20)?;
    let hash = Sha256::digest(&signed_info_bytes);
    let signature: p256::ecdsa::Signature = signer_key
        .sign_prehash(&hash)
        .map_err(|e| e.to_string())?;
    let signature_bytes = signature.to_bytes();
    let signature_b64 = b64(signature_bytes.as_slice());
    Ok(with_digest.replacen("SIGPLACEHOLDER", &signature_b64, 1))
}

fn status_uri(status: &str) -> String {
    match status {
        "withdrawn" => "http://uri.etsi.org/TrstSvc/TrustedList/Svcstatus/withdrawn".into(),
        _ => "http://uri.etsi.org/TrstSvc/TrustedList/Svcstatus/granted".into(),
    }
}

fn qualification_xml(tails: &[&str], criteria: &str) -> String {
    let qualifiers = tails
        .iter()
        .map(|tail| {
            format!(
                r#"<ecc:Qualifier uri="http://uri.etsi.org/TrstSvc/TrustedList/SvcInfoExt/{tail}"/>"#
            )
        })
        .collect::<String>();
    format!(
        r#"<ServiceInformationExtensions><ecc:Qualifications><ecc:QualificationElement><ecc:Qualifiers>{qualifiers}</ecc:Qualifiers>{criteria}</ecc:QualificationElement></ecc:Qualifications></ServiceInformationExtensions>"#
    )
}

fn signing_criteria_xml() -> &'static str {
    r#"<ecc:CriteriaList assert="all"><ecc:KeyUsage><ecc:KeyUsageBit name="digitalSignature">true</ecc:KeyUsageBit></ecc:KeyUsage></ecc:CriteriaList>"#
}

fn qualifiers_xml(tail: Option<&str>) -> String {
    let Some(tail) = tail else { return String::new() };
    qualification_xml(&[tail], signing_criteria_xml())
}

fn raw_service_xml(
    kind: &str,
    name: &str,
    cert_b64: &str,
    status: &str,
    start: &str,
    extensions: &str,
) -> String {
    format!(
        r#"<TSPService><ServiceInformation><ServiceTypeIdentifier>{kind}</ServiceTypeIdentifier><ServiceName><Name xml:lang="en">{name}</Name></ServiceName><ServiceDigitalIdentity><DigitalId><X509Certificate>{cert_b64}</X509Certificate></DigitalId></ServiceDigitalIdentity><ServiceStatus>{}</ServiceStatus><StatusStartingTime>{start}</StatusStartingTime>{extensions}</ServiceInformation></TSPService>"#,
        status_uri(status)
    )
}

fn service_xml(service: &ServiceDef) -> Result<String, String> {
    let Some(first) = service.slices.first() else {
        return Err("service has no slices".into());
    };
    let mut out = format!(
        r#"<TSPService><ServiceInformation><ServiceTypeIdentifier>{}</ServiceTypeIdentifier><ServiceName><Name xml:lang="en">{}</Name></ServiceName><ServiceDigitalIdentity><DigitalId><X509Certificate>{}</X509Certificate></DigitalId></ServiceDigitalIdentity><ServiceStatus>{}</ServiceStatus><StatusStartingTime>{}</StatusStartingTime>{}</ServiceInformation>"#,
        service.kind,
        service.name,
        service.cert_b64,
        status_uri(first.status),
        first.start,
        qualifiers_xml(first.qualifier)
    );
    if service.slices.len() > 1 {
        out.push_str("<ServiceHistory>");
        for slice in &service.slices[1..] {
            let _ = write!(
                out,
                r#"<ServiceHistoryInstance><ServiceStatus>{}</ServiceStatus><StatusStartingTime>{}</StatusStartingTime>{}</ServiceHistoryInstance>"#,
                status_uri(slice.status),
                slice.start,
                qualifiers_xml(slice.qualifier)
            );
        }
        out.push_str("</ServiceHistory>");
    }
    out.push_str("</TSPService>");
    Ok(out)
}

fn build_signed_tsl_xml(
    fx: &Fixture,
    services: &str,
    sequence: u64,
    territory: &str,
) -> Result<String, String> {
    let body = format!(
        r#"<SchemeInformation><TSLVersionIdentifier>6</TSLVersionIdentifier><TSLSequenceNumber>{sequence}</TSLSequenceNumber><ListIssueDateTime>2025-01-01T00:00:00Z</ListIssueDateTime><NextUpdate><dateTime>2035-01-01T00:00:00Z</dateTime></NextUpdate><SchemeTerritory>{territory}</SchemeTerritory></SchemeInformation><TrustServiceProviderList><TrustServiceProvider><TSPInformation><TSPName><Name xml:lang="en">Example Qualified Trust RO</Name></TSPName></TSPInformation><TSPServices>{services}</TSPServices></TrustServiceProvider></TrustServiceProviderList>"#
    );
    sign_tsl_xml(&body, &fx.nat_signer.b64, &fx.nat_signer.key)
}

fn build_ro_tsl_xml(fx: &Fixture) -> Result<String, String> {
    let mut services = String::new();
    for service in &fx.services {
        services.push_str(&service_xml(service)?);
    }
    build_signed_tsl_xml(fx, &services, 1, "RO")
}

fn build_lotl_xml_full(
    fx: &Fixture,
    base: &str,
    sequence: u64,
    root_tsl_type: &str,
    territory: &str,
) -> Result<String, String> {
    let eu_url = format!("{base}/eu-lotl.xml");
    let pdf_url = format!("{base}/tsl-ro.pdf");
    let ro_url = format!("{base}/tsl-ro.xml");
    let pt_url = format!("{base}/tsl-pt.xml");
    let body = format!(
        r#"<SchemeInformation><TSLVersionIdentifier>6</TSLVersionIdentifier><TSLSequenceNumber>{sequence}</TSLSequenceNumber><ListIssueDateTime>2025-01-01T00:00:00Z</ListIssueDateTime><NextUpdate><dateTime>2035-01-01T00:00:00Z</dateTime></NextUpdate><SchemeTerritory>{territory}</SchemeTerritory><TSLType>{root_tsl_type}</TSLType><PointersToOtherTSL><OtherTSLPointer><ServiceDigitalIdentities><ServiceDigitalIdentity><DigitalId><X509Certificate>{lotl_cert}</X509Certificate></DigitalId></ServiceDigitalIdentity></ServiceDigitalIdentities><TSLLocation>{eu_url}</TSLLocation><add:AdditionalInformation><add:MimeType>application/vnd.etsi.tsl+xml</add:MimeType><SchemeTerritory>EU</SchemeTerritory><TSLType>http://uri.etsi.org/TrstSvc/TrustedList/TSLType/EUlistofthelists</TSLType></add:AdditionalInformation></OtherTSLPointer><OtherTSLPointer><ServiceDigitalIdentities><ServiceDigitalIdentity><DigitalId><X509Certificate>{nat_cert}</X509Certificate></DigitalId></ServiceDigitalIdentity></ServiceDigitalIdentities><TSLLocation>{pdf_url}</TSLLocation><add:AdditionalInformation><add:MimeType>application/pdf</add:MimeType><SchemeTerritory>RO</SchemeTerritory><TSLType>http://uri.etsi.org/TrstSvc/TrustedList/TSLType/EUgeneric</TSLType></add:AdditionalInformation></OtherTSLPointer><OtherTSLPointer><ServiceDigitalIdentities><ServiceDigitalIdentity><DigitalId><X509Certificate>{nat_cert}</X509Certificate></DigitalId></ServiceDigitalIdentity></ServiceDigitalIdentities><TSLLocation>{ro_url}</TSLLocation><add:AdditionalInformation><add:MimeType>application/vnd.etsi.tsl+xml</add:MimeType><SchemeTerritory>RO</SchemeTerritory><TSLType>http://uri.etsi.org/TrstSvc/TrustedList/TSLType/EUgeneric</TSLType></add:AdditionalInformation></OtherTSLPointer><OtherTSLPointer><ServiceDigitalIdentities><ServiceDigitalIdentity><DigitalId><X509Certificate>{pt_cert}</X509Certificate></DigitalId></ServiceDigitalIdentity></ServiceDigitalIdentities><TSLLocation>{pt_url}</TSLLocation><add:AdditionalInformation><add:MimeType>application/vnd.etsi.tsl+xml</add:MimeType><SchemeTerritory>PT</SchemeTerritory><TSLType>http://uri.etsi.org/TrstSvc/TrustedList/TSLType/EUgeneric</TSLType></add:AdditionalInformation></OtherTSLPointer></PointersToOtherTSL></SchemeInformation>"#,
        lotl_cert = fx.lotl_signer.b64,
        nat_cert = fx.nat_signer.b64,
        pt_cert = fx.pt_signer.b64,
    );
    sign_tsl_xml(&body, &fx.lotl_signer.b64, &fx.lotl_signer.key)
}

fn build_lotl_xml(fx: &Fixture, base: &str) -> Result<String, String> {
    build_lotl_xml_full(fx, base, 1, EU_LOTL_TYPE, "EU")
}

fn tamper_ro_xml(xml: &str) -> Result<String, String> {
    let marker = "Example Qualified Trust RO";
    let position = xml.find(marker).ok_or_else(|| "RO TSP marker missing".to_string())?;
    let mut tampered = xml.to_string();
    tampered.replace_range(position..position + marker.len(), "Example Qualified Trust RO!");
    Ok(tampered)
}

#[derive(Clone)]
struct Route {
    status: u16,
    content_type: String,
    body: Vec<u8>,
}

struct EutlMock {
    http: MockHttp,
    base: String,
    lotl_xml: String,
    ro_xml: String,
    tampered_ro_xml: String,
}

impl EutlMock {
    fn start(fx: &Fixture) -> Result<Self, Failure> {
        Self::start_with_sequence(fx, 1)
    }

    fn start_with_sequence(fx: &Fixture, lotl_sequence: u64) -> Result<Self, Failure> {
        let routes = Arc::new(Mutex::new(HashMap::<String, Route>::new()));
        let route_handle = routes.clone();
        let http = ok(
            "eutl-server",
            MockHttp::start(move |req| {
                let path = req.path.split('?').next().unwrap_or(req.path.as_str()).to_string();
                let guard = route_handle.lock().unwrap_or_else(|p| p.into_inner());
                match guard.get(&path) {
                    Some(route) => HttpResponse::text(route.status, &route.content_type, route.body.clone()),
                    None => HttpResponse::text(404, "text/plain", b"not found".to_vec()),
                }
            }),
        )?;
        let base = format!("http://{}", http.addr());
        let lotl_xml = build_lotl_xml_full(fx, &base, lotl_sequence, EU_LOTL_TYPE, "EU")
            .map_err(|e| Failure::assert("eutl-lotl-xml", e))?;
        let ro_xml = build_ro_tsl_xml(fx).map_err(|e| Failure::assert("eutl-ro-xml", e))?;
        let tampered_ro_xml = tamper_ro_xml(&ro_xml).map_err(|e| Failure::assert("eutl-tamper", e))?;
        {
            let mut table = routes.lock().unwrap_or_else(|p| p.into_inner());
            table.insert(
                "/eu-lotl.xml".into(),
                Route { status: 200, content_type: "application/xml".into(), body: lotl_xml.as_bytes().to_vec() },
            );
            table.insert(
                "/tsl-ro.xml".into(),
                Route { status: 200, content_type: "application/xml".into(), body: ro_xml.as_bytes().to_vec() },
            );
            table.insert(
                "/tsl-ro.pdf".into(),
                Route {
                    status: 200,
                    content_type: "application/pdf".into(),
                    body: b"%PDF-1.7\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n%%EOF\n".to_vec(),
                },
            );
            table.insert(
                "/tsl-pt.xml".into(),
                Route { status: 500, content_type: "text/plain".into(), body: b"internal error".to_vec() },
            );
        }
        Ok(Self {
            http,
            base,
            lotl_xml,
            ro_xml,
            tampered_ro_xml,
        })
    }

    fn base(&self) -> &str {
        &self.base
    }

    fn addr(&self) -> SocketAddr {
        self.http.addr()
    }

    fn count(&self) -> usize {
        self.http.count()
    }

    fn requests(&self) -> Vec<HttpReq> {
        self.http.requests()
    }

    fn lotl_xml(&self) -> &str {
        &self.lotl_xml
    }

    fn ro_xml(&self) -> &str {
        &self.ro_xml
    }

    fn tampered_ro_xml(&self) -> &str {
        &self.tampered_ro_xml
    }
}

fn tsl_store_from_xml(
    xml: &str,
    fx: &Fixture,
    territory: [u8; 2],
) -> Result<Arc<eutl::EutlStore>, String> {
    let parsed = eutl::parse::parse_tsl(xml, Some(territory), &[fx.nat_signer.sha])?;
    let store = eutl::EutlStore::from_parsed(
        parsed.sequence,
        parsed.issued_at,
        parsed.next_update,
        1,
        vec![],
        &[parsed],
    )?;
    Ok(Arc::new(store))
}

fn refresh_store(
    dir: &Path,
    fx: &Fixture,
) -> Result<(Arc<eutl::EutlStore>, EutlMock, eutl::RefreshReport), Failure> {
    let mock = EutlMock::start(fx)?;
    let cache_dir = dir.join("eutl-cache");
    let _ = fs::remove_dir_all(&cache_dir);
    ok("eutl-cache-dir", fs::create_dir_all(&cache_dir))?;
    let options = eutl::RefreshOptions {
        lotl_url: format!("{}/eu-lotl.xml", mock.base()),
        trusted_lotl_sha256: vec![fx.lotl_signer.sha],
        allow_loopback_http: true,
        timeout: Duration::from_secs(5),
        max_workers: 2,
        cancel: Arc::new(AtomicBool::new(false)),
    };
    let report = ok("eutl-refresh", eutl::refresh(&cache_dir, &options))?;
    let store = ok(
        "eutl-open",
        eutl::EutlStore::open_file(&cache_dir.join(eutl::CACHE_FILE)),
    )?;
    Ok((Arc::new(store), mock, report))
}

// ---- CRL and local PDF helpers ----------------------------------------------------------------

fn p256_ecdsa_alg() -> AlgorithmIdentifierOwned {
    AlgorithmIdentifierOwned {
        oid: ObjectIdentifier::new_unwrap(OID_ECDSA_SHA256),
        parameters: None,
    }
}

fn make_crl(
    issuer: &Name,
    signer: &p256::ecdsa::SigningKey,
    crl_number: u8,
    revoked_serial: Option<u8>,
) -> Result<Vec<u8>, String> {
    let now = now_unix()?;
    let this_update = cert_time(now.saturating_sub(3600))?;
    let next_update = cert_time(now + 86_400)?;
    let revoked = match revoked_serial {
        Some(serial) => Some(vec![RevokedCert {
            serial_number: SerialNumber::new(&[serial]).map_err(|e| e.to_string())?,
            revocation_date: this_update,
            crl_entry_extensions: None,
        }]),
        None => None,
    };
    let scope = IssuingDistributionPoint {
        distribution_point: Some(DistributionPointName::FullName(vec![
            GeneralName::UniformResourceIdentifier(
                der::asn1::Ia5String::new("http://crl.test/signers.crl").map_err(|e| e.to_string())?,
            ),
        ])),
        only_contains_user_certs: true,
        only_contains_ca_certs: false,
        only_some_reasons: None,
        indirect_crl: false,
        only_contains_attribute_certs: false,
    };
    let number = OctetString::new(crl_number.to_der().map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let scope_value = OctetString::new(scope.to_der().map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let extensions = vec![
        Extension {
            extn_id: ObjectIdentifier::new_unwrap("2.5.29.20"),
            critical: false,
            extn_value: number,
        },
        Extension {
            extn_id: ObjectIdentifier::new_unwrap("2.5.29.28"),
            critical: true,
            extn_value: scope_value,
        },
    ];
    let tbs: TbsCertList = TbsCertList {
        version: Version::V2,
        signature: p256_ecdsa_alg(),
        issuer: issuer.clone(),
        this_update,
        next_update: Some(next_update),
        revoked_certificates: revoked,
        crl_extensions: Some(extensions),
    };
    let tbs_der = tbs.to_der().map_err(|e| e.to_string())?;
    let signature: p256::ecdsa::DerSignature = signer.sign(&tbs_der);
    let crl = CertificateList {
        tbs_cert_list: tbs,
        signature_algorithm: p256_ecdsa_alg(),
        signature: BitString::from_bytes(signature.as_bytes()).map_err(|e| e.to_string())?,
    };
    crl.to_der().map_err(|e| e.to_string())
}

fn matching_revoked_crl(
    issuer: &Name,
    signer: &p256::ecdsa::SigningKey,
    target_len: usize,
    serial: u8,
) -> Result<Vec<u8>, String> {
    for number in 1..=255u8 {
        let crl = make_crl(issuer, signer, number, Some(serial))?;
        if crl.len() == target_len {
            return Ok(crl);
        }
    }
    Err("no revoked CRL matched the good CRL length".into())
}

fn replace_bytes_same_len(haystack: &[u8], needle: &[u8], replacement: &[u8]) -> Result<Vec<u8>, String> {
    if needle.len() != replacement.len() {
        return Err("replacement CRL length differs".into());
    }
    let positions = haystack
        .windows(needle.len())
        .enumerate()
        .filter(|(_, window)| *window == needle)
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    if positions.is_empty() {
        return Err("target CRL bytes not found in PDF".into());
    }
    let mut out = haystack.to_vec();
    for position in positions {
        out[position..position + replacement.len()].copy_from_slice(replacement);
    }
    Ok(out)
}

fn pem_cert(der: &[u8]) -> String {
    let encoded = b64(der);
    let mut out = String::from("-----BEGIN CERTIFICATE-----\n");
    for chunk in encoded.as_bytes().chunks(64) {
        out.push_str(&String::from_utf8_lossy(chunk));
        out.push('\n');
    }
    out.push_str("-----END CERTIFICATE-----\n");
    out
}

fn local_identity(leaf: &EutlLeaf) -> Result<Identity, String> {
    let key = leaf.key.clone();
    Identity::external(&leaf.der, &[leaf.issuer_der.as_slice()], move |algorithm, input| {
        if algorithm != certificate::Algorithm::P256 {
            return Err(std::io::Error::other("local EUTL identity expects P-256").into());
        }
        let signature: p256::ecdsa::Signature = key
            .sign_prehash(input)
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        Ok(signature.to_der().as_bytes().to_vec())
    })
    .map_err(|e| e.to_string())
}

fn sign_local_pdf(
    leaf: &EutlLeaf,
    timestamp: Option<&TimestampServer>,
    long_term: Option<&LongTerm>,
    reason: &str,
) -> Result<Vec<u8>, String> {
    let identity = local_identity(leaf)?;
    let doc = edit::open(Arc::new(Bytes::Owned(form())), None, None).map_err(|e| e.to_string())?;
    let options = Options {
        identity: &identity,
        pin: None,
        timestamp,
        long_term,
        pkcs7: false,
        certify: None,
        placement: Placement::Invisible,
        appearance: None,
        show_details: false,
        reason,
        location: "",
        contact: "",
    };
    certificate::sign_bytes(doc, options).map_err(|e| e.to_string())
}

fn verify_pdf(pdf: Vec<u8>, trust: &Trust) -> Result<Vec<certificate::SignatureReport>, Failure> {
    let bytes = Arc::new(Bytes::Owned(pdf));
    ok("verify-signed-pdf", certificate::verify_bytes(bytes, None, trust))
}

fn qualification<'a>(
    report: &'a certificate::SignatureReport,
    name: &str,
) -> Result<&'a eutl::Qualification, Failure> {
    report
        .verification
        .qualification
        .as_ref()
        .ok_or_else(|| Failure::assert(name, "qualification missing"))
}

fn inject_timestamp_token(
    pdf: &[u8],
    fx: &Fixture,
    time_unix: u64,
) -> Result<Vec<u8>, String> {
    let (start, end) = last_contents_hex_range(pdf).map_err(|f| f.message)?;
    let padded = hex_decode(&pdf[start..end]).map_err(|f| f.message)?;
    let (mut tree, padding) = Asn1::parse_partial(&padded).map_err(|f| f.message)?;
    if !padding.iter().all(|&byte| byte == 0) {
        return Err("signature slot has non-zero padding".into());
    }
    let signature_bytes = match tree
        .node_mut(&[1, 0, 4, 0, 5])
        .map_err(|f| f.message)?
    {
        Asn1::Primitive(0x04, value) => value.clone(),
        _ => return Err("signature value is not an OCTET STRING".into()),
    };
    let token_der = issue_tsa_token(fx, &Sha256::digest(&signature_bytes), time_unix, None, 7)?;
    let (token_tree, leftover) = Asn1::parse_partial(&token_der).map_err(|f| f.message)?;
    if !leftover.is_empty() {
        return Err("timestamp token has trailing bytes".into());
    }
    let attr = Asn1::Constructed {
        tag: 0x30,
        indefinite: false,
        unclosed: false,
        children: vec![
            Asn1::Primitive(0x06, ObjectIdentifier::new_unwrap(OID_SIGNATURE_TIMESTAMP).as_bytes().to_vec()),
            Asn1::Constructed {
                tag: 0x31,
                indefinite: false,
                unclosed: false,
                children: vec![token_tree],
            },
        ],
    };
    let unsigned = Asn1::Constructed {
        tag: 0xA1,
        indefinite: false,
        unclosed: false,
        children: vec![attr],
    };
    let Asn1::Constructed { children, .. } = tree.node_mut(&[1, 0, 4, 0]).map_err(|f| f.message)? else {
        return Err("SignerInfo is not constructed".into());
    };
    children.push(unsigned);
    let repacked = tree.encode();
    write_cms_slot(pdf, start, end, &repacked).map_err(|f| f.message)
}

// ---- CSC client helpers -----------------------------------------------------------------------

fn make_client(base: &str, allow_loopback_http: bool) -> Result<csc::CscClient, Failure> {
    ok(
        "csc-client",
        csc::CscClient::new(csc::CscConfig {
            base_url: base.to_string(),
            allow_loopback_http,
            request_timeout: Duration::from_secs(5),
            sign_timeout: Duration::from_secs(5),
            poll_interval: Duration::from_millis(1),
            approval_timeout: Duration::from_secs(5),
            ..Default::default()
        }),
    )
}

fn expect_err_kind<T>(
    name: &str,
    result: Result<T, csc::CscError>,
    expected: &str,
) -> Result<(), Failure> {
    let observed = result.err().map(|error| format!("{:?}", error.kind));
    expect_eq!(name, observed, Some(expected.to_string()));
    Ok(())
}

fn cred<'a>(creds: &'a [csc::CredentialInfo], id: &str) -> Result<&'a csc::CredentialInfo, Failure> {
    creds
        .iter()
        .find(|credential| credential.credential_id == id)
        .ok_or_else(|| Failure::assert("credential", format!("missing credential {id}")))
}

fn spawn_callback(redirect_uri: &str, code: &str, state: &str) -> JoinHandle<()> {
    let address = redirect_uri
        .strip_prefix("http://")
        .and_then(|rest| rest.split('/').next())
        .unwrap_or("")
        .to_string();
    let request = format!(
        "GET /callback?code={code}&state={state} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
    );
    std::thread::spawn(move || {
        if let Ok(mut stream) = TcpStream::connect(address) {
            let _ = stream.write_all(request.as_bytes());
            let mut buffer = [0u8; 512];
            let _ = stream.read(&mut buffer);
        }
    })
}

fn deserialize_http(status: u16, body: &[u8]) -> Result<Value, Failure> {
    if status != 200 {
        return Err(Failure::assert("http", format!("unexpected status {status}")));
    }
    serde_json::from_slice(body).map_err(|e| Failure::assert("http-json", e.to_string()))
}

// ---- Full CSC API v2 checks -------------------------------------------------------------------

fn sign_csc_pdf(
    identity: &Identity,
    timestamp: Option<&TimestampServer>,
    long_term: Option<&LongTerm>,
    reason: &str,
) -> Result<Vec<u8>, Failure> {
    let doc = ok(
        "open-csc-form",
        edit::open(Arc::new(Bytes::Owned(form())), None, None),
    )?;
    let options = Options {
        identity,
        pin: None,
        timestamp,
        long_term,
        pkcs7: false,
        certify: None,
        placement: Placement::Invisible,
        appearance: None,
        show_details: false,
        reason,
        location: "",
        contact: "",
    };
    ok("sign-csc-pdf", certificate::sign_bytes(doc, options))
}

fn verify_one(
    pdf: Vec<u8>,
    trust: &Trust,
) -> Result<certificate::SignatureReport, Failure> {
    let mut reports = verify_pdf(pdf, trust)?;
    reports
        .drain(..)
        .find(|report| !report.document_timestamp)
        .ok_or_else(|| Failure::assert("verify-report", "no approval signature report"))
}

fn run_csc(dir: &Path, fx: &'static Fixture, bug: Option<&str>) -> Result<(), Failure> {
    let server = MockCsc::start(fx)?;
    let allow_url = format!("http://{}", server.addr());
    let allow_loopback = bug == Some(BUG_CLEARTEXT);

    let public_kind = csc::normalize_csc_base("http://example.com", false)
        .err()
        .map(|error| format!("{:?}", error.kind));
    expect_eq!(
        "csc-cleartext-public-refused",
        public_kind,
        Some("InsecureTransport".to_string())
    );
    expect_err_kind(
        "csc-cleartext-loopback-refused",
        csc::normalize_csc_base(&allow_url, allow_loopback),
        "InsecureTransport",
    )?;
    let cleartext_config = csc::CscConfig {
        base_url: allow_url.clone(),
        allow_loopback_http: allow_loopback,
        request_timeout: Duration::from_secs(5),
        sign_timeout: Duration::from_secs(5),
        poll_interval: Duration::from_millis(1),
        approval_timeout: Duration::from_secs(5),
        ..Default::default()
    };
    expect_err_kind(
        "csc-cleartext-loopback-client-refused",
        csc::CscClient::new(cleartext_config),
        "InsecureTransport",
    )?;

    let client = make_client(&server.base, true)?;
    let info = ok("csc-info", client.info())?;
    expect_eq!("csc-specs", info.specs.as_str(), "2.0.0.0");
    for required in ["oauth2code", "oauth2client", "external"] {
        expect_eq!(
            "csc-auth-type",
            info.auth_type.iter().any(|value| value == required),
            true
        );
    }
    expect_eq!("csc-oauth2", info.oauth2.is_some(), true);
    for method in [
        "credentials/list",
        "credentials/info",
        "credentials/getChallenge",
        "credentials/sendOTP",
        "credentials/authorize",
        "credentials/authorizeCheck",
        "signatures/signHash",
    ] {
        let listed = info
            .methods
            .iter()
            .any(|value| value.trim_start_matches('/') == method);
        expect_eq!("csc-method-listed", listed, true);
    }
    for algo in [OID_SHA256_RSA, OID_RSASSA_PSS, OID_ECDSA_SHA256, OID_ECDSA_SHA384] {
        expect_eq!(
            "csc-algo-listed",
            info.sign_algorithms.algos.iter().any(|value| value == algo),
            true
        );
    }
    let endpoints = ok("csc-oauth-endpoints", client.oauth2_endpoints(&info))?;
    expect_eq!(
        "csc-token-endpoint-path",
        endpoints.token.path(),
        "/csc/v2/oauth2/token"
    );

    let metadata_server = ok(
        "csc-oauth-metadata-server",
        MockHttp::start(|req| {
            let path = req.path.split('?').next().unwrap_or("");
            if path == "/.well-known/oauth-authorization-server" {
                HttpResponse::json(
                    200,
                    json!({
                        "issuer": "http://127.0.0.1:1/other-issuer",
                        "authorization_endpoint": "http://127.0.0.1:1/authorize",
                        "token_endpoint": "http://127.0.0.1:1/token"
                    }),
                )
            } else {
                HttpResponse::text(404, "text/plain", b"not found".to_vec())
            }
        }),
    )?;
    let metadata_base = format!("http://{}", metadata_server.addr());
    let metadata_client = make_client(&metadata_base, true)?;
    let mut issuer_info = info.clone();
    issuer_info.oauth2 = None;
    issuer_info.oauth2_issuer = Some(metadata_base);
    expect_eq!(
        "csc-oauth-metadata-issuer-mismatch-rejected",
        metadata_client
            .oauth2_endpoints(&issuer_info)
            .err()
            .is_some_and(|error| error.to_string().contains("issuer")),
        true
    );
    let https_client = make_client("https://example.com", true)?;
    let mut downgrade_info = info.clone();
    downgrade_info.oauth2 = Some(format!("http://{}/csc/v2", server.addr()));
    downgrade_info.oauth2_issuer = None;
    expect_err_kind(
        "csc-https-base-loopback-oauth-downgrade",
        https_client.oauth2_endpoints(&downgrade_info),
        "InsecureTransport",
    )?;

    let redirect = "http://127.0.0.1:9/callback";
    let pkce = ok("csc-pkce", csc::Pkce::generate())?;
    let scope_hash = Sha256::digest(b"authorization-scope");
    server.register_code("auth-code", &pkce.challenge, redirect);
    let authorize_url = csc::build_authorize_url(
        &endpoints.authorize,
        "client-id",
        redirect,
        &pkce,
        Some(&csc::CredentialScopeParams {
            credential_id: "cred-rsa-rootfirst",
            num_signatures: 1,
            hashes: &[scope_hash.as_slice()],
            hash_algorithm_oid: OID_SHA256,
            description: Some("test"),
        }),
        Some("en"),
    );
    let query = authorize_url
        .query_pairs()
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect::<HashMap<_, _>>();
    expect_eq!(
        "csc-authorize-response-type",
        query.get("response_type").map(String::as_str),
        Some("code")
    );
    expect_eq!(
        "csc-authorize-client-id",
        query.get("client_id").map(String::as_str),
        Some("client-id")
    );
    expect_eq!(
        "csc-authorize-redirect",
        query.get("redirect_uri").map(String::as_str),
        Some(redirect)
    );
    expect_eq!(
        "csc-authorize-scope",
        query.get("scope").map(String::as_str),
        Some("credential")
    );
    expect_eq!(
        "csc-authorize-credential",
        query.get("credentialID").map(String::as_str),
        Some("cred-rsa-rootfirst")
    );
    expect_eq!(
        "csc-authorize-num-sigs",
        query.get("numSignatures").map(String::as_str),
        Some("1")
    );
    let expected_hashes = b64url_nopad(&scope_hash);
    expect_eq!(
        "csc-authorize-hashes",
        query.get("hashes").map(String::as_str),
        Some(expected_hashes.as_str())
    );
    expect_eq!(
        "csc-authorize-hash-oid",
        query.get("hashAlgorithmOID").map(String::as_str),
        Some(OID_SHA256)
    );
    expect_eq!(
        "csc-authorize-description",
        query.get("description").map(String::as_str),
        Some("test")
    );
    expect_eq!(
        "csc-authorize-challenge",
        query.get("code_challenge").map(String::as_str),
        Some(pkce.challenge.as_str())
    );
    expect_eq!(
        "csc-authorize-challenge-method",
        query.get("code_challenge_method").map(String::as_str),
        Some("S256")
    );
    expect_eq!(
        "csc-authorize-state",
        query.get("state").map(String::as_str),
        Some(pkce.state.as_str())
    );
    expect_eq!(
        "csc-authorize-lang",
        query.get("lang").map(String::as_str),
        Some("en")
    );

    let listener = ok("csc-loopback-bind", csc::LoopbackListener::bind())?;
    let listener_redirect = listener.redirect_uri();
    let callback = spawn_callback(&listener_redirect, "auth-code-loop", &pkce.state);
    let cancel = AtomicBool::new(false);
    let code = ok(
        "csc-loopback-wait",
        listener.wait_for_code(&pkce.state, Duration::from_secs(2), &cancel),
    )?;
    let _ = callback.join();
    expect_eq!("csc-loopback-code", code.as_str(), "auth-code-loop");

    let listener_bad = ok("csc-loopback-bind-bad", csc::LoopbackListener::bind())?;
    let listener_bad_redirect = listener_bad.redirect_uri();
    let callback_bad = spawn_callback(&listener_bad_redirect, "auth-code-bad", "wrong-state");
    let expected_bad = if bug == Some(BUG_SKIPS_PKCE) {
        "wrong-state"
    } else {
        pkce.state.as_str()
    };
    let mismatch = listener_bad.wait_for_code(expected_bad, Duration::from_secs(2), &cancel);
    let _ = callback_bad.join();
    expect_eq!(
        "csc-loopback-state-mismatch",
        mismatch.err().map(|error| format!("{:?}", error.kind)),
        Some("StateMismatch".to_string())
    );

    let token = ok(
        "csc-exchange-code",
        client.exchange_code(
            &endpoints.token,
            "client-id",
            Some("client-secret"),
            "auth-code",
            redirect,
            pkce.verifier.as_str(),
        ),
    )?;
    expect_eq!("csc-token-present", token.access_token.is_empty(), false);
    expect_eq!("csc-token-refresh", token.refresh_token.is_some(), true);
    expect_err_kind(
        "csc-pkce-verifier-mismatch",
        client.exchange_code(
            &endpoints.token,
            "client-id",
            Some("client-secret"),
            "auth-code",
            redirect,
            "wrong-pkce-verifier",
        ),
        "InvalidGrant",
    )?;
    let cc = ok(
        "csc-client-credentials",
        client.client_credentials(
            &endpoints.token,
            "client-id",
            "client-secret",
            Some("service"),
        ),
    )?;
    expect_eq!("csc-client-credentials-token", cc.access_token.is_empty(), false);
    expect_err_kind(
        "csc-client-credentials-bad",
        client.client_credentials(&endpoints.token, "client-id", "wrong-secret", None),
        "InvalidClient",
    )?;
    let refreshed = ok(
        "csc-refresh-token",
        client.refresh_token(
            &endpoints.token,
            "client-id",
            Some("client-secret"),
            "refresh-123",
        ),
    )?;
    expect_eq!("csc-refreshed-token", refreshed.access_token.is_empty(), false);
    expect_err_kind(
        "csc-refresh-token-bad",
        client.refresh_token(
            &endpoints.token,
            "client-id",
            Some("client-secret"),
            "refresh-bad",
        ),
        "InvalidGrant",
    )?;

    let access = token.access_token.as_str();
    let creds = ok("csc-list-credentials", client.list_credentials(access))?;
    expect_eq!("csc-credential-count", creds.len() >= 5, true);
    let recorded = server.requests();
    expect_eq!(
        "csc-list-requested",
        recorded
            .iter()
            .any(|request| request.path == "/csc/v2/credentials/list"),
        true
    );
    let chain_flag = recorded.iter().any(|request| {
        request.path == "/csc/v2/credentials/list"
            && String::from_utf8_lossy(&request.body).contains("\"certificates\":\"chain\"")
    });
    expect_eq!("csc-list-chain-flag", chain_flag, true);
    let credential_rsa = cred(&creds, "cred-rsa-rootfirst")?;
    expect_eq!(
        "csc-rootfirst-chain-first",
        credential_rsa
            .cert
            .certificates
            .first()
            .map(String::as_str),
        Some(fx.csc_root.b64.as_str())
    );
    expect_eq!("csc-rootfirst-chain-len", credential_rsa.cert.certificates.len(), 2);
    let ordered = ok(
        "csc-order-cert-chain",
        csc::order_cert_chain(
            &credential_rsa.cert.certificates,
            credential_rsa.cert.serial_number.as_deref(),
        ),
    )?;
    expect_eq!("csc-order-cert-leaf", ordered.0 == fx.rsa_leaf_der, true);
    expect_eq!("csc-order-cert-issuers", ordered.1.len(), 1);
    let preview_rsa = ok("csc-preview-rsa", csc::preview_identity(credential_rsa))?;
    expect_eq!(
        "csc-preview-rsa-subject",
        preview_rsa.subject.contains("Test RSA Signer"),
        true
    );
    let credential_p256 = cred(&creds, "cred-p256")?;
    let explicit_info = ok(
        "csc-credential-info",
        client.credential_info(access, "cred-p256"),
    )?;
    expect_eq!(
        "csc-credential-info-id",
        explicit_info.credential_id.as_str(),
        "cred-p256"
    );
    expect_eq!(
        "csc-credential-info-chain",
        explicit_info.cert.certificates.len(),
        2
    );
    let credential_p384 = cred(&creds, "cred-p384")?;
    let expired = cred(&creds, "cred-expired")?;
    expect_eq!(
        "csc-expired-reason",
        expired.unusable_reason().map(|kind| format!("{kind:?}")),
        Some("CredentialExpired".to_string())
    );
    expect_err_kind(
        "csc-expired-preview",
        csc::preview_identity(expired),
        "CredentialExpired",
    )?;
    let revoked = cred(&creds, "cred-revoked")?;
    expect_eq!(
        "csc-revoked-reason",
        revoked.unusable_reason().map(|kind| format!("{kind:?}")),
        Some("CredentialRevoked".to_string())
    );
    expect_err_kind(
        "csc-revoked-preview",
        csc::preview_identity(revoked),
        "CredentialRevoked",
    )?;

    let challenge = ok(
        "csc-get-challenge",
        client.request_otp(access, &info, "cred-rsa-rootfirst", Some("OTP")),
    )?;
    expect_eq!("csc-challenge-value", challenge.as_deref(), Some("challenge-123"));
    let sent = ok(
        "csc-send-otp",
        client.request_otp(access, &info, "cred-rsa-rootfirst", None),
    )?;
    expect_eq!("csc-send-otp-empty", sent, None::<String>);

    let digest32: [u8; 32] = Sha256::digest(b"csc-authorization-hash").into();
    let hash_slice = [digest32.as_slice()];
    let mut request = csc::AuthorizeRequest::new("cred-rsa-rootfirst", &hash_slice, OID_SHA256);
    expect_err_kind(
        "csc-authorize-missing-authdata",
        client.authorize(access, &request),
        "AccessDenied",
    )?;
    request.auth_data = vec![
        csc::AuthData::new("PIN", "000000"),
        csc::AuthData::new("OTP", "654321"),
    ];
    expect_err_kind(
        "csc-authorize-wrong-pin",
        client.authorize(access, &request),
        "InvalidPin",
    )?;
    request.auth_data = vec![
        csc::AuthData::new("PIN", "LOCKED"),
        csc::AuthData::new("OTP", "654321"),
    ];
    expect_err_kind(
        "csc-authorize-locked-pin",
        client.authorize(access, &request),
        "PinLocked",
    )?;
    request.auth_data = vec![
        csc::AuthData::new("PIN", "123456"),
        csc::AuthData::new("OTP", "OTP-EXPIRED"),
    ];
    expect_err_kind(
        "csc-authorize-expired-otp",
        client.authorize(access, &request),
        "OtpExpired",
    )?;
    request.auth_data = vec![
        csc::AuthData::new("PIN", "123456"),
        csc::AuthData::new("OTP", "654321"),
    ];
    let outcome = ok("csc-authorize-sync", client.authorize(access, &request))?;
    match outcome {
        csc::AuthorizeOutcome::Sad { sad, .. } => {
            expect_eq!("csc-authorize-sad", sad.as_str(), "sad-valid");
        }
        _ => return Err(Failure::assert("csc-authorize-sync", "expected SAD")),
    }
    server.set_async_authorize(true);
    let outcome = ok("csc-authorize-async", client.authorize(access, &request))?;
    match outcome {
        csc::AuthorizeOutcome::Pending { handle } => {
            expect_eq!("csc-authorize-handle", handle.as_str(), "auth-handle-1");
        }
        _ => return Err(Failure::assert("csc-authorize-async", "expected pending handle")),
    }
    let checked = ok(
        "csc-authorize-check",
        client.authorize_check(access, "auth-handle-1"),
    )?;
    match checked {
        csc::AuthorizeOutcome::Sad { sad, .. } => {
            expect_eq!("csc-authorize-check-sad", sad.as_str(), "sad-valid");
        }
        _ => return Err(Failure::assert("csc-authorize-check", "expected SAD")),
    }
    expect_err_kind(
        "csc-authorize-check-bad",
        client.authorize_check(access, "missing-handle"),
        "InvalidSad",
    )?;

    let algo_rsa = ok(
        "csc-negotiate-rsa",
        csc::negotiate_algo(
            certificate::Algorithm::Rsa,
            &credential_rsa.key.algo,
            &info.sign_algorithms.algos,
        ),
    )?;
    expect_eq!("csc-rsa-algo", algo_rsa.sign_algo, OID_SHA256_RSA);
    let rsa_signature = ok(
        "csc-sign-hash-rsa",
        client.sign_hash(access, "cred-rsa-rootfirst", Some("sad-valid"), &digest32, &algo_rsa),
    )?;
    let rsa_verify_key = RsaPkcs1VerifyingKey::<Sha256>::new(fx.csc_rsa_key.to_public_key());
    let rsa_parsed = rsa::pkcs1v15::Signature::try_from(rsa_signature.as_slice());
    expect_eq!("csc-rsa-sig-parse", rsa_parsed.is_ok(), true);
    let rsa_parsed = rsa_parsed.map_err(|error| Failure::assert("csc-rsa-sig", error.to_string()))?;
    expect_eq!(
        "csc-rsa-sig-verify",
        rsa_verify_key.verify_prehash(&digest32, &rsa_parsed).is_ok(),
        true
    );

    let algo_pss = ok(
        "csc-negotiate-pss",
        csc::negotiate_algo(
            certificate::Algorithm::RsaPss,
            &credential_rsa.key.algo,
            &info.sign_algorithms.algos,
        ),
    )?;
    expect_eq!("csc-pss-algo", algo_pss.sign_algo, OID_RSASSA_PSS);
    let pss_params = ok(
        "csc-pss-params",
        algo_pss
            .sign_algo_params
            .ok_or_else(|| Failure::assert("csc-pss-params", "missing PSS params"))
            .and_then(|text| {
                b64_decode(text).map_err(|error| Failure::assert("csc-pss-params", error))
            }),
    )?;
    expect_eq!("csc-pss-params-len", pss_params.len(), 54);
    expect_eq!("csc-pss-params-der", AnyRef::from_der(&pss_params).is_ok(), true);
    let pss_signature = ok(
        "csc-sign-hash-pss",
        client.sign_hash(access, "cred-rsa-rootfirst", Some("sad-valid"), &digest32, &algo_pss),
    )?;
    let pss_verify_key = RsaPssVerifyingKey::<Sha256>::new_with_salt_len(fx.csc_rsa_key.to_public_key(), 32);
    let pss_parsed = rsa::pss::Signature::try_from(pss_signature.as_slice());
    expect_eq!("csc-pss-sig-parse", pss_parsed.is_ok(), true);
    let pss_parsed = pss_parsed.map_err(|error| Failure::assert("csc-pss-sig", error.to_string()))?;
    expect_eq!(
        "csc-pss-sig-verify",
        pss_verify_key.verify_prehash(&digest32, &pss_parsed).is_ok(),
        true
    );

    let algo_p256 = ok(
        "csc-negotiate-p256",
        csc::negotiate_algo(
            certificate::Algorithm::P256,
            &credential_p256.key.algo,
            &info.sign_algorithms.algos,
        ),
    )?;
    server.set_ecdsa_raw(false);
    let p256_der = ok(
        "csc-sign-hash-p256-der",
        client.sign_hash(access, "cred-p256", Some("sad-valid"), &digest32, &algo_p256),
    )?;
    let p256_der_parsed = p256::ecdsa::Signature::from_der(&p256_der);
    expect_eq!("csc-p256-der-parse", p256_der_parsed.is_ok(), true);
    let p256_der_parsed = p256_der_parsed.map_err(|error| Failure::assert("csc-p256-der", error.to_string()))?;
    expect_eq!(
        "csc-p256-der-verify",
        fx.csc_p256_key
            .verifying_key()
            .verify_prehash(&digest32, &p256_der_parsed)
            .is_ok(),
        true
    );
    server.set_ecdsa_raw(true);
    let p256_raw = ok(
        "csc-sign-hash-p256-raw",
        client.sign_hash(access, "cred-p256", Some("sad-valid"), &digest32, &algo_p256),
    )?;
    expect_eq!("csc-p256-raw-len", p256_raw.len(), 64);
    let p256_raw_parsed = p256::ecdsa::Signature::from_slice(&p256_raw);
    expect_eq!("csc-p256-raw-parse", p256_raw_parsed.is_ok(), true);
    let p256_raw_parsed = p256_raw_parsed.map_err(|error| Failure::assert("csc-p256-raw", error.to_string()))?;
    expect_eq!(
        "csc-p256-raw-verify",
        fx.csc_p256_key
            .verifying_key()
            .verify_prehash(&digest32, &p256_raw_parsed)
            .is_ok(),
        true
    );
    let p256_norm = ok(
        "csc-p256-normalize",
        csc::normalize_ecdsa_signature(certificate::Algorithm::P256, &p256_raw),
    )?;
    expect_eq!("csc-p256-normalize-candidates", p256_norm.is_empty(), false);

    let digest48: [u8; 48] = Sha384::digest(b"csc-p384-digest").into();
    let algo_p384 = ok(
        "csc-negotiate-p384",
        csc::negotiate_algo(
            certificate::Algorithm::P384,
            &credential_p384.key.algo,
            &info.sign_algorithms.algos,
        ),
    )?;
    expect_eq!("csc-p384-hash-oid", algo_p384.hash_oid, OID_SHA384);
    expect_eq!("csc-p384-digest-len", algo_p384.digest_len, 48);
    server.set_ecdsa_raw(false);
    let p384_der = ok(
        "csc-sign-hash-p384-der",
        client.sign_hash(access, "cred-p384", Some("sad-valid"), &digest48, &algo_p384),
    )?;
    let p384_der_parsed = p384::ecdsa::Signature::from_der(&p384_der);
    expect_eq!("csc-p384-der-parse", p384_der_parsed.is_ok(), true);
    let p384_der_parsed = p384_der_parsed.map_err(|error| Failure::assert("csc-p384-der", error.to_string()))?;
    expect_eq!(
        "csc-p384-der-verify",
        fx.csc_p384_key
            .verifying_key()
            .verify_prehash(&digest48, &p384_der_parsed)
            .is_ok(),
        true
    );
    server.set_ecdsa_raw(true);
    let p384_raw = ok(
        "csc-sign-hash-p384-raw",
        client.sign_hash(access, "cred-p384", Some("sad-valid"), &digest48, &algo_p384),
    )?;
    expect_eq!("csc-p384-raw-len", p384_raw.len(), 96);
    let p384_raw_parsed = p384::ecdsa::Signature::from_slice(&p384_raw);
    expect_eq!("csc-p384-raw-parse", p384_raw_parsed.is_ok(), true);
    let p384_raw_parsed = p384_raw_parsed.map_err(|error| Failure::assert("csc-p384-raw", error.to_string()))?;
    expect_eq!(
        "csc-p384-raw-verify",
        fx.csc_p384_key
            .verifying_key()
            .verify_prehash(&digest48, &p384_raw_parsed)
            .is_ok(),
        true
    );

    expect_err_kind(
        "csc-invalid-sad",
        client.sign_hash(
            access,
            "cred-rsa-rootfirst",
            Some("expired-sad"),
            &digest32,
            &algo_rsa,
        ),
        "InvalidSad",
    )?;
    expect_err_kind(
        "csc-short-digest-protocol",
        client.sign_hash(
            access,
            "cred-rsa-rootfirst",
            Some("sad-valid"),
            &digest32[..31],
            &algo_rsa,
        ),
        "Protocol",
    )?;

    server.set_fault(CscFault::MalformedInfo);
    expect_err_kind("csc-info-malformed-json", client.info(), "MalformedResponse")?;
    server.set_fault(CscFault::OversizedInfo);
    expect_err_kind("csc-info-oversized", client.info(), "ResponseTooLarge")?;
    server.set_fault(CscFault::RedirectInfo);
    expect_err_kind("csc-info-redirect", client.info(), "RedirectRefused")?;
    server.set_fault(CscFault::OversizedList);
    expect_err_kind(
        "csc-list-oversized",
        client.list_credentials(access),
        "ResponseTooLarge",
    )?;
    server.set_fault(CscFault::RedirectSignHash);
    expect_err_kind(
        "csc-signhash-redirect",
        client.sign_hash(access, "cred-rsa-rootfirst", Some("sad-valid"), &digest32, &algo_rsa),
        "RedirectRefused",
    )?;
    server.set_fault(CscFault::OversizedSignHash);
    expect_err_kind(
        "csc-signhash-oversized",
        client.sign_hash(access, "cred-rsa-rootfirst", Some("sad-valid"), &digest32, &algo_rsa),
        "ResponseTooLarge",
    )?;
    server.set_fault(CscFault::MalformedSignHash);
    expect_err_kind(
        "csc-signhash-malformed",
        client.sign_hash(access, "cred-rsa-rootfirst", Some("sad-valid"), &digest32, &algo_rsa),
        "MalformedResponse",
    )?;
    server.set_fault(CscFault::CorruptedSignature);
    let corrupt_slot = csc::CscAuthSlot::new(csc::CscSignAuth::Explicit {
        pin: Some(Zeroizing::new("123456".to_string())),
        otp: Some(Zeroizing::new("654321".to_string())),
        description: None,
        cancel: Arc::new(AtomicBool::new(false)),
    });
    let corrupt_identity = ok(
        "csc-corrupt-identity",
        client.identity_with_auth_slot(token.access_token.clone(), &info, credential_rsa, corrupt_slot),
    )?;
    let corrupt_path = dir.join("corrupt-signed.pdf");
    let corrupt_doc = ok(
        "csc-corrupt-open",
        edit::open(Arc::new(Bytes::Owned(form())), None, None),
    )?;
    let corrupt_result = certificate::sign_copy(
        corrupt_doc,
        &corrupt_path,
        Options {
            identity: &corrupt_identity,
            pin: None,
            timestamp: None,
            long_term: None,
            pkcs7: false,
            certify: None,
            placement: Placement::Invisible,
            appearance: None,
            show_details: false,
            reason: "Corrupt",
            location: "",
            contact: "",
        },
    );
    expect_eq!("csc-corrupt-rejected", corrupt_result.is_err(), true);
    expect_eq!("csc-corrupt-no-file", corrupt_path.exists(), false);
    let corrupt_message = corrupt_result
        .err()
        .map(|error| error.to_string())
        .unwrap_or_default();
    expect_eq!(
        "csc-corrupt-signature-invalid",
        corrupt_message.contains("signature does not match"),
        true
    );
    server.set_fault(CscFault::Normal);

    server.set_ecdsa_raw(true);
    server.set_async_authorize(true);
    let explicit_pin = csc::CscSignAuth::Explicit {
        pin: Some(Zeroizing::new("123456".to_string())),
        otp: None,
        description: Some("CSC PAdES".into()),
        cancel: Arc::new(AtomicBool::new(false)),
    };
    let identity_p256 = ok(
        "csc-identity-p256",
        client.identity(token.access_token.clone(), &info, credential_p256, explicit_pin),
    )?;
    let signed_bb = sign_csc_pdf(&identity_p256, None, None, "CSC B-B")?;
    if bug == Some(BUG_SENDS_PDF) {
        let pdf_document = form();
        let _ = http_request(
            server.addr(),
            "POST",
            "/csc/v2/signatures/signHash",
            &[("Content-Type", "application/pdf")],
            &pdf_document,
        );
    }
    let trust_csc = ok("csc-root-trust", Trust::from_der(&fx.csc_root.der))?;
    let report_bb = verify_one(signed_bb, &trust_csc)?;
    expect_eq!("csc-bb-subfilter", report_bb.subfilter.as_deref(), Some("ETSI.CAdES.detached"));
    expect_eq!("csc-bb-integrity", report_bb.verification.integrity.as_str(), "valid");
    expect_eq!("csc-bb-valid", report_bb.valid(), true);
    expect_eq!("csc-bb-trust", report_bb.verification.trust.as_str(), "trusted");
    expect_eq!(
        "csc-bb-trust-reason",
        report_bb.verification.trust_reason.as_deref(),
        Some("explicit_root")
    );
    expect_eq!(
        "csc-bb-fingerprint",
        report_bb.verification.fingerprint.as_ref(),
        Some(&identity_p256.fingerprint)
    );
    expect_eq!("csc-bb-reason", report_bb.reason.as_deref(), Some("CSC B-B"));

    server.set_async_authorize(false);
    server.set_ecdsa_raw(false);
    let tsa = MockTsa::start(fx)?;
    let tsa_pem_path = dir.join("tsa-root.pem");
    ok("write-tsa-pem", fs::write(&tsa_pem_path, pem_cert(&fx.tsa_root.der)))?;
    let tsa_server = ok(
        "tsa-server-config",
        TimestampServer::new(tsa.url(), Some(&tsa_pem_path)),
    )?;
    let explicit_pin_ts = csc::CscSignAuth::Explicit {
        pin: Some(Zeroizing::new("123456".to_string())),
        otp: None,
        description: Some("CSC timestamp".into()),
        cancel: Arc::new(AtomicBool::new(false)),
    };
    let identity_ts = ok(
        "csc-identity-ts",
        client.identity(token.access_token.clone(), &info, credential_p256, explicit_pin_ts),
    )?;
    let signed_bt = sign_csc_pdf(&identity_ts, Some(&tsa_server), None, "CSC B-T")?;
    let trust_base = ok(
        "csc-root-trust-ts",
        Trust::from_der(&fx.csc_root.der),
    )?;
    let trust_ts = ok(
        "csc-trust-ts",
        trust_base.with_timestamp_root(Some(&tsa_pem_path)),
    )?;
    let report_bt = verify_one(signed_bt, &trust_ts)?;
    expect_eq!("csc-bt-integrity", report_bt.verification.integrity.as_str(), "valid");
    expect_eq!("csc-bt-valid", report_bt.valid(), true);
    expect_eq!("csc-bt-timestamp", report_bt.verification.timestamp.as_str(), "valid");
    expect_eq!(
        "csc-bt-timestamp-provider",
        report_bt.verification.timestamp_provider.as_deref(),
        Some("Test TSA Signer")
    );
    expect_eq!("csc-bt-trust", report_bt.verification.trust.as_str(), "trusted");

    let good_csc_crl = ok(
        "csc-good-crl",
        make_crl(&fx.csc_root.name, &fx.csc_root.key, 1, Some(99)),
    )?;
    let tsa_crl = ok("tsa-crl", make_crl(&fx.tsa_root.name, &fx.tsa_root.key, 1, None))?;
    let long_term = LongTerm {
        crls: vec![good_csc_crl, tsa_crl],
        ocsps: vec![],
        archive: true,
    };
    let signed_lt = sign_csc_pdf(&identity_ts, Some(&tsa_server), Some(&long_term), "CSC B-LT")?;
    expect_eq!(
        "csc-lt-has-dss",
        signed_lt.windows(4).any(|window| window == b"/DSS"),
        true
    );
    expect_eq!(
        "csc-lt-has-vri",
        signed_lt.windows(4).any(|window| window == b"/VRI"),
        true
    );
    let reports_lt = verify_pdf(signed_lt, &trust_ts)?;
    let report_lt = reports_lt
        .iter()
        .find(|report| !report.document_timestamp)
        .ok_or_else(|| Failure::assert("csc-lt-report", "missing approval report"))?;
    expect_eq!("csc-lt-integrity", report_lt.verification.integrity.as_str(), "valid");
    expect_eq!("csc-lt-valid", report_lt.valid(), true);
    expect_eq!("csc-lt-timestamp", report_lt.verification.timestamp.as_str(), "valid");
    expect_eq!("csc-lt-revocation", report_lt.verification.revocation.as_str(), "good");
    expect_eq!("csc-lt-ltv", report_lt.verification.ltv, true);
    let changes = report_lt.changes.as_ref().ok_or_else(|| Failure::assert("csc-lt-changes", "missing changes"))?;
    expect_eq!("csc-lt-dss-change", changes.dss, true);
    expect_eq!("csc-lt-doc-timestamp-change", changes.document_timestamps.is_empty(), false);
    let has_doc_ts_report = reports_lt
        .iter()
        .any(|report| report.document_timestamp && report.verification.timestamp == "valid");
    expect_eq!("csc-lt-doc-timestamp-report", has_doc_ts_report, true);

    // OTP-only credential using CSC v2.0 type "Password" must not duplicate OTP as PIN.
    let credential_otp_only = cred(&creds, "cred-otp-password")?;
    expect_eq!("csc-otp-only-needs-pin", credential_otp_only.needs_pin(), false);
    expect_eq!("csc-otp-only-needs-otp", credential_otp_only.needs_otp(), true);
    expect_eq!("csc-otp-only-pin-object-none", credential_otp_only.pin_object().is_none(), true);
    expect_eq!(
        "csc-otp-only-otp-object-id",
        credential_otp_only.otp_object().map(|object| object.id.as_str()),
        Some("OTP")
    );
    let mut dup_request = csc::AuthorizeRequest::new("cred-otp-password", &hash_slice, OID_SHA256);
    dup_request.auth_data = vec![
        csc::AuthData::new("OTP", "654321"),
        csc::AuthData::new("OTP", "654321"),
    ];
    expect_err_kind(
        "csc-authorize-duplicate-id-rejected",
        client.authorize(access, &dup_request),
        "Protocol",
    )?;
    let explicit_otp_only = csc::CscSignAuth::Explicit {
        pin: None,
        otp: Some(Zeroizing::new("654321".to_string())),
        description: Some("CSC OTP-only".into()),
        cancel: Arc::new(AtomicBool::new(false)),
    };
    let identity_otp_only = ok(
        "csc-identity-otp-only",
        client.identity(token.access_token.clone(), &info, credential_otp_only, explicit_otp_only),
    )?;
    let signed_otp_only = sign_csc_pdf(&identity_otp_only, None, None, "CSC OTP-only")?;
    let report_otp_only = verify_one(signed_otp_only, &trust_csc)?;
    expect_eq!("csc-otp-only-integrity", report_otp_only.verification.integrity.as_str(), "valid");
    expect_eq!("csc-otp-only-valid", report_otp_only.valid(), true);
    expect_eq!("csc-otp-only-trust", report_otp_only.verification.trust.as_str(), "trusted");
    if bug == Some(BUG_DUPLICATE_OTP_AUTHDATA) {
        let dup_body = serde_json::to_vec(&json!({
            "credentialID": "cred-otp-password",
            "numSignatures": 1,
            "hashes": [b64(&digest32)],
            "hashAlgorithmOID": OID_SHA256,
            "authData": [
                {"id": "OTP", "value": "654321"},
                {"id": "OTP", "value": "654321"},
            ],
        }))
        .unwrap_or_default();
        let _ = http_request(
            server.addr(),
            "POST",
            "/csc/v2/credentials/authorize",
            &[
                ("Authorization", "Bearer access-123"),
                ("Content-Type", "application/json"),
            ],
            &dup_body,
        );
    }

    let all_requests = server.requests();
    expect_eq!("csc-request-count", all_requests.is_empty(), false);
    expect_eq!(
        "csc-header-sizes-recorded",
        all_requests.iter().all(|request| request.header_size > 0),
        true
    );
    let leaked_pdf = all_requests
        .iter()
        .any(|request| request.body.windows(5).any(|window| window == b"%PDF-"));
    expect_eq!("csc-no-pdf-bytes-on-wire", leaked_pdf, false);
    let mut otp_only_auth_seen = false;
    for request in all_requests
        .iter()
        .filter(|request| request.path == "/csc/v2/credentials/authorize")
    {
        let value: Value = ok(
            "csc-authorize-recorded-json",
            serde_json::from_slice(&request.body),
        )?;
        let entries = value
            .get("authData")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let mut seen_ids = std::collections::HashSet::new();
        for entry in entries {
            let id = entry.get("id").and_then(Value::as_str).unwrap_or("");
            expect_eq!("csc-authorize-no-duplicate-authdata", seen_ids.insert(id), true);
        }
        if value.get("credentialID").and_then(Value::as_str) == Some("cred-otp-password") {
            otp_only_auth_seen = true;
            expect_eq!("csc-otp-only-authdata-len", entries.len(), 1);
            expect_eq!(
                "csc-otp-only-authdata-id",
                entries[0].get("id").and_then(Value::as_str),
                Some("OTP")
            );
        }
    }
    expect_eq!("csc-otp-only-authorize-recorded", otp_only_auth_seen, true);
    for path in [
        "/csc/v2/info",
        "/csc/v2/oauth2/token",
        "/csc/v2/credentials/list",
        "/csc/v2/credentials/info",
        "/csc/v2/credentials/getChallenge",
        "/csc/v2/credentials/sendOTP",
        "/csc/v2/credentials/authorize",
        "/csc/v2/credentials/authorizeCheck",
        "/csc/v2/signatures/signHash",
    ] {
        expect_eq!(
            "csc-endpoint-used",
            all_requests.iter().any(|request| request.path == path),
            true
        );
    }
    let sign_requests = all_requests
        .iter()
        .filter(|request| request.path == "/csc/v2/signatures/signHash")
        .collect::<Vec<_>>();
    expect_eq!("csc-signhash-recorded", sign_requests.is_empty(), false);
    for request in sign_requests {
        let value: Value = ok(
            "csc-signhash-json",
            serde_json::from_slice(&request.body),
        )?;
        let hashes = value
            .get("hashes")
            .and_then(Value::as_array)
            .ok_or_else(|| Failure::assert("csc-signhash-hashes", "missing hashes"))?;
        expect_eq!("csc-signhash-one-hash", hashes.len(), 1);
        let raw = ok(
            "csc-signhash-hash-b64",
            b64_decode(hashes[0].as_str().unwrap_or("")),
        )?;
        expect_eq!("csc-signhash-digest-length", matches!(raw.len(), 32 | 48 | 64), true);
        if let Some(params) = value.get("signAlgoParams").and_then(Value::as_str) {
            let decoded = ok("csc-signhash-pss-params", b64_decode(params))?;
            expect_eq!("csc-signhash-pss-length", decoded.len(), 54);
        }
    }
    Ok(())
}

// ---- Full EUTL/LOTL checks --------------------------------------------------------------------

fn run_eutl(dir: &Path, fx: &'static Fixture, bug: Option<&str>) -> Result<(), Failure> {
    let (store, mock, report) = refresh_store(dir, fx)?;
    let requests = mock.requests();
    expect_eq!(
        "eutl-fetched-lotl",
        requests.iter().any(|request| request.path == "/eu-lotl.xml"),
        true
    );
    expect_eq!(
        "eutl-fetched-ro",
        requests.iter().any(|request| request.path == "/tsl-ro.xml"),
        true
    );
    expect_eq!(
        "eutl-fetched-pt",
        requests.iter().any(|request| request.path == "/tsl-pt.xml"),
        true
    );
    expect_eq!(
        "eutl-skipped-pdf-pointer",
        requests.iter().any(|request| request.path == "/tsl-ro.pdf"),
        false
    );

    let lotl = ok(
        "eutl-parse-lotl",
        eutl::parse::parse_lotl(mock.lotl_xml(), &[fx.lotl_signer.sha]),
    )?;
    expect_eq!("eutl-lotl-pointer-count", lotl.pointers.len(), 2);
    let territories = lotl
        .pointers
        .iter()
        .map(|pointer| String::from_utf8_lossy(&pointer.territory).into_owned())
        .collect::<Vec<_>>();
    expect_eq!("eutl-lotl-ro-present", territories.iter().any(|code| code == "RO"), true);
    expect_eq!("eutl-lotl-pt-present", territories.iter().any(|code| code == "PT"), true);
    expect_eq!("eutl-lotl-eu-skipped", territories.iter().any(|code| code == "EU"), false);
    let ro_pointer = lotl
        .pointers
        .iter()
        .find(|pointer| pointer.territory == *b"RO")
        .ok_or_else(|| Failure::assert("eutl-lotl-ro", "RO pointer missing"))?;
    expect_eq!(
        "eutl-lotl-ro-url",
        ro_pointer.url.ends_with("/tsl-ro.xml"),
        true
    );
    expect_eq!(
        "eutl-lotl-eu-signer-captured",
        lotl.eu_signer_sha256.is_empty(),
        false
    );

    let parsed_ro = ok(
        "eutl-parse-ro",
        eutl::parse::parse_tsl(mock.ro_xml(), Some(*b"RO"), &[fx.nat_signer.sha]),
    )?;
    expect_eq!("eutl-ro-territory", parsed_ro.territory == *b"RO", true);
    let tampered_xml = if bug == Some(BUG_ACCEPTS_TAMPERED) {
        mock.ro_xml()
    } else {
        mock.tampered_ro_xml()
    };
    let tampered_result = eutl::parse::parse_tsl(
        tampered_xml,
        Some(*b"RO"),
        &[fx.nat_signer.sha],
    );
    expect_eq!("eutl-tampered-xml-rejected", tampered_result.is_err(), true);

    let ro_xml = mock.ro_xml();
    let dtd_xml = ro_xml.replacen(
        "<TrustServiceStatusList",
        "<!DOCTYPE TrustServiceStatusList [<!ENTITY xxe \"x\">]><TrustServiceStatusList",
        1,
    );
    expect_eq!(
        "eutl-xmldsig-dtd-rejected",
        eutl::parse::parse_tsl(&dtd_xml, Some(*b"RO"), &[fx.nat_signer.sha])
            .err()
            .is_some_and(|error| error.contains("document type")),
        true
    );
    let duplicate_id_xml = ro_xml.replacen(
        "</ds:Signature>",
        "</ds:Signature><ds:Object Id=\"sig1\"/>",
        1,
    );
    expect_eq!(
        "eutl-xmldsig-duplicate-id-rejected",
        eutl::parse::parse_tsl(&duplicate_id_xml, Some(*b"RO"), &[fx.nat_signer.sha])
            .err()
            .is_some_and(|error| error.contains("duplicate Id")),
        true
    );
    let second_signature_xml = ro_xml.replacen(
        "</ds:Signature>",
        "</ds:Signature><ds:Signature Id=\"sig2\"></ds:Signature>",
        1,
    );
    expect_eq!(
        "eutl-xmldsig-second-signature-rejected",
        eutl::parse::parse_tsl(&second_signature_xml, Some(*b"RO"), &[fx.nat_signer.sha])
            .err()
            .is_some_and(|error| error.contains("multiple ds:Signature")),
        true
    );
    let sha1_digest_xml = ro_xml.replacen(
        "http://www.w3.org/2001/04/xmlenc#sha256",
        "http://www.w3.org/2000/09/xmldsig#sha1",
        1,
    );
    expect_eq!(
        "eutl-xmldsig-sha1-digest-rejected",
        eutl::parse::parse_tsl(&sha1_digest_xml, Some(*b"RO"), &[fx.nat_signer.sha])
            .err()
            .is_some_and(|error| error.contains("unsupported XML digest algorithm")),
        true
    );
    let sha1_signature_xml = ro_xml.replacen(
        "http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha256",
        "http://www.w3.org/2000/09/xmldsig#ecdsa-sha1",
        1,
    );
    expect_eq!(
        "eutl-xmldsig-sha1-signature-rejected",
        eutl::parse::parse_tsl(&sha1_signature_xml, Some(*b"RO"), &[fx.nat_signer.sha])
            .err()
            .is_some_and(|error| error.contains("unsupported XML signature algorithm")),
        true
    );

    expect_eq!("eutl-refresh-failed-count", report.failed.len(), 1);
    let pt_failed = report
        .failed
        .iter()
        .any(|(code, error)| code == "PT" && error.contains("500"));
    expect_eq!("eutl-refresh-pt-failed", pt_failed, true);
    expect_eq!(
        "eutl-refresh-missing-pt",
        report
            .meta
            .missing_territories
            .iter()
            .any(|code| code == "PT"),
        true
    );
    expect_eq!("eutl-refresh-missing-only-pt", report.meta.missing_territories.len(), 1);
    expect_eq!("eutl-refresh-territories-total", report.meta.territories_total, 2);
    expect_eq!("eutl-refresh-territories-ok", report.meta.territories_ok, 1);
    expect_eq!("eutl-refresh-service-count", report.meta.service_count >= 8, true);
    expect_eq!("eutl-store-missing-pt", store.is_territory_missing("PT"), true);
    expect_eq!("eutl-store-ro-available", store.is_territory_missing("RO"), false);

    let cache_path = dir.join("eutl-cache").join(eutl::CACHE_FILE);
    let cache_bytes = ok("eutl-cache-read", fs::read(&cache_path))?;
    let cert_der = ok("eutl-read-cert", store.read_cert_der(store.record(0)))?;
    expect_eq!("eutl-read-cert-der", cert_der.is_empty(), false);
    let mut tampered_cache = cache_bytes;
    let cert_position = tampered_cache
        .windows(cert_der.len())
        .position(|window| window == cert_der.as_slice())
        .ok_or_else(|| Failure::assert("eutl-cache-empty", "certificate bytes not found"))?;
    tampered_cache[cert_position] ^= 0x01;
    let tampered_cache_path = dir.join("tampered-eutl-v1.bin");
    ok("eutl-tampered-cache-write", fs::write(&tampered_cache_path, &tampered_cache))?;
    let tampered_store = ok(
        "eutl-tampered-cache-open",
        eutl::EutlStore::open_file(&tampered_cache_path),
    )?;
    let rejected = tampered_store
        .read_cert_der(tampered_store.record(0))
        .err()
        .unwrap_or_default();
    expect_eq!(
        "eutl-tampered-cache-cert-rejected",
        rejected.contains("digest mismatch"),
        true
    );

    let trust = Trust::default().with_eutl(Some(store.clone()));
    let pdf_qes = ok(
        "eutl-sign-qes",
        sign_local_pdf(&fx.qes_esign, None, None, "EUTL QES"),
    )?;
    let report_qes = verify_one(pdf_qes.clone(), &trust)?;
    expect_eq!("eutl-qes-integrity", report_qes.verification.integrity.as_str(), "valid");
    expect_eq!("eutl-qes-valid", report_qes.valid(), true);
    expect_eq!("eutl-qes-trust", report_qes.verification.trust.as_str(), "trusted");
    expect_eq!(
        "eutl-qes-trust-reason",
        report_qes.verification.trust_reason.as_deref(),
        Some("eutl")
    );
    let qes_qual = qualification(&report_qes, "eutl-qes-qual")?;
    expect_eq!("eutl-qes-level", qes_qual.level.as_str(), "qes");
    expect_eq!("eutl-qes-reason", qes_qual.reason.as_str(), "granted_qscd");
    expect_eq!("eutl-qes-checked", qes_qual.eutl_checked, true);
    expect_eq!("eutl-qes-compliance", qes_qual.qc_compliance, true);
    expect_eq!("eutl-qes-qscd", qes_qual.qscd, true);
    expect_eq!("eutl-qes-qc-type", qes_qual.qc_type.as_deref(), Some("esign"));
    expect_eq!("eutl-qes-territory", qes_qual.territory.as_deref(), Some("RO"));
    expect_eq!(
        "eutl-qes-tsp",
        qes_qual.tsp_name.as_deref(),
        Some("Example Qualified Trust RO")
    );
    expect_eq!("eutl-qes-status", qes_qual.service_status.as_deref(), Some("granted"));
    expect_eq!("eutl-qes-qualified-timestamp", qes_qual.qualified_timestamp, false);

    let pdf_eseal = ok(
        "eutl-sign-eseal",
        sign_local_pdf(&fx.qeseal, None, None, "EUTL QESeal"),
    )?;
    let report_eseal = verify_one(pdf_eseal, &trust)?;
    let eseal_qual = qualification(&report_eseal, "eutl-eseal-qual")?;
    expect_eq!("eutl-eseal-level", eseal_qual.level.as_str(), "qeseal");
    expect_eq!("eutl-eseal-reason", eseal_qual.reason.as_str(), "granted_qscd");
    expect_eq!("eutl-eseal-qc-type", eseal_qual.qc_type.as_deref(), Some("eseal"));
    expect_eq!("eutl-eseal-qscd", eseal_qual.qscd, true);

    let no_qscd_trust = if bug == Some(BUG_PROMOTES_NON_QSCD) {
        let mut promoted = parsed_ro.clone();
        for service in &mut promoted.services {
            if service
                .certs_der
                .iter()
                .any(|der| *der == fx.no_qscd.issuer_der)
            {
                for slice in &mut service.slices {
                    for rule in &mut slice.rules {
                        if rule.qualifiers & eutl::parse::Q_NO_QSCD != 0 {
                            rule.qualifiers = (rule.qualifiers & !eutl::parse::Q_NO_QSCD)
                                | eutl::parse::Q_WITH_QSCD;
                        }
                    }
                }
            }
        }
        let promoted_store = ok(
            "eutl-no-qscd-promoted-store",
            eutl::EutlStore::from_parsed(
                report.meta.lotl_sequence,
                report.meta.updated_at,
                report.meta.next_update,
                report.meta.territories_total,
                report.meta.missing_territories.clone(),
                &[promoted],
            ),
        )?;
        Trust::default().with_eutl(Some(Arc::new(promoted_store)))
    } else {
        trust.clone()
    };
    let pdf_no_qscd = ok(
        "eutl-sign-no-qscd",
        sign_local_pdf(&fx.no_qscd, None, None, "EUTL No QSCD"),
    )?;
    let report_no_qscd = verify_one(pdf_no_qscd, &no_qscd_trust)?;
    let no_qscd_qual = qualification(&report_no_qscd, "eutl-no-qscd-qual")?;
    expect_eq!("eutl-no-qscd-level", no_qscd_qual.level.as_str(), "ades_qc");
    expect_eq!("eutl-no-qscd-reason", no_qscd_qual.reason.as_str(), "granted_no_qscd");
    expect_eq!("eutl-no-qscd-qscd", no_qscd_qual.qscd, false);
    expect_eq!("eutl-no-qscd-qc-type", no_qscd_qual.qc_type.as_deref(), Some("esign"));

    let pdf_web = ok(
        "eutl-sign-web",
        sign_local_pdf(&fx.web, None, None, "EUTL Web"),
    )?;
    let report_web = verify_one(pdf_web, &trust)?;
    let web_qual = qualification(&report_web, "eutl-web-qual")?;
    expect_eq!("eutl-web-level", web_qual.level.as_str(), "unknown");
    expect_eq!("eutl-web-reason", web_qual.reason.as_str(), "web_cert");
    expect_eq!("eutl-web-qc-type", web_qual.qc_type.as_deref(), Some("web"));

    let pdf_non_eu = ok(
        "eutl-sign-non-eu",
        sign_local_pdf(&fx.non_eu, None, None, "EUTL Non EU"),
    )?;
    let report_non_eu = verify_one(pdf_non_eu, &trust)?;
    let non_eu_qual = qualification(&report_non_eu, "eutl-non-eu-qual")?;
    expect_eq!("eutl-non-eu-level", non_eu_qual.level.as_str(), "ades");
    expect_eq!("eutl-non-eu-reason", non_eu_qual.reason.as_str(), "non_eu_legislation");
    expect_eq!("eutl-non-eu-not-qes", non_eu_qual.level.as_str() == "qes", false);

    let pdf_notq = ok(
        "eutl-sign-notq",
        sign_local_pdf(&fx.notq, None, None, "EUTL NotQualified"),
    )?;
    let report_notq = verify_one(pdf_notq, &trust)?;
    let notq_qual = qualification(&report_notq, "eutl-notq-qual")?;
    expect_eq!("eutl-notq-level", notq_qual.level.as_str(), "ades");
    expect_eq!("eutl-notq-reason", notq_qual.reason.as_str(), "not_qualified_qualifier");
    expect_eq!("eutl-notq-not-qes", notq_qual.level.as_str() == "qes", false);

    let pdf_hist_plain = ok(
        "eutl-sign-hist",
        sign_local_pdf(&fx.withdrawn_hist, None, None, "EUTL Withdrawn history"),
    )?;
    let pdf_hist = ok(
        "eutl-inject-historical-timestamp",
        inject_timestamp_token(&pdf_hist_plain, fx, TSA_HISTORICAL_TIME)
            .map_err(|error| Failure::assert("eutl-inject-ts", error)),
    )?;
    let report_hist = verify_one(pdf_hist, &trust)?;
    expect_eq!("eutl-hist-integrity", report_hist.verification.integrity.as_str(), "valid");
    expect_eq!("eutl-hist-timestamp", report_hist.verification.timestamp.as_str(), "valid");
    expect_eq!(
        "eutl-hist-timestamp-provider",
        report_hist.verification.timestamp_provider.as_deref(),
        Some("Test TSA Signer")
    );
    let hist_qual = qualification(&report_hist, "eutl-hist-qual")?;
    expect_eq!("eutl-hist-level", hist_qual.level.as_str(), "qes");
    expect_eq!("eutl-hist-reason", hist_qual.reason.as_str(), "granted_qscd");
    expect_eq!("eutl-hist-status", hist_qual.service_status.as_deref(), Some("granted"));
    expect_eq!("eutl-hist-qualified-timestamp", hist_qual.qualified_timestamp, true);

    let withdrawn_trust = if bug == Some(BUG_IGNORES_WITHDRAWN) {
        let mut ignored = parsed_ro.clone();
        for service in &mut ignored.services {
            if service
                .certs_der
                .iter()
                .any(|der| *der == fx.withdrawn_hist.issuer_der)
            {
                for slice in &mut service.slices {
                    if slice.status == eutl::ServiceStatus::Withdrawn {
                        slice.status = eutl::ServiceStatus::Granted;
                    }
                }
            }
        }
        let ignored_store = ok(
            "eutl-withdrawn-granted-store",
            eutl::EutlStore::from_parsed(
                report.meta.lotl_sequence,
                report.meta.updated_at,
                report.meta.next_update,
                report.meta.territories_total,
                report.meta.missing_territories.clone(),
                &[ignored],
            ),
        )?;
        Trust::default().with_eutl(Some(Arc::new(ignored_store)))
    } else {
        trust.clone()
    };
    let pdf_withdrawn_signing = ok(
        "eutl-sign-withdrawn-signing",
        sign_local_pdf(&fx.withdrawn_hist, None, None, "EUTL Withdrawn after"),
    )?;
    let report_withdrawn_signing = verify_one(pdf_withdrawn_signing, &withdrawn_trust)?;
    let withdrawn_signing_qual = qualification(&report_withdrawn_signing, "eutl-withdrawn-qual")?;
    expect_eq!(
        "eutl-withdrawn-signing-reason",
        withdrawn_signing_qual.reason.as_str(),
        "withdrawn_at_signing"
    );
    expect_eq!(
        "eutl-withdrawn-signing-not-qes",
        withdrawn_signing_qual.level.as_str() == "qes",
        false
    );
    expect_eq!(
        "eutl-withdrawn-signing-status",
        withdrawn_signing_qual.service_status.as_deref(),
        Some("withdrawn")
    );

    let pdf_withdrawn_issuance = ok(
        "eutl-sign-withdrawn-issuance",
        sign_local_pdf(&fx.withdrawn_issuance, None, None, "EUTL Withdrawn issuance"),
    )?;
    let report_withdrawn_issuance = verify_one(pdf_withdrawn_issuance, &trust)?;
    let withdrawn_issuance_qual = qualification(&report_withdrawn_issuance, "eutl-issuance-qual")?;
    expect_eq!(
        "eutl-withdrawn-issuance-reason",
        withdrawn_issuance_qual.reason.as_str(),
        "withdrawn_at_issuance"
    );
    expect_eq!(
        "eutl-withdrawn-issuance-not-qes",
        withdrawn_issuance_qual.level.as_str() == "qes",
        false
    );

    let pdf_pt = ok(
        "eutl-sign-pt",
        sign_local_pdf(&fx.pt_leaf, None, None, "EUTL PT missing"),
    )?;
    let report_pt = verify_one(pdf_pt, &trust)?;
    let pt_qual = qualification(&report_pt, "eutl-pt-qual")?;
    expect_eq!("eutl-pt-level", pt_qual.level.as_str(), "unknown");
    expect_eq!("eutl-pt-reason", pt_qual.reason.as_str(), "list_unavailable");
    expect_eq!("eutl-pt-territory", pt_qual.territory.as_deref(), Some("PT"));

    let mut tampered_pdf = pdf_qes.clone();
    let marker = PAGE.as_bytes();
    let position = tampered_pdf
        .windows(marker.len())
        .position(|window| window == marker)
        .ok_or_else(|| Failure::assert("eutl-tamper-pdf", "page content missing"))?;
    tampered_pdf[position] ^= 0x01;
    let report_tampered = verify_one(tampered_pdf, &trust)?;
    expect_eq!(
        "eutl-tampered-pdf-integrity",
        report_tampered.verification.integrity.as_str(),
        "invalid"
    );
    expect_eq!("eutl-tampered-pdf-valid", report_tampered.valid(), false);
    expect_eq!(
        "eutl-tampered-pdf-never-qes",
        report_tampered
            .verification
            .qualification
            .as_ref()
            .is_none_or(|qualification| qualification.level != "qes"),
        true
    );

    let disabled_server = ok(
        "eutl-disabled-server",
        MockHttp::start(|_| HttpResponse::text(500, "text/plain", b"should not be fetched".to_vec())),
    )?;
    let eutl_enabled = bug == Some(BUG_FETCHES_DISABLED);
    let disabled_refresh_dir = dir.join("eutl-disabled-cache");
    let _ = fs::remove_dir_all(&disabled_refresh_dir);
    let disabled_store = if eutl_enabled {
        let options = eutl::RefreshOptions {
            lotl_url: format!("http://{}/eu-lotl.xml", disabled_server.addr()),
            trusted_lotl_sha256: vec![fx.lotl_signer.sha],
            allow_loopback_http: true,
            timeout: Duration::from_secs(2),
            max_workers: 1,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let _ = eutl::refresh(&disabled_refresh_dir, &options);
        eutl::EutlStore::open_file(&disabled_refresh_dir.join(eutl::CACHE_FILE))
            .ok()
            .map(Arc::new)
    } else {
        None
    };
    let disabled_trust = Trust::default().with_eutl(disabled_store);
    let report_disabled = verify_one(pdf_qes.clone(), &disabled_trust)?;
    expect_eq!(
        "eutl-disabled-integrity",
        report_disabled.verification.integrity.as_str(),
        "valid"
    );
    let disabled_qual = qualification(&report_disabled, "eutl-disabled-qual")?;
    expect_eq!("eutl-disabled-level", disabled_qual.level.as_str(), "not_checked");
    expect_eq!("eutl-disabled-reason", disabled_qual.reason.as_str(), "eutl_disabled");
    expect_eq!("eutl-disabled-checked", disabled_qual.eutl_checked, false);
    expect_eq!("eutl-disabled-compliance", disabled_qual.qc_compliance, true);
    expect_eq!("eutl-disabled-qscd", disabled_qual.qscd, true);
    expect_eq!("eutl-disabled-qc-type", disabled_qual.qc_type.as_deref(), Some("esign"));
    expect_eq!("eutl-disabled-no-requests", disabled_server.count(), 0);

    let tsa = MockTsa::start(fx)?;
    let tsa_pem_path = dir.join("tsa-root-revoked.pem");
    ok("write-tsa-pem-revoked", fs::write(&tsa_pem_path, pem_cert(&fx.tsa_root.der)))?;
    let tsa_server = ok(
        "tsa-server-revoked",
        TimestampServer::new(tsa.url(), Some(&tsa_pem_path)),
    )?;
    let good_qes_crl = ok(
        "qes-good-crl",
        make_crl(&fx.qes_ca.name, &fx.qes_ca.key, 1, Some(99)),
    )?;
    let revoked_qes_crl = ok(
        "qes-revoked-crl",
        matching_revoked_crl(
            &fx.qes_ca.name,
            &fx.qes_ca.key,
            good_qes_crl.len(),
            fx.revoked_leaf.serial,
        ),
    )?;
    let tsa_crl = ok("qes-tsa-crl", make_crl(&fx.tsa_root.name, &fx.tsa_root.key, 1, None))?;
    let long_term_revoked = LongTerm {
        crls: vec![good_qes_crl.clone(), tsa_crl],
        ocsps: vec![],
        archive: false,
    };
    let pdf_revoked_ok = ok(
        "eutl-sign-revoked-base",
        sign_local_pdf(
            &fx.revoked_leaf,
            Some(&tsa_server),
            Some(&long_term_revoked),
            "Revoked QES",
        ),
    )?;
    let pdf_revoked = ok(
        "eutl-swap-revoked-crl",
        replace_bytes_same_len(&pdf_revoked_ok, &good_qes_crl, &revoked_qes_crl)
            .map_err(|error| Failure::assert("eutl-swap-crl", error)),
    )?;
    let report_revoked = verify_one(pdf_revoked, &trust)?;
    expect_eq!(
        "eutl-revoked-revocation",
        report_revoked.verification.revocation.as_str(),
        "revoked"
    );
    let revoked_qual = qualification(&report_revoked, "eutl-revoked-qual")?;
    expect_eq!("eutl-revoked-level", revoked_qual.level.as_str(), "unknown");
    expect_eq!("eutl-revoked-reason", revoked_qual.reason.as_str(), "revoked");

    // Explicit unrelated root plus EUTL must not promote an untrusted signer to qes.
    let unrelated_trust = ok(
        "eutl-unrelated-explicit-root",
        Trust::from_der(&fx.csc_root.der),
    )?
    .with_eutl(Some(store.clone()));
    let report_unrelated = verify_one(pdf_qes.clone(), &unrelated_trust)?;
    expect_eq!(
        "eutl-explicit-root-unrelated-trust",
        report_unrelated.verification.trust.as_str(),
        "untrusted"
    );
    let unrelated_qual = qualification(&report_unrelated, "eutl-explicit-root-unrelated-qual")?;
    expect_eq!(
        "eutl-explicit-root-unrelated-level",
        unrelated_qual.level.as_str(),
        "unknown"
    );

    let esign_qc = Some(QcSpec {
        compliance: true,
        sscd: true,
        kind: Some("esign"),
        legislation: None,
    });

    // A withdrawn subordinate CA/QC under a granted root CA/QC remains untrusted and withdrawn.
    let sub_ca = ok(
        "eutl-c2-sub-ca",
        make_sub_ca(&fx.qes_ca, 81, "RO", "Test Withdrawn Sub CA", 41),
    )?;
    let sub_leaf = ok(
        "eutl-c2-sub-leaf",
        make_p256_leaf(&sub_ca, 82, "Subordinate Signer", 42, T_2025_01_15, esign_qc),
    )?;
    let root_ca_service = ServiceDef {
        kind: "http://uri.etsi.org/TrstSvc/Svctype/CA/QC",
        name: "Granted Root CA",
        cert_b64: fx.qes_ca.b64.clone(),
        slices: vec![SliceDef {
            status: "granted",
            start: "2024-01-01T00:00:00Z",
            qualifier: Some("QCWithQSCD"),
        }],
    };
    let sub_ca_service = ServiceDef {
        kind: "http://uri.etsi.org/TrstSvc/Svctype/CA/QC",
        name: "Withdrawn Sub CA",
        cert_b64: sub_ca.b64.clone(),
        slices: vec![
            SliceDef {
                status: "withdrawn",
                start: "2025-10-01T00:00:00Z",
                qualifier: Some("QCWithQSCD"),
            },
            SliceDef {
                status: "granted",
                start: "2024-01-01T00:00:00Z",
                qualifier: Some("QCWithQSCD"),
            },
        ],
    };
    let mut c2_services = ok("eutl-c2-root-service", service_xml(&root_ca_service))?;
    c2_services.push_str(&ok("eutl-c2-sub-service", service_xml(&sub_ca_service))?);
    let c2_xml = ok(
        "eutl-c2-tsl",
        build_signed_tsl_xml(fx, &c2_services, 1, "RO"),
    )?;
    let c2_store = ok("eutl-c2-store", tsl_store_from_xml(&c2_xml, fx, *b"RO"))?;
    let pdf_c2 = ok(
        "eutl-c2-sign",
        sign_local_pdf(&sub_leaf, None, None, "Withdrawn Sub CA"),
    )?;
    let c2_trust = Trust::default().with_eutl(Some(c2_store));
    let report_c2 = verify_one(pdf_c2, &c2_trust)?;
    expect_eq!(
        "eutl-withdrawn-subca-trust",
        report_c2.verification.trust.as_str(),
        "untrusted"
    );
    let c2_qual = qualification(&report_c2, "eutl-withdrawn-subca-qual")?;
    expect_eq!(
        "eutl-withdrawn-subca-reason",
        c2_qual.reason.as_str(),
        "withdrawn_at_signing"
    );
    expect_eq!(
        "eutl-withdrawn-subca-not-qes",
        c2_qual.level.as_str() == "qes",
        false
    );

    // A revoked direct-leaf TSA/QTST must reject the timestamp even without a pinned TSA root.
    let h4_tsa_root_service = ServiceDef {
        kind: "http://uri.etsi.org/TrstSvc/Svctype/CA/QC",
        name: "Test TSA Root CA",
        cert_b64: fx.tsa_root.b64.clone(),
        slices: vec![SliceDef {
            status: "granted",
            start: "2024-01-01T00:00:00Z",
            qualifier: Some("QCWithQSCD"),
        }],
    };
    let mut h4_services = String::new();
    for service in &fx.services {
        h4_services.push_str(&ok("eutl-h4-service", service_xml(service))?);
    }
    h4_services.push_str(&ok("eutl-h4-tsa-root-service", service_xml(&h4_tsa_root_service))?);
    let h4_xml = ok(
        "eutl-h4-tsl",
        build_signed_tsl_xml(fx, &h4_services, 1, "RO"),
    )?;
    let h4_store = ok("eutl-h4-store", tsl_store_from_xml(&h4_xml, fx, *b"RO"))?;
    let h4_tsa = MockTsa::start(fx)?;
    let h4_tsa_pem_path = dir.join("h4-tsa-root.pem");
    ok("eutl-h4-tsa-pem", fs::write(&h4_tsa_pem_path, pem_cert(&fx.tsa_root.der)))?;
    let h4_tsa_server = ok(
        "eutl-h4-tsa-server",
        TimestampServer::new(h4_tsa.url(), Some(&h4_tsa_pem_path)),
    )?;
    let pdf_h4 = ok(
        "eutl-h4-sign",
        sign_local_pdf(&fx.qes_esign, Some(&h4_tsa_server), None, "H4 Revoked TSA"),
    )?;
    let tsa_revoked_crl = ok(
        "eutl-h4-crl",
        make_crl(&fx.tsa_root.name, &fx.tsa_root.key, 1, Some(2)),
    )?;
    let h4_trust = Trust::default()
        .with_eutl(Some(h4_store))
        .with_dss(vec![fx.tsa_root.der.clone()], vec![tsa_revoked_crl], vec![]);
    let report_h4 = verify_one(pdf_h4, &h4_trust)?;
    expect_eq!(
        "eutl-h4-revoked-tsa-timestamp",
        report_h4.verification.timestamp.as_str() == "valid",
        false
    );
    let h4_qual = qualification(&report_h4, "eutl-h4-qual")?;
    expect_eq!(
        "eutl-h4-revoked-tsa-not-qualified",
        h4_qual.qualified_timestamp,
        false
    );

    // CriteriaList PolicySet requires all listed policy OIDs; unsupported criteria fail closed.
    let h5_ca = ok("eutl-h5-ca", make_ca(83, "RO", "Test Criteria CA", 43))?;
    let h5_leaf = ok(
        "eutl-h5-leaf",
        make_p256_leaf_with_policies(
            &h5_ca,
            84,
            "Criteria Signer",
            44,
            T_2025_01_15,
            Some(QcSpec {
                compliance: true,
                sscd: false,
                kind: Some("esign"),
                legislation: None,
            }),
            &["1.2.3.4.5.1"],
        ),
    )?;
    let pdf_h5 = ok(
        "eutl-h5-sign",
        sign_local_pdf(&h5_leaf, None, None, "H5 Criteria"),
    )?;
    let policy_criteria = r#"<ecc:CriteriaList assert="all"><ecc:PolicySet><ecc:PolicyIdentifier><xades:Identifier>1.2.3.4.5.1</xades:Identifier></ecc:PolicyIdentifier><ecc:PolicyIdentifier><xades:Identifier>1.2.3.4.5.2</xades:Identifier></ecc:PolicyIdentifier></ecc:PolicySet></ecc:CriteriaList>"#;
    let policy_service = raw_service_xml(
        "http://uri.etsi.org/TrstSvc/Svctype/CA/QC",
        "Criteria Policy CA",
        &h5_ca.b64,
        "granted",
        "2024-01-01T00:00:00Z",
        &qualification_xml(&["QCWithQSCD"], policy_criteria),
    );
    let policy_xml = ok(
        "eutl-h5-policy-tsl",
        build_signed_tsl_xml(fx, &policy_service, 1, "RO"),
    )?;
    let policy_store = ok("eutl-h5-policy-store", tsl_store_from_xml(&policy_xml, fx, *b"RO"))?;
    let report_policy = verify_one(pdf_h5.clone(), &Trust::default().with_eutl(Some(policy_store)))?;
    let policy_qual = qualification(&report_policy, "eutl-h5-policy-qual")?;
    expect_eq!(
        "eutl-h5-policyset-and-level",
        policy_qual.level.as_str(),
        "ades_qc"
    );
    expect_eq!(
        "eutl-h5-policyset-and-reason",
        policy_qual.reason.as_str(),
        "granted_no_qscd"
    );
    let other_criteria = r#"<ecc:CriteriaList assert="all"><ecc:otherCriteriaList><ecc:CertSubjectDNAttribute/></ecc:otherCriteriaList></ecc:CriteriaList>"#;
    let promote_service = raw_service_xml(
        "http://uri.etsi.org/TrstSvc/Svctype/CA/QC",
        "Criteria Promote CA",
        &h5_ca.b64,
        "granted",
        "2024-01-01T00:00:00Z",
        &qualification_xml(&["QCWithQSCD"], other_criteria),
    );
    let promote_xml = ok(
        "eutl-h5-promote-tsl",
        build_signed_tsl_xml(fx, &promote_service, 1, "RO"),
    )?;
    let promote_store = ok(
        "eutl-h5-promote-store",
        tsl_store_from_xml(&promote_xml, fx, *b"RO"),
    )?;
    let report_promote =
        verify_one(pdf_h5.clone(), &Trust::default().with_eutl(Some(promote_store)))?;
    let promote_qual = qualification(&report_promote, "eutl-h5-promote-qual")?;
    expect_eq!(
        "eutl-h5-other-criteria-not-promoted",
        promote_qual.level.as_str() == "qes",
        false
    );
    expect_eq!(
        "eutl-h5-other-criteria-promote-level",
        promote_qual.level.as_str(),
        "ades_qc"
    );
    let downgrade_service = raw_service_xml(
        "http://uri.etsi.org/TrstSvc/Svctype/CA/QC",
        "Criteria Downgrade CA",
        &h5_ca.b64,
        "granted",
        "2024-01-01T00:00:00Z",
        &qualification_xml(&["NotQualified"], other_criteria),
    );
    let downgrade_xml = ok(
        "eutl-h5-downgrade-tsl",
        build_signed_tsl_xml(fx, &downgrade_service, 1, "RO"),
    )?;
    let downgrade_store = ok(
        "eutl-h5-downgrade-store",
        tsl_store_from_xml(&downgrade_xml, fx, *b"RO"),
    )?;
    let report_downgrade =
        verify_one(pdf_h5, &Trust::default().with_eutl(Some(downgrade_store)))?;
    let downgrade_qual = qualification(&report_downgrade, "eutl-h5-downgrade-qual")?;
    expect_eq!(
        "eutl-h5-other-criteria-downgrade-level",
        downgrade_qual.level.as_str(),
        "unknown"
    );
    expect_eq!(
        "eutl-h5-other-criteria-downgrade-reason",
        downgrade_qual.reason.as_str(),
        "indeterminate"
    );

    // LOTL must be an EU list of trusted lists and refresh must refuse sequence rollback.
    let bad_territory_lotl = ok(
        "eutl-h6-territory-lotl-xml",
        build_lotl_xml_full(fx, mock.base(), 1, EU_LOTL_TYPE, "RO"),
    )?;
    expect_eq!(
        "eutl-lotl-non-eu-territory-rejected",
        eutl::parse::parse_lotl(&bad_territory_lotl, &[fx.lotl_signer.sha]).is_err(),
        true
    );
    let bad_type_lotl = ok(
        "eutl-h6-type-lotl-xml",
        build_lotl_xml_full(
            fx,
            mock.base(),
            1,
            "http://uri.etsi.org/TrstSvc/TrustedList/TSLType/EUgeneric",
            "EU",
        ),
    )?;
    expect_eq!(
        "eutl-lotl-wrong-type-rejected",
        eutl::parse::parse_lotl(&bad_type_lotl, &[fx.lotl_signer.sha]).is_err(),
        true
    );
    let rollback_mock = EutlMock::start_with_sequence(fx, 0)?;
    let rollback_dir = dir.join("eutl-rollback-cache");
    let _ = fs::remove_dir_all(&rollback_dir);
    ok("eutl-rollback-dir", fs::create_dir_all(&rollback_dir))?;
    let rollback_cache_bytes = ok("eutl-rollback-cache-read", fs::read(&cache_path))?;
    ok(
        "eutl-rollback-cache-write",
        fs::write(rollback_dir.join(eutl::CACHE_FILE), &rollback_cache_bytes),
    )?;
    let rollback_options = eutl::RefreshOptions {
        lotl_url: format!("{}/eu-lotl.xml", rollback_mock.base()),
        trusted_lotl_sha256: vec![fx.lotl_signer.sha],
        allow_loopback_http: true,
        timeout: Duration::from_secs(5),
        max_workers: 2,
        cancel: Arc::new(AtomicBool::new(false)),
    };
    expect_eq!(
        "eutl-lotl-rollback-rejected",
        eutl::refresh(&rollback_dir, &rollback_options)
            .err()
            .is_some_and(|error| error.to_ascii_lowercase().contains("rollback")),
        true
    );

    // A historical ServiceHistoryInstance with a non-CA/QC service type is not a granted CA/QC.
    let m9_history_extensions = qualification_xml(&["QCWithQSCD"], signing_criteria_xml());
    let m9_service = format!(
        r#"<TSPService><ServiceInformation><ServiceTypeIdentifier>http://uri.etsi.org/TrstSvc/Svctype/CA/QC</ServiceTypeIdentifier><ServiceName><Name xml:lang="en">Withdrawn CA</Name></ServiceName><ServiceDigitalIdentity><DigitalId><X509Certificate>{}</X509Certificate></DigitalId></ServiceDigitalIdentity><ServiceStatus>http://uri.etsi.org/TrstSvc/TrustedList/Svcstatus/withdrawn</ServiceStatus><StatusStartingTime>2025-10-01T00:00:00Z</StatusStartingTime>{m9_history_extensions}</ServiceInformation><ServiceHistory><ServiceHistoryInstance><ServiceTypeIdentifier>http://uri.etsi.org/TrstSvc/Svctype/CA/PKC</ServiceTypeIdentifier><ServiceStatus>http://uri.etsi.org/TrstSvc/TrustedList/Svcstatus/granted</ServiceStatus><StatusStartingTime>2024-01-01T00:00:00Z</StatusStartingTime>{m9_history_extensions}</ServiceHistoryInstance></ServiceHistory></TSPService>"#,
        fx.qes_ca.b64
    );
    let tsa_service = fx
        .services
        .iter()
        .find(|service| service.name == "Timestamp Signer")
        .ok_or_else(|| Failure::assert("eutl-m9-tsa-service", "missing timestamp signer"))?;
    let mut m9_services = m9_service;
    m9_services.push_str(&ok("eutl-m9-tsa-service-xml", service_xml(tsa_service))?);
    let m9_xml = ok(
        "eutl-m9-tsl",
        build_signed_tsl_xml(fx, &m9_services, 1, "RO"),
    )?;
    let m9_store = ok("eutl-m9-store", tsl_store_from_xml(&m9_xml, fx, *b"RO"))?;
    let pdf_m9_plain = ok(
        "eutl-m9-sign",
        sign_local_pdf(&fx.qes_esign, None, None, "M9 History"),
    )?;
    let pdf_m9 = ok(
        "eutl-m9-timestamp",
        inject_timestamp_token(&pdf_m9_plain, fx, TSA_HISTORICAL_TIME)
            .map_err(|error| Failure::assert("eutl-m9-timestamp", error)),
    )?;
    let report_m9 = verify_one(pdf_m9, &Trust::default().with_eutl(Some(m9_store)))?;
    expect_eq!(
        "eutl-m9-history-type-trust",
        report_m9.verification.trust.as_str(),
        "untrusted"
    );
    let m9_qual = qualification(&report_m9, "eutl-m9-qual")?;
    expect_eq!(
        "eutl-m9-history-type-not-granted",
        m9_qual.service_status.as_deref() == Some("granted"),
        false
    );
    expect_eq!(
        "eutl-m9-history-type-not-qes",
        m9_qual.level.as_str() == "qes",
        false
    );

    // An unknown QC type OID must not silently default to eSign or qes.
    let m10_leaf = ok(
        "eutl-m10-leaf",
        make_p256_leaf(
            &fx.qes_ca,
            85,
            "Unknown QC Type",
            45,
            T_2025_01_15,
            Some(QcSpec {
                compliance: true,
                sscd: true,
                kind: Some("unknown"),
                legislation: None,
            }),
        ),
    )?;
    let pdf_m10 = ok(
        "eutl-m10-sign",
        sign_local_pdf(&m10_leaf, None, None, "M10 Unknown QC Type"),
    )?;
    let report_m10 = verify_one(pdf_m10, &trust)?;
    let m10_qual = qualification(&report_m10, "eutl-m10-qual")?;
    expect_eq!(
        "eutl-m10-unknown-qctype-not-qes",
        m10_qual.level.as_str() == "qes",
        false
    );
    expect_eq!(
        "eutl-m10-unknown-qctype-not-esign",
        m10_qual.qc_type.as_deref() == Some("esign"),
        false
    );
    expect_eq!("eutl-m10-unknown-qctype-level", m10_qual.level.as_str(), "unknown");

    // Spanish ACA / EU eIDAS profile: EKU lists only clientAuth + emailProtection alongside
    // KeyUsage digitalSignature + nonRepudiation + keyEncipherment and QcCompliance + eSign.
    let aca_ekus: &[&str] = if bug == Some(BUG_EIDAS_EKU_REJECTS_ACA) {
        &[OID_SERVER_AUTH]
    } else {
        &[OID_CLIENT_AUTH, OID_EMAIL_PROTECTION]
    };
    let aca_leaf = ok(
        "eutl-aca-leaf",
        make_p256_leaf_with_eku(
            &fx.qes_ca,
            86,
            "ACA Qualified Signer",
            46,
            T_2025_01_15,
            KeyUsages::DigitalSignature | KeyUsages::NonRepudiation | KeyUsages::KeyEncipherment,
            aca_ekus,
            esign_qc,
        ),
    )?;
    let pdf_aca = ok(
        "eutl-sign-aca-qes",
        sign_local_pdf(&aca_leaf, None, None, "EUTL ACA QES"),
    )?;
    let report_aca = verify_one(pdf_aca, &trust)?;
    expect_eq!("eutl-aca-integrity", report_aca.verification.integrity.as_str(), "valid");
    expect_eq!("eutl-aca-valid", report_aca.valid(), true);
    expect_eq!("eutl-aca-usage", report_aca.verification.certificate_usage, Some(true));
    expect_eq!("eutl-aca-trust", report_aca.verification.trust.as_str(), "trusted");
    expect_eq!(
        "eutl-aca-trust-reason",
        report_aca.verification.trust_reason.as_deref(),
        Some("eutl")
    );
    let aca_qual = qualification(&report_aca, "eutl-aca-qual")?;
    expect_eq!("eutl-aca-level", aca_qual.level.as_str(), "qes");
    expect_eq!("eutl-aca-reason", aca_qual.reason.as_str(), "granted_qscd");
    expect_eq!("eutl-aca-qc-type", aca_qual.qc_type.as_deref(), Some("esign"));

    // eIDAS QES leaf with clientAuth-only EKU and digitalSignature (no nonRepudiation) exercises
    // the eIDAS qcStatements EKU path directly end-to-end through signing and EUTL verification.
    let client_qes_leaf = ok(
        "eutl-client-qes-leaf",
        make_p256_leaf_with_eku(
            &fx.qes_ca,
            90,
            "eIDAS ClientAuth QES Signer",
            50,
            T_2025_01_15,
            KeyUsages::DigitalSignature.into(),
            &[OID_CLIENT_AUTH],
            esign_qc,
        ),
    )?;
    let pdf_client_qes = ok(
        "eutl-sign-client-qes",
        sign_local_pdf(&client_qes_leaf, None, None, "EUTL ClientAuth QES"),
    )?;
    let report_client_qes = verify_one(pdf_client_qes, &trust)?;
    expect_eq!("eutl-client-qes-valid", report_client_qes.valid(), true);
    expect_eq!("eutl-client-qes-trust", report_client_qes.verification.trust.as_str(), "trusted");
    let client_qes_qual = qualification(&report_client_qes, "eutl-client-qes-qual")?;
    expect_eq!("eutl-client-qes-level", client_qes_qual.level.as_str(), "qes");

    // A subordinate CA restricting EKU to serverAuth under a granted EUTL root must fail
    // with trust_reason = invalid_usage and qualification.reason = signature_invalid.
    let server_sub_key = ok(
        "eutl-server-sub-key",
        p256::ecdsa::SigningKey::from_slice(&[91; 32]).map_err(|e| e.to_string()),
    )?;
    let server_sub_name: Name = ok(
        "eutl-server-sub-name",
        "C=RO,CN=ServerAuth Only Sub CA".parse().map_err(|e: der::Error| e.to_string()),
    )?;
    let server_sub_pub = ok(
        "eutl-server-sub-pub",
        SubjectPublicKeyInfo::from_key(server_sub_key.verifying_key()).map_err(|e| e.to_string()),
    )?;
    let (server_sub_cert, server_sub_der) = ok(
        "eutl-server-sub-cert",
        build_cert(
            &fx.qes_ca.name,
            &server_sub_name,
            51,
            T_2024,
            T_2035,
            server_sub_pub,
            &fx.qes_ca.key,
            vec![
                ok("eutl-server-sub-bc", basic_constraints(true))?,
                ok("eutl-server-sub-ku", key_usage(KeyUsages::KeyCertSign | KeyUsages::CRLSign))?,
                ok("eutl-server-sub-eku", extended_key_usage(&[OID_SERVER_AUTH], false))?,
            ],
        ),
    )?;
    let server_sub_ca = Ca {
        key: server_sub_key,
        name: server_sub_name,
        cert: server_sub_cert,
        sha: Sha256::digest(&server_sub_der).into(),
        b64: b64(&server_sub_der),
        der: server_sub_der,
    };
    let server_sub_leaf = ok(
        "eutl-server-sub-leaf",
        make_p256_leaf_with_eku(
            &server_sub_ca,
            92,
            "Blocked By Inter EKU",
            52,
            T_2025_01_15,
            KeyUsages::DigitalSignature | KeyUsages::NonRepudiation,
            &[OID_CLIENT_AUTH, OID_EMAIL_PROTECTION],
            esign_qc,
        ),
    )?;
    let pdf_server_sub = ok(
        "eutl-server-sub-sign",
        sign_local_pdf(&server_sub_leaf, None, None, "Blocked Inter EKU"),
    )?;
    let report_server_sub = verify_one(pdf_server_sub, &trust)?;
    expect_eq!("eutl-server-sub-trust", report_server_sub.verification.trust.as_str(), "untrusted");
    expect_eq!(
        "eutl-server-sub-reason",
        report_server_sub.verification.trust_reason.as_deref(),
        Some("invalid_usage")
    );
    let server_sub_qual = qualification(&report_server_sub, "eutl-server-sub-qual")?;
    expect_eq!("eutl-server-sub-qual-level", server_sub_qual.level.as_str(), "unknown");
    expect_eq!("eutl-server-sub-qual-reason", server_sub_qual.reason.as_str(), "signature_invalid");

    // Negative security checks: QWAC with clientAuth+emailProtection or wildcard EKU,
    // TLS serverAuth, and plain clientAuth-only without qcStatements must remain rejected.
    let qwac_ekus: &[&str] = if bug == Some(BUG_EKU_ACCEPTS_QWAC) {
        &[OID_DOCUMENT_SIGNING]
    } else {
        &[OID_CLIENT_AUTH, OID_EMAIL_PROTECTION]
    };
    let qwac_leaf = ok(
        "eutl-qwac-eku-leaf",
        make_p256_leaf_with_eku(
            &fx.qes_ca,
            87,
            "QWAC Website Auth",
            47,
            T_2025_01_15,
            KeyUsages::DigitalSignature | KeyUsages::NonRepudiation,
            qwac_ekus,
            Some(QcSpec { compliance: true, sscd: true, kind: Some("web"), legislation: None }),
        ),
    )?;
    expect_eq!("eutl-qwac-eku-rejected", local_identity(&qwac_leaf).is_err(), true);

    let qwac_any_leaf = ok(
        "eutl-qwac-any-leaf",
        make_p256_leaf_with_eku(
            &fx.qes_ca,
            93,
            "QWAC Any EKU",
            53,
            T_2025_01_15,
            KeyUsages::DigitalSignature | KeyUsages::NonRepudiation,
            &["2.5.29.37.0"],
            Some(QcSpec { compliance: true, sscd: true, kind: Some("web"), legislation: None }),
        ),
    )?;
    expect_eq!("eutl-qwac-any-rejected", local_identity(&qwac_any_leaf).is_err(), true);

    let tls_server_leaf = ok(
        "eutl-tls-server-leaf",
        make_p256_leaf_with_eku(
            &fx.qes_ca,
            88,
            "TLS Server",
            48,
            T_2025_01_15,
            KeyUsages::DigitalSignature | KeyUsages::NonRepudiation,
            &[OID_SERVER_AUTH],
            None,
        ),
    )?;
    expect_eq!("eutl-tls-server-rejected", local_identity(&tls_server_leaf).is_err(), true);

    let client_only_leaf = ok(
        "eutl-client-only-leaf",
        make_p256_leaf_with_eku(
            &fx.qes_ca,
            89,
            "Plain Client Auth",
            49,
            T_2025_01_15,
            KeyUsages::DigitalSignature | KeyUsages::NonRepudiation,
            &[OID_CLIENT_AUTH],
            None,
        ),
    )?;
    expect_eq!("eutl-client-only-rejected", local_identity(&client_only_leaf).is_err(), true);

    let _ = mock.base();
    Ok(())
}

pub fn run(dir: &Path, planted: Option<&str>) -> Result<(), Failure> {
    if let Ok(sample_dir) = std::env::var("READER_WRITE_CSC_EUTL_SAMPLES")
        && !sample_dir.trim().is_empty()
    {
        write_sample_eutl_and_pdfs(Path::new(&sample_dir))
            .map_err(|error| Failure::assert("csc-eutl-samples", error))?;
    }
    let fx = fixture()?;
    run_csc(dir, fx, planted)?;
    run_eutl(dir, fx, planted)
}

fn sample_page_pdf() -> Vec<u8> {
    let content = "0.93 0.95 0.98 rg 36 764 523 42 re f\n0.10 0.18 0.30 rg 48 784 190 10 re f\n0.72 0.76 0.82 rg 48 120 499 1 re f";
    pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Contents 4 0 R >>".into(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
    ])
}

fn sign_sample_pdf(
    bytes: Vec<u8>,
    leaf: &EutlLeaf,
    reason: &str,
    placement: Placement,
    show_details: bool,
) -> Result<Vec<u8>, String> {
    let identity = local_identity(leaf)?;
    let doc = edit::open(Arc::new(Bytes::Owned(bytes)), None, None).map_err(|e| e.to_string())?;
    let options = Options {
        identity: &identity,
        pin: None,
        timestamp: None,
        long_term: None,
        pkcs7: false,
        certify: None,
        placement,
        appearance: None,
        show_details,
        reason,
        location: "",
        contact: "",
    };
    certificate::sign_bytes(doc, options).map_err(|e| e.to_string())
}

/// Write the mock trustworthy lists and sample qualification PDFs for inspection.
pub(crate) fn write_sample_eutl_and_pdfs(dir: &Path) -> Result<(), String> {
    let fx = match FIXTURE.get_or_init(build_fixture) {
        Ok(fixture) => fixture,
        Err(error) => return Err(error.clone()),
    };
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let cache_root = dir.join("eutl-sample-cache");
    let _ = fs::remove_dir_all(&cache_root);
    let (_store, mock, report) = refresh_store(&cache_root, fx).map_err(|failure| failure.message)?;
    fs::write(dir.join("eu-lotl.xml"), mock.lotl_xml()).map_err(|e| e.to_string())?;
    fs::write(dir.join("tsl-ro.xml"), mock.ro_xml()).map_err(|e| e.to_string())?;
    let cache = cache_root.join("eutl-cache").join(eutl::CACHE_FILE);
    let cache_bytes = fs::read(&cache).map_err(|e| e.to_string())?;
    let store_path = dir.join(eutl::CACHE_FILE);
    fs::write(&store_path, &cache_bytes).map_err(|e| e.to_string())?;
    let store = eutl::EutlStore::open_file(&store_path).map_err(|e| e.to_string())?;
    if !store.is_territory_missing("PT")
        || store.is_territory_missing("RO")
        || report.meta.service_count < 8
    {
        return Err("mock EUTL store is missing the expected RO services or PT gap".into());
    }
    let _ = fs::remove_dir_all(&cache_root);

    let plain = sample_page_pdf();
    fs::write(dir.join("plain.pdf"), &plain).map_err(|e| e.to_string())?;
    let visible = |bottom: f64| Placement::New { page: 0, rect: [320.0, bottom, 555.0, bottom + 130.0] };
    for (name, leaf, reason) in [
        ("qes.pdf", &fx.qes_esign, "EUTL QES"),
        ("qeseal.pdf", &fx.qeseal, "EUTL QESeal"),
        ("ades-qc.pdf", &fx.no_qscd, "EUTL No QSCD"),
        ("web.pdf", &fx.web, "EUTL Web"),
        ("non-eu.pdf", &fx.non_eu, "EUTL Non EU"),
        ("not-qualified.pdf", &fx.notq, "EUTL NotQualified"),
        ("withdrawn.pdf", &fx.withdrawn_hist, "EUTL Withdrawn"),
        ("pt-missing.pdf", &fx.pt_leaf, "EUTL PT"),
    ] {
        let signed = sign_sample_pdf(plain.clone(), leaf, reason, visible(660.0), true)?;
        fs::write(dir.join(name), signed).map_err(|e| e.to_string())?;
    }
    let mut multi = sign_sample_pdf(plain, &fx.qes_esign, "QES", visible(660.0), true)?;
    multi = sign_sample_pdf(multi, &fx.qeseal, "QESeal", visible(500.0), true)?;
    multi = sign_sample_pdf(multi, &fx.no_qscd, "AdES-QC", visible(340.0), true)?;
    fs::write(dir.join("multi.pdf"), multi).map_err(|e| e.to_string())?;
    Ok(())
}

