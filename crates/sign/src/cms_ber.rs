//! CMS SignedData decoding for detached signatures and timestamps.
//!
//! The outer envelope and containers may use BER indefinite lengths. Signed
//! attributes and embedded certificates stay strictly DER, matching the bytes
//! that are signed or bound to the signature.
use super::{Oid, Result, detached::*};
use cms::{
    cert::CertificateChoices,
    content_info::{CmsVersion, ContentInfo},
    revocation::{RevocationInfoChoice, RevocationInfoChoices},
    signed_data::{
        CertificateSet, DigestAlgorithmIdentifiers, EncapsulatedContentInfo, SignedData, SignerIdentifier, SignerInfo, SignerInfos,
    },
};
use der::{
    Any, Decode, DecodeValue, Encode, EncodingRules, FixedTag, Header, IsConstructed, Reader, SliceReader, Tag, TagNumber, Tagged,
    asn1::{ContextSpecific, OctetString, SetOfVec},
};
use x509_cert::{
    Certificate,
    attr::{Attribute, Attributes},
    spki::AlgorithmIdentifierOwned,
};

struct RawConstructed<'a>(&'a [u8]);

impl<'a> DecodeValue<'a> for RawConstructed<'a> {
    type Error = der::Error;

    fn decode_value<R: Reader<'a>>(reader: &mut R, header: Header) -> der::Result<Self> {
        if !header.is_constructed() {
            return Err(reader.error(header.tag().non_canonical_error()));
        }
        Ok(Self(reader.read_slice(header.length())?))
    }
}

impl IsConstructed for RawConstructed<'_> {
    const CONSTRUCTED: bool = true;
}

struct RawSet<'a>(&'a [u8]);

impl<'a> DecodeValue<'a> for RawSet<'a> {
    type Error = der::Error;

    fn decode_value<R: Reader<'a>>(reader: &mut R, header: Header) -> der::Result<Self> {
        if !header.is_constructed() {
            return Err(reader.error(header.tag().non_canonical_error()));
        }
        Ok(Self(reader.read_slice(header.length())?))
    }
}

impl FixedTag for RawSet<'_> {
    const TAG: Tag = Tag::Set;
}

struct RawSeq<'a>(&'a [u8]);

impl<'a> DecodeValue<'a> for RawSeq<'a> {
    type Error = der::Error;

    fn decode_value<R: Reader<'a>>(reader: &mut R, header: Header) -> der::Result<Self> {
        if !header.is_constructed() {
            return Err(reader.error(header.tag().non_canonical_error()));
        }
        Ok(Self(reader.read_slice(header.length())?))
    }
}

impl FixedTag for RawSeq<'_> {
    const TAG: Tag = Tag::Sequence;
}

fn decode_der<'a, T>(sir: &mut SliceReader<'a>, bytes: &'a [u8]) -> Result<T>
where
    T: Decode<'a, Error = der::Error> + Encode,
{
    let start = usize::try_from(sir.position())?;
    let mut der_reader = SliceReader::new(&bytes[start..])?;
    let value = T::decode(&mut der_reader)?;
    let consumed = der_reader.position();
    let used = usize::try_from(consumed)?;
    if &bytes[start..start + used] != value.to_der()?.as_slice() {
        return Err("noncanonical CMS signer information".into());
    }
    sir.drain(consumed)?;
    Ok(value)
}

fn decode_econtent_octet_string(body: &[u8]) -> Result<Any> {
    let mut ber = SliceReader::new_with_encoding_rules(body, EncodingRules::Ber)?;
    let header = Header::peek(&ber)?;
    if header.tag() != Tag::OctetString {
        return Err(ber.error(header.tag().unexpected_error(Some(Tag::OctetString))).into());
    }
    if !header.is_constructed() {
        let mut der = SliceReader::new(body)?;
        let octets = OctetString::decode(&mut der)?;
        der.finish()?;
        return Ok(Any::encode_from(&octets)?);
    }
    // Tag::OctetString is a one-octet tag; 0x80 is the only indefinite length form.
    if body.get(1) != Some(&0x80) {
        return Err(ber.error(header.tag().non_canonical_error()).into());
    }
    let outer = Any::decode(&mut ber)?;
    ber.finish()?;
    let chunks = outer.value();
    let mut cr = SliceReader::new_with_encoding_rules(chunks, EncodingRules::Ber)?;
    let mut assembled = Vec::with_capacity(chunks.len());
    while !cr.is_finished() {
        let chunk = Header::decode(&mut cr)?;
        if chunk.tag() != Tag::OctetString || chunk.is_constructed() {
            return Err(cr.error(chunk.tag().non_canonical_error()).into());
        }
        assembled.extend_from_slice(cr.read_slice(chunk.length())?);
    }
    cr.finish()?;
    let octets = OctetString::new(assembled)?;
    Ok(Any::encode_from(&octets)?)
}

pub(crate) fn decode_cms(cms: &[u8], allow_zero_padding: bool) -> Result<SignedData> {
    let mut reader = SliceReader::new_with_encoding_rules(cms, EncodingRules::Ber)?;
    let token = ContentInfo::decode(&mut reader)?;
    let padding = &cms[usize::try_from(reader.position())?..];
    if allow_zero_padding {
        if padding.iter().any(|&byte| byte != 0) {
            return Err("unexpected data after CMS signature".into());
        }
    } else if !padding.is_empty() {
        return Err("unexpected trailing data in CMS".into());
    }
    if token.content_type != SIGNED_DATA {
        return Err("expected CMS signed data".into());
    }
    if token.content.tag() != Tag::Sequence {
        return Err("expected CMS signed data".into());
    }

    let body = token.content.value();
    let mut r = SliceReader::new_with_encoding_rules(body, EncodingRules::Ber)?;
    let version: CmsVersion = r.decode()?;
    let digest_algorithms: DigestAlgorithmIdentifiers = r.decode()?;
    let encap_content_info: EncapsulatedContentInfo = r.sequence(|er| -> Result<_> {
        let econtent_type: Oid = er.decode()?;
        let econtent = if er.is_finished() {
            None
        } else {
            let raw = ContextSpecific::<RawConstructed<'_>>::decode_implicit(er, TagNumber(0))?
                .ok_or("missing CMS encapsulated content")?;
            Some(decode_econtent_octet_string(raw.value.0)?)
        };
        Ok(EncapsulatedContentInfo { econtent_type, econtent })
    })?;

    let certificates = match ContextSpecific::<RawConstructed<'_>>::decode_implicit(&mut r, TagNumber(0))? {
        Some(raw) => {
            let certs_body = raw.value.0;
            let mut cr = SliceReader::new_with_encoding_rules(certs_body, EncodingRules::Ber)?;
            let mut certs = Vec::new();
            while !cr.is_finished() {
                if Tag::peek(&cr)? == Tag::Sequence {
                    // Embedded X.509 certificates are decoded strictly as DER.
                    let start = usize::try_from(cr.position())?;
                    let mut der_reader = SliceReader::new(&certs_body[start..])?;
                    let cert = Certificate::decode(&mut der_reader)?;
                    cr.drain(der_reader.position())?;
                    certs.push(CertificateChoices::Certificate(cert));
                } else {
                    certs.push(CertificateChoices::decode(&mut cr)?);
                }
            }
            cr.finish()?;
            Some(CertificateSet::try_from(certs)?)
        }
        None => None,
    };

    let crls = match ContextSpecific::<RawConstructed<'_>>::decode_implicit(&mut r, TagNumber(1))? {
        Some(raw) => {
            let mut cr = SliceReader::new_with_encoding_rules(raw.value.0, EncodingRules::Ber)?;
            let mut choices = Vec::new();
            while !cr.is_finished() {
                choices.push(RevocationInfoChoice::decode(&mut cr)?);
            }
            cr.finish()?;
            Some(RevocationInfoChoices(SetOfVec::try_from(choices)?))
        }
        None => None,
    };

    let raw_signers = r.decode::<RawSet<'_>>()?;
    let mut sr = SliceReader::new_with_encoding_rules(raw_signers.0, EncodingRules::Ber)?;
    let mut signer_infos = Vec::new();
    while !sr.is_finished() {
        let raw_si = sr.decode::<RawSeq<'_>>()?;
        let si_bytes = raw_si.0;
        let mut sir = SliceReader::new_with_encoding_rules(si_bytes, EncodingRules::Ber)?;
        let version: CmsVersion = decode_der(&mut sir, si_bytes)?;
        let sid: SignerIdentifier = decode_der(&mut sir, si_bytes)?;
        let digest_alg: AlgorithmIdentifierOwned = decode_der(&mut sir, si_bytes)?;
        let signed_attrs = {
            let start = usize::try_from(sir.position())?;
            let tail = &si_bytes[start..];
            let mut der_reader = SliceReader::new(tail)?;
            let attrs = ContextSpecific::<Attributes>::decode_implicit(&mut der_reader, TagNumber(0))?;
            if let Some(attrs) = attrs {
                let consumed = der_reader.position();
                let used = usize::try_from(consumed)?;
                if &tail[..used] != attrs.to_der()?.as_slice() {
                    return Err("noncanonical CMS signer information".into());
                }
                sir.drain(consumed)?;
                Some(attrs.value)
            } else {
                None
            }
        };
        let signature_algorithm: AlgorithmIdentifierOwned = decode_der(&mut sir, si_bytes)?;
        let signature: OctetString = decode_der(&mut sir, si_bytes)?;
        let unsigned_attrs = if !sir.is_finished() {
            let raw = ContextSpecific::<RawConstructed<'_>>::decode_implicit(&mut sir, TagNumber(1))?
                .ok_or("unexpected CMS signer information")?;
            let mut ur = SliceReader::new_with_encoding_rules(raw.value.0, EncodingRules::Ber)?;
            let mut attrs = Vec::new();
            while !ur.is_finished() {
                attrs.push(Attribute::decode(&mut ur)?);
            }
            ur.finish()?;
            Some(Attributes::try_from(attrs)?)
        } else {
            None
        };
        sir.finish()?;
        signer_infos.push(SignerInfo {
            version,
            sid,
            digest_alg,
            signed_attrs,
            signature_algorithm,
            signature,
            unsigned_attrs,
        });
    }
    sr.finish()?;
    r.finish()?;

    let data = SignedData {
        version,
        digest_algorithms,
        encap_content_info,
        certificates,
        crls,
        signer_infos: SignerInfos::try_from(signer_infos)?,
    };
    for signer in data.signer_infos.0.iter() {
        if !data.digest_algorithms.iter().any(|alg| alg.oid == signer.digest_alg.oid) {
            return Err("missing CMS digest algorithm".into());
        }
    }
    Ok(data)
}
