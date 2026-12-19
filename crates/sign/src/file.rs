use super::{Algorithm, Identity, Key, Oid, Result};
use der::{Decode, Encode};
use pkcs8::{DecodePrivateKey, EncodePrivateKey, EncodePublicKey, EncryptedPrivateKeyInfoRef, PrivateKeyInfoRef};
use rsa::pkcs1::DecodeRsaPrivateKey;
use signature::{SignatureEncoding, hazmat::PrehashSigner};
use std::{io::Read, path::Path, sync::Arc};
use zeroize::Zeroizing;

pub(super) const RSA: Oid = Oid::new_unwrap("1.2.840.113549.1.1.1");

fn read(path: &Path) -> Result<Zeroizing<Vec<u8>>> {
    let mut bytes = Zeroizing::new(Vec::new());
    std::fs::File::open(path)?.take((16 << 20) + 1).read_to_end(&mut bytes)?;
    if bytes.len() > 16 << 20 {
        return Err("certificate file exceeds 16 MiB".into());
    }
    Ok(bytes)
}

pub(super) fn open(path: &Path, password: &str) -> Result<Vec<Identity>> {
    let archive = p12_keystore::Pkcs12Archive::from_pkcs12(&read(path)?, password)
        .map_err(|_| "could not open PKCS#12 file, check the file and password")?;
    let keys = archive.keys.iter().map(|bag| bag.key.as_der());
    let certs = archive.certs.iter().map(|bag| bag.cert.as_der()).collect::<Vec<_>>();
    identities(&certs, keys)
}

pub(super) fn pem(path: &Path, separate: Option<&Path>, password: &str) -> Result<Vec<Identity>> {
    let mut certs = Vec::new();
    let mut key = None;
    for file in std::iter::once(path).chain(separate) {
        let bytes = read(file)?;
        let text = std::str::from_utf8(&bytes)?;
        let mut block = None;
        let mut offset = 0;
        for line in text.split_inclusive('\n') {
            if line.starts_with("-----BEGIN ") && block.replace(offset).is_some() {
                return Err("nested PEM block".into());
            }
            offset += line.len();
            if !line.starts_with("-----END ") {
                continue;
            }
            let start = block.take().ok_or("invalid PEM boundary")?;
            let (label, data) = pem_rfc7468::decode_vec(&bytes[start..offset])?;
            let data = Zeroizing::new(data);
            let pkcs8 = match label {
                "CERTIFICATE" if file == path => {
                    certs.push(data);
                    continue;
                }
                "PRIVATE KEY" => data,
                "RSA PRIVATE KEY" => Zeroizing::new(rsa::PrivateKey::from_pkcs1_der(&data)?.to_pkcs8_der()?.as_bytes().to_vec()),
                "ENCRYPTED PRIVATE KEY" => {
                    Zeroizing::new(EncryptedPrivateKeyInfoRef::from_der(&data)?.decrypt(password)?.as_bytes().to_vec())
                }
                _ => continue,
            };
            if file == separate.unwrap_or(path) && key.replace(pkcs8).is_some() {
                return Err("provide exactly one PEM private key".into());
            }
        }
        if block.is_some() {
            return Err("incomplete PEM block".into());
        }
    }
    let key = key.ok_or("provide a PKCS#8 or RSA PKCS#1 PEM private key")?;
    identities(&certs.iter().map(|c| c.as_slice()).collect::<Vec<_>>(), [key.as_slice()])
}

// A PKCS#12 localKeyId can be absent or reused. Match by public key, including
// when a PEM chain has been supplied in issuer-first order.
fn identities<'a>(certs: &[&[u8]], keys: impl IntoIterator<Item = &'a [u8]>) -> Result<Vec<Identity>> {
    let keys = keys
        .into_iter()
        .filter_map(|bytes| {
            let public = if PrivateKeyInfoRef::from_der(bytes).ok()?.algorithm.oid == RSA {
                rsa::PrivateKey::from_pkcs8_der(bytes).ok()?.to_public_key().to_public_key_der()
            } else if let Ok(key) = p256::ecdsa::SigningKey::from_pkcs8_der(bytes) {
                key.verifying_key().to_public_key_der()
            } else {
                p384::ecdsa::SigningKey::from_pkcs8_der(bytes).ok()?.verifying_key().to_public_key_der()
            }
            .ok()?;
            Some((public, FileKey(Arc::new(Zeroizing::new(bytes.to_vec())))))
        })
        .collect::<Vec<_>>();
    let mut ids = vec![];
    for der in certs {
        let Ok(cert) = x509_cert::Certificate::from_der(der) else {
            continue;
        };
        let spki = cert.tbs_certificate().subject_public_key_info().to_der()?;
        if let Some((_, key)) = keys.iter().find(|(public, _)| public.as_bytes() == spki)
            && let Ok(mut id) = Identity::new(der, key.clone())
            && !ids.iter().any(|other: &Identity| other.fingerprint == id.fingerprint)
        {
            while certs.iter().any(|issuer| id.add_issuer(issuer)) {}
            ids.push(id);
        }
    }
    Ok(ids)
}

#[derive(Clone)]
struct FileKey(Arc<Zeroizing<Vec<u8>>>);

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
