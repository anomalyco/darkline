//! Non-document-signing EKU certificates: visible ineligible listing, explicit opt-in,
//! hard denials, deterministic ordering, and the CLI surface. Real X.509 certificates are
//! generated from a P-256 issuer and verified through the real signing and verification paths.

use super::{form, open};
use crate::common::ok;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use der::{Encode, asn1::{ObjectIdentifier, OctetString}};
use p256::ecdsa::SigningKey;
use p256::pkcs8::EncodePrivateKey;
use reader_ops::Bytes;
use reader_ops::edit::certificate::{
    self, Candidate, Identity, IneligibleReason, Options, Placement, Source, Trust, UsagePolicy,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, UNIX_EPOCH},
};
use tear_host::{Failure, expect_eq};
use x509_cert::{
    Certificate, TbsCertificate,
    builder::{Builder, CertificateBuilder, Result as BuildResult, profile::BuilderProfile},
    ext::{
        Extension,
        pkix::{BasicConstraints, ExtendedKeyUsage, KeyUsage, KeyUsages},
    },
    name::Name,
    serial_number::SerialNumber,
    spki::{SubjectPublicKeyInfoOwned as SubjectPublicKeyInfo, SubjectPublicKeyInfoRef},
    time::{Time, Validity},
};

// ---- Planted bugs (read from ctx.bug / --bug-name) --------------------------------------------

pub(crate) const BUG_ALLOWS_SC_WITHOUT_OPT_IN: &str = "sign-allows-sc-logon-without-opt-in";
pub(crate) const BUG_HIDES_INELIGIBLE: &str = "sign-hides-ineligible-cert";
pub(crate) const BUG_OPT_IN_ALLOWS_SERVER_AUTH: &str = "sign-opt-in-allows-server-auth";

const BUGS: [&str; 3] = [
    BUG_ALLOWS_SC_WITHOUT_OPT_IN,
    BUG_HIDES_INELIGIBLE,
    BUG_OPT_IN_ALLOWS_SERVER_AUTH,
];

pub(crate) fn handles_bug(name: &str) -> bool {
    BUGS.contains(&name)
}

/// One generated step for the signatures host. The field is required so an untagged
/// deserialisation never collides with the structured sign request.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Scene {
    pub(crate) non_doc: u8,
}

pub(crate) struct FixturePems {
    pub(crate) root_der: PathBuf,
    pub(crate) doc_signing: PathBuf,
    pub(crate) smart_card: PathBuf,
    pub(crate) expired: PathBuf,
    pub(crate) server_auth: PathBuf,
    pub(crate) qwac: PathBuf,
    pub(crate) mixed: PathBuf,
    pub(crate) doc_fp: String,
    pub(crate) smart_card_fp: String,
    pub(crate) expired_fp: String,
    pub(crate) server_auth_fp: String,
    #[allow(dead_code)]
    pub(crate) qwac_fp: String,
}

// ---- X.509 fixture generation -----------------------------------------------------------------

const T_2020: u64 = 1_577_836_800;
const T_2021: u64 = 1_609_459_200;
const T_2024: u64 = 1_704_067_200;
const T_2035: u64 = 2_051_222_400;
const T_2036: u64 = 2_082_758_400;
const T_2040: u64 = 2_209_017_600;

const OID_DOCUMENT_SIGNING: &str = "1.3.6.1.5.5.7.3.36";
const OID_SERVER_AUTH: &str = "1.3.6.1.5.5.7.3.1";
const OID_CLIENT_AUTH: &str = "1.3.6.1.5.5.7.3.2";
const OID_CODE_SIGNING: &str = "1.3.6.1.5.5.7.3.3";
const OID_EMAIL_PROTECTION: &str = "1.3.6.1.5.5.7.3.4";
const OID_TIME_STAMPING: &str = "1.3.6.1.5.5.7.3.8";
const OID_OCSP_SIGNING: &str = "1.3.6.1.5.5.7.3.9";
const OID_SMART_CARD_LOGON: &str = "1.3.6.1.4.1.311.20.2.2";
const OID_PIV_AUTH: &str = "2.16.840.1.101.3.6.7";
const OID_QC_STATEMENTS: &str = "1.3.6.1.5.5.7.1.3";

fn b64_pem(label: &str, bytes: &[u8]) -> String {
    let encoded = STANDARD.encode(bytes);
    let mut out = format!("-----BEGIN {label}-----\n");
    for chunk in encoded.as_bytes().chunks(64) {
        out.push_str(&String::from_utf8_lossy(chunk));
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

fn cert_pem(der: &[u8]) -> String {
    b64_pem("CERTIFICATE", der)
}

fn key_pem(key: &SigningKey) -> Result<String, String> {
    let der = key.to_pkcs8_der().map_err(|e| e.to_string())?;
    Ok(b64_pem("PRIVATE KEY", der.as_bytes()))
}

fn hex_sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn cert_time(unix: u64) -> Result<Time, String> {
    (UNIX_EPOCH + Duration::from_secs(unix))
        .try_into()
        .map_err(|_| "invalid certificate time".to_string())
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

#[allow(clippy::too_many_arguments)]
fn build_cert(
    issuer: &Name,
    subject: &Name,
    serial: u8,
    not_before: u64,
    not_after: u64,
    public: SubjectPublicKeyInfo,
    signer: &SigningKey,
    extensions: Vec<Extension>,
) -> Result<Vec<u8>, String> {
    let validity = Validity::new(cert_time(not_before)?, cert_time(not_after)?);
    let serial = SerialNumber::new(&[serial]).map_err(|e| e.to_string())?;
    let mut builder = CertificateBuilder::new(
        PlainProfile {
            issuer: issuer.clone(),
            subject: subject.clone(),
        },
        serial,
        validity,
        public,
    )
    .map_err(|e| e.to_string())?;
    for extension in extensions {
        builder.add_extension(extension).map_err(|e| e.to_string())?;
    }
    let cert: Certificate = builder
        .build::<_, p256::ecdsa::DerSignature>(signer)
        .map_err(|e| e.to_string())?;
    cert.to_der().map_err(|e| e.to_string())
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
    make_extension("2.5.29.19", true, &BasicConstraints { ca, path_len_constraint: None })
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

fn qc_web_extension() -> Result<Extension, String> {
    let statements = der_sequence(&[
        der_sequence(&[der_oid("0.4.0.1862.1.1")?]),
        der_sequence(&[der_oid("0.4.0.1862.1.6")?, der_sequence(&[der_oid("0.4.0.1862.1.6.3")?])]),
    ]);
    Ok(Extension {
        extn_id: ObjectIdentifier::new_unwrap(OID_QC_STATEMENTS),
        critical: false,
        extn_value: OctetString::new(statements).map_err(|e| e.to_string())?,
    })
}

struct Ca {
    key: SigningKey,
    name: Name,
}

fn subject_name(cn: &str) -> Result<Name, String> {
    format!("O=Example Corp,CN={cn}")
        .parse()
        .map_err(|e: der::Error| e.to_string())
}

fn make_ca() -> Result<(Ca, Vec<u8>), String> {
    let key = SigningKey::from_slice(&[0x10; 32]).map_err(|e| e.to_string())?;
    let name = subject_name("Example Corp Issuing CA")?;
    let public = SubjectPublicKeyInfo::from_key(key.verifying_key()).map_err(|e| e.to_string())?;
    let extensions = vec![
        basic_constraints(true)?,
        key_usage(KeyUsages::KeyCertSign | KeyUsages::CRLSign)?,
    ];
    let der = build_cert(&name, &name, 1, T_2024, T_2040, public, &key, extensions)?;
    Ok((Ca { key, name }, der))
}

#[allow(clippy::too_many_arguments)]
fn leaf_cert(
    ca: &Ca,
    key: &SigningKey,
    cn: &str,
    serial: u8,
    not_before: u64,
    not_after: u64,
    ku: der::flagset::FlagSet<KeyUsages>,
    ekus: &[&str],
    qc_web: bool,
) -> Result<Vec<u8>, String> {
    let public = SubjectPublicKeyInfo::from_key(key.verifying_key()).map_err(|e| e.to_string())?;
    let subject = subject_name(cn)?;
    let mut extensions = vec![basic_constraints(false)?, key_usage(ku)?];
    if !ekus.is_empty() {
        extensions.push(extended_key_usage(ekus, false)?);
    }
    if qc_web {
        extensions.push(qc_web_extension()?);
    }
    build_cert(&ca.name, &subject, serial, not_before, not_after, public, &ca.key, extensions)
}

#[allow(clippy::too_many_arguments)]
fn make_leaf(
    ca: &Ca,
    seed: u8,
    cn: &str,
    serial: u8,
    not_before: u64,
    not_after: u64,
    ku: KeyUsages,
    ekus: &[&str],
) -> Result<(SigningKey, Vec<u8>), String> {
    let key = SigningKey::from_slice(&[seed; 32]).map_err(|e| e.to_string())?;
    let der = leaf_cert(ca, &key, cn, serial, not_before, not_after, ku.into(), ekus, false)?;
    Ok((key, der))
}

fn cert_and_key_pem(der: &[u8], key: &SigningKey) -> Result<Vec<u8>, String> {
    let mut out = cert_pem(der);
    out.push_str(&key_pem(key)?);
    Ok(out.into_bytes())
}

struct Generated {
    root_der: Vec<u8>,
    files: Vec<(&'static str, Vec<u8>)>,
    doc_fp: String,
    smart_card_fp: String,
    expired_fp: String,
    server_auth_fp: String,
    qwac_fp: String,
}

fn build_generated() -> Result<Generated, String> {
    let (ca, root_der) = make_ca()?;
    let shared = SigningKey::from_slice(&[0x21; 32]).map_err(|e| e.to_string())?;

    let doc_der = leaf_cert(
        &ca,
        &shared,
        "Alex Rivera (Signing)",
        2,
        T_2024,
        T_2035,
        KeyUsages::DigitalSignature.into(),
        &[OID_DOCUMENT_SIGNING],
        false,
    )?;
    let smart_der = leaf_cert(
        &ca,
        &shared,
        "Alex Rivera",
        3,
        T_2024,
        T_2035,
        KeyUsages::DigitalSignature.into(),
        &[OID_CLIENT_AUTH, OID_SMART_CARD_LOGON],
        false,
    )?;
    let expired_der = leaf_cert(
        &ca,
        &shared,
        "Alex Rivera (Old)",
        4,
        T_2020,
        T_2021,
        KeyUsages::DigitalSignature.into(),
        &[OID_CLIENT_AUTH, OID_SMART_CARD_LOGON],
        false,
    )?;
    let server_der = leaf_cert(
        &ca,
        &shared,
        "portal.example.com",
        5,
        T_2024,
        T_2035,
        KeyUsages::DigitalSignature.into(),
        &[OID_SERVER_AUTH],
        false,
    )?;
    let qwac_key = SigningKey::from_slice(&[0x31; 32]).map_err(|e| e.to_string())?;
    let qwac_der = leaf_cert(
        &ca,
        &qwac_key,
        "web.example.eu",
        6,
        T_2024,
        T_2035,
        KeyUsages::DigitalSignature.into(),
        &[OID_CLIENT_AUTH],
        true,
    )?;

    let (sc_only_key, sc_only_der) = make_leaf(
        &ca,
        0x41,
        "Alex Rivera (Smart Card Only)",
        7,
        T_2024,
        T_2035,
        KeyUsages::DigitalSignature,
        &[OID_SMART_CARD_LOGON],
    )?;
    let (client_only_key, client_only_der) = make_leaf(
        &ca,
        0x42,
        "Alex Rivera (Client Auth)",
        8,
        T_2024,
        T_2035,
        KeyUsages::DigitalSignature,
        &[OID_CLIENT_AUTH],
    )?;
    let (email_only_key, email_only_der) = make_leaf(
        &ca,
        0x43,
        "Alex Rivera (Email)",
        9,
        T_2024,
        T_2035,
        KeyUsages::DigitalSignature,
        &[OID_EMAIL_PROTECTION],
    )?;
    let (sc_user_key, sc_user_der) = make_leaf(
        &ca,
        0x44,
        "Alex Rivera (Smart Card Email)",
        10,
        T_2024,
        T_2035,
        KeyUsages::DigitalSignature,
        &[OID_CLIENT_AUTH, OID_SMART_CARD_LOGON, OID_EMAIL_PROTECTION],
    )?;
    let (not_yet_key, not_yet_der) = make_leaf(
        &ca,
        0x45,
        "Alex Rivera (Future)",
        11,
        T_2035,
        T_2036,
        KeyUsages::DigitalSignature,
        &[OID_CLIENT_AUTH, OID_SMART_CARD_LOGON],
    )?;
    let (encipher_key, encipher_der) = make_leaf(
        &ca,
        0x46,
        "Alex Rivera (Encryption)",
        12,
        T_2024,
        T_2035,
        KeyUsages::KeyEncipherment,
        &[OID_EMAIL_PROTECTION],
    )?;
    let (client_server_key, client_server_der) = make_leaf(
        &ca,
        0x47,
        "portal.example.com",
        13,
        T_2024,
        T_2035,
        KeyUsages::DigitalSignature,
        &[OID_CLIENT_AUTH, OID_SERVER_AUTH],
    )?;
    let (code_key, code_der) = make_leaf(
        &ca,
        0x48,
        "Example Corp Build Signing",
        14,
        T_2024,
        T_2035,
        KeyUsages::DigitalSignature,
        &[OID_CODE_SIGNING],
    )?;
    let (client_code_key, client_code_der) = make_leaf(
        &ca,
        0x49,
        "Example Corp Client Signing",
        15,
        T_2024,
        T_2035,
        KeyUsages::DigitalSignature,
        &[OID_CLIENT_AUTH, OID_CODE_SIGNING],
    )?;
    let (timestamp_key, timestamp_der) = make_leaf(
        &ca,
        0x4a,
        "Example Corp Timestamping",
        16,
        T_2024,
        T_2035,
        KeyUsages::DigitalSignature,
        &[OID_TIME_STAMPING],
    )?;
    let (ocsp_key, ocsp_der) = make_leaf(
        &ca,
        0x4b,
        "Example Corp OCSP Responder",
        17,
        T_2024,
        T_2035,
        KeyUsages::DigitalSignature,
        &[OID_OCSP_SIGNING],
    )?;
    let (piv_key, piv_der) = make_leaf(
        &ca,
        0x4c,
        "Alex Rivera (PIV)",
        18,
        T_2024,
        T_2035,
        KeyUsages::DigitalSignature,
        &[OID_PIV_AUTH],
    )?;

    let shared_key_pem = key_pem(&shared)?;
    let mut mixed = String::new();
    for cert in [&server_der, &expired_der, &smart_der, &doc_der, &root_der] {
        mixed.push_str(&cert_pem(cert));
    }
    mixed.push_str(&shared_key_pem);

    Ok(Generated {
        root_der,
        files: vec![
            ("doc_signing.pem", cert_and_key_pem(&doc_der, &shared)?),
            ("smart_card.pem", cert_and_key_pem(&smart_der, &shared)?),
            ("expired.pem", cert_and_key_pem(&expired_der, &shared)?),
            ("server_auth.pem", cert_and_key_pem(&server_der, &shared)?),
            ("qwac.pem", cert_and_key_pem(&qwac_der, &qwac_key)?),
            ("sc_only.pem", cert_and_key_pem(&sc_only_der, &sc_only_key)?),
            ("client_only.pem", cert_and_key_pem(&client_only_der, &client_only_key)?),
            ("email_only.pem", cert_and_key_pem(&email_only_der, &email_only_key)?),
            ("sc_user.pem", cert_and_key_pem(&sc_user_der, &sc_user_key)?),
            ("not_yet_valid.pem", cert_and_key_pem(&not_yet_der, &not_yet_key)?),
            ("key_encipherment_only.pem", cert_and_key_pem(&encipher_der, &encipher_key)?),
            ("client_plus_server.pem", cert_and_key_pem(&client_server_der, &client_server_key)?),
            ("code_signing.pem", cert_and_key_pem(&code_der, &code_key)?),
            ("client_plus_code.pem", cert_and_key_pem(&client_code_der, &client_code_key)?),
            ("time_stamping.pem", cert_and_key_pem(&timestamp_der, &timestamp_key)?),
            ("ocsp_signing.pem", cert_and_key_pem(&ocsp_der, &ocsp_key)?),
            ("piv_9e.pem", cert_and_key_pem(&piv_der, &piv_key)?),
            ("mixed.pem", mixed.into_bytes()),
        ],
        doc_fp: hex_sha256(&doc_der),
        smart_card_fp: hex_sha256(&smart_der),
        expired_fp: hex_sha256(&expired_der),
        server_auth_fp: hex_sha256(&server_der),
        qwac_fp: hex_sha256(&qwac_der),
    })
}

static GENERATED: OnceLock<Result<Generated, String>> = OnceLock::new();

fn generated() -> Result<&'static Generated, String> {
    GENERATED.get_or_init(build_generated).as_ref().map_err(Clone::clone)
}

pub(crate) fn write_fixture_pems(dir: &Path) -> Result<FixturePems, String> {
    let generated = generated()?;
    let folder = dir.join("non-doc-eku");
    fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let root_der = folder.join("root.der");
    fs::write(&root_der, &generated.root_der).map_err(|e| e.to_string())?;
    for (name, bytes) in &generated.files {
        fs::write(folder.join(name), bytes).map_err(|e| e.to_string())?;
    }
    Ok(FixturePems {
        root_der,
        doc_signing: folder.join("doc_signing.pem"),
        smart_card: folder.join("smart_card.pem"),
        expired: folder.join("expired.pem"),
        server_auth: folder.join("server_auth.pem"),
        qwac: folder.join("qwac.pem"),
        mixed: folder.join("mixed.pem"),
        doc_fp: generated.doc_fp.clone(),
        smart_card_fp: generated.smart_card_fp.clone(),
        expired_fp: generated.expired_fp.clone(),
        server_auth_fp: generated.server_auth_fp.clone(),
        qwac_fp: generated.qwac_fp.clone(),
    })
}

// ---- API checks -------------------------------------------------------------------------------

static RUNS: AtomicU64 = AtomicU64::new(0);

fn source(path: &Path) -> Source {
    Source::Pem {
        certificates: path.to_path_buf(),
        key: None,
    }
}

fn check_opt_in_candidate(path: &Path, label: &str, bug: Option<&str>) -> Result<(), Failure> {
    let source = source(path);
    let mut candidates = ok(label, source.candidates("", UsagePolicy::Strict))?;
    if bug == Some(BUG_HIDES_INELIGIBLE) {
        candidates.retain(Candidate::is_eligible);
    }
    expect_eq!(label, candidates.len(), 1);
    match &candidates[0] {
        Candidate::Ineligible(cert) => {
            expect_eq!(label, cert.reason.code(), IneligibleReason::EkuExcludesDocumentSigning.code());
            expect_eq!(label, cert.opt_in_eligible, true);
        }
        Candidate::Eligible(_) => {
            return Err(Failure::assert(label, "certificate must be listed as ineligible under strict policy"));
        }
    }
    let strict = if bug == Some(BUG_ALLOWS_SC_WITHOUT_OPT_IN) {
        source.identities_with_policy("", UsagePolicy::AllowNonDocumentSigning).map(drop)
    } else {
        source.identities("").map(drop)
    };
    match strict {
        Ok(_) => Err(Failure::assert(label, "strict identities must refuse non-document certificate")),
        Err(error) => {
            expect_eq!(label, error.to_string(), certificate::NoIdentities.to_string());
            Ok(())
        }
    }
}

fn opt_in_identity(path: &Path, label: &str) -> Result<Identity, Failure> {
    let source = source(path);
    let mut identities = ok(label, source.identities_with_policy("", UsagePolicy::AllowNonDocumentSigning))?;
    expect_eq!(label, identities.len(), 1);
    let identity = identities.pop().ok_or_else(|| Failure::assert(label, "missing opt-in identity"))?;
    expect_eq!(label, identity.is_non_document_signing(), true);
    Ok(identity)
}

fn check_ineligible(path: &Path, label: &str, reason: IneligibleReason, allow_server_auth_bug: bool) -> Result<(), Failure> {
    let source = source(path);
    let mut candidates = ok(label, source.candidates("", UsagePolicy::AllowNonDocumentSigning))?;
    if allow_server_auth_bug && label == "server-auth" {
        // Simulate misclassifying a serverAuth certificate as opt-in eligible.
        for candidate in &mut candidates {
            if let Candidate::Ineligible(cert) = candidate {
                cert.reason = IneligibleReason::EkuExcludesDocumentSigning;
                cert.opt_in_eligible = true;
            }
        }
    }
    expect_eq!(label, candidates.len(), 1);
    match &candidates[0] {
        Candidate::Ineligible(cert) => {
            expect_eq!(label, cert.reason.code(), reason.code());
            expect_eq!(label, cert.opt_in_eligible, false);
        }
        Candidate::Eligible(_) => {
            return Err(Failure::assert(label, "certificate must remain ineligible after opt-in"));
        }
    }
    match source.identities_with_policy("", UsagePolicy::AllowNonDocumentSigning).map(drop) {
        Ok(_) => Err(Failure::assert(label, "identities must refuse hard-denied certificate")),
        Err(error) => {
            expect_eq!(label, error.to_string(), certificate::NoIdentities.to_string());
            Ok(())
        }
    }
}

fn options(identity: &Identity) -> Options<'_> {
    Options {
        identity,
        pin: None,
        timestamp: None,
        long_term: None,
        pkcs7: false,
        certify: None,
        placement: Placement::Invisible,
        appearance: None,
        show_details: false,
        reason: "Non-document signing opt-in",
        location: "",
        contact: "",
    }
}

fn verify_non_doc_signed(bytes: &[u8], fixture: &FixturePems) -> Result<(), Failure> {
    let doc = open(bytes)?;
    let trust = ok("trust", Trust::new(Some(&fixture.root_der), None))?;
    let reports = ok("verify", certificate::verify(&doc, &trust))?;
    expect_eq!("report-count", reports.len(), 1);
    let report = &reports[0];
    let verification = &report.verification;
    expect_eq!("integrity", verification.integrity.as_str(), "valid");
    expect_eq!("certificate-valid", verification.certificate_valid, Some(true));
    expect_eq!("certificate-usage", verification.certificate_usage, Some(false));
    expect_eq!("trust", verification.trust.as_str(), "untrusted");
    expect_eq!("trust-reason", verification.trust_reason.as_deref(), Some("invalid_usage"));
    expect_eq!("report-valid", report.valid(), false);
    expect_eq!("qualification", verification.qualification.is_none(), true);
    let version = ok("signed-version", report.signed_version(&doc))?;
    expect_eq!("signed-version-bytes", version.as_slice() == bytes, true);
    Ok(())
}

#[derive(Clone, Copy)]
enum Expected {
    Eligible { non_doc: bool },
    Ineligible { reason: IneligibleReason, opt_in: bool },
}

fn candidate_rank(candidate: &Candidate) -> u8 {
    match candidate {
        Candidate::Eligible(identity) if !identity.is_non_document_signing() => 0,
        Candidate::Eligible(_) => 1,
        Candidate::Ineligible(cert) if cert.opt_in_eligible => 2,
        Candidate::Ineligible(_) => 3,
    }
}

fn check_mixed(
    fixture: &FixturePems,
    policy: UsagePolicy,
    expected: &[(&str, u8, Expected)],
    label: &str,
) -> Result<(), Failure> {
    let source = source(&fixture.mixed);
    let candidates = ok(label, source.candidates("", policy))?;
    expect_eq!(label, candidates.len(), expected.len());
    for (candidate, (fingerprint, rank, want)) in candidates.iter().zip(expected) {
        expect_eq!(label, candidate.fingerprint(), *fingerprint);
        expect_eq!(label, candidate_rank(candidate), *rank);
        match (candidate, *want) {
            (Candidate::Eligible(identity), Expected::Eligible { non_doc }) => {
                expect_eq!(label, identity.is_non_document_signing(), non_doc);
            }
            (Candidate::Ineligible(cert), Expected::Ineligible { reason, opt_in }) => {
                expect_eq!(label, cert.reason.code(), reason.code());
                expect_eq!(label, cert.opt_in_eligible, opt_in);
            }
            _ => return Err(Failure::assert(label, "mixed candidate kind mismatch")),
        }
    }
    Ok(())
}

fn api_checks(fixture: &FixturePems, folder: &Path, run_dir: &Path, bug: Option<&str>) -> Result<(), Failure> {
    let opt_in_paths = [
        ("smart-card", fixture.smart_card.clone()),
        ("sc-only", folder.join("sc_only.pem")),
        ("client-only", folder.join("client_only.pem")),
        ("email-only", folder.join("email_only.pem")),
        ("sc-user", folder.join("sc_user.pem")),
    ];
    for (label, path) in &opt_in_paths {
        check_opt_in_candidate(path, label, bug)?;
    }
    for (label, path) in &opt_in_paths {
        opt_in_identity(path, label)?;
    }

    let identity = opt_in_identity(&fixture.smart_card, "smart-card-signing")?;
    let copy_path = run_dir.join("api-copy.pdf");
    let doc = open(&form())?;
    ok("sign-copy", certificate::sign_copy(doc, &copy_path, options(&identity)))?;
    let copy_bytes = ok("read-copy", fs::read(&copy_path))?;
    verify_non_doc_signed(&copy_bytes, fixture)?;
    let doc = open(&form())?;
    let signed_bytes = ok("sign-bytes", certificate::sign_bytes(doc, options(&identity)))?;
    verify_non_doc_signed(&signed_bytes, fixture)?;

    let server_auth_path = fixture.server_auth.as_path();
    let hard_denied = [
        ("expired", fixture.expired.clone(), IneligibleReason::Expired),
        ("not-yet-valid", folder.join("not_yet_valid.pem"), IneligibleReason::NotYetValid),
        (
            "key-encipherment-only",
            folder.join("key_encipherment_only.pem"),
            IneligibleReason::KeyUsageExcludesSigning,
        ),
        (
            "server-auth",
            server_auth_path.to_path_buf(),
            IneligibleReason::IncompatiblePurpose,
        ),
        (
            "client-plus-server",
            folder.join("client_plus_server.pem"),
            IneligibleReason::IncompatiblePurpose,
        ),
        ("code-signing", folder.join("code_signing.pem"), IneligibleReason::IncompatiblePurpose),
        (
            "client-plus-code",
            folder.join("client_plus_code.pem"),
            IneligibleReason::IncompatiblePurpose,
        ),
        ("time-stamping", folder.join("time_stamping.pem"), IneligibleReason::IncompatiblePurpose),
        ("ocsp-signing", folder.join("ocsp_signing.pem"), IneligibleReason::IncompatiblePurpose),
        ("qwac", fixture.qwac.clone(), IneligibleReason::IncompatiblePurpose),
        ("piv-9e", folder.join("piv_9e.pem"), IneligibleReason::IncompatiblePurpose),
    ];
    for (label, path, reason) in &hard_denied {
        check_ineligible(path, label, *reason, bug == Some(BUG_OPT_IN_ALLOWS_SERVER_AUTH))?;
    }

    check_mixed(
        fixture,
        UsagePolicy::Strict,
        &[
            (
                fixture.doc_fp.as_str(),
                0,
                Expected::Eligible { non_doc: false },
            ),
            (
                fixture.smart_card_fp.as_str(),
                2,
                Expected::Ineligible {
                    reason: IneligibleReason::EkuExcludesDocumentSigning,
                    opt_in: true,
                },
            ),
            (
                fixture.server_auth_fp.as_str(),
                3,
                Expected::Ineligible {
                    reason: IneligibleReason::IncompatiblePurpose,
                    opt_in: false,
                },
            ),
            (
                fixture.expired_fp.as_str(),
                3,
                Expected::Ineligible {
                    reason: IneligibleReason::Expired,
                    opt_in: false,
                },
            ),
        ],
        "mixed-strict",
    )?;
    check_mixed(
        fixture,
        UsagePolicy::AllowNonDocumentSigning,
        &[
            (
                fixture.doc_fp.as_str(),
                0,
                Expected::Eligible { non_doc: false },
            ),
            (
                fixture.smart_card_fp.as_str(),
                1,
                Expected::Eligible { non_doc: true },
            ),
            (
                fixture.server_auth_fp.as_str(),
                3,
                Expected::Ineligible {
                    reason: IneligibleReason::IncompatiblePurpose,
                    opt_in: false,
                },
            ),
            (
                fixture.expired_fp.as_str(),
                3,
                Expected::Ineligible {
                    reason: IneligibleReason::Expired,
                    opt_in: false,
                },
            ),
        ],
        "mixed-opt-in",
    )?;
    Ok(())
}

// ---- CLI end-to-end checks --------------------------------------------------------------------

struct CliOutput {
    code: i32,
    stdout: String,
    stderr: String,
}

fn cli_binary() -> Result<PathBuf, Failure> {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let own = ok("own-manifest", fs::read_to_string(here.join("Cargo.toml")))?;
    let ops = own
        .lines()
        .find_map(|line| line.strip_prefix(r#"reader-ops = { path = ""#).and_then(|rest| rest.split('"').next()))
        .ok_or_else(|| Failure::assert("own-manifest", "no reader-ops path"))?;
    let manifest = here.join(ops).join("../../apps/cli/Cargo.toml");
    let text = ok("cli-manifest", fs::read_to_string(&manifest))?;
    let bin = text.split("[[bin]]").nth(1).ok_or_else(|| Failure::assert("cli-manifest", "no [[bin]]"))?;
    let name = bin
        .lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix("name")
                .map(|rest| rest.trim().trim_start_matches('=').trim().trim_matches('"').to_string())
        })
        .ok_or_else(|| Failure::assert("cli-manifest", "no [[bin]] name"))?;
    let exe = ok("current-exe", std::env::current_exe())?;
    let path = exe.parent().map(|dir| dir.join(&name)).unwrap_or_default();
    if !path.exists() {
        return Err(Failure::assert(
            "cli-binary",
            format!("{} isn't built: cargo build --release -p reader-cli with this CARGO_TARGET_DIR", path.display()),
        ));
    }
    Ok(path)
}

fn run_cli(cli: &Path, args: &[String]) -> Result<CliOutput, Failure> {
    let output = Command::new(cli)
        .args(args)
        .output()
        .map_err(|e| Failure::assert("cli-run", e.to_string()))?;
    Ok(CliOutput {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

fn arg_path(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn parse_json(stdout: &str) -> Result<Value, Failure> {
    serde_json::from_str(stdout.trim()).map_err(|e| Failure::assert("cli-json", format!("{e}: {stdout}")))
}

fn json_array<'a>(value: &'a Value, key: &str) -> Result<&'a Vec<Value>, Failure> {
    value
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::assert("cli-json", format!("missing array {key}")))
}

fn json_str<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn cli_checks(fixture: &FixturePems, run_dir: &Path) -> Result<(), Failure> {
    let cli = cli_binary()?;
    let input = run_dir.join("input.pdf");
    ok("write-input", fs::write(&input, form()))?;

    let list = run_cli(
        &cli,
        &[
            "sign".into(),
            "--pem".into(),
            arg_path(&fixture.smart_card),
            "--list".into(),
            "--json".into(),
        ],
    )?;
    expect_eq!("list-smart-exit", list.code, 0);
    let value = parse_json(&list.stdout)?;
    expect_eq!("list-smart-schema", json_str(&value, "schema"), Some("reader.certificates/1"));
    expect_eq!("list-smart-certificates", json_array(&value, "certificates")?.len(), 0);
    let ineligible = json_array(&value, "ineligible")?;
    expect_eq!("list-smart-ineligible", ineligible.len(), 1);
    let item = &ineligible[0];
    expect_eq!("list-smart-fp", json_str(item, "fingerprint"), Some(fixture.smart_card_fp.as_str()));
    expect_eq!("list-smart-reason", json_str(item, "reason"), Some("eku_excludes_document_signing"));
    expect_eq!("list-smart-opt-in", item.get("opt_in_eligible").and_then(Value::as_bool), Some(true));
    let purposes: Vec<&str> = item
        .get("purposes")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    expect_eq!("list-smart-client", purposes.contains(&"client_auth"), true);
    expect_eq!("list-smart-smart-card", purposes.contains(&"smart_card_logon"), true);

    let allow_list = run_cli(
        &cli,
        &[
            "sign".into(),
            "--pem".into(),
            arg_path(&fixture.smart_card),
            "--allow-non-document-cert".into(),
            "--list".into(),
            "--json".into(),
        ],
    )?;
    expect_eq!("allow-list-exit", allow_list.code, 0);
    let value = parse_json(&allow_list.stdout)?;
    let certificates = json_array(&value, "certificates")?;
    expect_eq!("allow-list-certificates", certificates.len(), 1);
    expect_eq!(
        "allow-list-opt-in",
        certificates[0].get("non_document_signing").and_then(Value::as_bool),
        Some(true)
    );
    expect_eq!("allow-list-no-ineligible", value.get("ineligible").is_none(), true);

    let doc_list = run_cli(
        &cli,
        &[
            "sign".into(),
            "--pem".into(),
            arg_path(&fixture.doc_signing),
            "--list".into(),
            "--json".into(),
        ],
    )?;
    expect_eq!("doc-list-exit", doc_list.code, 0);
    let value = parse_json(&doc_list.stdout)?;
    let certificates = json_array(&value, "certificates")?;
    expect_eq!("doc-list-certificates", certificates.len(), 1);
    expect_eq!(
        "doc-list-no-flag",
        certificates[0].get("non_document_signing").is_none(),
        true
    );
    expect_eq!("doc-list-no-ineligible", value.get("ineligible").is_none(), true);

    let refused = run_dir.join("refused.pdf");
    let result = run_cli(
        &cli,
        &[
            "sign".into(),
            "--pem".into(),
            arg_path(&fixture.smart_card),
            arg_path(&input),
            "-o".into(),
            arg_path(&refused),
        ],
    )?;
    expect_eq!("refused-exit", result.code, 2);
    expect_eq!("refused-missing", refused.exists(), false);
    expect_eq!("refused-hint", result.stderr.contains("--allow-non-document-cert"), true);

    let signed = run_dir.join("signed.pdf");
    let result = run_cli(
        &cli,
        &[
            "sign".into(),
            "--pem".into(),
            arg_path(&fixture.smart_card),
            "--allow-non-document-cert".into(),
            arg_path(&input),
            "-o".into(),
            arg_path(&signed),
        ],
    )?;
    expect_eq!("signed-exit", result.code, 0);
    expect_eq!("signed-exists", signed.exists(), true);
    let bytes = ok("read-signed", fs::read(&signed))?;
    let trust = ok("cli-trust", Trust::new(Some(&fixture.root_der), None))?;
    let reports = ok(
        "cli-verify",
        certificate::verify_bytes(Arc::new(Bytes::Owned(bytes)), None, &trust),
    )?;
    expect_eq!("cli-verify-count", reports.len(), 1);
    let verification = &reports[0].verification;
    expect_eq!("cli-integrity", verification.integrity.as_str(), "valid");
    expect_eq!("cli-usage", verification.certificate_usage, Some(false));
    expect_eq!("cli-trust-reason", verification.trust_reason.as_deref(), Some("invalid_usage"));

    let server = run_dir.join("server.pdf");
    let result = run_cli(
        &cli,
        &[
            "sign".into(),
            "--pem".into(),
            arg_path(&fixture.server_auth),
            "--allow-non-document-cert".into(),
            arg_path(&input),
            "-o".into(),
            arg_path(&server),
        ],
    )?;
    expect_eq!("server-exit", result.code, 2);
    expect_eq!("server-missing", server.exists(), false);

    let mixed_strict = run_dir.join("mixed-strict.pdf");
    let result = run_cli(
        &cli,
        &[
            "sign".into(),
            "--pem".into(),
            arg_path(&fixture.mixed),
            "--certificate".into(),
            fixture.smart_card_fp.clone(),
            arg_path(&input),
            "-o".into(),
            arg_path(&mixed_strict),
        ],
    )?;
    expect_eq!("mixed-strict-exit", result.code, 2);
    expect_eq!("mixed-strict-missing", mixed_strict.exists(), false);

    let mixed_allow = run_dir.join("mixed-allow.pdf");
    let result = run_cli(
        &cli,
        &[
            "sign".into(),
            "--pem".into(),
            arg_path(&fixture.mixed),
            "--certificate".into(),
            fixture.smart_card_fp.clone(),
            "--allow-non-document-cert".into(),
            arg_path(&input),
            "-o".into(),
            arg_path(&mixed_allow),
        ],
    )?;
    expect_eq!("mixed-allow-exit", result.code, 0);
    expect_eq!("mixed-allow-exists", mixed_allow.exists(), true);
    Ok(())
}

pub(crate) fn run(dir: &Path, bug: Option<&str>) -> Result<(), Failure> {
    let fixture = write_fixture_pems(dir).map_err(|e| Failure::assert("non-doc-eku-fixture", e))?;
    let folder = dir.join("non-doc-eku");
    let run_dir = folder.join(format!("run-{}", RUNS.fetch_add(1, Ordering::Relaxed)));
    let _ = fs::remove_dir_all(&run_dir);
    ok("run-dir", fs::create_dir_all(&run_dir))?;
    api_checks(&fixture, &folder, &run_dir, bug)?;
    cli_checks(&fixture, &run_dir)?;
    Ok(())
}
