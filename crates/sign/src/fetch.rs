/// What a fetch brought back, as the authority served it, so embedding does not re-encode a CRL
/// or a response or lose bytes a validator reads.
#[derive(Clone, Default)]
pub struct Fetched {
    pub crls: Vec<Vec<u8>>,
    pub ocsps: Vec<Vec<u8>>,
    /// What couldn't be asked about, or was asked and refused: names, addresses and reasons.
    pub notes: Vec<String>,
}

#[cfg(target_arch = "wasm32")]
pub fn fetch_revocation(_certs_der: &[Vec<u8>], _crls_der: &[Vec<u8>], _ocsps_der: &[Vec<u8>]) -> Fetched {
    Fetched { notes: vec!["revocation can't be fetched in the browser build".into()], ..Fetched::default() }
}

/// What `crls_der` and `ocsps_der` say about the first certificate's revocation status, when that
/// material is this certificate's own and current. Used to warn a signer that the material they
/// asked to fetch revokes the certificate the signature is being made with.
#[cfg(target_arch = "wasm32")]
pub fn signer_revocation(_certs_der: &[Vec<u8>], _crls_der: &[Vec<u8>], _ocsps_der: &[Vec<u8>]) -> Option<String> {
    None
}

#[cfg(not(target_arch = "wasm32"))]
pub fn signer_revocation(certs_der: &[Vec<u8>], crls_der: &[Vec<u8>], ocsps_der: &[Vec<u8>]) -> Option<String> {
    native::signer_revocation(certs_der, crls_der, ocsps_der)
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use super::Fetched;
    use der::asn1::{Any, BitString, GeneralizedTime, ObjectIdentifier, OctetString};
    use der::oid::db::rfc5912;
    use der::{Decode, Encode, Sequence, SliceReader, Tag, Tagged};
    use sha1::{Digest as _, Sha1};
    use sha2::{Sha256, Sha384, Sha512};
    use std::time::{Duration, SystemTime};
    use x509_cert::certificate::Certificate;
    use x509_cert::crl::CertificateList;
    use x509_cert::ext::pkix::ExtendedKeyUsage;
    use x509_cert::ext::pkix::name::{DistributionPointName, GeneralName};
    use x509_cert::ext::pkix::{AuthorityInfoAccessSyntax, CrlDistributionPoints};
    use x509_cert::name::Name;
    use x509_cert::serial_number::SerialNumber;
    use x509_cert::spki::{AlgorithmIdentifierOwned, SubjectPublicKeyInfoOwned};

    /// `id-kp-OCSPSigning` (RFC 5280 §4.2.1.12 / RFC 6960 §4.2.2.2).
    const ID_KP_OCSP_SIGNING: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.3.9");
    /// `id-sha1` (RFC 3279 / RFC 6960 CertID default hash).
    const ID_SHA1: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.14.3.2.26");

#[cfg(not(target_arch = "wasm32"))]
const MAX_RESPONSE: u64 = 4 << 20;

#[cfg(not(target_arch = "wasm32"))]
pub fn fetch_revocation(certs_der: &[Vec<u8>], _crls_der: &[Vec<u8>], ocsps_der: &[Vec<u8>]) -> Fetched {
    let certs: Vec<Certificate> = certs_der.iter().filter_map(|d| Certificate::from_der(d).ok()).collect();
    let mut anchors = system_anchors();
    if let Ok(root) = Certificate::from_der(crate::timestamp::DIGICERT_G4.as_ref()) {
        anchors.push(root);
    }
    // A cross-signed copy of a root already trusted here (the timestamp token carries DigiCert's)
    // needs no issuer of its own; the anchor's key is the same, so it is skipped with the root.
    let self_signed: Vec<Certificate> = certs.iter().filter(|c| {
        let t = c.tbs_certificate();
        t.subject() == t.issuer()
    }).cloned().collect();
    anchors.extend(self_signed);
    let given_ocsps: Vec<ParsedOcsp> = ocsps_der.iter().filter_map(|d| parse_ocsp(d).ok()).collect();
    let mut out = Fetched::default();
    let mut known_ocsps = given_ocsps;
    // One pass over the certificates as given: a fetched response can carry the status for several
    // certificates, while a CRL is fetched per distribution point since partitioned CRLs share an
    // issuer name without covering each other's certificates.
    for cert in &certs {
        let tbs = cert.tbs_certificate();
        if anchors.iter().any(|root| {
            let other = root.tbs_certificate();
            other.subject() == tbs.subject()
                && other.subject_public_key_info().subject_public_key.as_bytes()
                    == tbs.subject_public_key_info().subject_public_key.as_bytes()
        }) {
            continue;
        }
        let issuer = match find_issuer(cert, &certs, &anchors) {
            Some(i) => i,
            None => {
                if tbs.subject() != tbs.issuer() {
                    out.notes.push(format!(
                        "{subject} was signed by an issuer the chain doesn't carry and the system's trust store doesn't have, so its revocation can't be asked about",
                        subject = tbs.subject()
                    ));
                }
                continue;
            }
        };
        if ocsps_cover(&known_ocsps, cert, issuer) {
            continue;
        }
        let subject = tbs.subject();
        match fetch_one(cert, issuer) {
            Ok(Some(Material::Crl(der, _crl))) => {
                out.notes.push(format!("revocation for {subject} came from its CRL, over the network"));
                out.crls.push(der);
            }
            Ok(Some(Material::Ocsp(der, response))) => {
                out.notes.push(format!("revocation for {subject} came from its authority's OCSP responder, over the network"));
                known_ocsps.push(response);
                out.ocsps.push(der);
            }
            Ok(None) => out.notes.push(format!("{subject} names no CRL distribution point or OCSP responder, so its revocation can't be asked about")),
            Err((code, detail)) => out.notes.push(match code {
                "unusable" => format!("the revocation answer for {subject} was ignored: {detail}"),
                _ => format!("{subject}'s revocation couldn't be fetched: {detail}"),
            }),
        }
    }
    out
}

    /// What the given revocation material says about the first certificate's own status.
    pub(super) fn signer_revocation(certs_der: &[Vec<u8>], crls_der: &[Vec<u8>], ocsps_der: &[Vec<u8>]) -> Option<String> {
        let certs: Vec<Certificate> = certs_der.iter().filter_map(|d| Certificate::from_der(d).ok()).collect();
        let signer = certs.first()?;
        let tbs = signer.tbs_certificate();
        let mut anchors = system_anchors();
        if let Ok(root) = Certificate::from_der(crate::timestamp::DIGICERT_G4.as_ref()) {
            anchors.push(root);
        }
        let issuer = find_issuer(signer, &certs[1..], &anchors)?;
        let now = SystemTime::now();
        let subject = tbs.subject();
        let serial = tbs.serial_number();
        for der in crls_der {
            let Ok(crl) = CertificateList::from_der(der) else { continue };
            if crl_usable(&crl, issuer, now).is_err() {
                continue;
            }
            if let Some(entry) = crl.tbs_cert_list.revoked_certificates.as_ref().and_then(|entries| {
                entries.iter().find(|entry| &entry.serial_number == serial)
            }) {
                return Some(format!(
                    "the certificate this signature is made with is revoked: the certificate for {subject} was revoked on {}",
                    entry.revocation_date.to_date_time()
                ));
            }
        }
        for der in ocsps_der {
            let Ok(ocsp) = parse_ocsp(der) else { continue };
            if ocsp_usable(&ocsp, signer, issuer, now).is_err() {
                continue;
            }
            if matching(&ocsp, signer, issuer).is_some_and(|single| matches!(single.status, CertStatus::Revoked)) {
                return Some(format!(
                    "the certificate this signature is made with is revoked: the OCSP responder says the certificate for {subject} was revoked"
                ));
            }
        }
        None
    }

enum Material {
    Crl(Vec<u8>, CertificateList),
    Ocsp(Vec<u8>, ParsedOcsp),
}

fn find_issuer<'a>(cert: &Certificate, certs: &'a [Certificate], anchors: &'a [Certificate]) -> Option<&'a Certificate> {
    let tbs = cert.tbs_certificate();
    certs.iter().chain(anchors.iter()).find(|c| {
        let other = c.tbs_certificate();
        other.subject() == tbs.issuer() && other.subject() != tbs.subject() && verify_cert(cert, c)
    })
}

/// Why a fetch brought back nothing worth carrying: the address didn't answer, or it answered with
/// something that isn't this certificate's status. Try every distribution point before falling back
/// to OCSP, so one dead URL doesn't hide the others.
fn fetch_one(cert: &Certificate, issuer: &Certificate) -> Result<Option<Material>, (&'static str, String)> {
    let now = SystemTime::now();
    let urls = crl_urls(cert);
    let mut failure = None;
    for url in urls {
        match fetch_crl(&url, issuer, now) {
            Ok((der, crl)) => return Ok(Some(Material::Crl(der, crl))),
            Err(error) => failure = Some(error),
        }
    }
    let ocsp_urls = ocsp_urls(cert);
    for url in ocsp_urls {
        match fetch_ocsp(&url, cert, issuer, now) {
            Ok((bytes, response)) => return Ok(Some(Material::Ocsp(bytes, response))),
            Err(error) => {
                if failure.is_none() {
                    failure = Some(error);
                }
            }
        }
    }
    if let Some(error) = failure {
        return Err(error);
    }
    Ok(None)
}

fn fetch_crl(url: &str, issuer: &Certificate, now: SystemTime) -> Result<(Vec<u8>, CertificateList), (&'static str, String)> {
    let bytes = get(url).map_err(|e| ("unreachable", e))?;
    let der = match pem_rfc7468::decode_vec(&bytes) {
        Ok((_, der)) => der,
        Err(_) => bytes,
    };
    let crl = CertificateList::from_der(&der).map_err(|e| ("unusable", format!("the CRL at {url} doesn't parse: {e}")))?;
    crl_usable(&crl, issuer, now).map_err(|why| ("unusable", format!("the CRL at {url} isn't this certificate's status: {why}")))?;
    Ok((der, crl))
}

fn fetch_ocsp(url: &str, cert: &Certificate, issuer: &Certificate, now: SystemTime) -> Result<(Vec<u8>, ParsedOcsp), (&'static str, String)> {
    let id = cert_id(cert, issuer).ok_or(("unusable", "the OCSP request couldn't be built".to_string()))?;
    let request = OcspRequest { tbs_request: TbsRequest { request_list: vec![RequestItem { req_cert: id }] } }
        .to_der()
        .map_err(|e| ("unusable", format!("the OCSP request doesn't encode: {e}")))?;
    let bytes = post(url, &request).map_err(|e| ("unreachable", e))?;
    let response = parse_ocsp(&bytes).map_err(|e| ("unusable", format!("the OCSP response from {url} isn't usable: {e}")))?;
    ocsp_usable(&response, cert, issuer, now)
        .map_err(|why| ("unusable", format!("the OCSP response from {url} isn't this certificate's status: {why}")))?;
    Ok((bytes, response))
}

fn crl_urls(cert: &Certificate) -> Vec<String> {
    let Ok(Some((_, cdp))) = cert.tbs_certificate().get_extension::<CrlDistributionPoints>() else { return Vec::new() };
    let mut urls = Vec::new();
    for point in &cdp.0 {
        if let Some(DistributionPointName::FullName(names)) = &point.distribution_point {
            for name in names.iter() {
                if let GeneralName::UniformResourceIdentifier(uri) = name {
                    let text = String::from_utf8_lossy(uri.as_bytes()).into_owned();
                    if is_http(&text) && !urls.contains(&text) {
                        urls.push(text);
                    }
                }
            }
        }
    }
    urls
}

fn ocsp_urls(cert: &Certificate) -> Vec<String> {
    let Ok(Some((_, aia))) = cert.tbs_certificate().get_extension::<AuthorityInfoAccessSyntax>() else { return Vec::new() };
    let mut urls = Vec::new();
    for description in &aia.0 {
        if description.access_method != der::oid::db::rfc5280::ID_AD_OCSP {
            continue;
        }
        if let GeneralName::UniformResourceIdentifier(uri) = &description.access_location {
            let text = String::from_utf8_lossy(uri.as_bytes()).into_owned();
            if is_http(&text) && !urls.contains(&text) {
                urls.push(text);
            }
        }
    }
    urls
}

fn is_http(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

#[cfg(not(target_arch = "wasm32"))]
fn agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(30)))
        .timeout_connect(Some(Duration::from_secs(15)))
        .build();
    ureq::Agent::with_parts(
        config,
        ureq::unversioned::transport::DefaultConnector::default(),
        crate::eutl::store::PublicOnlyResolver::default(),
    )
}

#[cfg(not(target_arch = "wasm32"))]
fn read(mut response: ureq::http::Response<ureq::Body>, what: &str, url: &str) -> Result<Vec<u8>, String> {
    let status = response.status().as_u16();
    if status != 200 {
        return Err(format!("{what} at {url} answered HTTP {status}"));
    }
    response.body_mut().with_config().limit(MAX_RESPONSE).read_to_vec().map_err(|e| format!("{what} at {url} couldn't be read: {e}"))
}

#[cfg(not(target_arch = "wasm32"))]
fn get(url: &str) -> Result<Vec<u8>, String> {
    let response = agent().get(url).call().map_err(|e| format!("{url} couldn't be reached: {e}"))?;
    read(response, "the CRL", url)
}

#[cfg(not(target_arch = "wasm32"))]
fn post(url: &str, body: &[u8]) -> Result<Vec<u8>, String> {
    let response = agent()
        .post(url)
        .header("Content-Type", "application/ocsp-request")
        .header("Accept", "application/ocsp-response")
        .send(body)
        .map_err(|e| format!("{url} couldn't be reached: {e}"))?;
    read(response, "the OCSP response", url)
}

#[cfg(not(target_arch = "wasm32"))]
fn system_anchors() -> Vec<Certificate> {
    let mut anchors = Vec::new();
    let native = rustls_native_certs::load_native_certs();
    for cert in native.certs {
        if let Ok(c) = Certificate::from_der(cert.as_ref()) {
            anchors.push(c);
        }
    }
    anchors
}

/// Why `crl` can't be stored as a certificate's revocation status under `issuer`, or `Ok`: it has
/// to be the issuer's own, signed by its key (with `cRLSign` where its key usage says), and not
/// have gone out of date. Material a validator would ignore is not worth carrying, and a stale
/// or not-yet-valid CRL is what a replay over plain `http` would put in a file that looks archived.
fn crl_usable(crl: &CertificateList, issuer: &Certificate, now: SystemTime) -> Result<(), String> {
    let tbs = issuer.tbs_certificate();
    if &crl.tbs_cert_list.issuer != tbs.subject() {
        return Err("it names an issuer that isn't this certificate's".into());
    }
    let can_sign_crl = tbs
        .get_extension::<x509_cert::ext::pkix::KeyUsage>()
        .ok()
        .flatten()
        .is_none_or(|(_, ku)| ku.crl_sign());
    if !can_sign_crl {
        return Err("the issuer's key usage doesn't allow signing CRLs".into());
    }
    if !verify_with_key(tbs.subject_public_key_info(), &crl.signature_algorithm, &crl.tbs_cert_list.to_der().map_err(|e| e.to_string())?, crl.signature.raw_bytes()) {
        return Err("it isn't signed by the issuer's key".into());
    }
    let start = crl.tbs_cert_list.this_update.to_system_time();
    if start > now + Duration::from_secs(300) {
        return Err(format!("it isn't valid before {}", crl.tbs_cert_list.this_update.to_date_time()));
    }
    if let Some(next) = &crl.tbs_cert_list.next_update
        && next.to_system_time() < now
    {
        return Err(format!("it went out of date on {}", next.to_date_time()));
    }
    Ok(())
}

fn verify_with_key(spki: &SubjectPublicKeyInfoOwned, alg: &AlgorithmIdentifierOwned, msg: &[u8], sig: &[u8]) -> bool {
    let Some(key) = spki.subject_public_key.as_bytes() else { return false };
    let Ok(key_alg) = der::Any::encode_from(&spki.algorithm) else { return false };
    let Ok(sig_alg) = der::Any::encode_from(alg) else { return false };
    webpki::ALL_VERIFICATION_ALGS.iter().any(|a| {
        a.public_key_alg_id().as_ref() == key_alg.value()
            && a.signature_alg_id().as_ref() == sig_alg.value()
            && a.verify_signature(key, msg, sig).is_ok()
    })
}

fn verify_cert(cert: &Certificate, issuer: &Certificate) -> bool {
    let Ok(tbs) = cert.tbs_certificate().to_der() else { return false };
    verify_with_key(issuer.tbs_certificate().subject_public_key_info(), cert.signature_algorithm(), &tbs, cert.signature().raw_bytes())
}

#[derive(Clone)]
struct ParsedOcsp {
    tbs_der: Vec<u8>,
    signature_algorithm: AlgorithmIdentifierOwned,
    signature: Vec<u8>,
    certs: Vec<Certificate>,
    responder_id: ResponderId,
    produced_at: SystemTime,
    responses: Vec<SingleStatus>,
}

#[derive(Clone)]
enum ResponderId {
    ByName(Name),
    ByKey(Vec<u8>),
}

#[derive(Clone)]
struct SingleStatus {
    hash_alg: ObjectIdentifier,
    issuer_name_hash: Vec<u8>,
    issuer_key_hash: Vec<u8>,
    serial_number: SerialNumber,
    status: CertStatus,
    this_update: SystemTime,
    this_update_display: String,
    next_update: Option<(SystemTime, String)>,
}

#[derive(Clone)]
enum CertStatus {
    Good,
    Revoked,
    Unknown,
}

#[derive(Sequence)]
struct OcspResponseWire {
    response_status: Any,
    #[asn1(context_specific = "0", tag_mode = "EXPLICIT", optional = "true")]
    response_bytes: Option<ResponseBytesWire>,
}

#[derive(Sequence)]
struct ResponseBytesWire {
    response_type: ObjectIdentifier,
    response: OctetString,
}

#[derive(Sequence)]
struct BasicOcspResponseWire {
    tbs_response_data: Any,
    signature_algorithm: AlgorithmIdentifierOwned,
    signature: BitString,
    #[asn1(context_specific = "0", tag_mode = "EXPLICIT", optional = "true")]
    certs: Option<Vec<Certificate>>,
}

#[derive(Sequence)]
struct ResponseDataWire {
    #[asn1(context_specific = "0", tag_mode = "EXPLICIT", optional = "true")]
    _version: Option<u8>,
    responder_id: Any,
    produced_at: GeneralizedTime,
    responses: Vec<SingleResponseWire>,
    #[asn1(context_specific = "1", tag_mode = "EXPLICIT", optional = "true")]
    _response_extensions: Option<Any>,
}

#[derive(Sequence)]
struct SingleResponseWire {
    cert_id: CertIdWire,
    cert_status: Any,
    this_update: GeneralizedTime,
    #[asn1(context_specific = "0", tag_mode = "EXPLICIT", optional = "true")]
    next_update: Option<GeneralizedTime>,
    #[asn1(context_specific = "1", tag_mode = "EXPLICIT", optional = "true")]
    _single_extensions: Option<Any>,
}

#[derive(Sequence)]
struct CertIdWire {
    hash_algorithm: AlgorithmIdentifierOwned,
    issuer_name_hash: OctetString,
    issuer_key_hash: OctetString,
    serial_number: SerialNumber,
}

fn parse_ocsp(bytes: &[u8]) -> Result<ParsedOcsp, String> {
    let resp = OcspResponseWire::from_der(bytes).map_err(|e| format!("invalid OCSPResponse: {e}"))?;
    if resp.response_status.tag() != Tag::Enumerated || resp.response_status.value() != [0] {
        return Err("OCSP response status is not successful".into());
    }
    let rb = resp.response_bytes.ok_or_else(|| "OCSP response has no responseBytes".to_string())?;
    if rb.response_type != der::oid::db::rfc6960::ID_PKIX_OCSP_BASIC {
        return Err(format!("unsupported OCSP response type {}", rb.response_type));
    }
    let basic = BasicOcspResponseWire::from_der(rb.response.as_bytes()).map_err(|e| format!("invalid BasicOCSPResponse: {e}"))?;
    let tbs_der = basic.tbs_response_data.to_der().map_err(|e| format!("OCSP ResponseData doesn't encode: {e}"))?;
    let data = ResponseDataWire::from_der(&tbs_der).map_err(|e| format!("invalid OCSP ResponseData: {e}"))?;
    let responder_id = parse_responder_id(&data.responder_id)?;
    let mut responses = Vec::with_capacity(data.responses.len());
    for sr in data.responses {
        let status = parse_cert_status(&sr.cert_status)?;
        responses.push(SingleStatus {
            hash_alg: sr.cert_id.hash_algorithm.oid,
            issuer_name_hash: sr.cert_id.issuer_name_hash.as_bytes().to_vec(),
            issuer_key_hash: sr.cert_id.issuer_key_hash.as_bytes().to_vec(),
            serial_number: sr.cert_id.serial_number,
            status,
            this_update: sr.this_update.to_system_time(),
            this_update_display: sr.this_update.to_date_time().to_string(),
            next_update: sr.next_update.map(|t| (t.to_system_time(), t.to_date_time().to_string())),
        });
    }
    Ok(ParsedOcsp {
        tbs_der,
        signature_algorithm: basic.signature_algorithm,
        signature: basic.signature.raw_bytes().to_vec(),
        certs: basic.certs.unwrap_or_default(),
        responder_id,
        produced_at: data.produced_at.to_system_time(),
        responses,
    })
}

fn parse_responder_id(any: &Any) -> Result<ResponderId, String> {
    match any.tag() {
        Tag::ContextSpecific { number, constructed: true } if number.value() == 1 => {
            let name = Name::from_der(any.value()).map_err(|e| format!("invalid OCSP byName responderID: {e}"))?;
            Ok(ResponderId::ByName(name))
        }
        Tag::ContextSpecific { number, constructed: true } if number.value() == 2 => {
            let key = OctetString::from_der(any.value()).map_err(|e| format!("invalid OCSP byKey responderID: {e}"))?;
            Ok(ResponderId::ByKey(key.as_bytes().to_vec()))
        }
        t => Err(format!("unexpected OCSP responderID tag {t}")),
    }
}

fn parse_cert_status(any: &Any) -> Result<CertStatus, String> {
    match any.tag() {
        Tag::ContextSpecific { number, .. } if number.value() == 0 => Ok(CertStatus::Good),
        Tag::ContextSpecific { number, constructed: true } if number.value() == 1 => {
            let mut reader = SliceReader::new(any.value()).map_err(|e| format!("invalid OCSP RevokedInfo: {e}"))?;
            let _gt = GeneralizedTime::decode(&mut reader).map_err(|e| format!("invalid OCSP revocationTime: {e}"))?;
            Ok(CertStatus::Revoked)
        }
        Tag::ContextSpecific { number, .. } if number.value() == 2 => Ok(CertStatus::Unknown),
        t => Err(format!("unexpected OCSP certStatus tag {t}")),
    }
}

fn ocsp_usable(ocsp: &ParsedOcsp, cert: &Certificate, issuer: &Certificate, now: SystemTime) -> Result<(), String> {
    let Some(single) = matching(ocsp, cert, issuer) else {
        return Err("the answer isn't about this certificate".into());
    };
    if !verify_responder(ocsp, issuer) {
        return Err("the answer isn't signed by the certificate's issuer or a responder it authorised".into());
    }
    if ocsp.produced_at > now + Duration::from_secs(300) {
        return Err("the answer's production time is in the future".into());
    }
    if single.this_update > now + Duration::from_secs(300) {
        return Err(format!("the answer isn't valid before {}", single.this_update_display));
    }
    if let Some((next, display)) = &single.next_update
        && *next < now
    {
        return Err(format!("the answer went out of date on {display}"));
    }
    if matches!(single.status, CertStatus::Unknown) {
        return Err("the answer says the certificate's status is unknown".into());
    }
    Ok(())
}

fn ocsps_cover(ocsps: &[ParsedOcsp], cert: &Certificate, issuer: &Certificate) -> bool {
    ocsps.iter().any(|o| matching(o, cert, issuer).is_some())
}

fn matching<'a>(ocsp: &'a ParsedOcsp, cert: &Certificate, issuer: &Certificate) -> Option<&'a SingleStatus> {
    let issuer_name_der = issuer.tbs_certificate().subject().to_der().ok()?;
    let issuer_key_bytes = issuer.tbs_certificate().subject_public_key_info().subject_public_key.raw_bytes();
    let serial = cert.tbs_certificate().serial_number();
    ocsp.responses.iter().find(|r| {
        &r.serial_number == serial
            && digest_oid(r.hash_alg, &issuer_name_der).is_some_and(|h| h == r.issuer_name_hash)
            && digest_oid(r.hash_alg, issuer_key_bytes).is_some_and(|h| h == r.issuer_key_hash)
    })
}

fn cert_id(cert: &Certificate, issuer: &Certificate) -> Option<CertIdWire> {
    let name_der = issuer.tbs_certificate().subject().to_der().ok()?;
    let key_bytes = issuer.tbs_certificate().subject_public_key_info().subject_public_key.raw_bytes();
    Some(CertIdWire {
        hash_algorithm: AlgorithmIdentifierOwned { oid: ID_SHA1, parameters: Some(Any::null()) },
        issuer_name_hash: OctetString::new(digest_oid(ID_SHA1, &name_der)?).ok()?,
        issuer_key_hash: OctetString::new(digest_oid(ID_SHA1, key_bytes)?).ok()?,
        serial_number: cert.tbs_certificate().serial_number().clone(),
    })
}

fn verify_responder(ocsp: &ParsedOcsp, issuer: &Certificate) -> bool {
    if matches_responder_id(issuer, &ocsp.responder_id)
        && verify_with_key(issuer.tbs_certificate().subject_public_key_info(), &ocsp.signature_algorithm, &ocsp.tbs_der, &ocsp.signature)
    {
        return true;
    }
    let issuer_subject = issuer.tbs_certificate().subject();
    for cand in &ocsp.certs {
        if !matches_responder_id(cand, &ocsp.responder_id) {
            continue;
        }
        if cand.tbs_certificate().issuer() != issuer_subject {
            continue;
        }
        let has_ocsp_eku = cand
            .tbs_certificate()
            .get_extension::<ExtendedKeyUsage>()
            .ok()
            .flatten()
            .is_some_and(|(_, eku)| eku.0.contains(&ID_KP_OCSP_SIGNING));
        if !has_ocsp_eku {
            continue;
        }
        if !verify_cert(cand, issuer) {
            continue;
        }
        if verify_with_key(cand.tbs_certificate().subject_public_key_info(), &ocsp.signature_algorithm, &ocsp.tbs_der, &ocsp.signature) {
            return true;
        }
    }
    false
}

fn matches_responder_id(cert: &Certificate, id: &ResponderId) -> bool {
    match id {
        ResponderId::ByName(name) => cert.tbs_certificate().subject() == name,
        ResponderId::ByKey(hash) => {
            let key = cert.tbs_certificate().subject_public_key_info().subject_public_key.raw_bytes();
            Sha1::digest(key).as_slice() == hash.as_slice()
        }
    }
}

fn digest_oid(oid: ObjectIdentifier, data: &[u8]) -> Option<Vec<u8>> {
    if oid == ID_SHA1 {
        Some(Sha1::digest(data).to_vec())
    } else if oid == rfc5912::ID_SHA_256 {
        Some(Sha256::digest(data).to_vec())
    } else if oid == rfc5912::ID_SHA_384 {
        Some(Sha384::digest(data).to_vec())
    } else if oid == rfc5912::ID_SHA_512 {
        Some(Sha512::digest(data).to_vec())
    } else {
        None
    }
}

/// An `OCSPRequest` (RFC 6960 §4.1.1): one `Request` for one certificate, no requestor name, no
/// extensions, and no optional signature.
#[derive(Sequence)]
struct OcspRequest {
    tbs_request: TbsRequest,
}

#[derive(Sequence)]
struct TbsRequest {
    request_list: Vec<RequestItem>,
}

#[derive(Sequence)]
struct RequestItem {
    req_cert: CertIdWire,
}

}

#[cfg(not(target_arch = "wasm32"))]
pub use native::fetch_revocation;
