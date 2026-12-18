//! CMS (RFC 5652) SignedData as PDF signatures carry it, detached, through RustCrypto's `cms`:
//! made with its builder as PAdES baseline asks (ETSI EN 319 142-1: content type, message digest
//! and the signing certificate's hash among the signed attributes, no signing time there), and
//! read back to check others'.

use cms::builder::{SignedDataBuilder, SignerInfoBuilder};
use cms::cert::{CertificateChoices, IssuerAndSerialNumber};
use cms::content_info::ContentInfo;
use cms::signed_data::{EncapsulatedContentInfo, SignedData, SignerIdentifier, SignerInfo};
use der::asn1::{ObjectIdentifier as Oid, OctetString, SetOfVec};
use der::{Any, Decode, Encode, Sequence};
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha384, Sha512};
use spki::AlgorithmIdentifierOwned;
use x509_cert::Certificate;
pub use x509_cert::attr::Attribute;

pub mod oids {
    use der::asn1::ObjectIdentifier as Oid;
    pub const DATA: Oid = Oid::new_unwrap("1.2.840.113549.1.7.1");
    pub const SIGNED_DATA: Oid = Oid::new_unwrap("1.2.840.113549.1.7.2");
    pub const MESSAGE_DIGEST: Oid = Oid::new_unwrap("1.2.840.113549.1.9.4");
    pub const SIGNING_TIME: Oid = Oid::new_unwrap("1.2.840.113549.1.9.5");
    pub const SIGNING_CERT_V2: Oid = Oid::new_unwrap("1.2.840.113549.1.9.16.2.47");
    pub const TIMESTAMP_TOKEN: Oid = Oid::new_unwrap("1.2.840.113549.1.9.16.2.14");
    pub const SHA1: Oid = Oid::new_unwrap("1.3.14.3.2.26");
    pub const SHA256: Oid = Oid::new_unwrap("2.16.840.1.101.3.4.2.1");
    pub const SHA384: Oid = Oid::new_unwrap("2.16.840.1.101.3.4.2.2");
    pub const SHA512: Oid = Oid::new_unwrap("2.16.840.1.101.3.4.2.3");
    pub const RSA: Oid = Oid::new_unwrap("1.2.840.113549.1.1.1");
    pub const RSA_SHA1: Oid = Oid::new_unwrap("1.2.840.113549.1.1.5");
    pub const RSA_SHA256: Oid = Oid::new_unwrap("1.2.840.113549.1.1.11");
    pub const RSA_SHA384: Oid = Oid::new_unwrap("1.2.840.113549.1.1.12");
    pub const RSA_SHA512: Oid = Oid::new_unwrap("1.2.840.113549.1.1.13");
    pub const RSA_PSS: Oid = Oid::new_unwrap("1.2.840.113549.1.1.10");
    pub const EC_PUBLIC_KEY: Oid = Oid::new_unwrap("1.2.840.10045.2.1");
    pub const ECDSA_SHA1: Oid = Oid::new_unwrap("1.2.840.10045.4.1");
    pub const ECDSA_SHA256: Oid = Oid::new_unwrap("1.2.840.10045.4.3.2");
    pub const ECDSA_SHA384: Oid = Oid::new_unwrap("1.2.840.10045.4.3.3");
    pub const ECDSA_SHA512: Oid = Oid::new_unwrap("1.2.840.10045.4.3.4");
    pub const P256: Oid = Oid::new_unwrap("1.2.840.10045.3.1.7");
    pub const P384: Oid = Oid::new_unwrap("1.3.132.0.34");
    pub const COMMON_NAME: Oid = Oid::new_unwrap("2.5.4.3");
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hash {
    Sha1,
    Sha256,
    Sha384,
    Sha512,
}

impl Hash {
    pub fn of_oid(o: &Oid) -> Option<Hash> {
        [(oids::SHA1, Hash::Sha1), (oids::SHA256, Hash::Sha256), (oids::SHA384, Hash::Sha384), (oids::SHA512, Hash::Sha512)].into_iter().find(|(x, _)| x == o).map(|(_, h)| h)
    }

    pub fn oid(self) -> Oid {
        match self {
            Hash::Sha1 => oids::SHA1,
            Hash::Sha256 => oids::SHA256,
            Hash::Sha384 => oids::SHA384,
            Hash::Sha512 => oids::SHA512,
        }
    }

    pub fn algorithm(self) -> AlgorithmIdentifierOwned {
        AlgorithmIdentifierOwned { oid: self.oid(), parameters: None }
    }

    pub fn name(self) -> &'static str {
        match self {
            Hash::Sha1 => "SHA-1",
            Hash::Sha256 => "SHA-256",
            Hash::Sha384 => "SHA-384",
            Hash::Sha512 => "SHA-512",
        }
    }

    /// The digest of `parts` one after the other.
    pub fn digest(self, parts: &[&[u8]]) -> Vec<u8> {
        fn run<D: Digest>(parts: &[&[u8]]) -> Vec<u8> {
            let mut h = D::new();
            for p in parts {
                h.update(p);
            }
            h.finalize().to_vec()
        }
        match self {
            Hash::Sha1 => run::<Sha1>(parts),
            Hash::Sha256 => run::<Sha256>(parts),
            Hash::Sha384 => run::<Sha384>(parts),
            Hash::Sha512 => run::<Sha512>(parts),
        }
    }
}

// ---- Certificates ----

/// An X.509 certificate and its DER.
#[derive(Clone, Debug)]
pub struct Cert {
    pub cert: Certificate,
    pub der: Vec<u8>,
    pub not_before: i64,
    pub not_after: i64,
}

fn unix(t: &x509_cert::time::Time) -> i64 {
    t.to_unix_duration().as_secs() as i64
}

impl Cert {
    pub fn parse(der_bytes: &[u8]) -> Option<Cert> {
        Cert::from(Certificate::from_der(der_bytes).ok()?)
    }

    fn from(cert: Certificate) -> Option<Cert> {
        let der = cert.to_der().ok()?;
        let v = cert.tbs_certificate().validity();
        let (not_before, not_after) = (unix(&v.not_before), unix(&v.not_after));
        Some(Cert { cert, der, not_before, not_after })
    }

    fn tbs(&self) -> &x509_cert::certificate::TbsCertificateInner {
        self.cert.tbs_certificate()
    }

    pub fn spki(&self) -> Vec<u8> {
        self.tbs().subject_public_key_info().to_der().unwrap_or_default()
    }

    pub fn subject_name(&self) -> (String, Option<String>) {
        name(self.tbs().subject())
    }

    pub fn issuer_name(&self) -> (String, Option<String>) {
        name(self.tbs().issuer())
    }

    pub fn self_issued(&self) -> bool {
        self.tbs().issuer() == self.tbs().subject()
    }

    /// Whether `by` is named as this certificate's issuer.
    pub fn issued_by(&self, by: &Cert) -> bool {
        self.tbs().issuer() == by.tbs().subject()
    }

    /// Whether `issuer`'s key signed this certificate.
    pub fn signed_by(&self, issuer: &Cert) -> bool {
        let (Ok(tbs), Some(sig)) = (self.tbs().to_der(), self.cert.signature().as_bytes()) else { return false };
        verify_raw(&issuer.spki(), &self.cert.signature_algorithm().oid, &tbs, sig).unwrap_or(false)
    }

    pub fn serial_hex(&self) -> String {
        let b = self.tbs().serial_number().as_bytes();
        let skip = b.iter().take_while(|x| **x == 0).count().min(b.len().saturating_sub(1));
        b[skip..].iter().map(|x| format!("{x:02X}")).collect()
    }

    fn issuer_and_serial(&self) -> IssuerAndSerialNumber {
        IssuerAndSerialNumber { issuer: self.tbs().issuer().clone(), serial_number: self.tbs().serial_number().clone() }
    }

    fn matches(&self, sid: &SignerIdentifier) -> bool {
        match sid {
            SignerIdentifier::IssuerAndSerialNumber(i) => i.issuer == *self.tbs().issuer() && i.serial_number == *self.tbs().serial_number(),
            SignerIdentifier::SubjectKeyIdentifier(ski) => {
                use x509_cert::ext::pkix::SubjectKeyIdentifier;
                self.tbs().get_extension::<SubjectKeyIdentifier>().ok().flatten().is_some_and(|(_, k)| k == *ski)
            }
        }
    }
}

/// A name as people read it (RFC 4514: `CN=…,O=…,C=…`), and its common name alone.
fn name(n: &x509_cert::name::Name) -> (String, Option<String>) {
    let mut cn = None;
    for rdn in n.iter_rdn() {
        for atv in rdn.iter() {
            if atv.oid == oids::COMMON_NAME {
                cn = directory_string(&atv.value);
            }
        }
    }
    (n.to_string(), cn)
}

fn directory_string(v: &Any) -> Option<String> {
    use x509_cert::ext::pkix::name::DirectoryString;
    match v.decode_as::<DirectoryString>().ok()? {
        DirectoryString::Utf8String(s) => Some(s),
        DirectoryString::PrintableString(s) => Some(s.to_string()),
        DirectoryString::TeletexString(s) => Some(s.to_string()),
        DirectoryString::BmpString(s) => Some(s.to_string()),
    }
}

// ---- Keys ----

pub enum Key {
    Rsa(rsa::pkcs1v15::SigningKey<Sha256>),
    P256(p256::ecdsa::SigningKey),
    P384(p384::ecdsa::SigningKey),
}

impl Key {
    /// A PKCS#8 private key (DER).
    pub fn from_pkcs8(der_bytes: &[u8]) -> Result<Key, String> {
        use rsa::pkcs8::DecodePrivateKey;
        if let Ok(k) = rsa::PrivateKey::from_pkcs8_der(der_bytes) {
            return Ok(Key::rsa(k));
        }
        if let Ok(k) = p256::ecdsa::SigningKey::from_pkcs8_der(der_bytes) {
            return Ok(Key::P256(k));
        }
        if let Ok(k) = p384::ecdsa::SigningKey::from_pkcs8_der(der_bytes) {
            return Ok(Key::P384(k));
        }
        Err("the private key isn't RSA, P-256 or P-384, or doesn't read".into())
    }

    pub fn rsa(k: rsa::PrivateKey) -> Key {
        Key::Rsa(rsa::pkcs1v15::SigningKey::new(k))
    }

    /// The public key as a certificate holds it (SubjectPublicKeyInfo, DER).
    pub fn spki(&self) -> Option<Vec<u8>> {
        use rsa::pkcs8::EncodePublicKey;
        use rsa::signature::Keypair;
        let d = match self {
            Key::Rsa(k) => k.verifying_key().to_public_key_der().ok()?,
            Key::P256(k) => k.verifying_key().to_public_key_der().ok()?,
            Key::P384(k) => k.verifying_key().to_public_key_der().ok()?,
        };
        Some(d.as_bytes().to_vec())
    }

    /// The digest signatures with this key use.
    pub fn hash(&self) -> Hash {
        match self {
            Key::P384(_) => Hash::Sha384,
            _ => Hash::Sha256,
        }
    }

    /// The longest signature this key makes (an ECDSA signature's DER varies by a few bytes).
    pub fn max_signature_len(&self) -> usize {
        use rsa::signature::Keypair;
        use rsa::traits::PublicKeyParts;
        match self {
            Key::Rsa(k) => k.verifying_key().as_ref().size(),
            Key::P256(_) => 72,
            Key::P384(_) => 104,
        }
    }
}

// ---- Making a signature ----

/// ESS SigningCertificateV2 (RFC 5035), which PAdES requires among the signed attributes: the
/// signer's certificate's SHA-256 (the default algorithm, so not written). Neither `cms` nor
/// `x509-cert` defines it.
#[derive(Sequence)]
struct SigningCertificateV2 {
    certs: Vec<EssCertIdV2>,
}

#[derive(Sequence)]
struct EssCertIdV2 {
    cert_hash: OctetString,
}

fn attribute(oid: Oid, value: Any) -> Result<Attribute, String> {
    let mut values = SetOfVec::new();
    values.insert(value).map_err(|e| e.to_string())?;
    Ok(Attribute { oid, values })
}

/// What turns a signature value into its unsigned attributes.
pub type Unsigned<'a> = dyn FnMut(&[u8]) -> Result<Vec<Attribute>, String> + 'a;

/// A ContentInfo holding SignedData over `digest` (the document's, by the key's algorithm),
/// signed by `chain[0]`'s key, the chain carried for validators. `unsigned` turns the signature
/// value into unsigned attributes (a timestamp token over it) before it's assembled.
pub fn signed_data(key: &Key, chain: &[Cert], digest: &[u8], unsigned: &mut Unsigned) -> Result<Vec<u8>, String> {
    let e = |e: cms::builder::Error| format!("{e:?}");
    let cert = &chain[0];
    let hash = key.hash();
    let eci = EncapsulatedContentInfo { econtent_type: oids::DATA, econtent: None };
    let mut sib = SignerInfoBuilder::new(SignerIdentifier::IssuerAndSerialNumber(cert.issuer_and_serial()), hash.algorithm(), &eci, Some(digest)).map_err(e)?;
    let ess = SigningCertificateV2 { certs: vec![EssCertIdV2 { cert_hash: OctetString::new(Hash::Sha256.digest(&[&cert.der])).map_err(|e| e.to_string())? }] };
    let ess = Any::from_der(&ess.to_der().map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    sib.add_signed_attribute(attribute(oids::SIGNING_CERT_V2, ess)?).map_err(e)?;
    let mut b = SignedDataBuilder::new(&eci);
    b.add_digest_algorithm(hash.algorithm()).map_err(e)?;
    for c in chain {
        b.add_certificate(CertificateChoices::Certificate(c.cert.clone())).map_err(e)?;
    }
    let mut failed = None;
    let cb = |si: &mut SignerInfo| -> Result<(), cms::builder::Error> {
        match unsigned(si.signature.as_bytes()) {
            Ok(attrs) if attrs.is_empty() => Ok(()),
            Ok(attrs) => {
                si.unsigned_attrs = Some(attrs.try_into().map_err(|_| der::Error::from(der::ErrorKind::Failed))?);
                Ok(())
            }
            Err(m) => {
                failed = Some(m);
                Err(der::Error::from(der::ErrorKind::Failed).into())
            }
        }
    };
    let added = match key {
        Key::Rsa(k) => b.add_signer_info_cb::<_, rsa::pkcs1v15::Signature, _>(sib, k, cb).map(|_| ()),
        Key::P256(k) => b.add_signer_info_cb::<_, p256::ecdsa::DerSignature, _>(sib, k, cb).map(|_| ()),
        Key::P384(k) => b.add_signer_info_cb::<_, p384::ecdsa::DerSignature, _>(sib, k, cb).map(|_| ()),
    };
    if let Some(m) = failed {
        return Err(m);
    }
    added.map_err(e)?;
    b.build().map_err(e)?.to_der().map_err(|e| e.to_string())
}

/// The unsigned attribute holding a timestamp token (a ContentInfo, DER).
pub fn timestamp_attribute(token: &[u8]) -> Result<Attribute, String> {
    attribute(oids::TIMESTAMP_TOKEN, Any::from_der(token).map_err(|e| e.to_string())?)
}

// ---- Reading a signature ----

pub struct Parsed {
    pub certs: Vec<Cert>,
    pub signer: Option<Cert>,
    pub digest_alg: Option<Hash>,
    /// The signed attributes as they were signed (a SET), if any.
    pub signed_attrs: Option<Vec<u8>>,
    pub message_digest: Option<Vec<u8>>,
    pub signing_time: Option<i64>,
    pub sig_alg: Oid,
    pub signature: Vec<u8>,
    pub timestamp_token: Option<Vec<u8>>,
    /// Encapsulated content, when the signature isn't detached (a timestamp token's TSTInfo).
    pub content: Option<Vec<u8>>,
}

/// A ContentInfo with SignedData and its first signer. `bytes` may have zeros after it (a
/// signature's `/Contents` is reserved larger than it).
pub fn parse(bytes: &[u8]) -> Option<Parsed> {
    use der::{Reader, SliceReader};
    let mut r = SliceReader::new(bytes).ok()?;
    let ci = ContentInfo::decode(&mut r).ok()?;
    let rest = r.read_slice(r.remaining_len()).ok()?;
    if !rest.iter().all(|b| *b == 0) || ci.content_type != oids::SIGNED_DATA {
        return None;
    }
    let sd: SignedData = ci.content.decode_as().ok()?;
    let certs: Vec<Cert> = sd
        .certificates
        .as_ref()
        .map(|s| s.0.iter().filter_map(|c| if let CertificateChoices::Certificate(c) = c { Cert::from(c.clone()) } else { None }).collect())
        .unwrap_or_default();
    let content = sd.encap_content_info.econtent.as_ref().and_then(|c| c.decode_as::<OctetString>().ok()).map(|o| o.as_bytes().to_vec());
    let si = sd.signer_infos.0.iter().next()?;
    let signer = certs.iter().find(|c| c.matches(&si.sid)).cloned();
    let mut message_digest = None;
    let mut signing_time = None;
    if let Some(attrs) = &si.signed_attrs {
        for a in attrs.iter() {
            let Some(v) = a.values.iter().next() else { continue };
            if a.oid == oids::MESSAGE_DIGEST {
                message_digest = v.decode_as::<OctetString>().ok().map(|o| o.as_bytes().to_vec());
            } else if a.oid == oids::SIGNING_TIME {
                signing_time = v.decode_as::<x509_cert::time::Time>().ok().map(|t| unix(&t));
            }
        }
    }
    let timestamp_token = si.unsigned_attrs.as_ref().and_then(|u| u.iter().find(|a| a.oid == oids::TIMESTAMP_TOKEN)).and_then(|a| a.values.iter().next()).and_then(|v| v.to_der().ok());
    Some(Parsed {
        signer,
        digest_alg: Hash::of_oid(&si.digest_alg.oid),
        signed_attrs: si.signed_attrs.as_ref().and_then(|a| a.to_der().ok()),
        message_digest,
        signing_time,
        sig_alg: si.signature_algorithm.oid,
        signature: si.signature.as_bytes().to_vec(),
        timestamp_token,
        content,
        certs,
    })
}

/// Why a signature's cryptography doesn't hold, or that it does.
#[derive(Debug, PartialEq, Eq)]
pub enum Check {
    Valid,
    DigestMismatch,
    BadSignature,
    Unsupported(String),
    Malformed(String),
}

/// Check a parsed SignedData against its content's digest under each algorithm (`digest_of`):
/// the message digest attribute matches it and the signer's key signed the attributes, or, with
/// no attributes, signed the digest itself.
pub fn check(p: &Parsed, digest_of: &dyn Fn(Hash) -> Vec<u8>) -> Check {
    let Some(signer) = &p.signer else { return Check::Malformed("the signer's certificate isn't in the signature".into()) };
    let Some(hash) = p.digest_alg else { return Check::Unsupported("the digest algorithm".into()) };
    let digest = digest_of(hash);
    let result = match (&p.signed_attrs, &p.message_digest) {
        (Some(attrs), Some(md)) => {
            if *md != digest {
                return Check::DigestMismatch;
            }
            verify_raw(&signer.spki(), &p.sig_alg, attrs, &p.signature)
        }
        (Some(_), None) => return Check::Malformed("the signed attributes have no message digest".into()),
        // The signature is over the content itself: verify against its digest.
        (None, _) => verify_prehashed(&signer.spki(), &p.sig_alg, hash, &digest, &p.signature),
    };
    match result {
        Ok(true) => Check::Valid,
        Ok(false) => Check::BadSignature,
        Err(e) => Check::Unsupported(e),
    }
}

/// The digest a signature algorithm hashes with, when it names one (rsaEncryption doesn't).
fn alg_hash(o: &Oid) -> Option<Hash> {
    [
        (oids::RSA_SHA1, Hash::Sha1),
        (oids::RSA_SHA256, Hash::Sha256),
        (oids::RSA_SHA384, Hash::Sha384),
        (oids::RSA_SHA512, Hash::Sha512),
        (oids::ECDSA_SHA1, Hash::Sha1),
        (oids::ECDSA_SHA256, Hash::Sha256),
        (oids::ECDSA_SHA384, Hash::Sha384),
        (oids::ECDSA_SHA512, Hash::Sha512),
    ]
    .into_iter()
    .find(|(x, _)| x == o)
    .map(|(_, h)| h)
}

/// Verify `sig` over `msg` with the key in `spki`, by the algorithm `o` (and its digest, or, for
/// plain rsaEncryption, SHA-256's).
fn verify_raw(spki: &[u8], o: &Oid, msg: &[u8], sig: &[u8]) -> Result<bool, String> {
    let h = alg_hash(o).unwrap_or(Hash::Sha256);
    verify_prehashed(spki, o, h, &h.digest(&[msg]), sig)
}

fn verify_prehashed(spki: &[u8], o: &Oid, hash: Hash, digest: &[u8], sig: &[u8]) -> Result<bool, String> {
    use rsa::pkcs8::DecodePublicKey;
    use rsa::signature::hazmat::PrehashVerifier;
    if *o == oids::RSA_PSS {
        return Err("RSASSA-PSS signatures aren't checked yet".into());
    }
    let info = spki::SubjectPublicKeyInfoRef::from_der(spki).map_err(|e| e.to_string())?;
    let hash = alg_hash(o).unwrap_or(hash);
    if info.algorithm.oid == oids::RSA {
        let pk = rsa::PublicKey::from_public_key_der(spki).map_err(|e| e.to_string())?;
        let Ok(s) = rsa::pkcs1v15::Signature::try_from(sig) else { return Ok(false) };
        let ok = match hash {
            Hash::Sha1 => rsa::pkcs1v15::VerifyingKey::<Sha1>::new(pk).verify_prehash(digest, &s),
            Hash::Sha256 => rsa::pkcs1v15::VerifyingKey::<Sha256>::new(pk).verify_prehash(digest, &s),
            Hash::Sha384 => rsa::pkcs1v15::VerifyingKey::<Sha384>::new(pk).verify_prehash(digest, &s),
            Hash::Sha512 => rsa::pkcs1v15::VerifyingKey::<Sha512>::new(pk).verify_prehash(digest, &s),
        };
        return Ok(ok.is_ok());
    }
    if info.algorithm.oid == oids::EC_PUBLIC_KEY {
        let curve = info.algorithm.parameters.and_then(|p| p.decode_as::<Oid>().ok());
        if curve == Some(oids::P256) {
            let vk = p256::ecdsa::VerifyingKey::from_public_key_der(spki).map_err(|e| e.to_string())?;
            let Ok(s) = p256::ecdsa::Signature::from_der(sig) else { return Ok(false) };
            return Ok(vk.verify_prehash(digest, &s).is_ok());
        }
        if curve == Some(oids::P384) {
            let vk = p384::ecdsa::VerifyingKey::from_public_key_der(spki).map_err(|e| e.to_string())?;
            let Ok(s) = p384::ecdsa::Signature::from_der(sig) else { return Ok(false) };
            return Ok(vk.verify_prehash(digest, &s).is_ok());
        }
        return Err("ECDSA on a curve other than P-256 or P-384".into());
    }
    Err("a key type other than RSA or ECDSA".into())
}

/// A timestamp token's time and whether it's over `signature` and holds up.
pub struct Timestamp {
    pub time: Option<i64>,
    pub authority: Option<String>,
    pub valid: bool,
}

pub fn timestamp(token: &[u8], signature: &[u8]) -> Option<Timestamp> {
    let p = parse(token)?;
    let content = p.content.as_deref()?;
    let tst = x509_tsp::TstInfo::from_der(content).ok()?;
    let imprint = &tst.message_imprint;
    let h = Hash::of_oid(&imprint.hash_algorithm.oid)?;
    let over_signature = imprint.hashed_message.as_bytes() == h.digest(&[signature]).as_slice();
    let time = Some(tst.gen_time.to_unix_duration().as_secs() as i64);
    let valid = over_signature && check(&p, &|h| h.digest(&[content])) == Check::Valid;
    let authority = p.signer.as_ref().map(|c| {
        let (full, cn) = c.subject_name();
        cn.unwrap_or(full)
    });
    Some(Timestamp { time, authority, valid })
}
