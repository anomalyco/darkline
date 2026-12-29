//! Qualified certificate profile inspection for trust-list signers.
#![forbid(unsafe_code)]

use der::asn1::{Ia5String, ObjectIdentifier as Oid, PrintableString};
use der::{AnyRef, Decode};
#[cfg(feature = "timestamp")]
use der::Encode;
#[cfg(feature = "timestamp")]
use sha2::{Digest, Sha256};
#[cfg(feature = "timestamp")]
use x509_cert::ext::pkix::{CertificatePolicies, ExtendedKeyUsage, KeyUsage};

const MAX_QC_EXT_LEN: usize = 64 * 1024;
const MAX_QC_STATEMENTS: usize = 32;
const MAX_QC_TYPES: usize = 8;
const MAX_PDS_LOCATIONS: usize = 16;
const MAX_PDS_URL_LEN: usize = 512;
const MAX_PDS_LANGUAGE_LEN: usize = 8;
const MAX_CC_LEGISLATION: usize = 16;
#[cfg(feature = "timestamp")]
const MAX_POLICIES: usize = 32;
#[cfg(feature = "timestamp")]
const MAX_EXT_KEY_USAGES: usize = 32;
const MAX_RETENTION_YEARS: i64 = 10_000;

pub(crate) const ID_PE_QC_STATEMENTS: Oid = Oid::new_unwrap("1.3.6.1.5.5.7.1.3");
const QC_COMPLIANCE: Oid = Oid::new_unwrap("0.4.0.1862.1.1");
const QC_RETENTION_PERIOD: Oid = Oid::new_unwrap("0.4.0.1862.1.3");
const QC_SSCD: Oid = Oid::new_unwrap("0.4.0.1862.1.4");
const QC_PDS: Oid = Oid::new_unwrap("0.4.0.1862.1.5");
const QC_TYPE: Oid = Oid::new_unwrap("0.4.0.1862.1.6");
const QC_TYPE_ESIGN: Oid = Oid::new_unwrap("0.4.0.1862.1.6.1");
const QC_TYPE_ESEAL: Oid = Oid::new_unwrap("0.4.0.1862.1.6.2");
const QC_TYPE_WEB: Oid = Oid::new_unwrap("0.4.0.1862.1.6.3");
const QC_CCLEGISLATION: Oid = Oid::new_unwrap("0.4.0.1862.1.7");
#[cfg(feature = "timestamp")]
const CERTIFICATE_POLICIES: Oid = Oid::new_unwrap("2.5.29.32");
#[cfg(feature = "timestamp")]
const KEY_USAGE: Oid = Oid::new_unwrap("2.5.29.15");
#[cfg(feature = "timestamp")]
const EXT_KEY_USAGE: Oid = Oid::new_unwrap("2.5.29.37");

#[cfg(feature = "timestamp")]
pub const KU_DIGITAL_SIGNATURE: u16 = 1 << 0;
#[cfg(feature = "timestamp")]
pub const KU_NON_REPUDIATION: u16 = 1 << 1;
#[cfg(feature = "timestamp")]
pub const KU_KEY_ENCIPHERMENT: u16 = 1 << 2;
#[cfg(feature = "timestamp")]
pub const KU_DATA_ENCIPHERMENT: u16 = 1 << 3;
#[cfg(feature = "timestamp")]
pub const KU_KEY_AGREEMENT: u16 = 1 << 4;
#[cfg(feature = "timestamp")]
pub const KU_KEY_CERT_SIGN: u16 = 1 << 5;
#[cfg(feature = "timestamp")]
pub const KU_CRL_SIGN: u16 = 1 << 6;
#[cfg(feature = "timestamp")]
pub const KU_ENCIPHER_ONLY: u16 = 1 << 7;
#[cfg(feature = "timestamp")]
pub const KU_DECIPHER_ONLY: u16 = 1 << 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QcType {
    ESign,
    ESeal,
    Web,
    Unknown,
}

#[cfg(feature = "timestamp")]
impl QcType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ESign => "esign",
            Self::ESeal => "eseal",
            Self::Web => "web",
            Self::Unknown => "unknown",
        }
    }
}

#[cfg_attr(not(feature = "timestamp"), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PdsLocation {
    pub url: String,
    pub language: String,
}

#[cfg_attr(not(feature = "timestamp"), allow(dead_code))]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QcStatements {
    pub present: bool,
    pub compliance: bool,
    pub sscd: bool,
    pub qc_types: Vec<QcType>,
    pub retention_years: Option<u32>,
    pub pds: Vec<PdsLocation>,
    pub cc_legislation: Vec<String>,
}

#[cfg(feature = "timestamp")]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CertProfile {
    pub qc: QcStatements,
    pub policies: Vec<String>,
    pub key_usage: u16,
    pub has_key_usage: bool,
    pub ext_key_usage: Vec<String>,
    pub issuer_country: Option<String>,
    pub not_before_unix: i64,
    pub not_after_unix: i64,
    pub subject_sha256: [u8; 32],
    pub issuer_sha256: [u8; 32],
    pub spki_sha256: [u8; 32],
    pub cert_sha256: [u8; 32],
}

pub fn parse_qc_statements(ext_value_der: &[u8]) -> Result<QcStatements, String> {
    if ext_value_der.len() > MAX_QC_EXT_LEN {
        return Err("QC statements extension exceeds 64 KiB".into());
    }
    let sequence = AnyRef::from_der(ext_value_der).map_err(|e| format!("invalid QC statements extension: {e}"))?;
    let statements: Vec<AnyRef<'_>> = sequence.decode_as().map_err(|e| format!("invalid QC statements sequence: {e}"))?;
    if statements.len() > MAX_QC_STATEMENTS {
        return Err("too many QC statements".into());
    }
    let mut result = QcStatements { present: true, ..QcStatements::default() };
    for statement in statements {
        let fields: Vec<AnyRef<'_>> = statement.decode_as().map_err(|e| format!("invalid QC statement: {e}"))?;
        let first = *fields.first().ok_or("empty QC statement")?;
        let statement_id: Oid = first.decode_as().map_err(|e| format!("invalid QC statement identifier: {e}"))?;
        let info = fields.get(1).copied();
        if statement_id == QC_COMPLIANCE {
            result.compliance = true;
        } else if statement_id == QC_SSCD {
            result.sscd = true;
        } else if statement_id == QC_RETENTION_PERIOD {
            let info = info.ok_or("missing QC retention period")?;
            let years = info.decode_as::<i64>().map_err(|e| format!("invalid QC retention period: {e}"))?;
            if !(0..=MAX_RETENTION_YEARS).contains(&years) {
                return Err("QC retention period out of range".into());
            }
            result.retention_years = Some(u32::try_from(years).map_err(|_| "QC retention period out of range")?);
        } else if statement_id == QC_PDS {
            let info = info.ok_or("missing QC PDS locations")?;
            let entries: Vec<AnyRef<'_>> = info.decode_as().map_err(|e| format!("invalid QC PDS locations: {e}"))?;
            if entries.len() > MAX_PDS_LOCATIONS {
                return Err("too many QC PDS locations".into());
            }
            for entry in entries {
                let parts: Vec<AnyRef<'_>> = entry.decode_as().map_err(|e| format!("invalid QC PDS location: {e}"))?;
                if parts.len() != 2 {
                    return Err("invalid QC PDS location".into());
                }
                let mut parts = parts.into_iter();
                let url_any = parts.next().ok_or("invalid QC PDS location")?;
                let language_any = parts.next().ok_or("invalid QC PDS location")?;
                let url: Ia5String = url_any.decode_as().map_err(|e| format!("invalid QC PDS URL: {e}"))?;
                let language: PrintableString = language_any.decode_as().map_err(|e| format!("invalid QC PDS language: {e}"))?;
                if url.as_str().len() > MAX_PDS_URL_LEN {
                    return Err("QC PDS URL too long".into());
                }
                if language.as_str().len() > MAX_PDS_LANGUAGE_LEN {
                    return Err("QC PDS language too long".into());
                }
                result.pds.push(PdsLocation {
                    url: url.as_str().to_string(),
                    language: language.as_str().to_string(),
                });
            }
        } else if statement_id == QC_TYPE {
            let info = info.ok_or("missing QC type")?;
            let types: Vec<AnyRef<'_>> = info.decode_as().map_err(|e| format!("invalid QC types: {e}"))?;
            if types.len() > MAX_QC_TYPES {
                return Err("too many QC types".into());
            }
            for value in types {
                let value: Oid = value.decode_as().map_err(|e| format!("invalid QC type: {e}"))?;
                if value == QC_TYPE_ESIGN {
                    result.qc_types.push(QcType::ESign);
                } else if value == QC_TYPE_ESEAL {
                    result.qc_types.push(QcType::ESeal);
                } else if value == QC_TYPE_WEB {
                    result.qc_types.push(QcType::Web);
                } else {
                    result.qc_types.push(QcType::Unknown);
                }
            }
        } else if statement_id == QC_CCLEGISLATION {
            let info = info.ok_or("missing QC legislation")?;
            let laws: Vec<AnyRef<'_>> = info.decode_as().map_err(|e| format!("invalid QC legislation: {e}"))?;
            if laws.len() > MAX_CC_LEGISLATION {
                return Err("too many QC legislation values".into());
            }
            for law in laws {
                let law: PrintableString = law.decode_as().map_err(|e| format!("invalid QC legislation value: {e}"))?;
                result.cc_legislation.push(law.as_str().to_string());
            }
        }
    }
    Ok(result)
}

#[cfg(feature = "timestamp")]
fn key_usage_mask(usage: &KeyUsage) -> u16 {
    let mut mask = 0u16;
    if usage.digital_signature() {
        mask |= KU_DIGITAL_SIGNATURE;
    }
    if usage.non_repudiation() {
        mask |= KU_NON_REPUDIATION;
    }
    if usage.key_encipherment() {
        mask |= KU_KEY_ENCIPHERMENT;
    }
    if usage.data_encipherment() {
        mask |= KU_DATA_ENCIPHERMENT;
    }
    if usage.key_agreement() {
        mask |= KU_KEY_AGREEMENT;
    }
    if usage.key_cert_sign() {
        mask |= KU_KEY_CERT_SIGN;
    }
    if usage.crl_sign() {
        mask |= KU_CRL_SIGN;
    }
    if usage.encipher_only() {
        mask |= KU_ENCIPHER_ONLY;
    }
    if usage.decipher_only() {
        mask |= KU_DECIPHER_ONLY;
    }
    mask
}

#[cfg(feature = "timestamp")]
fn sha256_parts(parts: &[&[u8]]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part);
    }
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest[..]);
    out
}

#[cfg(feature = "timestamp")]
pub fn inspect_cert(cert: &x509_cert::Certificate, cert_der: &[u8]) -> Result<CertProfile, String> {
    let tbs = cert.tbs_certificate();
    let mut profile = CertProfile::default();
    if let Some(extensions) = tbs.extensions() {
        for extension in extensions {
            if extension.extn_id == ID_PE_QC_STATEMENTS {
                profile.qc = parse_qc_statements(extension.extn_value.as_bytes())?;
            } else if extension.extn_id == CERTIFICATE_POLICIES {
                let policies = CertificatePolicies::from_der(extension.extn_value.as_bytes())
                    .map_err(|e| format!("invalid certificate policies: {e}"))?;
                for policy in policies.0.iter().take(MAX_POLICIES) {
                    profile.policies.push(policy.policy_identifier.to_string());
                }
            } else if extension.extn_id == KEY_USAGE {
                let usage = KeyUsage::from_der(extension.extn_value.as_bytes())
                    .map_err(|e| format!("invalid key usage: {e}"))?;
                profile.key_usage = key_usage_mask(&usage);
                profile.has_key_usage = true;
            } else if extension.extn_id == EXT_KEY_USAGE {
                let usage = ExtendedKeyUsage::from_der(extension.extn_value.as_bytes())
                    .map_err(|e| format!("invalid extended key usage: {e}"))?;
                for oid in usage.0.iter().take(MAX_EXT_KEY_USAGES) {
                    profile.ext_key_usage.push(oid.to_string());
                }
            }
        }
    }
    profile.issuer_country = tbs.issuer().country().ok().flatten().and_then(|country| {
        let value = country.as_str().trim();
        if value.len() == 2 && value.bytes().all(|b| b.is_ascii_alphabetic()) {
            Some(value.to_ascii_uppercase())
        } else {
            None
        }
    });
    let validity = tbs.validity();
    profile.not_before_unix = cert_time_to_unix(&validity.not_before);
    profile.not_after_unix = cert_time_to_unix(&validity.not_after);
    profile.subject_sha256 = name_sha256(tbs.subject())?;
    profile.issuer_sha256 = name_sha256(tbs.issuer())?;
    let spki = tbs
        .subject_public_key_info()
        .to_der()
        .map_err(|e| format!("invalid subject public key info: {e}"))?;
    profile.spki_sha256 = sha256_parts(&[&spki]);
    profile.cert_sha256 = sha256_parts(&[cert_der]);
    Ok(profile)
}

#[cfg(feature = "timestamp")]
pub fn cert_time_to_unix(t: &x509_cert::time::Time) -> i64 {
    let seconds = t.to_unix_duration().as_secs();
    i64::try_from(seconds).unwrap_or(i64::MAX)
}

#[cfg(feature = "timestamp")]
pub fn name_sha256(name: &x509_cert::name::Name) -> Result<[u8; 32], String> {
    let der = name.to_der().map_err(|e| format!("invalid distinguished name: {e}"))?;
    Ok(sha256_parts(&[&der]))
}

#[cfg(feature = "timestamp")]
pub fn has_qc_statements_ext(cert: &x509_cert::Certificate) -> bool {
    cert.tbs_certificate()
        .extensions()
        .is_some_and(|extensions| extensions.iter().any(|extension| extension.extn_id == ID_PE_QC_STATEMENTS))
}

#[cfg(feature = "timestamp")]
pub fn parse_rfc3339_unix(s: &str) -> Result<i64, String> {
    time::OffsetDateTime::parse(s.trim(), &time::format_description::well_known::Rfc3339)
        .map(|value| value.unix_timestamp())
        .map_err(|e| format!("invalid RFC 3339 time: {e}"))
}
