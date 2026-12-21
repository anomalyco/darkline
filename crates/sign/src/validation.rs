//! Collect evidence for the signer and the timestamp authority. A certificate
//! being present in a DSS does not make it a trust anchor.
use super::{
    Certificate, Oid, Result, TimestampServer, issued_by,
    timestamp::{require, signed_data},
};
use cms::{cert::CertificateChoices, content_info::ContentInfo, signed_data::SignerIdentifier};
use der::{Decode, Encode};
use sha1::{Digest, Sha1};
use x509_cert::{
    crl::CertificateList,
    ext::pkix::{KeyUsage, SubjectKeyIdentifier},
};

const STAMP: Oid = Oid::new_unwrap("1.2.840.113549.1.9.16.2.14");

/// ISO 32000-2 uses SHA-1 only as the index into the VRI dictionary.
pub fn vri_key(contents: &[u8]) -> String {
    hex::encode_upper(Sha1::digest(contents))
}

pub fn check_crls(crls: &[Vec<u8>]) -> Result<()> {
    if crls.is_empty() || crls.len() > 64 || crls.iter().map(Vec::len).sum::<usize>() > 32 << 20 {
        return Err("provide up to 64 DER revocation lists, at most 32 MiB in total".into());
    }
    for bytes in crls {
        webpki::BorrowedCertRevocationList::from_der(bytes)?;
    }
    Ok(())
}

fn collect(token: &ContentInfo, certs: &mut Vec<Certificate>) -> Result<Certificate> {
    let data = signed_data(token)?;
    let signer = data.signer_infos.0.get(0).ok_or("missing CMS signer")?;
    let mut leaf = None;
    for choice in data.certificates.as_ref().ok_or("missing certificates")?.0.iter() {
        let CertificateChoices::Certificate(cert) = choice else {
            continue;
        };
        let tbs = cert.tbs_certificate();
        let matches = match &signer.sid {
            SignerIdentifier::IssuerAndSerialNumber(id) => tbs.issuer() == &id.issuer && tbs.serial_number() == &id.serial_number,
            SignerIdentifier::SubjectKeyIdentifier(id) => tbs.get_extension::<SubjectKeyIdentifier>()?.is_some_and(|(_, ski)| &ski == id),
        };
        if matches {
            leaf = Some(cert.clone());
        }
        if !certs.contains(cert) {
            certs.push(cert.clone());
        }
    }
    leaf.ok_or_else(|| "missing signing certificate".into())
}

/// Only a complete issuer path with fresh, signed status evidence can be
/// archived. A local self-signed test identity cannot supply that evidence.
pub fn validation_certs(cms: &[u8], crls: &[Vec<u8>], server: &TimestampServer) -> Result<Vec<Vec<u8>>> {
    check_evidence(&ContentInfo::from_der(cms)?, crls, server.root.as_ref(), crate::now().duration_since(std::time::UNIX_EPOCH)?)
}

pub(super) fn check_evidence(
    token: &ContentInfo,
    crls: &[Vec<u8>],
    root: Option<&rustls_pki_types::CertificateDer<'_>>,
    now: std::time::Duration,
) -> Result<Vec<Vec<u8>>> {
    check_crls(crls)?;
    let data = signed_data(token)?;
    let attrs = data.signer_infos.0.get(0).and_then(|s| s.unsigned_attrs.as_ref()).ok_or("missing timestamp")?;
    let timestamp = require(attrs, STAMP)?.decode_as::<ContentInfo>()?;
    let mut certs = Vec::new();
    let signer = collect(token, &mut certs)?;
    let tsa = collect(&timestamp, &mut certs)?;
    if let Some(root) = root {
        let cert = Certificate::from_der(root.as_ref())?;
        if !certs.contains(&cert) {
            certs.push(cert);
        }
    }
    for mut cert in [signer, tsa] {
        let mut depth = 0;
        loop {
            let tbs = cert.tbs_certificate();
            if tbs.issuer() == tbs.subject() && depth > 0 {
                break;
            }
            depth += 1;
            if depth > 12 {
                return Err("issuer path too long for long-term validation".into());
            }
            let issuer = certs
                .iter()
                .find(|candidate| issued_by(&cert, candidate).unwrap_or(false))
                .ok_or("long-term signing needs the complete certificate chains, including the issuing roots")?;
            let authority = issuer.tbs_certificate();
            if authority.get_extension::<KeyUsage>()?.is_some_and(|(_, usage)| !usage.crl_sign()) {
                return Err("issuer is not authorized to sign revocation lists".into());
            }
            let mut covered = false;
            for raw in crls {
                let list: CertificateList = CertificateList::from_der(raw)?;
                let info = &list.tbs_cert_list;
                if &info.issuer != authority.subject() {
                    continue;
                }
                if info.signature != list.signature_algorithm
                    || info.this_update.to_unix_duration() > now
                    || info.next_update.is_none_or(|next| next.to_unix_duration() < now)
                    || info.crl_extensions.iter().flatten().any(|e| e.critical || e.extn_id == Oid::new_unwrap("2.5.29.28"))
                {
                    return Err("supply a current, complete issuer revocation list".into());
                }
                let spki = authority.subject_public_key_info();
                let key = spki.subject_public_key.as_bytes().ok_or("invalid issuer key")?;
                let key_alg = der::Any::encode_from(&spki.algorithm)?;
                let sig_alg = der::Any::encode_from(&list.signature_algorithm)?;
                let signature = list.signature.as_bytes().ok_or("invalid revocation list signature")?;
                let signed = info.to_der()?;
                if !webpki::ALL_VERIFICATION_ALGS.iter().any(|alg| {
                    alg.signature_alg_id().as_ref() == sig_alg.value()
                        && alg.public_key_alg_id().as_ref() == key_alg.value()
                        && alg.verify_signature(key, &signed, signature).is_ok()
                }) {
                    return Err("could not authenticate issuer revocation list".into());
                }
                if info.revoked_certificates.iter().flatten().any(|entry| &entry.serial_number == tbs.serial_number()) {
                    return Err("a certificate in the signing or timestamp chain has been revoked".into());
                }
                covered = true;
            }
            if !covered {
                return Err("missing issuer revocation list for the signing or timestamp chain".into());
            }
            cert = issuer.clone();
        }
    }
    certs.iter().map(|c| c.to_der().map_err(Into::into)).collect()
}
