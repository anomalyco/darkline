//! ETSI TS 119 612 trusted-list parsing. Signatures are verified before any field is used.

use super::{qc, xmldsig};
use roxmltree::Node;
use sha2::{Digest, Sha256};

pub const TSL: &str = "http://uri.etsi.org/02231/v2#";
pub const ADD: &str = "http://uri.etsi.org/02231/v2/additionaltypes#";
pub const ECC: &str = "http://uri.etsi.org/TrstSvc/SvcInfoExt/eSigDir-1999-93-EC-TrustedList/#";
pub const XADES: &str = "http://uri.etsi.org/01903/v1.3.2#";

const EU_LOTL_TYPE: &str = "http://uri.etsi.org/TrstSvc/TrustedList/TSLType/EUlistofthelists";
const MIME_TSL: &str = "application/vnd.etsi.tsl+xml";
const SVCINFOEXT: &str = "http://uri.etsi.org/TrstSvc/TrustedList/SvcInfoExt/";
const XML_LANG_NS: &str = "http://www.w3.org/XML/1998/namespace";

/// Services and certificates under the pre-eIDAS regime are only qualified before this instant.
pub const EIDAS_CUTOFF_UNIX: i64 = 1_467_324_000;

pub const ASI_ESIG: u8 = 1 << 0;
pub const ASI_ESEAL: u8 = 1 << 1;
pub const ASI_WEB: u8 = 1 << 2;
/// A downgrading qualification criterion (such as CertSubjectDNAttribute) was not understood.
pub const ASI_UNSUPPORTED_DOWNGRADE: u8 = 1 << 7;

pub const Q_QC_STATEMENT: u16 = 1 << 0;
pub const Q_NOT_QUALIFIED: u16 = 1 << 1;
pub const Q_WITH_QSCD: u16 = 1 << 2;
pub const Q_NO_QSCD: u16 = 1 << 3;
pub const Q_QSCD_AS_IN_CERT: u16 = 1 << 4;
pub const Q_QSCD_MANAGED_ON_BEHALF: u16 = 1 << 5;
pub const Q_FOR_ESIG: u16 = 1 << 6;
pub const Q_FOR_ESEAL: u16 = 1 << 7;
pub const Q_FOR_WSA: u16 = 1 << 8;
pub const Q_FOR_LEGAL_PERSON: u16 = 1 << 9;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TslPointer {
    pub territory: [u8; 2],
    pub url: String,
    pub signer_sha256: Vec<[u8; 32]>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lotl {
    pub version: u32,
    pub sequence: u64,
    pub issued_at: i64,
    pub next_update: Option<i64>,
    pub pointers: Vec<TslPointer>,
    pub pivot_urls: Vec<String>,
    pub eu_signer_sha256: Vec<[u8; 32]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ServiceKind {
    CaQc = 1,
    TsaQtst = 2,
    OcspQc = 3,
    CrlQc = 4,
}

impl ServiceKind {
    pub fn from_uri(uri: &str) -> Option<Self> {
        match uri.trim() {
            "http://uri.etsi.org/TrstSvc/Svctype/CA/QC" => Some(Self::CaQc),
            "http://uri.etsi.org/TrstSvc/Svctype/TSA/QTST" => Some(Self::TsaQtst),
            "http://uri.etsi.org/TrstSvc/Svctype/Certstatus/OCSP/QC" => Some(Self::OcspQc),
            "http://uri.etsi.org/TrstSvc/Svctype/Certstatus/CRL/QC" => Some(Self::CrlQc),
            _ => None,
        }
    }

    pub fn as_u8(self) -> u8 {
        self as u8
    }

    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::CaQc),
            2 => Some(Self::TsaQtst),
            3 => Some(Self::OcspQc),
            4 => Some(Self::CrlQc),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceStatus {
    Granted = 1,
    Withdrawn = 2,
    Accredited = 3,
    UnderSupervision = 4,
    Other = 5,
}

impl ServiceStatus {
    pub fn from_uri(uri: &str) -> Self {
        let tail = uri.trim().rsplit('/').next().unwrap_or("").trim();
        match tail {
            "granted" => Self::Granted,
            "accredited" => Self::Accredited,
            "undersupervision" | "supervisionincessation" => Self::UnderSupervision,
            "withdrawn"
            | "supervisionceased"
            | "supervisionrevoked"
            | "accreditationceased"
            | "accreditationrevoked"
            | "deprecatedatnationallevel"
            | "deprecatedbynationallaw" => Self::Withdrawn,
            _ => Self::Other,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Granted => "granted",
            Self::Withdrawn => "withdrawn",
            Self::Accredited => "accredited",
            Self::UnderSupervision => "under_supervision",
            Self::Other => "other",
        }
    }

    pub fn as_u8(self) -> u8 {
        self as u8
    }

    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Granted),
            2 => Some(Self::Withdrawn),
            3 => Some(Self::Accredited),
            4 => Some(Self::UnderSupervision),
            5 => Some(Self::Other),
            _ => None,
        }
    }

    pub fn is_qualified_at(self, unix_time: i64) -> bool {
        match self {
            Self::Granted => true,
            Self::Accredited | Self::UnderSupervision => unix_time < EIDAS_CUTOFF_UNIX,
            Self::Withdrawn | Self::Other => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssertMode {
    All = 0,
    AtLeastOne = 1,
    None = 2,
}

impl AssertMode {
    pub fn as_u8(self) -> u8 {
        self as u8
    }

    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::All),
            1 => Some(Self::AtLeastOne),
            2 => Some(Self::None),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CriteriaList {
    pub assert_mode: AssertMode,
    pub key_usages: Vec<(u16, u16)>,
    pub policy_sets: Vec<Vec<String>>,
    pub ekus: Vec<Vec<String>>,
    pub children: Vec<CriteriaList>,
}

impl CriteriaList {
    fn empty(assert_mode: AssertMode) -> Self {
        Self {
            assert_mode,
            key_usages: Vec::new(),
            policy_sets: Vec::new(),
            ekus: Vec::new(),
            children: Vec::new(),
        }
    }

    fn is_empty(&self) -> bool {
        self.key_usages.is_empty()
            && self.policy_sets.is_empty()
            && self.ekus.is_empty()
            && self.children.is_empty()
    }

    fn any_match(&self, profile: &qc::CertProfile) -> bool {
        let key_match = |item: &(u16, u16)| {
            let (mask, expected) = *item;
            mask != 0 && profile.has_key_usage && (profile.key_usage & mask) == expected
        };
        if self.key_usages.iter().any(key_match) {
            return true;
        }
        if self.policy_sets.iter().any(|set| {
            !set.is_empty()
                && set.iter().all(|want| {
                    let want = normalize_oid(want);
                    profile
                        .policies
                        .iter()
                        .any(|have| normalize_oid(have) == want)
                })
        }) {
            return true;
        }
        if self.ekus.iter().any(|set| {
            !set.is_empty()
                && set.iter().all(|want| {
                    let want = normalize_oid(want);
                    profile
                        .ext_key_usage
                        .iter()
                        .any(|have| normalize_oid(have) == want)
                })
        }) {
            return true;
        }
        self.children.iter().any(|child| child.matches(profile))
    }

    fn all_match(&self, profile: &qc::CertProfile) -> bool {
        let key_match = |item: &(u16, u16)| {
            let (mask, expected) = *item;
            mask != 0 && profile.has_key_usage && (profile.key_usage & mask) == expected
        };
        if !self.key_usages.iter().all(key_match) {
            return false;
        }
        if !self.policy_sets.iter().all(|set| {
            !set.is_empty()
                && set.iter().all(|want| {
                    let want = normalize_oid(want);
                    profile
                        .policies
                        .iter()
                        .any(|have| normalize_oid(have) == want)
                })
        }) {
            return false;
        }
        if !self.ekus.iter().all(|set| {
            !set.is_empty()
                && set.iter().all(|want| {
                    let want = normalize_oid(want);
                    profile
                        .ext_key_usage
                        .iter()
                        .any(|have| normalize_oid(have) == want)
                })
        }) {
            return false;
        }
        self.children.iter().all(|child| child.matches(profile))
    }

    pub fn matches(&self, profile: &qc::CertProfile) -> bool {
        if self.is_empty() {
            return false;
        }
        match self.assert_mode {
            AssertMode::All => self.all_match(profile),
            AssertMode::AtLeastOne => self.any_match(profile),
            AssertMode::None => !self.any_match(profile),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QualRule {
    pub qualifiers: u16,
    pub criteria: CriteriaList,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusSlice {
    pub start_unix: i64,
    pub status: ServiceStatus,
    pub asi_flags: u8,
    pub rules: Vec<QualRule>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawService {
    pub territory: [u8; 2],
    pub tsp_name: String,
    pub kind: ServiceKind,
    pub certs_der: Vec<Vec<u8>>,
    pub slices: Vec<StatusSlice>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedTsl {
    pub territory: [u8; 2],
    pub sequence: u64,
    pub issued_at: i64,
    pub next_update: Option<i64>,
    pub services: Vec<RawService>,
}

struct SchemeHeader {
    version: u32,
    sequence: u64,
    issued_at: i64,
    next_update: Option<i64>,
    territory: String,
}

fn is_el(node: Node<'_, '_>, ns: &str, local: &str) -> bool {
    node.is_element() && node.tag_name().namespace() == Some(ns) && node.tag_name().name() == local
}

fn child<'a, 'input>(node: Node<'a, 'input>, ns: &str, local: &str) -> Option<Node<'a, 'input>> {
    node.children().find(|n| is_el(*n, ns, local))
}

fn descendant<'a, 'input>(
    node: Node<'a, 'input>,
    ns: &str,
    local: &str,
) -> Option<Node<'a, 'input>> {
    node.descendants().find(|n| is_el(*n, ns, local))
}

fn text_content(node: Node<'_, '_>) -> String {
    let mut text = String::new();
    for child in node.children() {
        if child.is_text()
            && let Some(part) = child.text()
        {
            text.push_str(part);
        }
    }
    text.trim().to_string()
}

fn truncate_utf8(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

fn normalize_oid(value: &str) -> String {
    let trimmed = value.trim();
    let without_prefix = trimmed
        .strip_prefix("urn:oid:")
        .or_else(|| trimmed.strip_prefix("URN:OID:"))
        .unwrap_or(trimmed);
    without_prefix
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect()
}

fn parse_territory(text: &str) -> Option<[u8; 2]> {
    let bytes = text.trim().as_bytes();
    if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1].is_ascii_alphabetic() {
        Some([bytes[0].to_ascii_uppercase(), bytes[1].to_ascii_uppercase()])
    } else {
        None
    }
}

fn parse_rfc3339_optional(node: Option<Node<'_, '_>>) -> Result<Option<i64>, String> {
    match node {
        Some(n) => {
            let text = text_content(n);
            if text.is_empty() {
                Ok(None)
            } else {
                Ok(Some(qc::parse_rfc3339_unix(&text)?))
            }
        }
        None => Ok(None),
    }
}

fn parse_scheme(root: Node<'_, '_>) -> Result<SchemeHeader, String> {
    let scheme = child(root, TSL, "SchemeInformation").ok_or("missing SchemeInformation")?;
    let version_text = child(scheme, TSL, "TSLVersionIdentifier")
        .map(text_content)
        .ok_or("missing TSLVersionIdentifier")?;
    let version = version_text
        .parse::<u32>()
        .map_err(|_| "invalid TSLVersionIdentifier")?;
    let sequence_text = child(scheme, TSL, "TSLSequenceNumber")
        .map(text_content)
        .ok_or("missing TSLSequenceNumber")?;
    let sequence = sequence_text
        .parse::<u64>()
        .map_err(|_| "invalid TSLSequenceNumber")?;
    let issued_text = child(scheme, TSL, "ListIssueDateTime")
        .map(text_content)
        .ok_or("missing ListIssueDateTime")?;
    let issued_at = qc::parse_rfc3339_unix(&issued_text)?;
    let next_update = match child(scheme, TSL, "NextUpdate") {
        Some(node) => parse_rfc3339_optional(child(node, TSL, "dateTime"))?,
        None => None,
    };
    let territory = child(scheme, TSL, "SchemeTerritory")
        .map(text_content)
        .unwrap_or_default();
    Ok(SchemeHeader {
        version,
        sequence,
        issued_at,
        next_update,
        territory,
    })
}

fn collect_pivot_urls(root: Node<'_, '_>) -> Vec<String> {
    let mut urls = Vec::new();
    let Some(scheme) = child(root, TSL, "SchemeInformation") else {
        return urls;
    };
    let Some(parent) = child(scheme, TSL, "SchemeInformationURI") else {
        return urls;
    };
    for uri_node in parent.children().filter(|n| is_el(*n, TSL, "URI")) {
        if urls.len() >= 32 {
            break;
        }
        let uri = text_content(uri_node);
        let lower = uri.to_ascii_lowercase();
        if lower.ends_with(".xml") && lower.contains("pivot") && !urls.contains(&uri) {
            urls.push(uri);
        }
    }
    urls
}

/// Extract candidate pivot LOTL URLs without verifying the document. Used only to discover
/// pivots before the chained signature check.
pub fn peek_pivot_urls(xml: &str) -> Result<Vec<String>, String> {
    let doc = xmldsig::parse_xml_bounded(xml)?;
    let root = doc.root_element();
    if !is_el(root, TSL, "TrustServiceStatusList") {
        return Err("root element is not TrustServiceStatusList".into());
    }
    Ok(collect_pivot_urls(root))
}

fn cert_hashes(node: Node<'_, '_>, max: usize) -> Vec<[u8; 32]> {
    let mut out = Vec::new();
    for cert_node in node
        .descendants()
        .filter(|n| is_el(*n, TSL, "X509Certificate"))
    {
        if out.len() >= max {
            break;
        }
        let encoded = text_content(cert_node);
        if let Ok(der) = xmldsig::decode_b64_ws(&encoded, 64 * 1024) {
            let digest = Sha256::digest(&der);
            let mut hash = [0u8; 32];
            hash.copy_from_slice(&digest);
            if !out.contains(&hash) {
                out.push(hash);
            }
        }
    }
    out
}

pub fn parse_lotl(xml: &str, trusted_sha256: &[[u8; 32]]) -> Result<Lotl, String> {
    let doc = xmldsig::parse_xml_bounded(xml)?;
    xmldsig::verify_enveloped(&doc, trusted_sha256)?;
    let root = doc.root_element();
    if !is_el(root, TSL, "TrustServiceStatusList") {
        return Err("root element is not TrustServiceStatusList".into());
    }
    let header = parse_scheme(root)?;
    if !(5..=10).contains(&header.version) {
        return Err("unsupported TSL version".into());
    }
    let scheme = child(root, TSL, "SchemeInformation").ok_or("missing SchemeInformation")?;
    let tsl_type = child(scheme, TSL, "TSLType")
        .map(text_content)
        .unwrap_or_default();
    if tsl_type != EU_LOTL_TYPE {
        return Err("not an EU list of trusted lists".into());
    }
    if header.territory != "EU" {
        return Err("LOTL SchemeTerritory is not EU".into());
    }
    let pivot_urls = collect_pivot_urls(root);
    let mut pointers = Vec::new();
    let mut eu_signer_sha256 = Vec::new();
    if let Some(parent) = child(scheme, TSL, "PointersToOtherTSL") {
        for pointer in parent
            .children()
            .filter(|n| is_el(*n, TSL, "OtherTSLPointer"))
        {
            let territory_raw = descendant(pointer, TSL, "SchemeTerritory")
                .map(text_content)
                .unwrap_or_default();
            let tsl_type = descendant(pointer, TSL, "TSLType")
                .map(text_content)
                .unwrap_or_default();
            let is_eu = territory_raw.eq_ignore_ascii_case("EU") || tsl_type == EU_LOTL_TYPE;
            if is_eu {
                for hash in cert_hashes(pointer, 16) {
                    if eu_signer_sha256.len() < 32 && !eu_signer_sha256.contains(&hash) {
                        eu_signer_sha256.push(hash);
                    }
                }
                continue;
            }
            let mime = descendant(pointer, ADD, "MimeType")
                .map(text_content)
                .unwrap_or_default();
            if mime != MIME_TSL {
                continue;
            }
            let Some(territory) = parse_territory(&territory_raw) else {
                continue;
            };
            if pointers.len() >= 64 {
                break;
            }
            if pointers
                .iter()
                .any(|p: &TslPointer| p.territory == territory)
            {
                continue;
            }
            let url = descendant(pointer, TSL, "TSLLocation")
                .map(text_content)
                .unwrap_or_default();
            if url.is_empty() {
                continue;
            }
            pointers.push(TslPointer {
                territory,
                url,
                signer_sha256: cert_hashes(pointer, 16),
            });
        }
    }
    Ok(Lotl {
        version: header.version,
        sequence: header.sequence,
        issued_at: header.issued_at,
        next_update: header.next_update,
        pointers,
        pivot_urls,
        eu_signer_sha256,
    })
}

fn parse_tsp_name(provider: Node<'_, '_>) -> String {
    let Some(info) = child(provider, TSL, "TSPInformation") else {
        return String::new();
    };
    let Some(tsp_name) = child(info, TSL, "TSPName") else {
        return String::new();
    };
    let mut first: Option<String> = None;
    let mut english: Option<String> = None;
    for name in tsp_name.children().filter(|n| is_el(*n, TSL, "Name")) {
        let text = text_content(name);
        let lang = name.attribute((XML_LANG_NS, "lang")).unwrap_or("");
        if english.is_none() && lang.eq_ignore_ascii_case("en") {
            english = Some(text.clone());
        }
        if first.is_none() {
            first = Some(text);
        }
    }
    truncate_utf8(english.or(first).unwrap_or_default().trim(), 256)
}

fn qualifier_bit(uri: &str) -> u16 {
    let tail = uri.trim().rsplit('/').next().unwrap_or("").trim();
    match tail {
        "QCStatement" => Q_QC_STATEMENT,
        "NotQualified" => Q_NOT_QUALIFIED,
        "QCWithQSCD" | "QCWithSSCD" => Q_WITH_QSCD,
        "QCNoQSCD" | "QCNoSSCD" => Q_NO_QSCD,
        "QCQSCDStatusAsInCert" | "QCSSCDStatusAsInCert" => Q_QSCD_AS_IN_CERT,
        "QCQSCDManagedOnBehalf" => Q_QSCD_MANAGED_ON_BEHALF,
        "QCForESig" => Q_FOR_ESIG,
        "QCForESeal" => Q_FOR_ESEAL,
        "QCForWSA" => Q_FOR_WSA,
        "QCForLegalPerson" => Q_FOR_LEGAL_PERSON,
        _ => 0,
    }
}

fn key_usage_bit(name: &str) -> Option<u16> {
    match name.trim() {
        "digitalSignature" => Some(qc::KU_DIGITAL_SIGNATURE),
        "nonRepudiation" => Some(qc::KU_NON_REPUDIATION),
        "keyEncipherment" => Some(qc::KU_KEY_ENCIPHERMENT),
        "dataEncipherment" => Some(qc::KU_DATA_ENCIPHERMENT),
        "keyAgreement" => Some(qc::KU_KEY_AGREEMENT),
        "keyCertSign" => Some(qc::KU_KEY_CERT_SIGN),
        "crlSign" => Some(qc::KU_CRL_SIGN),
        "encipherOnly" => Some(qc::KU_ENCIPHER_ONLY),
        "decipherOnly" => Some(qc::KU_DECIPHER_ONLY),
        _ => None,
    }
}

fn is_xades_namespace(ns: Option<&str>) -> bool {
    ns == Some(XADES) || ns.is_some_and(|u| u.starts_with("http://uri.etsi.org/01903/v1."))
}

fn parse_eku_set(c: Node<'_, '_>, list: &mut CriteriaList) -> Result<(), String> {
    if list.ekus.len() >= 64 {
        return Err("too many EKU criteria".into());
    }
    let mut set = Vec::new();
    for purpose in c
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "KeyPurposeId")
    {
        if set.len() >= 64 {
            return Err("EKU set too large".into());
        }
        let oid = normalize_oid(&text_content(purpose));
        if !oid.is_empty() {
            set.push(oid);
        }
    }
    if set.is_empty() {
        return Err("empty ExtendedKeyUsage criterion".into());
    }
    list.ekus.push(set);
    Ok(())
}

fn parse_criteria_list(node: Node<'_, '_>, depth: usize) -> Result<CriteriaList, String> {
    if depth > 8 {
        return Err("criteria nesting too deep".into());
    }
    let assert_mode = match node.attribute("assert").map(str::trim) {
        Some("all") | None => AssertMode::All,
        Some("atLeastOne") => AssertMode::AtLeastOne,
        Some("none") => AssertMode::None,
        Some(_) => return Err("invalid criteria assert mode".into()),
    };
    let mut list = CriteriaList::empty(assert_mode);
    for c in node.children() {
        if !c.is_element() {
            continue;
        }
        let ns = c.tag_name().namespace();
        let local = c.tag_name().name();
        if (ns == Some(ECC) || ns == Some(ADD)) && local == "Description" {
            continue;
        } else if ns == Some(ECC) && local == "KeyUsage" {
            if list.key_usages.len() >= 64 {
                return Err("too many key usage criteria".into());
            }
            let mut mask = 0u16;
            let mut expected = 0u16;
            let mut seen = 0usize;
            for bit in c.children().filter(|n| is_el(*n, ECC, "KeyUsageBit")) {
                let name = bit.attribute("name").ok_or("missing KeyUsageBit name")?;
                let bit_value = key_usage_bit(name).ok_or("unknown KeyUsageBit name")?;
                mask |= bit_value;
                let value = text_content(bit);
                if value.eq_ignore_ascii_case("true") || value == "1" {
                    expected |= bit_value;
                } else if !value.eq_ignore_ascii_case("false") && value != "0" {
                    return Err("invalid KeyUsageBit boolean".into());
                }
                seen += 1;
            }
            if seen == 0 {
                return Err("empty KeyUsage criterion".into());
            }
            list.key_usages.push((mask, expected));
        } else if ns == Some(ECC) && local == "PolicySet" {
            if list.policy_sets.len() >= 64 {
                return Err("too many policy sets".into());
            }
            let mut set = Vec::new();
            for identifier in c
                .descendants()
                .filter(|n| is_el(*n, ECC, "PolicyIdentifier"))
            {
                for value in identifier.descendants().filter(|n| {
                    n.is_element()
                        && n.tag_name().name() == "Identifier"
                        && is_xades_namespace(n.tag_name().namespace())
                }) {
                    if set.len() >= 64 {
                        return Err("policy set too large".into());
                    }
                    let oid = normalize_oid(&text_content(value));
                    if !oid.is_empty() {
                        set.push(oid);
                    }
                }
            }
            if set.is_empty() {
                return Err("empty PolicySet criterion".into());
            }
            list.policy_sets.push(set);
        } else if (ns == Some(ECC) || ns == Some(ADD)) && local == "ExtendedKeyUsage" {
            parse_eku_set(c, &mut list)?;
        } else if ns == Some(ECC) && local == "CriteriaList" {
            if list.children.len() >= 64 {
                return Err("too many nested criteria".into());
            }
            list.children.push(parse_criteria_list(c, depth + 1)?);
        } else if ns == Some(ECC) && local == "otherCriteriaList" {
            for child in c.children().filter(|n| n.is_element()) {
                let cns = child.tag_name().namespace();
                let clocal = child.tag_name().name();
                if (cns == Some(ECC) || cns == Some(ADD)) && clocal == "Description" {
                    continue;
                } else if (cns == Some(ECC) || cns == Some(ADD))
                    && clocal == "ExtendedKeyUsage"
                {
                    parse_eku_set(child, &mut list)?;
                } else {
                    return Err("unsupported criterion".into());
                }
            }
        } else {
            return Err("unsupported criterion".into());
        }
    }
    Ok(list)
}

fn parse_qual_rules(extensions: Node<'_, '_>) -> (u8, Vec<QualRule>) {
    let mut rules = Vec::new();
    let mut extra_flags = 0u8;
    for qualifications in extensions
        .descendants()
        .filter(|n| is_el(*n, ECC, "Qualifications"))
    {
        if rules.len() >= 64 {
            break;
        }
        for element in qualifications
            .children()
            .filter(|n| is_el(*n, ECC, "QualificationElement"))
        {
            if rules.len() >= 64 {
                break;
            }
            let mut qualifiers = 0u16;
            if let Some(qs) = child(element, ECC, "Qualifiers") {
                for qualifier in qs.children().filter(|n| is_el(*n, ECC, "Qualifier")) {
                    if let Some(uri) = qualifier.attribute("uri") {
                        qualifiers |= qualifier_bit(uri);
                    }
                }
            }
            let criteria = match child(element, ECC, "CriteriaList") {
                Some(criteria_node) => match parse_criteria_list(criteria_node, 0) {
                    Ok(criteria) => criteria,
                    Err(_) => {
                        if qualifiers & (Q_NOT_QUALIFIED | Q_NO_QSCD) != 0 {
                            extra_flags |= ASI_UNSUPPORTED_DOWNGRADE;
                        }
                        continue;
                    }
                },
                None => CriteriaList::empty(AssertMode::All),
            };
            rules.push(QualRule {
                qualifiers,
                criteria,
            });
        }
    }
    (extra_flags, rules)
}

fn parse_asi_flags(extensions: Node<'_, '_>) -> u8 {
    let mut flags = 0u8;
    for node in extensions
        .descendants()
        .filter(|n| is_el(*n, TSL, "AdditionalServiceInformation"))
    {
        for uri_node in node.children().filter(|n| is_el(*n, TSL, "URI")) {
            let uri = text_content(uri_node);
            match uri.strip_prefix(SVCINFOEXT) {
                Some("ForeSignatures") => flags |= ASI_ESIG,
                Some("ForeSeals") => flags |= ASI_ESEAL,
                Some("ForWebSiteAuthentication") => flags |= ASI_WEB,
                _ => {}
            }
        }
    }
    flags
}

fn parse_slice(node: Node<'_, '_>, kind: ServiceKind) -> Option<StatusSlice> {
    let status_text = text_content(child(node, TSL, "ServiceStatus")?);
    let mut status = ServiceStatus::from_uri(&status_text);
    if let Some(type_text) = child(node, TSL, "ServiceTypeIdentifier").map(text_content)
        && ServiceKind::from_uri(&type_text) != Some(kind)
    {
        status = ServiceStatus::Other;
    }
    let start_text = text_content(child(node, TSL, "StatusStartingTime")?);
    let start_unix = qc::parse_rfc3339_unix(&start_text).ok()?;
    let extensions = child(node, TSL, "ServiceInformationExtensions");
    let (asi_flags, rules) = match extensions {
        Some(ext) => {
            let (extra_flags, rules) = parse_qual_rules(ext);
            (parse_asi_flags(ext) | extra_flags, rules)
        }
        None => (0, Vec::new()),
    };
    Some(StatusSlice {
        start_unix,
        status,
        asi_flags,
        rules,
    })
}

fn parse_service(service: Node<'_, '_>, territory: [u8; 2], tsp_name: &str) -> Option<RawService> {
    let info = child(service, TSL, "ServiceInformation")?;
    let type_text = text_content(child(info, TSL, "ServiceTypeIdentifier")?);
    let kind = ServiceKind::from_uri(&type_text)?;
    let mut certs_der = Vec::new();
    if let Some(identity) = child(info, TSL, "ServiceDigitalIdentity") {
        for cert_node in identity
            .descendants()
            .filter(|n| is_el(*n, TSL, "X509Certificate"))
        {
            if certs_der.len() >= 16 {
                break;
            }
            let encoded = text_content(cert_node);
            if let Ok(der) = xmldsig::decode_b64_ws(&encoded, 64 * 1024)
                && !der.is_empty()
            {
                certs_der.push(der);
            }
        }
    }
    let mut slices = Vec::new();
    if let Some(slice) = parse_slice(info, kind) {
        slices.push(slice);
    }
    if let Some(history) = child(service, TSL, "ServiceHistory") {
        for instance in history
            .children()
            .filter(|n| is_el(*n, TSL, "ServiceHistoryInstance"))
            .take(128)
        {
            if slices.len() >= 128 {
                break;
            }
            if let Some(slice) = parse_slice(instance, kind) {
                slices.push(slice);
            }
        }
    }
    slices.sort_by_key(|slice| std::cmp::Reverse(slice.start_unix));
    slices.truncate(64);
    Some(RawService {
        territory,
        tsp_name: tsp_name.to_string(),
        kind,
        certs_der,
        slices,
    })
}

pub fn parse_tsl(
    xml: &str,
    expected_territory: Option<[u8; 2]>,
    trusted_sha256: &[[u8; 32]],
) -> Result<ParsedTsl, String> {
    let doc = xmldsig::parse_xml_bounded(xml)?;
    xmldsig::verify_enveloped(&doc, trusted_sha256)?;
    let root = doc.root_element();
    if !is_el(root, TSL, "TrustServiceStatusList") {
        return Err("root element is not TrustServiceStatusList".into());
    }
    let header = parse_scheme(root)?;
    let territory = parse_territory(&header.territory).ok_or("invalid SchemeTerritory")?;
    if let Some(expected) = expected_territory
        && territory != expected
    {
        return Err("trusted list territory mismatch".into());
    }
    let mut services = Vec::new();
    if let Some(providers) = child(root, TSL, "TrustServiceProviderList") {
        'providers: for provider in providers
            .children()
            .filter(|n| is_el(*n, TSL, "TrustServiceProvider"))
        {
            let tsp_name = parse_tsp_name(provider);
            let Some(services_node) = child(provider, TSL, "TSPServices") else {
                continue;
            };
            for service in services_node
                .children()
                .filter(|n| is_el(*n, TSL, "TSPService"))
            {
                if services.len() >= 8192 {
                    break 'providers;
                }
                if let Some(raw) = parse_service(service, territory, &tsp_name) {
                    services.push(raw);
                }
            }
        }
    }
    Ok(ParsedTsl {
        territory,
        sequence: header.sequence,
        issued_at: header.issued_at,
        next_update: header.next_update,
        services,
    })
}

/// Peek only the root SchemeTerritory element of a national trusted list.
pub fn peek_territory(xml: &str) -> Option<[u8; 2]> {
    let mut from = 0usize;
    while let Some(rel) = xml[from..].find("SchemeTerritory") {
        let idx = from + rel;
        let after_name = idx + "SchemeTerritory".len();
        from = after_name;
        let Some(start) = xml[..idx].rfind('<') else {
            continue;
        };
        let inside = &xml[start + 1..idx];
        if inside.starts_with('/')
            || inside.contains(|c: char| c.is_whitespace() || c == '>' || c == '<' || c == '/')
        {
            continue;
        }
        let rest = xml[after_name..].trim_start();
        let Some(content) = rest.strip_prefix('>') else {
            continue;
        };
        let Some(end) = content.find('<') else {
            continue;
        };
        if let Some(territory) = parse_territory(content[..end].trim()) {
            return Some(territory);
        }
    }
    None
}
