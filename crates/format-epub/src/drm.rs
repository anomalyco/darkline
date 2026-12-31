//! Detection of content encryption and font obfuscation metadata.

use roxmltree::Document;
use rustc_hash::FxHashMap;
use sha1::{Digest, Sha1};
use unicode_normalization::UnicodeNormalization;

use crate::budget::CancelFn;
use crate::container::{Container, is_external_uri, resolve_href};
use crate::error::{DrmScheme, Error, Result};

/// Font obfuscation scheme recorded in `META-INF/encryption.xml`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontObfuscation {
    Idpf,
    LegacyUuid,
}

/// Summary of DRM-related metadata discovered in container `META-INF` files.
#[derive(Clone, Debug, Default)]
pub struct EncryptionInfo {
    pub obfuscated_fonts: FxHashMap<String, FontObfuscation>,
    pub encrypted_entries: Vec<(String, String)>,
    pub has_lcp_license: bool,
    pub has_sinf: bool,
    pub has_rights_key: bool,
    pub has_weak_rights: bool,
}

pub const IDPF_OBFUSCATION: &str = "http://www.idpf.org/2008/embedding";
pub const LEGACY_UUID_OBFUSCATION: &str = "http://ns.adobe.com/pdf/enc#RC";

const RIGHTS_ENVELOPE_URI: &str = "http://ns.adobe.com/adept";
const LCP_ENCRYPTED_CONTENT_KEY: &str = "http://readium.org/2014/01/lcp#EncryptedContentKey";

fn check_cancel(cancel: Option<CancelFn<'_>>) -> Result<()> {
    if let Some(is_cancelled) = cancel
        && is_cancelled()
    {
        return Err(Error::Cancelled);
    }
    Ok(())
}

fn decode_xml(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        let units: Vec<u16> = bytes[2..]
            .as_chunks::<2>().0.iter()
            .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let units: Vec<u16> = bytes[2..]
            .as_chunks::<2>().0.iter()
            .map(|chunk| u16::from_be_bytes([chunk[0], chunk[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    let text = String::from_utf8_lossy(bytes);
    text.trim_start_matches('\u{feff}').to_string()
}

fn parse_xml(text: &str) -> std::result::Result<Document<'_>, roxmltree::Error> {
    let options = roxmltree::ParsingOptions {
        allow_dtd: false,
        nodes_limit: 16_384,
        ..Default::default()
    };
    Document::parse_with_options(text, options)
}

fn read_optional(
    container: &Container,
    path: &str,
    cancel: Option<CancelFn<'_>>,
) -> Result<Option<Vec<u8>>> {
    if container.find(path).is_none() {
        return Ok(None);
    }
    let max_bytes = container.limits().max_entry_bytes;
    Ok(Some(container.read_entry(path, max_bytes, cancel)?))
}

fn resolve_cipher_uri(container: &Container, opf_dir: &str, raw: &str) -> Option<String> {
    let raw = raw.trim_matches(|c: char| c.is_ascii_whitespace());
    if raw.is_empty() || is_external_uri(raw) {
        return None;
    }
    let root = resolve_href("", raw).map(|(path, _)| path);
    let opf_dir = opf_dir.trim_matches('/');
    let opf_base = if opf_dir.is_empty() {
        "_".to_string()
    } else {
        format!("{opf_dir}/_")
    };
    let relative = resolve_href(&opf_base, raw).map(|(path, _)| path);
    if root.as_ref().is_some_and(|path| container.contains(path)) {
        return root;
    }
    if relative
        .as_ref()
        .is_some_and(|path| container.contains(path))
    {
        return relative;
    }
    root.or(relative)
}

fn path_key(path: &str) -> String {
    path.trim_start_matches('/')
        .nfc()
        .collect::<String>()
        .to_lowercase()
}

fn algorithm_scheme(algorithm: &str, has_lcp: bool, has_sinf: bool) -> DrmScheme {
    let lower = algorithm.to_ascii_lowercase();
    if has_lcp || lower.contains("aes256-cbc") || lower.contains("lcp") {
        DrmScheme::Lcp
    } else if has_sinf || lower.contains("itunes.apple.com") {
        DrmScheme::Sinf
    } else if lower.contains("aes128-cbc") || lower.contains(RIGHTS_ENVELOPE_URI) {
        DrmScheme::Aes128Rights
    } else {
        DrmScheme::EncryptedContent
    }
}

fn is_font_obfuscation_algorithm(algorithm: &str) -> bool {
    let algorithm = algorithm.trim();
    algorithm == IDPF_OBFUSCATION || algorithm == LEGACY_UUID_OBFUSCATION
}

fn path_extension(path: &str) -> String {
    path.trim_end_matches('/')
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn is_font_resource_path(path: &str) -> bool {
    matches!(
        path_extension(path).as_str(),
        "ttf" | "otf" | "ttc" | "woff" | "woff2"
    )
}

fn is_content_or_image_resource(path: &str) -> bool {
    matches!(
        path_extension(path).as_str(),
        "xhtml"
            | "xht"
            | "html"
            | "htm"
            | "xml"
            | "css"
            | "svg"
            | "svgz"
            | "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "bmp"
            | "tif"
            | "tiff"
            | "avif"
            | "mp3"
            | "mp4"
            | "m4a"
            | "m4v"
            | "ogg"
            | "oga"
            | "ogv"
            | "webm"
            | "wav"
            | "aac"
    )
}

fn looks_utf16(bytes: &[u8]) -> bool {
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        return true;
    }
    if bytes.len() >= 4 {
        let even_slots = bytes.len().div_ceil(2);
        let odd_slots = bytes.len() / 2;
        let even_zeros = bytes.iter().step_by(2).filter(|&&byte| byte == 0).count();
        let odd_zeros = bytes
            .iter()
            .skip(1)
            .step_by(2)
            .filter(|&&byte| byte == 0)
            .count();
        if even_slots > 0 && even_zeros * 2 >= even_slots {
            return true;
        }
        if odd_slots > 0 && odd_zeros * 2 >= odd_slots {
            return true;
        }
    }
    false
}

fn is_nonprintable(byte: u8) -> bool {
    byte >= 0x80 || (byte < 0x20 && !matches!(byte, b'\t' | b'\n' | b'\r')) || byte == 0x7f
}

fn looks_like_ciphertext(head: &[u8]) -> bool {
    if head.is_empty() {
        return false;
    }
    if head.contains(&0) && !looks_utf16(head) {
        return true;
    }
    if std::str::from_utf8(head).is_err() && !head.contains(&b'<') {
        let nonprintable = head.iter().filter(|&&byte| is_nonprintable(byte)).count();
        return nonprintable * 5 > head.len();
    }
    false
}

fn scheme_from_flags(info: &EncryptionInfo) -> DrmScheme {
    if info.has_lcp_license {
        DrmScheme::Lcp
    } else if info.has_sinf {
        DrmScheme::Sinf
    } else if info.has_rights_key || info.has_weak_rights {
        DrmScheme::Aes128Rights
    } else {
        DrmScheme::EncryptedContent
    }
}

/// Inspects the container's `META-INF` metadata without treating font obfuscation
/// or unrelated metadata files alone as content DRM.
pub fn inspect(
    container: &Container,
    opf_dir: &str,
    cancel: Option<CancelFn<'_>>,
) -> Result<EncryptionInfo> {
    check_cancel(cancel)?;
    let mut info = EncryptionInfo::default();
    let mut has_lcp_retrieval = false;

    if let Some(bytes) = read_optional(container, "META-INF/encryption.xml", cancel)? {
        check_cancel(cancel)?;
        let text = decode_xml(&bytes);
        let doc = parse_xml(&text)
            .map_err(|err| Error::invalid(format!("invalid META-INF/encryption.xml: {err}")))?;
        for node in doc.descendants() {
            if !node.is_element() || node.tag_name().name() != "EncryptedData" {
                continue;
            }
            check_cancel(cancel)?;
            let algorithm = node
                .descendants()
                .find(|n| n.is_element() && n.tag_name().name() == "EncryptionMethod")
                .and_then(|n| n.attribute("Algorithm"))
                .unwrap_or("")
                .trim()
                .to_string();
            let lcp_retrieval = node.descendants().any(|n| {
                n.is_element()
                    && n.tag_name().name() == "RetrievalMethod"
                    && n.attribute("Type")
                        .is_some_and(|value| value.trim() == LCP_ENCRYPTED_CONTENT_KEY)
            });
            if lcp_retrieval {
                has_lcp_retrieval = true;
            }
            let uri = node
                .descendants()
                .find(|n| n.is_element() && n.tag_name().name() == "CipherReference")
                .and_then(|n| n.attribute("URI"));
            let Some(uri) = uri else {
                continue;
            };
            let Some(resolved) = resolve_cipher_uri(container, opf_dir, uri) else {
                continue;
            };
            if algorithm == IDPF_OBFUSCATION {
                info.obfuscated_fonts
                    .entry(resolved.clone())
                    .or_insert(FontObfuscation::Idpf);
            } else if algorithm == LEGACY_UUID_OBFUSCATION {
                info.obfuscated_fonts
                    .entry(resolved.clone())
                    .or_insert(FontObfuscation::LegacyUuid);
            }
            info.encrypted_entries.push((resolved, algorithm));
        }
    }

    info.has_lcp_license = has_lcp_retrieval || container.contains("META-INF/license.lcpl");

    if let Some(bytes) = read_optional(container, "META-INF/sinf.xml", cancel)? {
        let text = decode_xml(&bytes);
        match parse_xml(&text) {
            Ok(doc) => {
                info.has_sinf = doc.descendants().any(|node| {
                    node.is_element() && matches!(node.tag_name().name(), "sinf" | "sData")
                });
            }
            Err(_) => {
                info.has_sinf = text.contains("sinf") || text.contains("sData");
            }
        }
    }

    if let Some(bytes) = read_optional(container, "META-INF/rights.xml", cancel)? {
        let text = decode_xml(&bytes);
        let mut strong = text.contains(RIGHTS_ENVELOPE_URI);
        let mut kdrm = false;
        match parse_xml(&text) {
            Ok(doc) => {
                for node in doc.descendants() {
                    if !node.is_element() {
                        continue;
                    }
                    match node.tag_name().name() {
                        "encryptedKey" => {
                            let content: String = node
                                .descendants()
                                .filter(|n| n.is_text())
                                .filter_map(|n| n.text())
                                .collect();
                            let base64_len = content
                                .bytes()
                                .filter(|byte| !byte.is_ascii_whitespace())
                                .count();
                            if base64_len >= 64 {
                                strong = true;
                            }
                        }
                        "kdrm" => kdrm = true,
                        _ => {}
                    }
                }
            }
            Err(_) => {
                kdrm = text.contains("kdrm");
            }
        }
        info.has_rights_key = strong;
        info.has_weak_rights = kdrm && !strong;
    }

    Ok(info)
}

impl EncryptionInfo {
    /// Rejects spine resources that are encrypted with DRM while allowing plaintext
    /// books, font-only obfuscation, and harmless metadata files.
    pub fn check_spine_drm(
        &self,
        container: &Container,
        spine_paths: &[&str],
        is_font_path: impl Fn(&str) -> bool,
    ) -> Result<()> {
        let spines: Vec<(String, &str)> = spine_paths
            .iter()
            .map(|&path| (path_key(path), path))
            .collect();
        for (uri, algorithm) in &self.encrypted_entries {
            let uri_key = path_key(uri);
            let obfuscated = is_font_obfuscation_algorithm(algorithm);
            let uri_is_font = is_font_path(uri) || is_font_resource_path(uri);
            let mut spine_match: Option<&str> = None;
            for (spine_key, spine) in &spines {
                if *spine_key == uri_key {
                    spine_match = Some(spine);
                    break;
                }
            }
            if let Some(spine) = spine_match {
                if obfuscated && (is_font_path(spine) || is_font_resource_path(spine)) {
                    continue;
                }
                return Err(Error::DrmProtected(algorithm_scheme(
                    algorithm,
                    self.has_lcp_license,
                    self.has_sinf,
                )));
            }
            if !obfuscated && !uri_is_font && is_content_or_image_resource(uri) {
                return Err(Error::DrmProtected(algorithm_scheme(
                    algorithm,
                    self.has_lcp_license,
                    self.has_sinf,
                )));
            }
        }

        let should_probe =
            self.has_weak_rights || self.has_rights_key || self.has_lcp_license || self.has_sinf;
        if should_probe {
            let scheme = scheme_from_flags(self);
            for spine in spine_paths.iter().take(16) {
                let head = match container.read_head(spine, 256) {
                    Ok(head) => head,
                    Err(Error::DrmProtected(scheme)) => return Err(Error::DrmProtected(scheme)),
                    Err(_) => continue,
                };
                if crate::image::probe_dimensions(&head).is_some() {
                    continue;
                }
                if looks_like_ciphertext(&head) {
                    return Err(Error::DrmProtected(scheme));
                }
            }
        }

        Ok(())
    }

    /// XOR-deobfuscates font bytes with the first candidate key matching a font signature.
    pub fn deobfuscate_font(
        &self,
        path: &str,
        bytes: &mut [u8],
        unique_id: Option<&str>,
        all_ids: &[String],
    ) {
        let Some(scheme) = self.font_scheme(path) else {
            return;
        };
        if has_font_magic(bytes) {
            return;
        }
        match scheme {
            FontObfuscation::Idpf => deobfuscate_idpf(bytes, unique_id, all_ids),
            FontObfuscation::LegacyUuid => deobfuscate_legacy_uuid(bytes, unique_id, all_ids),
        }
    }

    fn font_scheme(&self, path: &str) -> Option<FontObfuscation> {
        if let Some(&scheme) = self.obfuscated_fonts.get(path) {
            return Some(scheme);
        }
        let lower = path.to_lowercase();
        self.obfuscated_fonts
            .iter()
            .find_map(|(key, &scheme)| (key.to_lowercase() == lower).then_some(scheme))
    }
}

fn key_matches_magic(bytes: &[u8], key: &[u8]) -> bool {
    if bytes.len() < 4 || key.is_empty() {
        return false;
    }
    let mut probe = [0u8; 4];
    for (index, slot) in probe.iter_mut().enumerate() {
        *slot = bytes[index] ^ key[index % key.len()];
    }
    has_font_magic(&probe)
}

fn xor_cyclic(bytes: &mut [u8], key: &[u8], max_prefix: usize) {
    if key.is_empty() {
        return;
    }
    let limit = bytes.len().min(max_prefix);
    for (index, byte) in bytes[..limit].iter_mut().enumerate() {
        *byte ^= key[index % key.len()];
    }
}

fn idpf_key(identifier: &str) -> [u8; 20] {
    let mut hasher = Sha1::new();
    let cleaned: Vec<u8> = identifier
        .bytes()
        .filter(|byte| !matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))
        .collect();
    hasher.update(cleaned);
    let digest = hasher.finalize();
    let mut key = [0u8; 20];
    for (slot, &byte) in key.iter_mut().zip(digest.as_slice()) {
        *slot = byte;
    }
    key
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn legacy_uuid_key(identifier: &str) -> Option<[u8; 16]> {
    let filtered: String = identifier
        .chars()
        .filter(|ch| !ch.is_ascii_whitespace() && !matches!(ch, '{' | '}' | '-'))
        .collect();
    let rest = match filtered.get(..9) {
        Some(prefix) if prefix.eq_ignore_ascii_case("urn:uuid:") => &filtered[9..],
        _ => filtered.as_str(),
    };
    if rest.len() != 32 || !rest.is_ascii() {
        return None;
    }
    let bytes = rest.as_bytes();
    let mut key = [0u8; 16];
    for index in 0..16 {
        let high = hex_digit(bytes[index * 2])?;
        let low = hex_digit(bytes[index * 2 + 1])?;
        key[index] = (high << 4) | low;
    }
    Some(key)
}

fn deobfuscate_idpf(bytes: &mut [u8], unique_id: Option<&str>, all_ids: &[String]) {
    let primary = unique_id.map(idpf_key);
    let mut candidates: Vec<[u8; 20]> = Vec::new();
    if let Some(key) = primary {
        candidates.push(key);
    }
    for identifier in all_ids {
        let key = idpf_key(identifier);
        if !candidates.contains(&key) {
            candidates.push(key);
        }
    }
    for key in &candidates {
        if key_matches_magic(bytes, key) {
            xor_cyclic(bytes, key, 1040);
            return;
        }
    }
    if let Some(key) = primary {
        xor_cyclic(bytes, &key, 1040);
    }
}

fn deobfuscate_legacy_uuid(bytes: &mut [u8], unique_id: Option<&str>, all_ids: &[String]) {
    let primary = unique_id.and_then(legacy_uuid_key);
    let mut candidates: Vec<[u8; 16]> = Vec::new();
    if let Some(key) = primary {
        candidates.push(key);
    }
    for identifier in all_ids {
        let Some(key) = legacy_uuid_key(identifier) else {
            continue;
        };
        if !candidates.contains(&key) {
            candidates.push(key);
        }
    }
    for key in &candidates {
        if key_matches_magic(bytes, key) {
            xor_cyclic(bytes, key, 1024);
            return;
        }
    }
    if let Some(key) = primary {
        xor_cyclic(bytes, &key, 1024);
    }
}

/// Reports whether a buffer starts with a known OpenType, TrueType, collection,
/// or WOFF signature.
pub fn has_font_magic(bytes: &[u8]) -> bool {
    if bytes.len() < 4 {
        return false;
    }
    let tag = &bytes[..4];
    tag == [0u8, 1, 0, 0]
        || tag == b"OTTO"
        || tag == b"true"
        || tag == b"ttcf"
        || tag == b"wOFF"
        || tag == b"wOF2"
}
