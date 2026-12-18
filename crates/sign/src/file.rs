use super::{Algorithm, Identity, Key, Result};
use p12_keystore::{KeyStore, KeyStoreEntry, Pkcs12ImportPolicy};
use rsa::pkcs8::DecodePrivateKey;
use signature::{SignatureEncoding, hazmat::PrehashSigner};
use std::{io::Read, path::Path};
use zeroize::Zeroizing;

pub(super) fn open(path: &Path, password: &str) -> Result<Vec<Identity>> {
    let mut bytes = Zeroizing::new(Vec::new());
    std::fs::File::open(path)?.take((16 << 20) + 1).read_to_end(&mut bytes)?;
    if bytes.len() > 16 << 20 {
        return Err("PKCS#12 file exceeds 16 MiB".into());
    }
    let store = KeyStore::from_pkcs12(&bytes, password, Pkcs12ImportPolicy::Strict)
        .map_err(|_| "could not open PKCS#12 file, check the file and password")?;
    let mut ids = vec![];
    for (_, entry) in store.entries() {
        let KeyStoreEntry::PrivateKeyChain(chain) = entry else { continue };
        let Some((leaf, issuers)) = chain.certs().split_first() else { continue };
        let key = FileKey(Zeroizing::new(chain.key().as_der().to_vec()));
        if let Ok(mut id) = Identity::new(leaf.as_der(), key) {
            for issuer in issuers {
                id.add_issuer(issuer.as_der());
            }
            ids.push(id);
        }
    }
    Ok(ids)
}

struct FileKey(Zeroizing<Vec<u8>>);

impl Key for FileKey {
    fn sign(&self, algorithm: Algorithm, digest: &[u8], _: Option<&str>) -> Result<Vec<u8>> {
        Ok(match algorithm {
            Algorithm::Rsa => {
                let key = rsa::pkcs1v15::SigningKey::<sha2::Sha256>::new(rsa::PrivateKey::from_pkcs8_der(&self.0)?);
                key.sign_prehash(digest)?.to_vec()
            }
            Algorithm::P256 => {
                let key = p256::ecdsa::SigningKey::from_pkcs8_der(&self.0)?;
                let sig: p256::ecdsa::Signature = key.sign_prehash(digest)?;
                sig.to_der().as_bytes().to_vec()
            }
            Algorithm::P384 => {
                let key = p384::ecdsa::SigningKey::from_pkcs8_der(&self.0)?;
                let sig: p384::ecdsa::Signature = key.sign_prehash(digest)?;
                sig.to_der().as_bytes().to_vec()
            }
        })
    }
}
