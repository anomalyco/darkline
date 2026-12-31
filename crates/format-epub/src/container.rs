//! EPUB/OCF ZIP container access, path normalization, and file sniffing.

use std::io::{Cursor, Read};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use memchr::memmem;
use rustc_hash::{FxHashMap, FxHashSet};
use unicode_normalization::UnicodeNormalization;
use zip::result::ZipError;
use zip::{CompressionMethod, ZipArchive, ZipReadOptions};

use crate::budget::{CancelFn, Limits};
use crate::error::{DrmScheme, Error, Result};
use crate::types::SharedBytes;

const EPUB_MIMETYPE: &[u8] = b"application/epub+zip";
const CONTAINER_MARKER: &[u8] = b"META-INF/container.xml";
const SNIFF_WINDOW: usize = 64 * 1024;

/// A shared byte buffer plus a cursor, implementing the slice view required by
/// `Cursor` without copying the archive.
struct SharedCursor(SharedBytes);

impl AsRef<[u8]> for SharedCursor {
    fn as_ref(&self) -> &[u8] {
        let inner: &dyn AsRef<[u8]> = self.0.as_ref();
        inner.as_ref()
    }
}

type Archive = ZipArchive<Cursor<SharedCursor>>;
type ArchiveGuard<'a> = MutexGuard<'a, Archive>;

/// Metadata for one file entry in a ZIP archive.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntryInfo {
    pub index: usize,
    pub name: String,
    pub compressed_size: u64,
    pub uncompressed_size: u64,
}

/// Read-only ZIP container with normalized entry lookup and resource limits.
pub struct Container {
    archive: Mutex<Archive>,
    entries: Vec<EntryInfo>,
    exact: FxHashMap<String, usize>,
    lower: FxHashMap<String, usize>,
    limits: Limits,
    total_inflated: AtomicU64,
    inflated_seen: Mutex<FxHashSet<usize>>,
}

/// Formats the archive boundary check for a first-entry OCF mimetype.
fn has_stored_mimetype(bytes: &[u8]) -> bool {
    if bytes.len() < 30 {
        return false;
    }
    let method = u16::from_le_bytes([bytes[8], bytes[9]]);
    if method != 0 {
        return false;
    }
    if bytes.len() >= 58 && &bytes[30..38] == b"mimetype" && &bytes[38..58] == EPUB_MIMETYPE {
        return true;
    }
    let name_len = usize::from(u16::from_le_bytes([bytes[26], bytes[27]]));
    let extra_len = usize::from(u16::from_le_bytes([bytes[28], bytes[29]]));
    if name_len != b"mimetype".len() {
        return false;
    }
    let Some(name_end) = 30usize.checked_add(name_len) else {
        return false;
    };
    let Some(data_start) = name_end.checked_add(extra_len) else {
        return false;
    };
    let Some(data_end) = data_start.checked_add(EPUB_MIMETYPE.len()) else {
        return false;
    };
    if data_end > bytes.len() {
        return false;
    }
    &bytes[30..name_end] == b"mimetype" && &bytes[data_start..data_end] == EPUB_MIMETYPE
}

/// Finds the OCF container descriptor in the leading or trailing archive window.
fn contains_container_marker(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(SNIFF_WINDOW)];
    if memmem::find(head, CONTAINER_MARKER).is_some() {
        return true;
    }
    if bytes.len() > SNIFF_WINDOW {
        let tail = &bytes[bytes.len() - SNIFF_WINDOW..];
        if memmem::find(tail, CONTAINER_MARKER).is_some() {
            return true;
        }
    }
    false
}

/// Estimates how likely a byte buffer is an EPUB archive.
///
/// Works on both full files and short (for example, 1024-byte) sniff buffers.
/// Returns 250 for a stored first-entry OCF mimetype, 200 for a ZIP named with
/// the `epub` extension, 180 for a ZIP carrying `META-INF/container.xml` in
/// its head or tail window, and 0 otherwise.
pub fn probe(bytes: &[u8], ext: Option<&str>) -> u8 {
    if bytes.len() < 4 || &bytes[..4] != b"PK\x03\x04" {
        return 0;
    }
    if has_stored_mimetype(bytes) {
        return 250;
    }
    if let Some(ext) = ext
        && ext
            .strip_prefix('.')
            .unwrap_or(ext)
            .eq_ignore_ascii_case("epub")
    {
        return 200;
    }
    if bytes.len() > 64 && contains_container_marker(bytes) {
        return 180;
    }
    0
}

/// Normalizes a ZIP entry name to an NFC, slash-separated relative path.
///
/// Rejects NUL bytes, drive-letter prefixes, absolute paths, parent-directory
/// components, and names that normalize to nothing.
pub fn normalize_zip_path(raw: &str) -> Result<String> {
    if raw.is_empty() {
        return Err(Error::invalid("empty ZIP path"));
    }
    if raw.contains('\0') {
        return Err(Error::invalid("NUL byte in ZIP path"));
    }
    let replaced = raw.replace('\\', "/");
    if replaced.starts_with('/') {
        return Err(Error::invalid("absolute ZIP path"));
    }
    let mut segments: Vec<&str> = Vec::new();
    for segment in replaced.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            return Err(Error::invalid("parent traversal in ZIP path"));
        }
        let bytes = segment.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return Err(Error::invalid("drive letter in ZIP path"));
        }
        segments.push(segment);
    }
    if segments.is_empty() {
        return Err(Error::invalid("empty normalized ZIP path"));
    }
    let joined = segments.join("/");
    Ok(joined.nfc().collect())
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Decodes percent-escaped bytes as UTF-8, leaving `+` and invalid escapes intact.
pub fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    if !bytes.contains(&b'%') {
        return s.to_string();
    }
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(high), Some(low)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            decoded.push((high << 4) | low);
            i += 3;
            continue;
        }
        decoded.push(bytes[i]);
        i += 1;
    }
    match String::from_utf8(decoded) {
        Ok(text) => text,
        Err(err) => String::from_utf8_lossy(err.as_bytes()).into_owned(),
    }
}

fn scheme_end(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let first = *bytes.first()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    for (index, &byte) in bytes.iter().enumerate().skip(1) {
        if byte == b':' {
            return Some(index);
        }
        if !(byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.')) {
            return None;
        }
    }
    None
}

/// Reports whether a link uses an explicit URI scheme or is protocol-relative.
pub fn is_external_uri(href: &str) -> bool {
    let trimmed = href.trim_matches(|c: char| c.is_ascii_whitespace());
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.starts_with("//") {
        return true;
    }
    scheme_end(trimmed).is_some()
}

/// Allows only `http`, `https`, and `mailto` external URI schemes.
#[allow(dead_code)]
pub fn is_safe_external_uri(href: &str) -> bool {
    let trimmed = href.trim_matches(|c: char| c.is_ascii_whitespace());
    let Some(end) = scheme_end(trimmed) else {
        return false;
    };
    if trimmed.bytes().any(|byte| byte < 0x20 || byte == 0x7f) {
        return false;
    }
    let scheme = &trimmed[..end];
    scheme.eq_ignore_ascii_case("http")
        || scheme.eq_ignore_ascii_case("https")
        || scheme.eq_ignore_ascii_case("mailto")
}

/// Resolves a relative href against a container-relative base file path.
///
/// Returns `None` for empty or external references and for paths that escape
/// above the container root. A fragment, when present and non-empty, is
/// percent-decoded once and returned separately.
pub fn resolve_href(base_path: &str, href: &str) -> Option<(String, Option<String>)> {
    let href = href.trim_matches(|c: char| c.is_ascii_whitespace());
    if href.is_empty() || is_external_uri(href) {
        return None;
    }
    let (before_fragment, raw_fragment) = match href.split_once('#') {
        Some((path, fragment)) => (path, Some(fragment)),
        None => (href, None),
    };
    let fragment = raw_fragment
        .map(percent_decode)
        .filter(|fragment| !fragment.is_empty());
    let path_part = before_fragment
        .split_once('?')
        .map_or(before_fragment, |(path, _)| path);
    if path_part.is_empty() {
        return Some((base_path.to_string(), fragment));
    }
    let mut stack: Vec<String> = Vec::new();
    if !path_part.starts_with('/') {
        let mut base_parts: Vec<&str> = base_path
            .split('/')
            .filter(|part| !part.is_empty())
            .collect();
        base_parts.pop();
        for part in base_parts {
            stack.push(part.to_string());
        }
    }
    for raw_segment in path_part.split('/') {
        if raw_segment.is_empty() || raw_segment == "." {
            continue;
        }
        let segment = percent_decode(raw_segment);
        if segment.contains('\0') || segment.contains('/') || segment.contains('\\') {
            return None;
        }
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            stack.pop()?;
        } else {
            stack.push(segment);
        }
    }
    if stack.is_empty() {
        return None;
    }
    let resolved: String = stack.join("/").nfc().collect();
    if resolved.is_empty() {
        return None;
    }
    Some((resolved, fragment))
}

fn check_cancel(cancel: Option<CancelFn<'_>>) -> Result<()> {
    if let Some(is_cancelled) = cancel
        && is_cancelled()
    {
        return Err(Error::Cancelled);
    }
    Ok(())
}

fn map_io_error(err: std::io::Error) -> Error {
    if err.kind() == std::io::ErrorKind::Unsupported {
        Error::unsupported(err.to_string())
    } else {
        Error::invalid(err.to_string())
    }
}

fn map_zip_error(err: ZipError) -> Error {
    match err {
        ZipError::UnsupportedArchive(message) if message == ZipError::PASSWORD_REQUIRED => {
            Error::DrmProtected(DrmScheme::EncryptedContent)
        }
        ZipError::UnsupportedArchive(message) => Error::unsupported(message),
        ZipError::CompressionMethodNotSupported(id) => {
            Error::unsupported(format!("ZIP compression method {id}"))
        }
        ZipError::InvalidPassword => Error::DrmProtected(DrmScheme::EncryptedContent),
        ZipError::Io(err) => map_io_error(err),
        other => Error::invalid(other.to_string()),
    }
}

fn ensure_supported_compression(method: CompressionMethod) -> Result<()> {
    match method {
        CompressionMethod::Stored | CompressionMethod::Deflated => Ok(()),
        _ => Err(Error::unsupported("unsupported ZIP compression method")),
    }
}

impl Container {
    /// Opens an archive from shared bytes under the supplied resource bounds.
    pub fn open(data: SharedBytes, limits: Limits, cancel: Option<CancelFn<'_>>) -> Result<Self> {
        check_cancel(cancel)?;
        let inner: &dyn AsRef<[u8]> = data.as_ref();
        let input_len = inner.as_ref().len() as u64;
        if input_len > limits.max_input_bytes {
            return Err(Error::limit(format!(
                "input size {input_len} exceeds limit {}",
                limits.max_input_bytes
            )));
        }
        let cursor = Cursor::new(SharedCursor(data));
        let archive = ZipArchive::new(cursor).map_err(map_zip_error)?;
        if archive.len() > limits.max_zip_entries {
            return Err(Error::limit(format!(
                "ZIP entry count {} exceeds limit {}",
                archive.len(),
                limits.max_zip_entries
            )));
        }
        let entry_count = archive.len();
        let mut entries = Vec::new();
        let mut exact: FxHashMap<String, usize> = FxHashMap::default();
        let mut lower: FxHashMap<String, usize> = FxHashMap::default();
        for index in 0..entry_count {
            if index & 0xFF == 0 {
                check_cancel(cancel)?;
            }
            let (name, unix_mode, is_dir, is_symlink, compressed_size, uncompressed_size) = {
                let entry = archive.by_index_data(index).map_err(map_zip_error)?;
                let name = entry.name().map_err(map_zip_error)?.into_owned();
                (
                    name,
                    entry.unix_mode(),
                    entry.is_dir(),
                    entry.is_symlink(),
                    entry.compressed_size(),
                    entry.size(),
                )
            };
            let symlink = is_symlink || unix_mode.is_some_and(|mode| (mode & 0o170000) == 0o120000);
            if symlink {
                return Err(Error::invalid(format!(
                    "symbolic link entry in archive: {name}"
                )));
            }
            let directory = is_dir || unix_mode.is_some_and(|mode| (mode & 0o170000) == 0o040000);
            if directory {
                continue;
            }
            let normalized = normalize_zip_path(&name)?;
            let lower_name = normalized.to_lowercase();
            let pos = entries.len();
            entries.push(EntryInfo {
                index,
                name: normalized.clone(),
                compressed_size,
                uncompressed_size,
            });
            exact.entry(normalized).or_insert(pos);
            lower.entry(lower_name).or_insert(pos);
        }
        Ok(Self {
            archive: Mutex::new(archive),
            entries,
            exact,
            lower,
            limits,
            total_inflated: AtomicU64::new(0),
            inflated_seen: Mutex::new(FxHashSet::default()),
        })
    }

    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    #[allow(dead_code)]
    pub fn entries(&self) -> &[EntryInfo] {
        &self.entries
    }

    /// Looks up a file by NFC-normalized path, then case-insensitively.
    pub fn find(&self, path: &str) -> Option<&EntryInfo> {
        if path.contains('\0') || path.split(['/', '\\']).any(|segment| segment == "..") {
            return None;
        }
        let trimmed = path.trim_start_matches('/');
        if trimmed.is_empty() {
            return None;
        }
        let normalized: String = trimmed.nfc().collect();
        let lower_key = normalized.to_lowercase();
        let pos = self
            .exact
            .get(normalized.as_str())
            .or_else(|| self.lower.get(lower_key.as_str()))?;
        self.entries.get(*pos)
    }

    pub fn contains(&self, path: &str) -> bool {
        self.find(path).is_some()
    }

    #[allow(dead_code)]
    pub fn uncompressed_size(&self, path: &str) -> Option<u64> {
        self.find(path).map(|entry| entry.uncompressed_size)
    }

    fn lock_archive(&self) -> Result<ArchiveGuard<'_>> {
        self.archive
            .lock()
            .map_err(|_| Error::invalid("archive lock poisoned"))
    }

    fn is_inflated_seen(&self, index: usize) -> Result<bool> {
        let seen = self
            .inflated_seen
            .lock()
            .map_err(|_| Error::invalid("inflate tracker lock poisoned"))?;
        Ok(seen.contains(&index))
    }

    /// Reads and inflates a complete entry under per-entry, ratio, and total bounds.
    pub fn read_entry(
        &self,
        path: &str,
        max_bytes: u64,
        cancel: Option<CancelFn<'_>>,
    ) -> Result<Vec<u8>> {
        check_cancel(cancel)?;
        let entry = self
            .find(path)
            .ok_or_else(|| Error::invalid(format!("missing ZIP entry: {path}")))?;
        let index = entry.index;
        let cap = max_bytes.min(self.limits.max_entry_bytes);
        let mut archive = self.lock_archive()?;
        let (declared, compressed, encrypted, compression) = {
            let meta = archive.by_index_data(index).map_err(map_zip_error)?;
            (
                meta.size(),
                meta.compressed_size(),
                meta.encrypted(),
                meta.compression(),
            )
        };
        if encrypted {
            return Err(Error::DrmProtected(DrmScheme::EncryptedContent));
        }
        ensure_supported_compression(compression)?;
        if declared > cap {
            return Err(Error::limit(format!(
                "entry {path} uncompressed size {declared} exceeds limit {cap}"
            )));
        }
        let ratio_limit = if compressed > 0 {
            Some(
                compressed
                    .saturating_mul(self.limits.max_inflate_ratio)
                    .saturating_add(4096),
            )
        } else {
            None
        };
        if let Some(limit) = ratio_limit
            && declared > limit
        {
            return Err(Error::limit(format!(
                "entry {path} compression ratio exceeds limit"
            )));
        }
        let max_total = self.limits.max_total_inflated_bytes;
        let already_counted = self.is_inflated_seen(index)?;
        let unique_budget = if already_counted {
            u64::MAX
        } else {
            max_total.saturating_sub(self.total_inflated.load(Ordering::Acquire))
        };
        if !already_counted && declared > unique_budget {
            return Err(Error::limit("total inflated size exceeds limit"));
        }
        let mut file = archive
            .by_index_with_options(
                index,
                ZipReadOptions::new().override_uncompressed_size(u64::MAX),
            )
            .map_err(map_zip_error)?;
        let mut out = Vec::new();
        let reserve = declared.min(cap).min(1024 * 1024) as usize;
        if reserve > 0 {
            out.try_reserve(reserve)
                .map_err(|_| Error::limit("out of memory reserving entry buffer"))?;
        }
        let mut buffer = [0u8; 64 * 1024];
        let mut total: u64 = 0;
        loop {
            check_cancel(cancel)?;
            let read = match file.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => n,
                Err(err) => return Err(map_io_error(err)),
            };
            total = total
                .checked_add(read as u64)
                .ok_or_else(|| Error::limit("entry size overflow"))?;
            if total > cap {
                return Err(Error::limit(format!(
                    "entry {path} exceeds byte limit while inflating"
                )));
            }
            if let Some(limit) = ratio_limit
                && total > limit
            {
                return Err(Error::limit(format!(
                    "entry {path} compression ratio exceeded while inflating"
                )));
            }
            if !already_counted && total > unique_budget {
                return Err(Error::limit("total inflated size exceeds limit"));
            }
            out.try_reserve(read)
                .map_err(|_| Error::limit("out of memory growing entry buffer"))?;
            out.extend_from_slice(&buffer[..read]);
        }
        let mut seen = self
            .inflated_seen
            .lock()
            .map_err(|_| Error::invalid("inflate tracker lock poisoned"))?;
        if seen.insert(index) {
            let previous = self.total_inflated.fetch_add(total, Ordering::AcqRel);
            if previous > max_total.saturating_sub(total) {
                self.total_inflated.fetch_sub(total, Ordering::AcqRel);
                seen.remove(&index);
                return Err(Error::limit("total inflated size exceeds limit"));
            }
        }
        Ok(out)
    }

    /// Reads at most `max_bytes` from the beginning of an entry without inflating the rest.
    pub fn read_head(&self, path: &str, max_bytes: usize) -> Result<Vec<u8>> {
        let entry = self
            .find(path)
            .ok_or_else(|| Error::invalid(format!("missing ZIP entry: {path}")))?;
        let index = entry.index;
        let declared = entry.uncompressed_size;
        let cap = (max_bytes as u64).min(self.limits.max_entry_bytes);
        let mut archive = self.lock_archive()?;
        let compression = {
            let meta = archive.by_index_data(index).map_err(map_zip_error)?;
            if meta.encrypted() {
                return Err(Error::DrmProtected(DrmScheme::EncryptedContent));
            }
            meta.compression()
        };
        ensure_supported_compression(compression)?;
        if cap == 0 {
            return Ok(Vec::new());
        }
        let mut file = archive
            .by_index_with_options(
                index,
                ZipReadOptions::new().override_uncompressed_size(u64::MAX),
            )
            .map_err(map_zip_error)?;
        let mut out = Vec::new();
        let reserve = declared.min(cap).min(64 * 1024) as usize;
        if reserve > 0 {
            out.try_reserve(reserve)
                .map_err(|_| Error::limit("out of memory reserving head buffer"))?;
        }
        let mut buffer = [0u8; 16 * 1024];
        while (out.len() as u64) < cap {
            let remaining = cap - out.len() as u64;
            let want = remaining.min(buffer.len() as u64) as usize;
            let read = match file.read(&mut buffer[..want]) {
                Ok(0) => break,
                Ok(n) => n,
                Err(err) => return Err(map_io_error(err)),
            };
            out.try_reserve(read)
                .map_err(|_| Error::limit("out of memory growing head buffer"))?;
            out.extend_from_slice(&buffer[..read]);
        }
        Ok(out)
    }
}
