//! Keychain and CryptoTokenKit own these keys. SecKey requests authorization at signing.
use super::{Algorithm, Candidate, Key, Result, UsagePolicy, is_ca_cert, sort_candidates};
use security_framework::{
    certificate::SecCertificate,
    identity::SecIdentity,
    item::{ItemClass, ItemSearchOptions, Limit, Reference, SearchResult},
    key::Algorithm as SecAlgorithm,
    policy::SecPolicy,
    trust::SecTrust,
};
use x509_cert::ext::pkix::BasicConstraints;

fn search(query: &ItemSearchOptions) -> Result<Vec<SearchResult>> {
    const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;
    match query.search() {
        Ok(items) => Ok(items),
        Err(e) if e.code() == ERR_SEC_ITEM_NOT_FOUND => Ok(vec![]),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn open(policy: UsagePolicy) -> Result<Vec<Candidate>> {
    let mut query = ItemSearchOptions::new();
    query.class(ItemClass::identity()).load_refs(true).limit(Limit::All);
    let mut out = vec![];
    add_identities(&mut out, search(&query)?, &[], policy);
    // SecItem.h requires explicitly naming the external token group even though
    // every app has access to it. Either store may be empty.
    let tokens = search(query.access_group_token())?;
    if !tokens.is_empty() {
        // A token can expose an intermediate certificate without its private key.
        let mut issuers = vec![];
        for item in search(query.class(ItemClass::certificate())).unwrap_or_default() {
            if let SearchResult::Ref(Reference::Certificate(cert)) = item {
                issuers.push(cert);
            }
        }
        add_identities(&mut out, tokens, &issuers, policy);
    }
    sort_candidates(&mut out);
    Ok(out)
}

fn add_identities(out: &mut Vec<Candidate>, items: Vec<SearchResult>, issuers: &[SecCertificate], policy: UsagePolicy) {
    for item in items {
        let SearchResult::Ref(Reference::Identity(key)) = item else {
            continue;
        };
        let Ok(cert) = key.certificate() else {
            continue;
        };
        let der = cert.to_der();
        if is_ca_cert(&der) {
            continue;
        }
        let Ok(candidate) = Candidate::new(&der, key, policy) else {
            continue;
        };
        if out.iter().any(|other| other.fingerprint() == candidate.fingerprint()) {
            continue;
        }
        match candidate {
            Candidate::Eligible(mut id) => {
                let Ok(constraints) = id.cert.tbs_certificate().get_extension::<BasicConstraints>() else {
                    continue;
                };
                if constraints.is_some_and(|(_, c)| c.ca) {
                    continue;
                }
                // Collect locally available intermediates even if the issuer is private.
                let mut chain = vec![cert.clone()];
                chain.extend(issuers.iter().filter(|&issuer| issuer != &cert).cloned());
                if let Ok(mut trust) = SecTrust::create_with_certificates(&chain, &[SecPolicy::create_x509()])
                    && trust.set_network_fetch_allowed(false).is_ok()
                {
                    let _ = trust.evaluate_with_error();
                    for issuer in trust.chain().iter().skip(1) {
                        id.add_issuer(&issuer.to_der());
                    }
                }
                out.push(Candidate::Eligible(id));
            }
            Candidate::Ineligible(c) => out.push(Candidate::Ineligible(c)),
        }
    }
}

impl Key for SecIdentity {
    fn sign(&self, algorithm: Algorithm, digest: &[u8], _: Option<&str>) -> Result<Vec<u8>> {
        let alg = match algorithm {
            Algorithm::Rsa => SecAlgorithm::RSASignatureDigestPKCS1v15SHA256,
            Algorithm::P256 => SecAlgorithm::ECDSASignatureDigestX962SHA256,
            Algorithm::P384 => SecAlgorithm::ECDSASignatureDigestX962SHA384,
            Algorithm::P521 => SecAlgorithm::ECDSASignatureDigestX962SHA512,
            Algorithm::RsaPss | Algorithm::Ed25519 => return Err("unsupported Keychain signing algorithm".into()),
        };
        self.private_key()?.create_signature(alg, digest).map_err(|e| e.to_string().into())
    }
}
