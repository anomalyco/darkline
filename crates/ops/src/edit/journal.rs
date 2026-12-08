//! The recovery journal: a document's unsaved edits,
//! the operations undo replays, in a small file, so a crash or a kill loses none of them.
//!
//! A journal names the file the edits apply to by its identity (path, size, modified time and a
//! hash of its first and last 64 KiB), and the other documents pages came from. It is written
//! whole each time (`durable::write`: a temporary file, synced, renamed over the last one) behind
//! a checksum, so one read back is always complete. Restoring opens the file as it is and replays
//! the operations into a fresh history: they can be reviewed, undone or saved, and the file
//! itself is never written until they are.

use super::EditDoc;
use super::ops::Op;
use super::sign::Ink;
use crate::pdf::Source;
use crate::util::Bytes;
use reader_core::{Error, ErrorKind, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The first line's tag (the format's name and version).
const MAGIC: &str = "reader.journal/1";
/// What a journal file's name ends with.
pub const EXT: &str = "journal";

/// Which file, exactly.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub path: PathBuf,
    pub size: u64,
    /// Modified time, nanoseconds since 1970 (0 when unknown).
    pub mtime: i128,
    /// SHA-256 (hex) of the size and the first and last 64 KiB.
    pub hash: String,
}

impl Identity {
    /// The file at `path` as it is on disk now.
    pub fn of(path: &Path) -> std::io::Result<Identity> {
        let bytes = Bytes::open(path).map_err(|e| std::io::Error::other(e.to_string()))?;
        Ok(Identity::from_bytes(path, bytes.as_ref(), mtime(path)))
    }

    /// The file `path` whose content is `data` (as it was opened).
    pub fn from_bytes(path: &Path, data: &[u8], mtime: i128) -> Identity {
        let n = data.len().min(64 << 10);
        let mut h = Sha256::new();
        h.update((data.len() as u64).to_le_bytes());
        h.update(&data[..n]);
        h.update(&data[data.len() - n..]);
        Identity { path: path.to_path_buf(), size: data.len() as u64, mtime, hash: hex(&h.finalize()[..16]) }
    }
}

fn mtime(path: &Path) -> i128 {
    std::fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos() as i128)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A document pages came from, after the first (inserted from a file, or a blank page made in
/// memory).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Extra {
    File(Identity),
    Bytes(#[serde(with = "crate::util::b64")] Vec<u8>),
}

/// One operation, with what serde leaves out of it: an imported signature's PNG.
#[derive(Serialize, Deserialize)]
struct Entry {
    op: Op,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    png: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Journal {
    pub file: Identity,
    pub sources: Vec<Extra>,
    #[serde(serialize_with = "ser_ops", deserialize_with = "de_ops")]
    pub ops: Vec<Op>,
    /// When it was written, seconds since 1970.
    pub written: u64,
    /// The process that wrote it (one still running is another window's, not a crash's).
    pub pid: u32,
    /// The file the edits belong to, when it isn't `file.path`: a save wrote the document to
    /// another file, or over it whole, so the bytes the operations replay on are kept there or
    /// beside this journal (`remove`). None: the file at `file.path` is the document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    /// The file still begins with the document as opened, for this many bytes: the base is their
    /// beginning (a save appended its update). None: `file` is the base whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appended: Option<u64>,
    /// The document's file as it was left, when `path` is some: what a restore checks is still
    /// there (the base itself is ours, a copy or the file from before a save).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk: Option<Identity>,
}

fn ser_ops<S: serde::Serializer>(ops: &[Op], s: S) -> std::result::Result<S::Ok, S::Error> {
    use serde::ser::SerializeSeq;
    let mut seq = s.serialize_seq(Some(ops.len()))?;
    for op in ops {
        let png = match op {
            Op::AddSignature { sig, .. } => match &sig.ink {
                Ink::Image { png } => Some(crate::util::b64::encode(png)),
                _ => None,
            },
            Op::AddStamp { look: super::stamps::Look::Image { png, .. }, .. } => Some(crate::util::b64::encode(png)),
            _ => None,
        };
        seq.serialize_element(&Entry { op: op.clone(), png })?;
    }
    seq.end()
}

fn de_ops<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Vec<Op>, D::Error> {
    let entries = Vec::<Entry>::deserialize(d)?;
    entries
        .into_iter()
        .map(|mut e| {
            if let (Some(p), Op::AddSignature { sig, .. }) = (&e.png, &mut e.op)
                && let Ink::Image { png } = &mut sig.ink
            {
                *png = crate::util::b64::decode(p).ok_or_else(|| serde::de::Error::custom("a signature's image isn't base64"))?;
            }
            if let (Some(p), Op::AddStamp { look: super::stamps::Look::Image { png, .. }, .. }) = (&e.png, &mut e.op) {
                *png = crate::util::b64::decode(p).ok_or_else(|| serde::de::Error::custom("a stamp's image isn't base64"))?;
            }
            Ok(e.op)
        })
        .collect()
}

/// Whether the files a journal names are still the ones its edits were made on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fit {
    Same,
    /// It's there but different: what changed, in words.
    Changed(String),
    Missing,
}

fn bad(why: impl Into<String>) -> Error {
    Error::new(ErrorKind::InvalidPdf, format!("recovery journal: {}", why.into()))
}

/// Whether `doc`'s edits may be journaled: not when any of its documents is encrypted (read
/// repaired too), since the journal would keep in clear what was typed into it (form values,
/// text, notes) until journals are encrypted themselves; nor while a redaction is waiting to be
/// saved over images, since it holds their pixels as they were, unredacted (the journal written
/// before it stays until the save).
pub fn allowed(doc: &EditDoc) -> bool {
    (0..doc.source_count()).all(|i| !doc.source(i).trailer.encrypted) && !doc.history().iter().any(|o| matches!(o, Op::Redact { images, .. } if !images.is_empty()))
}

impl Journal {
    /// The journal of `doc`'s edits so far. Its file is source 0's, as it was opened (`mtime`:
    /// the file's when opened, so a later change on disk shows).
    pub fn of(doc: &EditDoc, mtime: i128) -> Result<Journal> {
        if !allowed(doc) {
            return Err(bad("an encrypted document's edits, and a redaction waiting to be saved, aren't journaled"));
        }
        let path = |s: &Source| s.path.clone().ok_or_else(|| bad("a document without a file can't be journaled"));
        let first = doc.source(0);
        let file = Identity::from_bytes(&path(first)?, first.data(), mtime);
        let sources = (1..doc.source_count())
            .map(|i| {
                let s = doc.source(i);
                match &s.path {
                    Some(p) => Extra::File(Identity::from_bytes(p, s.data(), self::mtime(p))),
                    None => Extra::Bytes(s.data().to_vec()),
                }
            })
            .collect();
        let written = reader_core::par::SystemTime::now().duration_since(reader_core::par::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        Ok(Journal { file, sources, ops: doc.history().to_vec(), written, pid: std::process::id(), path: None, appended: None, disk: None })
    }

    /// The journal of `doc`'s edits as the file at `path` now stands after a save: the operations
    /// still replay on the document as it was opened, so `appended` tells that the file begins
    /// with those bytes (the save appended its update to a copy of them), and otherwise the base
    /// is kept where it still is (the file opened, which a Save As leaves) or beside the journal
    /// (a save that wrote over it). `dir` is the journal's folder.
    pub fn of_saved(doc: &EditDoc, path: &Path, appended: bool, dir: &Path) -> Result<Journal> {
        let mut j = Self::of(doc, 0)?;
        let base = doc.source(0).data();
        if appended {
            j.file = Identity::from_bytes(path, base, mtime(path));
            j.appended = Some(base.len() as u64);
            j.path = None;
            j.disk = Some(Identity::of(path).map_err(|e| bad(format!("{}: {e}", path.display())))?);
            return Ok(j);
        }
        // The file no longer begins with the document as opened: its bytes as they were, from the
        // file it was opened from (a Save As leaves it) or a copy kept with the journal.
        let was = doc.source(0).path.clone().filter(|p| p.is_file());
        let intact = was.as_deref().filter(|p| Identity::of(p).is_ok_and(|id| id.hash == Identity::from_bytes(p, base, 0).hash));
        let base_path = match intact {
            Some(p) => p.to_path_buf(),
            None => {
                ensure_dir(dir).map_err(|e| bad(format!("{}: {e}", dir.display())))?;
                let copy = dir.join(format!("{}.base", file_name(path)));
                // Written once per document, not once per journal: a big one is not copied again
                // every quiet second. (Its hash is its bytes'; the journal's writes are atomic.)
                if !Identity::of(&copy).is_ok_and(|id| id.hash == Identity::from_bytes(&copy, base, 0).hash) {
                    crate::pdf::durable::write(&copy, base).map_err(|e| bad(format!("keeping the document's bytes: {e}")))?;
                }
                copy
            }
        };
        j.file = Identity::from_bytes(&base_path, base, mtime(&base_path));
        j.path = Some(path.to_path_buf());
        j.disk = Some(Identity::of(path).map_err(|e| bad(format!("{}: {e}", path.display())))?);
        Ok(j)
    }

    /// The document's file: where a restored tab points, and its saves go.
    pub fn document_path(&self) -> &Path {
        self.path.as_deref().unwrap_or(&self.file.path)
    }

    /// `reader.journal/1 <sha256 of the body> <its length>\n` then the body (JSON).
    pub fn encode(&self) -> Vec<u8> {
        let body = serde_json::to_vec(self).unwrap_or_default();
        let mut out = format!("{MAGIC} {} {}\n", hex(&Sha256::digest(&body)), body.len()).into_bytes();
        out.extend_from_slice(&body);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Journal> {
        let nl = bytes.iter().position(|b| *b == b'\n').ok_or_else(|| bad("no header"))?;
        let head = std::str::from_utf8(&bytes[..nl]).map_err(|_| bad("a header that isn't text"))?;
        let mut parts = head.split(' ');
        if parts.next() != Some(MAGIC) {
            return Err(bad(format!("not a journal this version reads ({head:.40})")));
        }
        let (Some(sum), Some(len)) = (parts.next(), parts.next().and_then(|l| l.parse::<usize>().ok())) else { return Err(bad("a damaged header")) };
        let body = &bytes[nl + 1..];
        if body.len() != len || hex(&Sha256::digest(body)) != sum {
            return Err(bad("its checksum doesn't match (a damaged file)"));
        }
        serde_json::from_slice(body).map_err(|e| bad(format!("doesn't read ({e})")))
    }

    pub fn read(file: &Path) -> Result<Journal> {
        let bytes = std::fs::read(file).map_err(|e| Error::new(ErrorKind::Io, format!("{}: {e}", file.display())))?;
        Journal::decode(&bytes)
    }

    /// Write it to `dir` atomically, as `file_name` of the document's path. The folder and the
    /// file are this user's only: a journal holds what was typed into the document.
    pub fn write(&self, dir: &Path) -> std::io::Result<PathBuf> {
        ensure_dir(dir)?;
        let file = dir.join(file_name(self.document_path()));
        crate::pdf::durable::write(&file, &self.encode())?;
        Ok(file)
    }

    /// Whether the document (and every file pages came from) is still as it was.
    pub fn fit(&self) -> Fit {
        match self.document_fit() {
            Fit::Same => {}
            other => return other,
        }
        let files = self.sources.iter().filter_map(|s| match s {
            Extra::File(id) => Some(id),
            Extra::Bytes(_) => None,
        });
        for id in files {
            match Identity::of(&id.path) {
                Err(_) => return Fit::Missing,
                Ok(now) if now.size != id.size || now.hash != id.hash => {
                    return Fit::Changed(format!("{} changed on disk since these edits were made", id.path.display()));
                }
                Ok(now) if id.mtime != 0 && now.mtime != id.mtime => {
                    return Fit::Changed(format!("{} was modified since these edits were made (its content looks the same)", id.path.display()));
                }
                Ok(_) => {}
            }
        }
        Fit::Same
    }

    /// The document itself: its file as it was left (`disk`), else the file that is the base.
    fn document_fit(&self) -> Fit {
        let id = self.disk.as_ref().unwrap_or(&self.file);
        let now = Identity::of(&id.path);
        match now {
            Err(_) => Fit::Missing,
            Ok(now) if now.size != id.size || now.hash != id.hash => Fit::Changed(format!("{} changed on disk since these edits were made", id.path.display())),
            Ok(now) if id.mtime != 0 && now.mtime != id.mtime => Fit::Changed(format!("{} was modified since these edits were made (its content looks the same)", id.path.display())),
            Ok(_) => Fit::Same,
        }
    }

    /// The document as the edits were made on it, with the other sources added, ready for
    /// `replay`: its bytes as opened, which are the beginning of the file when a save appended
    /// to it (`appended`), or the file `file` names.
    pub fn open(&self, password: Option<&str>) -> Result<EditDoc> {
        let bytes = match self.appended {
            Some(len) => Arc::new(Bytes::prefix(&self.file.path, len)?),
            None => Arc::new(Bytes::open(&self.file.path)?),
        };
        let mut doc = super::open(bytes, password, Some(self.document_path()))?;
        for (i, s) in self.sources.iter().enumerate() {
            let (bytes, path) = match s {
                Extra::File(id) => (Arc::new(Bytes::open(&id.path)?), Some(id.path.as_path())),
                Extra::Bytes(b) => (Arc::new(Bytes::Owned(b.clone())), None),
            };
            doc.add_source(Arc::new(super::source(bytes, None, path, (i + 1) as u16)?));
        }
        Ok(doc)
    }

    /// Apply the operations to `doc` (from `open`), into its history. Stops at the first that
    /// no longer applies (the file changed under it): returns how many did, and why it stopped.
    pub fn replay(&self, doc: &mut EditDoc) -> (usize, Option<Error>) {
        for (i, op) in self.ops.iter().enumerate() {
            if let Err(e) = doc.apply(op.clone()) {
                return (i, Some(e));
            }
        }
        (self.ops.len(), None)
    }
}

/// The journal file's name for the document at `path`.
pub fn file_name(path: &Path) -> String {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    format!("{}.{EXT}", hex(&Sha256::digest(abs.as_os_str().as_encoded_bytes())[..12]))
}

/// The journals in `dir`.
pub fn list(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == EXT)).collect()
}

/// Delete the journal of the document at `path` (saved, or its changes discarded), and the
/// bytes of the document as opened it may keep beside it.
pub fn remove(dir: &Path, path: &Path) -> std::io::Result<()> {
    let name = file_name(path);
    let gone = |r: std::io::Result<()>| match r {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        r => r,
    };
    gone(std::fs::remove_file(dir.join(format!("{name}.base"))))?;
    gone(std::fs::remove_file(dir.join(&name)))?;
    crate::pdf::durable::sync_dir(&dir.join("x"))
}

/// The bytes of the document as opened kept beside its journal (`Journal::of_saved`).
pub fn base_file(dir: &Path, path: &Path) -> PathBuf {
    dir.join(format!("{}.base", file_name(path)))
}

/// The journal folder, made if it isn't there, this user's only (a journal holds what was typed
/// into the document).
fn ensure_dir(dir: &Path) -> std::io::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(dir)
}
