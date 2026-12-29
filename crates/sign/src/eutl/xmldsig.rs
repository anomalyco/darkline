//! Verification of enveloped XML signatures over EU trust service lists.
use super::c14n;
use super::qc::parse_rfc3339_unix;
use base64::Engine as _;
use der::asn1::ObjectIdentifier as Oid;
use der::{Decode, Encode};
use pkcs8::{AssociatedOid, DecodePublicKey, SubjectPublicKeyInfoRef};
use rsa::pkcs1::DecodeRsaPublicKey;
use sha2::{Digest, Sha256, Sha384, Sha512};
use signature::hazmat::PrehashVerifier;
use std::collections::HashMap;

pub const MAX_XML_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_XML_DEPTH: usize = 64;

pub const OJEU_2026_LOTL_SHA256: [[u8; 32]; 6] = [
    [0xc0, 0x64, 0x1c, 0x4f, 0x7d, 0x56, 0xc4, 0x31, 0xb1, 0xc9, 0x24, 0x74, 0x2d, 0xb7, 0xfc, 0xe9, 0xc1, 0xee, 0xf7, 0xd7, 0xfd, 0x21, 0x21, 0x13, 0xa2, 0x76, 0x84, 0x86, 0xb3, 0xab, 0xcd, 0xc5],
    [0xe0, 0xa6, 0x20, 0xfb, 0xb6, 0x74, 0x73, 0x62, 0xbb, 0x93, 0x3a, 0xc4, 0x41, 0x69, 0xd6, 0x76, 0xa5, 0x53, 0x44, 0x47, 0x16, 0xcf, 0x5f, 0x31, 0x60, 0x5f, 0x12, 0xa2, 0x2b, 0x83, 0x96, 0xb1],
    [0xdf, 0x7e, 0x29, 0x36, 0x0c, 0x34, 0xb2, 0xb8, 0xd6, 0xd5, 0xf4, 0x03, 0x25, 0xc1, 0xd4, 0xd1, 0x2c, 0x99, 0x22, 0xce, 0xcd, 0x33, 0xb7, 0x40, 0x76, 0x74, 0xa7, 0x4b, 0x2b, 0x3c, 0xa1, 0xe5],
    [0xb6, 0x3d, 0x41, 0x67, 0x44, 0xe7, 0x09, 0x8b, 0xf9, 0xec, 0x2c, 0xaa, 0x59, 0x6a, 0x93, 0xbc, 0x24, 0x68, 0xe3, 0x7f, 0x82, 0x84, 0xba, 0x65, 0xec, 0xc0, 0x61, 0x71, 0x1b, 0xcb, 0xaa, 0x18],
    [0x23, 0x61, 0x03, 0xf0, 0x3a, 0x80, 0x31, 0xae, 0x8f, 0x47, 0xf9, 0x05, 0x9b, 0xf8, 0xde, 0x38, 0x56, 0x4c, 0xdb, 0xfe, 0xbe, 0xdd, 0xe4, 0xa5, 0x97, 0xd5, 0x0f, 0x89, 0x80, 0xaa, 0x65, 0x3b],
    [0xd2, 0x06, 0x4f, 0xdd, 0x70, 0xf6, 0x98, 0x2d, 0xcc, 0x51, 0x6b, 0x86, 0xd9, 0xd5, 0xc5, 0x6a, 0xea, 0x93, 0x94, 0x17, 0xc6, 0x24, 0xb2, 0xe4, 0x78, 0xc0, 0xb2, 0x9d, 0xe5, 0x4f, 0x84, 0x74],
];

const DS_NS: &str = "http://www.w3.org/2000/09/xmldsig#";
const EC_NS: &str = "http://www.w3.org/2001/10/xml-exc-c14n#";
const TSL_NS: &str = "http://uri.etsi.org/02231/v2#";
const XADES_NS_V1_3_2: &str = "http://uri.etsi.org/01903/v1.3.2#";
const XADES_NS_V1_4_1: &str = "http://uri.etsi.org/01903/v1.4.1#";
const ENVELOPED_SIGNATURE: &str = "http://www.w3.org/2000/09/xmldsig#enveloped-signature";
const SIGNED_PROPERTIES_TYPE: &str = "http://uri.etsi.org/01903#SignedProperties";

const DIGEST_SHA256: &str = "http://www.w3.org/2001/04/xmlenc#sha256";
const DIGEST_SHA384: &str = "http://www.w3.org/2001/04/xmldsig-more#sha384";
const DIGEST_SHA512: &str = "http://www.w3.org/2001/04/xmlenc#sha512";

const SIG_RSA_SHA256: &str = "http://www.w3.org/2001/04/xmldsig-more#rsa-sha256";
const SIG_RSA_SHA384: &str = "http://www.w3.org/2001/04/xmldsig-more#rsa-sha384";
const SIG_RSA_SHA512: &str = "http://www.w3.org/2001/04/xmldsig-more#rsa-sha512";
const SIG_RSA_PSS_SHA256: &str = "http://www.w3.org/2007/05/xmldsig-more#sha256-rsa-MGF1";
const SIG_RSA_PSS_SHA384: &str = "http://www.w3.org/2007/05/xmldsig-more#sha384-rsa-MGF1";
const SIG_RSA_PSS_SHA512: &str = "http://www.w3.org/2007/05/xmldsig-more#sha512-rsa-MGF1";
const SIG_ECDSA_SHA256: &str = "http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha256";
const SIG_ECDSA_SHA384: &str = "http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha384";
const SIG_ECDSA_SHA512: &str = "http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha512";

const RSA_PSS_OID: Oid = Oid::new_unwrap("1.2.840.113549.1.1.10");

#[derive(Clone, Debug)]
pub struct VerifiedXmlSig {
    pub signer_sha256: [u8; 32],
    pub signing_time_unix: Option<i64>,
}

pub fn parse_xml_bounded(xml: &str) -> Result<roxmltree::Document<'_>, String> {
    if xml.len() > MAX_XML_BYTES {
        return Err("XML document exceeds size limit".into());
    }
    if xml.contains("<!DOCTYPE") {
        return Err("XML document type declarations are not allowed".into());
    }
    let options = roxmltree::ParsingOptions { allow_dtd: false, ..roxmltree::ParsingOptions::default() };
    let document = roxmltree::Document::parse_with_options(xml, options).map_err(|e| format!("invalid XML document: {e}"))?;
    let mut stack: Vec<(roxmltree::Node<'_, '_>, usize)> = Vec::new();
    for child in document.root().children() {
        if child.is_element() {
            stack.push((child, 1));
        }
    }
    while let Some((node, depth)) = stack.pop() {
        if depth > MAX_XML_DEPTH {
            return Err("XML nesting exceeds maximum depth".into());
        }
        for child in node.children() {
            if child.is_element() {
                stack.push((child, depth + 1));
            }
        }
    }
    Ok(document)
}

pub fn decode_b64_ws(s: &str, max_out: usize) -> Result<Vec<u8>, String> {
    let mut count = 0usize;
    let mut padding = 0usize;
    for byte in s.bytes() {
        if matches!(byte, b' ' | b'\t' | b'\r' | b'\n') {
            continue;
        }
        if byte == b'=' {
            padding += 1;
        }
        count = count.checked_add(1).ok_or("base64 input too large")?;
    }
    if !count.is_multiple_of(4) {
        return Err("invalid base64 value".into());
    }
    if padding > 2 {
        return Err("invalid base64 value".into());
    }
    let decoded_len = (count / 4).saturating_mul(3).saturating_sub(padding);
    if decoded_len > max_out {
        return Err("base64 value exceeds size limit".into());
    }
    let mut cleaned = Vec::with_capacity(count);
    for byte in s.bytes() {
        if !matches!(byte, b' ' | b'\t' | b'\r' | b'\n') {
            cleaned.push(byte);
        }
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(cleaned)
        .map_err(|e| format!("invalid base64 value: {e}"))?;
    if decoded.len() > max_out {
        return Err("base64 value exceeds size limit".into());
    }
    Ok(decoded)
}

pub fn verify_enveloped(
    doc: &roxmltree::Document<'_>,
    trusted_cert_sha256: &[[u8; 32]],
) -> Result<VerifiedXmlSig, String> {
    if trusted_cert_sha256.is_empty() {
        return Err("no trusted signer certificates".into());
    }
    let root = doc.root_element();
    if !root.has_tag_name((TSL_NS, "TrustServiceStatusList")) {
        return Err("root element is not a trust service status list".into());
    }

    let mut signature = None;
    for node in doc.descendants() {
        if node.is_element() && node.has_tag_name((DS_NS, "Signature")) {
            if signature.is_some() {
                return Err("multiple ds:Signature elements".into());
            }
            signature = Some(node);
        }
    }
    let signature = signature.ok_or("missing ds:Signature element")?;
    if signature.parent() != Some(root) {
        return Err("ds:Signature is not a direct child of the root element".into());
    }

    let signed_info = required_child(signature, DS_NS, "SignedInfo")?;
    let signature_value_node = required_child(signature, DS_NS, "SignatureValue")?;
    let key_info = required_child(signature, DS_NS, "KeyInfo")?;
    let canonicalization_node = required_child(signed_info, DS_NS, "CanonicalizationMethod")?;
    let signature_method_node = required_child(signed_info, DS_NS, "SignatureMethod")?;

    let mut references = Vec::new();
    for child in signed_info.children() {
        if !child.is_element() {
            continue;
        }
        if child.has_tag_name((DS_NS, "CanonicalizationMethod")) || child.has_tag_name((DS_NS, "SignatureMethod")) {
            continue;
        }
        if child.has_tag_name((DS_NS, "Reference")) {
            references.push(child);
        } else {
            return Err("unsupported SignedInfo content".into());
        }
    }
    if references.is_empty() {
        return Err("SignedInfo has no references".into());
    }

    let signed_info_inclusive = parse_canonicalization_method(canonicalization_node)?;
    let signature_algorithm = parse_signature_method(signature_method_node)?;
    let ids = collect_ids(doc)?;

    let mut enveloped_count = 0usize;
    let mut signed_properties_node = None;
    for reference in references {
        let (kind, digest_algorithm, expected_digest) = parse_reference(reference)?;
        match kind {
            RefKind::Enveloped(inclusive) => {
                enveloped_count += 1;
                if enveloped_count > 1 {
                    return Err("multiple enveloped signature references".into());
                }
                let computed = c14n_digest(doc.root(), Some(signature.id()), &inclusive, digest_algorithm)?;
                if !constant_time_eq(&computed, &expected_digest) {
                    return Err("enveloped signature digest mismatch".into());
                }
            }
            RefKind::SignedProperties { id, inclusive } => {
                if signed_properties_node.is_some() {
                    return Err("multiple SignedProperties references".into());
                }
                let node = *ids.get(&id).ok_or("SignedProperties reference target not found")?;
                if !is_xades_name(node, "SignedProperties") {
                    return Err("reference target is not xades:SignedProperties".into());
                }
                let qualifier = node
                    .parent()
                    .filter(|parent| parent.is_element())
                    .ok_or("SignedProperties is not inside QualifyingProperties")?;
                if !is_xades_name(qualifier, "QualifyingProperties") {
                    return Err("SignedProperties is not inside QualifyingProperties".into());
                }
                let object = qualifier
                    .parent()
                    .filter(|parent| parent.is_element())
                    .ok_or("SignedProperties is not inside ds:Object")?;
                if !object.has_tag_name((DS_NS, "Object")) || object.parent() != Some(signature) {
                    return Err("SignedProperties is not inside ds:Signature/ds:Object".into());
                }
                if let (Some(signature_id), Some(target)) = (attr_no_ns(signature, "Id"), attr_no_ns(qualifier, "Target")) {
                    let expected = format!("#{signature_id}");
                    if target != expected.as_str() {
                        return Err("QualifyingProperties Target does not match ds:Signature Id".into());
                    }
                }
                let computed = c14n_digest(node, None, &inclusive, digest_algorithm)?;
                if !constant_time_eq(&computed, &expected_digest) {
                    return Err("SignedProperties digest mismatch".into());
                }
                signed_properties_node = Some(node);
            }
        }
    }
    if enveloped_count != 1 {
        return Err("missing enveloped signature reference".into());
    }

    let mut certificates = Vec::new();
    for child in key_info.children() {
        if !child.is_element() {
            continue;
        }
        if child.has_tag_name((DS_NS, "X509Data")) {
            for certificate_node in child.children() {
                if !certificate_node.is_element() {
                    continue;
                }
                if certificate_node.has_tag_name((DS_NS, "X509Certificate")) {
                    if certificates.len() >= 8 {
                        return Err("too many signer certificates".into());
                    }
                    let text = direct_text(certificate_node, 256 * 1024)?;
                    let der = decode_b64_ws(&text, 64 * 1024)?;
                    if der.is_empty() {
                        return Err("empty signer certificate".into());
                    }
                    certificates.push(der);
                }
            }
        }
    }
    if certificates.is_empty() {
        return Err("no signer certificate in KeyInfo".into());
    }

    let mut selected = None;
    for der in certificates {
        let digest = sha256_32(&der);
        if trusted_hash_match(&digest, trusted_cert_sha256) {
            selected = Some((der, digest));
            break;
        }
    }
    let (signer_der, signer_sha256) = selected.ok_or("signer certificate is not trusted")?;
    let signer_cert = x509_cert::Certificate::from_der(&signer_der)
        .map_err(|e| format!("invalid signer certificate: {e}"))?;
    let spki_der = signer_cert
        .tbs_certificate()
        .subject_public_key_info()
        .to_der()
        .map_err(|e| format!("invalid signer public key: {e}"))?;

    let mut signing_time_unix = None;
    if let Some(signed_properties) = signed_properties_node {
        let mut signing_certificate = None;
        for child in signed_properties.descendants() {
            if !child.is_element() || child.id() == signed_properties.id() {
                continue;
            }
            if is_xades_name(child, "SigningTime") {
                if signing_time_unix.is_some() {
                    return Err("duplicate SigningTime".into());
                }
                let text = direct_text(child, 128)?;
                signing_time_unix = Some(parse_rfc3339_unix(&text)?);
            } else if is_xades_name(child, "SigningCertificate") || is_xades_name(child, "SigningCertificateV2") {
                if signing_certificate.is_some() {
                    return Err("duplicate SigningCertificate".into());
                }
                signing_certificate = Some(child);
            }
        }
        if let Some(signing_certificate) = signing_certificate {
            verify_signing_certificate(signing_certificate, &signer_der)?;
        }
    }

    let signature_text = direct_text(signature_value_node, 16 * 1024)?;
    let signature_bytes = decode_b64_ws(&signature_text, 4096)?;
    if signature_bytes.is_empty() {
        return Err("empty signature value".into());
    }
    let signed_info_digest = c14n_digest(signed_info, None, &signed_info_inclusive, signature_algorithm.hash())?;
    verify_signature(&spki_der, signature_algorithm, &signed_info_digest, &signature_bytes)?;

    Ok(VerifiedXmlSig { signer_sha256, signing_time_unix })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HashAlg {
    Sha256,
    Sha384,
    Sha512,
}

impl HashAlg {
    fn from_digest_uri(uri: &str) -> Result<Self, String> {
        match uri {
            DIGEST_SHA256 => Ok(Self::Sha256),
            DIGEST_SHA384 => Ok(Self::Sha384),
            DIGEST_SHA512 => Ok(Self::Sha512),
            _ => Err("unsupported XML digest algorithm".into()),
        }
    }

    fn digest_len(self) -> usize {
        match self {
            Self::Sha256 => 32,
            Self::Sha384 => 48,
            Self::Sha512 => 64,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SigAlg {
    RsaPkcs1(HashAlg),
    RsaPss(HashAlg),
    Ecdsa(HashAlg),
}

impl SigAlg {
    fn from_uri(uri: &str) -> Result<Self, String> {
        match uri {
            SIG_RSA_SHA256 => Ok(Self::RsaPkcs1(HashAlg::Sha256)),
            SIG_RSA_SHA384 => Ok(Self::RsaPkcs1(HashAlg::Sha384)),
            SIG_RSA_SHA512 => Ok(Self::RsaPkcs1(HashAlg::Sha512)),
            SIG_RSA_PSS_SHA256 => Ok(Self::RsaPss(HashAlg::Sha256)),
            SIG_RSA_PSS_SHA384 => Ok(Self::RsaPss(HashAlg::Sha384)),
            SIG_RSA_PSS_SHA512 => Ok(Self::RsaPss(HashAlg::Sha512)),
            SIG_ECDSA_SHA256 => Ok(Self::Ecdsa(HashAlg::Sha256)),
            SIG_ECDSA_SHA384 => Ok(Self::Ecdsa(HashAlg::Sha384)),
            SIG_ECDSA_SHA512 => Ok(Self::Ecdsa(HashAlg::Sha512)),
            _ => Err("unsupported XML signature algorithm".into()),
        }
    }

    fn hash(self) -> HashAlg {
        match self {
            Self::RsaPkcs1(hash) | Self::RsaPss(hash) | Self::Ecdsa(hash) => hash,
        }
    }
}

enum Hasher {
    Sha256(Sha256),
    Sha384(Sha384),
    Sha512(Sha512),
}

impl Hasher {
    fn new(hash: HashAlg) -> Self {
        match hash {
            HashAlg::Sha256 => Self::Sha256(Sha256::new()),
            HashAlg::Sha384 => Self::Sha384(Sha384::new()),
            HashAlg::Sha512 => Self::Sha512(Sha512::new()),
        }
    }

    fn update(&mut self, data: &[u8]) {
        match self {
            Self::Sha256(hasher) => hasher.update(data),
            Self::Sha384(hasher) => hasher.update(data),
            Self::Sha512(hasher) => hasher.update(data),
        }
    }

    fn finalize(self) -> Vec<u8> {
        match self {
            Self::Sha256(hasher) => hasher.finalize().to_vec(),
            Self::Sha384(hasher) => hasher.finalize().to_vec(),
            Self::Sha512(hasher) => hasher.finalize().to_vec(),
        }
    }
}

enum Transform {
    Enveloped,
    ExclusiveC14n(Vec<String>),
}

enum RefKind {
    Enveloped(Vec<String>),
    SignedProperties { id: String, inclusive: Vec<String> },
}

fn attr_no_ns<'a, 'input>(node: roxmltree::Node<'a, 'input>, name: &str) -> Option<&'a str> {
    node.attributes()
        .find(|attribute| attribute.namespace().is_none() && attribute.name() == name)
        .map(|attribute| attribute.value())
}

fn is_xades_name(node: roxmltree::Node<'_, '_>, name: &str) -> bool {
    if node.tag_name().name() != name {
        return false;
    }
    matches!(node.tag_name().namespace(), Some(namespace) if namespace == XADES_NS_V1_3_2 || namespace == XADES_NS_V1_4_1)
}

fn single_child<'a, 'input>(
    parent: roxmltree::Node<'a, 'input>,
    namespace: &str,
    name: &str,
) -> Result<Option<roxmltree::Node<'a, 'input>>, String> {
    let mut found = None;
    for child in parent.children() {
        if child.is_element() && child.has_tag_name((namespace, name)) {
            if found.is_some() {
                return Err(format!("duplicate {name} element"));
            }
            found = Some(child);
        }
    }
    Ok(found)
}

fn required_child<'a, 'input>(
    parent: roxmltree::Node<'a, 'input>,
    namespace: &str,
    name: &str,
) -> Result<roxmltree::Node<'a, 'input>, String> {
    single_child(parent, namespace, name)?.ok_or_else(|| format!("missing {name} element"))
}

fn direct_text(node: roxmltree::Node<'_, '_>, max_len: usize) -> Result<String, String> {
    let mut text = String::new();
    for child in node.children() {
        if child.is_text() {
            let Some(value) = child.text() else {
                continue;
            };
            let new_len = text.len().saturating_add(value.len());
            if new_len > max_len {
                return Err("XML text content exceeds size limit".into());
            }
            text.push_str(value);
        } else if !child.is_comment() {
            return Err("unexpected XML markup in text content".into());
        }
    }
    Ok(text)
}

fn parse_inclusive_namespaces(node: roxmltree::Node<'_, '_>) -> Result<Vec<String>, String> {
    if node.children().any(|child| child.is_element()) {
        return Err("unexpected child in InclusiveNamespaces".into());
    }
    let Some(list) = attr_no_ns(node, "PrefixList") else {
        return Ok(Vec::new());
    };
    let mut prefixes = Vec::new();
    for token in list.split_ascii_whitespace() {
        if prefixes.len() >= 64 {
            return Err("too many inclusive namespace prefixes".into());
        }
        if token.len() > 128 {
            return Err("inclusive namespace prefix too long".into());
        }
        if token != "#default" && (token.contains('#') || token.contains(':')) {
            return Err("invalid inclusive namespace prefix".into());
        }
        prefixes.push(token.to_string());
    }
    Ok(prefixes)
}

fn parse_canonicalization_method(node: roxmltree::Node<'_, '_>) -> Result<Vec<String>, String> {
    let algorithm = attr_no_ns(node, "Algorithm").ok_or("missing canonicalization algorithm")?;
    if algorithm != c14n::EXC_C14N_URI {
        return Err("unsupported canonicalization algorithm".into());
    }
    let mut inclusive = None;
    for child in node.children() {
        if !child.is_element() {
            continue;
        }
        if !child.has_tag_name((EC_NS, "InclusiveNamespaces")) {
            return Err("unsupported canonicalization parameter".into());
        }
        if inclusive.is_some() {
            return Err("duplicate InclusiveNamespaces".into());
        }
        inclusive = Some(parse_inclusive_namespaces(child)?);
    }
    Ok(inclusive.unwrap_or_default())
}

fn parse_signature_method(node: roxmltree::Node<'_, '_>) -> Result<SigAlg, String> {
    let algorithm = attr_no_ns(node, "Algorithm").ok_or("missing signature algorithm")?;
    if node.children().any(|child| child.is_element()) {
        return Err("unsupported signature method parameters".into());
    }
    SigAlg::from_uri(algorithm)
}

fn parse_digest_method(node: roxmltree::Node<'_, '_>) -> Result<HashAlg, String> {
    let algorithm = attr_no_ns(node, "Algorithm").ok_or("missing digest algorithm")?;
    if node.children().any(|child| child.is_element()) {
        return Err("unsupported digest method parameters".into());
    }
    HashAlg::from_digest_uri(algorithm)
}

fn parse_digest_value(node: roxmltree::Node<'_, '_>) -> Result<Vec<u8>, String> {
    let text = direct_text(node, 512)?;
    let value = decode_b64_ws(&text, 64)?;
    if value.is_empty() {
        return Err("empty digest value".into());
    }
    Ok(value)
}

fn parse_transforms(node: roxmltree::Node<'_, '_>) -> Result<Vec<Transform>, String> {
    let mut result = Vec::new();
    for child in node.children() {
        if !child.is_element() {
            continue;
        }
        if !child.has_tag_name((DS_NS, "Transform")) {
            return Err("unsupported Transforms content".into());
        }
        let algorithm = attr_no_ns(child, "Algorithm").ok_or("missing transform algorithm")?;
        if algorithm == ENVELOPED_SIGNATURE {
            if child.children().any(|param| param.is_element()) {
                return Err("unsupported enveloped transform parameters".into());
            }
            result.push(Transform::Enveloped);
        } else if algorithm == c14n::EXC_C14N_URI {
            let mut inclusive = None;
            for param in child.children() {
                if !param.is_element() {
                    continue;
                }
                if !param.has_tag_name((EC_NS, "InclusiveNamespaces")) {
                    return Err("unsupported canonicalization transform parameter".into());
                }
                if inclusive.is_some() {
                    return Err("duplicate InclusiveNamespaces".into());
                }
                inclusive = Some(parse_inclusive_namespaces(param)?);
            }
            result.push(Transform::ExclusiveC14n(inclusive.unwrap_or_default()));
        } else {
            return Err("unsupported reference transform".into());
        }
    }
    Ok(result)
}

fn parse_reference(reference: roxmltree::Node<'_, '_>) -> Result<(RefKind, HashAlg, Vec<u8>), String> {
    let uri = attr_no_ns(reference, "URI").ok_or("Reference requires a URI attribute")?;
    let reference_type = attr_no_ns(reference, "Type");
    let mut transforms_node = None;
    let mut digest_method_node = None;
    let mut digest_value_node = None;
    for child in reference.children() {
        if !child.is_element() {
            continue;
        }
        if child.has_tag_name((DS_NS, "Transforms")) {
            if transforms_node.is_some() {
                return Err("duplicate Transforms element".into());
            }
            transforms_node = Some(child);
        } else if child.has_tag_name((DS_NS, "DigestMethod")) {
            if digest_method_node.is_some() {
                return Err("duplicate DigestMethod element".into());
            }
            digest_method_node = Some(child);
        } else if child.has_tag_name((DS_NS, "DigestValue")) {
            if digest_value_node.is_some() {
                return Err("duplicate DigestValue element".into());
            }
            digest_value_node = Some(child);
        } else {
            return Err("unsupported Reference content".into());
        }
    }
    let transforms_node = transforms_node.ok_or("Reference has no Transforms")?;
    let digest_method_node = digest_method_node.ok_or("Reference has no DigestMethod")?;
    let digest_value_node = digest_value_node.ok_or("Reference has no DigestValue")?;
    let digest_algorithm = parse_digest_method(digest_method_node)?;
    let digest = parse_digest_value(digest_value_node)?;
    let transforms = parse_transforms(transforms_node)?;
    let kind = if uri.is_empty() {
        if reference_type.is_some_and(|value| value == SIGNED_PROPERTIES_TYPE) {
            return Err("SignedProperties reference must have a fragment URI".into());
        }
        if transforms.len() != 2 {
            return Err("enveloped signature requires two transforms".into());
        }
        let mut transforms = transforms.into_iter();
        let first = transforms.next().ok_or("missing enveloped transform")?;
        let second = transforms.next().ok_or("missing canonicalization transform")?;
        let Transform::Enveloped = first else {
            return Err("expected enveloped-signature transform".into());
        };
        let Transform::ExclusiveC14n(inclusive) = second else {
            return Err("expected exclusive canonicalization transform".into());
        };
        RefKind::Enveloped(inclusive)
    } else if reference_type == Some(SIGNED_PROPERTIES_TYPE) {
        let id = uri.strip_prefix('#').ok_or("SignedProperties reference URI must start with #")?;
        if id.is_empty() || id.contains('#') {
            return Err("invalid SignedProperties reference URI".into());
        }
        if transforms.len() != 1 {
            return Err("SignedProperties reference requires one transform".into());
        }
        let mut transforms = transforms.into_iter();
        let transform = transforms.next().ok_or("missing canonicalization transform")?;
        let Transform::ExclusiveC14n(inclusive) = transform else {
            return Err("expected exclusive canonicalization transform".into());
        };
        RefKind::SignedProperties { id: id.to_string(), inclusive }
    } else {
        return Err("unsupported Reference".into());
    };
    Ok((kind, digest_algorithm, digest))
}

fn collect_ids<'a, 'input>(
    doc: &'a roxmltree::Document<'input>,
) -> Result<HashMap<String, roxmltree::Node<'a, 'input>>, String> {
    let mut ids = HashMap::new();
    for node in doc.descendants() {
        if !node.is_element() {
            continue;
        }
        for attribute in node.attributes() {
            if attribute.namespace().is_none() && attribute.name() == "Id" {
                let value = attribute.value().to_string();
                if ids.insert(value, node).is_some() {
                    return Err("duplicate Id attribute".into());
                }
            }
        }
    }
    Ok(ids)
}

fn verify_signing_certificate(signing_certificate: roxmltree::Node<'_, '_>, cert_der: &[u8]) -> Result<(), String> {
    let mut first_cert = None;
    for child in signing_certificate.children() {
        if child.is_element() && is_xades_name(child, "Cert") {
            first_cert = Some(child);
            break;
        }
    }
    let cert_node = first_cert.ok_or("SigningCertificate has no Cert")?;
    let mut digest_node = None;
    for child in cert_node.children() {
        if !child.is_element() {
            continue;
        }
        if is_xades_name(child, "CertDigest") {
            if digest_node.is_some() {
                return Err("duplicate CertDigest".into());
            }
            digest_node = Some(child);
        }
    }
    let digest_node = digest_node.ok_or("Cert has no CertDigest")?;
    let mut digest_method = None;
    let mut digest_value = None;
    for child in digest_node.children() {
        if !child.is_element() {
            continue;
        }
        if child.has_tag_name((DS_NS, "DigestMethod")) {
            if digest_method.is_some() {
                return Err("duplicate DigestMethod".into());
            }
            digest_method = Some(child);
        } else if child.has_tag_name((DS_NS, "DigestValue")) {
            if digest_value.is_some() {
                return Err("duplicate DigestValue".into());
            }
            digest_value = Some(child);
        } else {
            return Err("unsupported CertDigest content".into());
        }
    }
    let digest_method = digest_method.ok_or("missing digest method in CertDigest")?;
    let digest_value = digest_value.ok_or("missing digest value in CertDigest")?;
    let algorithm = parse_digest_method(digest_method)?;
    let expected = parse_digest_value(digest_value)?;
    let computed = hash_bytes(algorithm, cert_der);
    if !constant_time_eq(&computed, &expected) {
        return Err("signing certificate digest mismatch".into());
    }
    Ok(())
}

fn c14n_digest(
    root: roxmltree::Node<'_, '_>,
    skip: Option<roxmltree::NodeId>,
    inclusive: &[String],
    algorithm: HashAlg,
) -> Result<Vec<u8>, String> {
    let prefixes: Vec<&str> = inclusive.iter().map(String::as_str).collect();
    let mut hasher = Hasher::new(algorithm);
    c14n::exc_c14n_write(root, skip, &prefixes, &mut |chunk| hasher.update(chunk))?;
    Ok(hasher.finalize())
}

fn hash_bytes(algorithm: HashAlg, data: &[u8]) -> Vec<u8> {
    match algorithm {
        HashAlg::Sha256 => Sha256::digest(data).to_vec(),
        HashAlg::Sha384 => Sha384::digest(data).to_vec(),
        HashAlg::Sha512 => Sha512::digest(data).to_vec(),
    }
}

fn sha256_32(data: &[u8]) -> [u8; 32] {
    let digest = Sha256::digest(data);
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest[..]);
    out
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if core::hint::black_box(a.len()) != core::hint::black_box(b.len()) {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= core::hint::black_box(*x ^ *y);
    }
    core::hint::black_box(diff) == 0
}

fn trusted_hash_match(hash: &[u8; 32], trusted: &[[u8; 32]]) -> bool {
    let mut matched = 0u8;
    for candidate in trusted {
        matched |= u8::from(constant_time_eq(hash, candidate));
    }
    matched != 0
}

fn verify_signature(spki_der: &[u8], algorithm: SigAlg, digest: &[u8], signature: &[u8]) -> Result<(), String> {
    match algorithm {
        SigAlg::RsaPkcs1(hash) => verify_rsa_pkcs1(spki_der, hash, digest, signature),
        SigAlg::RsaPss(hash) => verify_rsa_pss(spki_der, hash, digest, signature),
        SigAlg::Ecdsa(hash) => verify_ecdsa(spki_der, hash, digest, signature),
    }
}

fn verify_rsa_pkcs1(spki_der: &[u8], hash: HashAlg, digest: &[u8], signature: &[u8]) -> Result<(), String> {
    let key = rsa::PublicKey::from_public_key_der(spki_der).map_err(|e| format!("invalid RSA public key: {e}"))?;
    let signature = rsa::pkcs1v15::Signature::try_from(signature).map_err(|e| format!("invalid RSA signature: {e}"))?;
    let result = match hash {
        HashAlg::Sha256 => rsa::pkcs1v15::VerifyingKey::<Sha256>::new(key).verify_prehash(digest, &signature),
        HashAlg::Sha384 => rsa::pkcs1v15::VerifyingKey::<Sha384>::new(key).verify_prehash(digest, &signature),
        HashAlg::Sha512 => rsa::pkcs1v15::VerifyingKey::<Sha512>::new(key).verify_prehash(digest, &signature),
    };
    result.map_err(|_| "invalid XML signature".to_string())
}

fn rsa_pss_key(spki_der: &[u8]) -> Result<rsa::PublicKey, String> {
    if let Ok(key) = rsa::PublicKey::from_public_key_der(spki_der) {
        return Ok(key);
    }
    let info = SubjectPublicKeyInfoRef::from_der(spki_der).map_err(|e| format!("invalid RSA public key: {e}"))?;
    if info.algorithm.oid == RSA_PSS_OID {
        let raw = info.subject_public_key.as_bytes().ok_or("invalid RSA-PSS public key")?;
        return rsa::PublicKey::from_pkcs1_der(raw).map_err(|e| format!("invalid RSA-PSS public key: {e}"));
    }
    Err("invalid RSA public key".into())
}

fn verify_rsa_pss(spki_der: &[u8], hash: HashAlg, digest: &[u8], signature: &[u8]) -> Result<(), String> {
    let key = rsa_pss_key(spki_der)?;
    let signature = rsa::pss::Signature::try_from(signature).map_err(|e| format!("invalid RSA-PSS signature: {e}"))?;
    let salt_len = hash.digest_len();
    let result = match hash {
        HashAlg::Sha256 => rsa::pss::VerifyingKey::<Sha256>::new_with_salt_len(key, salt_len).verify_prehash(digest, &signature),
        HashAlg::Sha384 => rsa::pss::VerifyingKey::<Sha384>::new_with_salt_len(key, salt_len).verify_prehash(digest, &signature),
        HashAlg::Sha512 => rsa::pss::VerifyingKey::<Sha512>::new_with_salt_len(key, salt_len).verify_prehash(digest, &signature),
    };
    result.map_err(|_| "invalid XML signature".to_string())
}

fn verify_ecdsa(spki_der: &[u8], hash: HashAlg, digest: &[u8], signature: &[u8]) -> Result<(), String> {
    if digest.len() != hash.digest_len() {
        return Err("ECDSA digest length mismatch".into());
    }
    let info = SubjectPublicKeyInfoRef::from_der(spki_der).map_err(|e| format!("invalid EC public key: {e}"))?;
    let curve = info.algorithm.parameters_oid().map_err(|e| format!("invalid EC curve: {e}"))?;
    if curve == p256::NistP256::OID {
        let key = p256::ecdsa::VerifyingKey::from_public_key_der(spki_der)
            .map_err(|e| format!("invalid P-256 public key: {e}"))?;
        let signature = p256::ecdsa::Signature::from_slice(signature)
            .map_err(|e| format!("invalid ECDSA signature: {e}"))?;
        key.verify_prehash(digest, &signature).map_err(|_| "invalid XML signature".to_string())
    } else if curve == p384::NistP384::OID {
        let key = p384::ecdsa::VerifyingKey::from_public_key_der(spki_der)
            .map_err(|e| format!("invalid P-384 public key: {e}"))?;
        let signature = p384::ecdsa::Signature::from_slice(signature)
            .map_err(|e| format!("invalid ECDSA signature: {e}"))?;
        key.verify_prehash(digest, &signature).map_err(|_| "invalid XML signature".to_string())
    } else if curve == p521::NistP521::OID {
        let key = p521::ecdsa::VerifyingKey::from_public_key_der(spki_der)
            .map_err(|e| format!("invalid P-521 public key: {e}"))?;
        let signature = p521::ecdsa::Signature::from_slice(signature)
            .map_err(|e| format!("invalid ECDSA signature: {e}"))?;
        key.verify_prehash(digest, &signature).map_err(|_| "invalid XML signature".to_string())
    } else {
        Err("unsupported EC curve".into())
    }
}
