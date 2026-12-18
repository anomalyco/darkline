//! RFC 3161 / RFC 5816. A successful HTTP request alone says nothing about what
//! was stamped or by whom. Authenticate the entire response before embedding it.
use super::{Oid, Result, Timestamp, detached::*};
use cms::{
    cert::CertificateChoices,
    content_info::ContentInfo,
    signed_data::{SignedData, SignerIdentifier, SignerInfo},
};
use der::{
    Any, Decode, Encode, Sequence, Tag, Tagged,
    asn1::{OctetString, Uint},
};
use rustls_pki_types::{CertificateDer, UnixTime, pem::PemObject};
use sha2::{Digest, Sha256, Sha384, Sha512};
use std::{path::Path, time::Duration};
use x509_cert::{attr::Attributes, ext::pkix::ExtendedKeyUsage, spki::AlgorithmIdentifierOwned};

const SHA256: Oid = Oid::new_unwrap("2.16.840.1.101.3.4.2.1");
const SHA384: Oid = Oid::new_unwrap("2.16.840.1.101.3.4.2.2");
const SHA512: Oid = Oid::new_unwrap("2.16.840.1.101.3.4.2.3");
const TST_INFO: Oid = Oid::new_unwrap("1.2.840.113549.1.9.16.1.4");
const TIME_STAMPING: Oid = Oid::new_unwrap("1.3.6.1.5.5.7.3.8");
const SIGNING_CERT: Oid = Oid::new_unwrap("1.2.840.113549.1.9.16.2.12");

pub struct TimestampServer {
    uri: ureq::http::Uri,
    root: Option<CertificateDer<'static>>,
}

impl TimestampServer {
    // Resolve configuration before asking a hardware device to authorize a signature.
    pub fn new(url: &str, root: Option<&Path>) -> Result<Self> {
        let uri = Self::parse(url).ok_or("use an HTTP or HTTPS timestamp URL without credentials")?;
        let root = root.map(CertificateDer::from_pem_file).transpose()?;
        if let Some(der) = &root {
            webpki::anchor_from_trusted_cert(der)?;
        }
        Ok(Self { uri, root })
    }

    pub fn valid_url(url: &str) -> bool {
        Self::parse(url).is_some()
    }

    fn parse(url: &str) -> Option<ureq::http::Uri> {
        let uri: ureq::http::Uri = url.parse().ok()?;
        (matches!(uri.scheme_str(), Some("http" | "https"))
            && uri.authority().is_some_and(|a| !a.host().is_empty() && !a.as_str().contains('@'))
            && !url.contains('#'))
        .then_some(uri)
    }
}

#[derive(Sequence)]
struct Imprint {
    algorithm: AlgorithmIdentifierOwned,
    hash: OctetString,
}

#[derive(Sequence)]
struct Request {
    version: u8,
    imprint: Imprint,
    nonce: Uint,
    cert_req: bool,
}

#[derive(Sequence)]
struct Response {
    status: Vec<Any>,
    token: Option<ContentInfo>,
}

impl Timestamp for TimestampServer {
    fn token(&self, imprint: &[u8]) -> Result<ContentInfo> {
        let mut random = [0; 16];
        getrandom::fill(&mut random).map_err(|_| "no timestamp nonce available")?;
        let query = Request {
            version: 1,
            imprint: Imprint {
                algorithm: AlgorithmIdentifierOwned { oid: SHA256, parameters: None },
                hash: OctetString::new(imprint.to_vec())?,
            },
            nonce: Uint::new(&random)?,
            cert_req: true,
        };
        let agent: ureq::Agent =
            ureq::Agent::config_builder().max_redirects(0).timeout_global(Some(Duration::from_secs(30))).build().into();
        let mut response = agent
            .post(self.uri.clone())
            .header("Content-Type", "application/timestamp-query")
            .header("Accept", "application/timestamp-reply")
            .send(query.to_der()?.as_slice())
            .map_err(|_| "could not reach the timestamp server")?;
        if !response.status().is_success() {
            return Err("timestamp request refused".into());
        }
        let body = response.body_mut().with_config().limit(128 << 10).read_to_vec()?;
        let response = Response::from_der(&body)?;
        if response.status.first().ok_or("missing status")?.decode_as::<u8>()? > 1 {
            return Err("the server rejected the timestamp request".into());
        }
        let token = response.token.ok_or("missing timestamp token")?;
        self.verify(&token, &query)?;
        Ok(token)
    }
}

fn require(attrs: &Attributes, oid: Oid) -> Result<&Any> {
    let mut iter = attrs.iter().filter(|a| a.oid == oid);
    let a = iter.next().ok_or("missing signed timestamp attribute")?;
    if iter.next().is_some() || a.values.len() != 1 {
        return Err("ambiguous timestamp attribute".into());
    }
    Ok(a.values.get(0).ok_or("missing timestamp attribute value")?)
}

fn hash(oid: Oid, data: &[u8]) -> Result<Vec<u8>> {
    Ok(match oid {
        SHA256 => Sha256::digest(data).to_vec(),
        SHA384 => Sha384::digest(data).to_vec(),
        SHA512 => Sha512::digest(data).to_vec(),
        _ => return Err("unsupported timestamp hash".into()),
    })
}

// The first ESSCertID identifies the signer. Further entries may describe its chain.
fn binding(attrs: &Attributes, cert: &[u8]) -> Result<()> {
    let v2 = attrs.iter().any(|a| a.oid == SIGNING_CERT_V2);
    let attr = require(attrs, if v2 { SIGNING_CERT_V2 } else { SIGNING_CERT })?;
    let outer: Vec<Any> = attr.decode_as()?;
    let certs: Vec<Any> = outer.first().ok_or("missing timestamp certificate list")?.decode_as()?;
    let id: Vec<Any> = certs.first().ok_or("missing timestamp certificate ID")?.decode_as()?;
    let (digest, index) = if !v2 {
        // RFC 3161's original ESSCertID always uses SHA-1, only as a certificate identifier.
        (sha1::Sha1::digest(cert).to_vec(), 0)
    } else if let Some(alg) = id.first().filter(|x| x.tag() == Tag::Sequence) {
        (hash(alg.decode_as::<AlgorithmIdentifierOwned>()?.oid, cert)?, 1)
    } else {
        (hash(SHA256, cert)?, 0)
    };
    if id.get(index).ok_or("missing timestamp certificate hash")?.decode_as::<OctetString>()?.as_bytes() != digest {
        return Err("timestamp certificate ID mismatch".into());
    }
    Ok(())
}

fn check_info(bytes: &[u8], query: &Request) -> Result<()> {
    // genTime may contain fractional seconds. Freshness comes from the unpredictable
    // nonce, as RFC 3161 §2.2 permits. Accuracy and ordering precede the optional nonce.
    let fields = Vec::<Any>::from_der(bytes)?;
    let [version, policy, imprint, serial, time, tail @ ..] = fields.as_slice() else {
        return Err("incomplete TSTInfo".into());
    };
    let imprint = imprint.decode_as::<Imprint>()?;
    if version.decode_as::<u8>()? != 1
        || policy.tag() != Tag::ObjectIdentifier
        || serial.tag() != Tag::Integer
        || time.tag() != Tag::GeneralizedTime
        || imprint.algorithm.oid != SHA256
        || imprint.hash != query.imprint.hash
    {
        return Err("timestamp does not cover this signature".into());
    }
    let mut tail = tail;
    for tag in [Tag::Sequence, Tag::Boolean] {
        if tail.first().is_some_and(|v| v.tag() == tag) {
            tail = &tail[1..];
        }
    }
    if tail.first().ok_or("missing nonce")?.decode_as::<Uint>()? != query.nonce {
        return Err("timestamp nonce mismatch".into());
    }
    Ok(())
}

impl TimestampServer {
    fn verify(&self, token: &ContentInfo, query: &Request) -> Result<()> {
        let data = token.content.decode_as::<SignedData>()?;
        let content = &data.encap_content_info;
        if token.content_type != SIGNED_DATA || content.econtent_type != TST_INFO || data.signer_infos.0.len() != 1 {
            return Err("expected a single timestamp signer".into());
        }
        let info = content.econtent.as_ref().ok_or("missing TSTInfo")?.decode_as::<OctetString>()?;
        check_info(info.as_bytes(), query)?;
        let signer = data.signer_infos.0.get(0).ok_or("missing timestamp signer")?;
        let attrs = signer.signed_attrs.as_ref().ok_or("unsigned timestamp attributes")?;
        if require(attrs, CONTENT_TYPE)?.decode_as::<Oid>()? != TST_INFO
            || require(attrs, MESSAGE_DIGEST)?.decode_as::<OctetString>()?.as_bytes() != hash(signer.digest_alg.oid, info.as_bytes())?
        {
            return Err("timestamp content mismatch".into());
        }
        let mut leaf = None;
        let mut chain = vec![];
        for choice in data.certificates.ok_or("missing timestamp certificates")?.0.iter() {
            let CertificateChoices::Certificate(cert) = choice else { continue };
            let tbs = cert.tbs_certificate();
            let der = CertificateDer::from(cert.to_der()?);
            let matches = match &signer.sid {
                SignerIdentifier::IssuerAndSerialNumber(id) => tbs.issuer() == &id.issuer && tbs.serial_number() == &id.serial_number,
                SignerIdentifier::SubjectKeyIdentifier(_) => SignerIdentifier::from(cert) == signer.sid,
            };
            if !matches {
                chain.push(der);
                continue;
            }
            let Some((true, usage)) = tbs.get_extension::<ExtendedKeyUsage>()? else {
                return Err("timestamping must be a critical extended key usage".into());
            };
            if usage.0 != [TIME_STAMPING] || leaf.is_some() {
                return Err("expected a dedicated timestamp certificate".into());
            }
            binding(attrs, der.as_ref())?;
            leaf = Some(der);
        }
        let leaf = leaf.ok_or("timestamp signing certificate not found")?;
        let cert = webpki::EndEntityCert::try_from(&leaf)?;
        let roots =
            if let Some(root) = &self.root { &[webpki::anchor_from_trusted_cert(root)?][..] } else { webpki_roots::TLS_SERVER_ROOTS };
        cert.verify_for_usage(
            webpki::ALL_VERIFICATION_ALGS,
            roots,
            &chain,
            UnixTime::now(),
            webpki::KeyUsage::required_if_present(TIME_STAMPING.as_bytes()),
            None,
            None,
        )
        .map_err(|e| format!("untrusted timestamp certificate ({e}), check the timestamp authority root"))?;
        verify_signature(&cert, signer, &attrs.to_der()?)
    }
}

fn verify_signature(cert: &webpki::EndEntityCert<'_>, signer: &SignerInfo, attrs: &[u8]) -> Result<()> {
    use webpki::aws_lc_rs::*;
    let alg = signer.signature_algorithm.oid.to_string();
    let algorithms = match (signer.digest_alg.oid, alg.as_str()) {
        (SHA256, "1.2.840.113549.1.1.1" | "1.2.840.113549.1.1.11") => &[RSA_PKCS1_2048_8192_SHA256][..],
        (SHA384, "1.2.840.113549.1.1.1" | "1.2.840.113549.1.1.12") => &[RSA_PKCS1_2048_8192_SHA384][..],
        (SHA512, "1.2.840.113549.1.1.1" | "1.2.840.113549.1.1.13") => &[RSA_PKCS1_2048_8192_SHA512][..],
        (SHA256, "1.2.840.10045.4.3.2") => &[ECDSA_P256_SHA256, ECDSA_P384_SHA256][..],
        (SHA384, "1.2.840.10045.4.3.3") => &[ECDSA_P256_SHA384, ECDSA_P384_SHA384][..],
        _ => return Err("unsupported timestamp signature algorithm".into()),
    };
    if !algorithms.iter().any(|a| cert.verify_signature(*a, attrs, signer.signature.as_bytes()).is_ok()) {
        return Err("invalid timestamp signature".into());
    }
    Ok(())
}
