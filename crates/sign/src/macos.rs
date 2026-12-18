//! Keychain and CryptoTokenKit own these keys. SecKey requests authorization at signing.
use super::{Algorithm, Identity, Key, Result};
use security_framework::{
    identity::SecIdentity,
    item::{ItemClass, ItemSearchOptions, Limit, Reference, SearchResult},
    key::Algorithm as SecAlgorithm,
    policy::SecPolicy,
    trust::SecTrust,
};

pub(super) fn open() -> Result<Vec<Identity>> {
    let items = ItemSearchOptions::new().class(ItemClass::identity()).load_refs(true).limit(Limit::All).search()?;
    let mut ids = vec![];
    for item in items {
        if let SearchResult::Ref(Reference::Identity(key)) = item
            && let Ok(cert) = key.certificate()
            && let Ok(mut id) = Identity::new(&cert.to_der(), key)
        {
            // Collect locally available intermediates even if the issuer is private.
            if let Ok(mut trust) = SecTrust::create_with_certificates(&[cert], &[SecPolicy::create_x509()])
                && trust.set_network_fetch_allowed(false).is_ok()
            {
                let _ = trust.evaluate_with_error();
                for issuer in trust.chain().iter().skip(1) {
                    id.add_issuer(&issuer.to_der());
                }
            }
            ids.push(id);
        }
    }
    Ok(ids)
}

impl Key for SecIdentity {
    fn sign(&self, algorithm: Algorithm, digest: &[u8], _: Option<&str>) -> Result<Vec<u8>> {
        let alg = match algorithm {
            Algorithm::Rsa => SecAlgorithm::RSASignatureDigestPKCS1v15SHA256,
            Algorithm::P256 => SecAlgorithm::ECDSASignatureDigestX962SHA256,
            Algorithm::P384 => SecAlgorithm::ECDSASignatureDigestX962SHA384,
        };
        self.private_key()?.create_signature(alg, digest).map_err(|e| e.to_string().into())
    }
}
