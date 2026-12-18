use super::{Algorithm, Identity, Oid, Result};
use cms::{
    cert::{CertificateChoices, IssuerAndSerialNumber},
    content_info::{CmsVersion, ContentInfo},
    signed_data::{EncapsulatedContentInfo, SignedData, SignerIdentifier, SignerInfo},
};
use der::{Any, Encode, Sequence, asn1::OctetString};
use sha2::{Digest, Sha256};
use x509_cert::{
    attr::{Attribute, Attributes},
    spki::AlgorithmIdentifierOwned,
};

pub(super) const DATA: Oid = Oid::new_unwrap("1.2.840.113549.1.7.1");
pub(super) const SIGNED_DATA: Oid = Oid::new_unwrap("1.2.840.113549.1.7.2");
pub(super) const CONTENT_TYPE: Oid = Oid::new_unwrap("1.2.840.113549.1.9.3");
pub(super) const MESSAGE_DIGEST: Oid = Oid::new_unwrap("1.2.840.113549.1.9.4");
pub(super) const SIGNING_CERT_V2: Oid = Oid::new_unwrap("1.2.840.113549.1.9.16.2.47");

// RFC 5035: SHA-256 is DEFAULT (omitted in DER), issuerSerial and policies are optional.
#[derive(Sequence)]
struct EssCertIdV2 {
    cert_hash: OctetString,
}

#[derive(Sequence)]
struct SigningCertificateV2 {
    certs: Vec<EssCertIdV2>,
}

fn attribute(oid: Oid, value: Any) -> der::Result<Attribute> {
    Ok(Attribute { oid, values: vec![value].try_into()? })
}

impl Identity {
    /// Detached CAdES for the two PDF byte ranges. PAdES puts signing time in /M only.
    pub fn detached(&self, parts: &[&[u8]], pin: Option<&str>, timestamp: Option<&dyn super::Timestamp>) -> Result<Vec<u8>> {
        let cert_hash = OctetString::new(Sha256::digest(self.cert.to_der()?).to_vec())?;
        let binding = SigningCertificateV2 { certs: vec![EssCertIdV2 { cert_hash }] };
        let digest = OctetString::new(self.algorithm.hash(parts))?;
        let attrs = Attributes::try_from(vec![
            attribute(CONTENT_TYPE, Any::encode_from(&DATA)?)?,
            attribute(MESSAGE_DIGEST, Any::encode_from(&digest)?)?,
            attribute(SIGNING_CERT_V2, Any::encode_from(&binding)?)?,
        ])?;
        // Sign the universal SET encoding, not SignerInfo's implicit context tag.
        let sig = self.sign_attributes(&attrs.to_der()?, pin)?;
        let unsigned_attrs = if let Some(server) = timestamp {
            let token = server.token(&Sha256::digest(&sig)).map_err(|e| format!("timestamp: {e}"))?;
            let oid = Oid::new_unwrap("1.2.840.113549.1.9.16.2.14");
            Some(Attributes::try_from(vec![attribute(oid, Any::encode_from(&token)?)?])?)
        } else {
            None
        };
        let (hash, signature, parameters) = match self.algorithm {
            Algorithm::Rsa => ("2.16.840.1.101.3.4.2.1", "1.2.840.113549.1.1.11", Some(Any::null())),
            Algorithm::P256 => ("2.16.840.1.101.3.4.2.1", "1.2.840.10045.4.3.2", None),
            Algorithm::P384 => ("2.16.840.1.101.3.4.2.2", "1.2.840.10045.4.3.3", None),
        };
        let digest_alg = AlgorithmIdentifierOwned { oid: Oid::new(hash)?, parameters: None };
        let tbs = self.cert.tbs_certificate();
        let signer = SignerInfo {
            version: CmsVersion::V1,
            sid: SignerIdentifier::IssuerAndSerialNumber(IssuerAndSerialNumber {
                issuer: tbs.issuer().clone(),
                serial_number: tbs.serial_number().clone(),
            }),
            digest_alg: digest_alg.clone(),
            signed_attrs: Some(attrs),
            signature_algorithm: AlgorithmIdentifierOwned { oid: Oid::new(signature)?, parameters },
            signature: OctetString::new(sig)?,
            unsigned_attrs,
        };
        let certs: Vec<_> = std::iter::once(&self.cert).chain(&self.chain).cloned().map(CertificateChoices::Certificate).collect();
        let data = SignedData {
            version: CmsVersion::V1,
            digest_algorithms: vec![digest_alg].try_into()?,
            encap_content_info: EncapsulatedContentInfo { econtent_type: DATA, econtent: None },
            certificates: Some(certs.try_into()?),
            crls: None,
            signer_infos: vec![signer].try_into()?,
        };
        Ok(ContentInfo { content_type: SIGNED_DATA, content: Any::encode_from(&data)? }.to_der()?)
    }
}
