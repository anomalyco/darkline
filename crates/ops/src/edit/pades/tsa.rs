//! A timestamp from an RFC 3161 authority (`x509-tsp`'s request and response): the hash of a
//! signature sent, a token signed by the authority saying when it saw it returned. Plain HTTP is
//! fine: the token is itself signed, and checked (`cms::timestamp`) before it goes in.

use super::cms::Hash;
use crate::util::invalid;
use der::asn1::{Int, OctetString};
use der::{Decode, Encode};
use reader_core::{Error, ErrorKind, Result};
use x509_tsp::{MessageImprint, TimeStampReq, TimeStampResp, TspVersion};

/// The authority's token (a ContentInfo, DER) over `signature`.
pub fn request(url: &str, signature: &[u8], hash: Hash) -> Result<Vec<u8>> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(invalid("a timestamp authority's address starts with http:// or https://"));
    }
    let der = |e: der::Error| invalid(format!("the timestamp request doesn't encode: {e}"));
    let mut nonce = [0u8; 8];
    getrandom::fill(&mut nonce).map_err(|e| Error::new(ErrorKind::Io, e.to_string()))?;
    nonce[0] &= 0x7F;
    let req = TimeStampReq {
        version: TspVersion::V1,
        message_imprint: MessageImprint { hash_algorithm: hash.algorithm(), hashed_message: OctetString::new(hash.digest(&[signature])).map_err(der)? },
        req_policy: None,
        nonce: Some(Int::new(&nonce).map_err(der)?),
        // The authority's certificate in the token, so the token can be checked from the file.
        cert_req: true,
        extensions: None,
    };
    let body = req.to_der().map_err(der)?;
    let config = ureq::Agent::config_builder()
        .tls_config(ureq::tls::TlsConfig::builder().provider(ureq::tls::TlsProvider::Rustls).build())
        .http_status_as_error(false)
        .timeout_global(Some(std::time::Duration::from_secs(30)))
        .build();
    let agent = ureq::Agent::new_with_config(config);
    let net = |e: ureq::Error| Error::new(ErrorKind::Io, format!("the timestamp authority couldn't be reached: {e}"));
    let mut resp = agent.post(url).header("Content-Type", "application/timestamp-query").send(&body[..]).map_err(net)?;
    if resp.status().as_u16() != 200 {
        return Err(Error::new(ErrorKind::Io, format!("the timestamp authority answered HTTP {}", resp.status().as_u16())));
    }
    let answer = resp.body_mut().with_config().limit(1 << 20).read_to_vec().map_err(net)?;
    let resp = TimeStampResp::from_der(&answer).map_err(|e| invalid(format!("the timestamp authority's answer doesn't read: {e}")))?;
    use x509_tsp::cmpv2::status::PkiStatus;
    if !matches!(resp.status.status, PkiStatus::Accepted | PkiStatus::GrantedWithMods) {
        return Err(invalid(format!("the timestamp authority refused ({:?})", resp.status.status)));
    }
    let token = resp.time_stamp_token.ok_or_else(|| invalid("the timestamp authority's answer has no token"))?;
    token.to_der().map_err(der)
}
