//! Inputs: file arguments (paths, globs, directories, `-` for stdin), opened lazily as a
//! `reader-core` document and/or a `reader-ops` inspector over the same bytes.

use crate::out::{Fail, Failures};
use clap::Args;
use reader_core::{CancelToken, Document, PaginationState};
use reader_ops::Bytes;
use reader_ops::inspect::Inspector;
use sha2::Digest;
use std::collections::HashMap;
use std::io::Read;
use std::sync::{Arc, Mutex, OnceLock};

/// Flags every reading command shares.
#[derive(Args, Clone, Debug)]
pub struct Common {
    /// PDF files: paths, quoted globs (`'docs/*.pdf'`), directories (their PDFs), or `-` for stdin.
    #[arg(required = true, num_args = 1.., value_name = "FILE")]
    pub files: Vec<String>,
    /// Pages, 1-based: `1-5,9`, `3-`, `-2`, `last`, `odd`, `even`, `all` (default).
    #[arg(short, long, default_value = "all")]
    pub pages: String,
    #[command(flatten)]
    pub password: crate::secret::PasswordArgs,
}

/// One input document.
pub struct Input {
    /// As given (`-` for stdin).
    pub name: String,
    pub bytes: Arc<Bytes>,
    /// Wiped from memory when the input is dropped (security audit M-4).
    password: Option<zeroize::Zeroizing<String>>,
    doc: OnceLock<Result<Document, Fail>>,
    inspector: OnceLock<Result<Inspector, Fail>>,
}

/// Open a named input, not a stream. Check the descriptor too: a path can be replaced after
/// metadata, and a blocking FIFO open would permanently occupy an MCP worker.
/// The caller applies confinement first (or owns the temporary file).
pub(crate) fn open_regular(name: &str) -> Result<std::fs::File, Fail> {
    let io = |e: std::io::Error| Fail::io(format!("{name}: {e}")).file(name);
    let check = |meta: std::fs::Metadata| {
        if meta.is_file() { Ok(()) } else { Err(Fail::usage(format!("{name}: not a regular file")).file(name)) }
    };
    check(std::fs::metadata(name).map_err(io)?)?;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(name).map_err(io)?;
    check(file.metadata().map_err(io)?)?;
    Ok(file)
}

impl Input {
    pub fn open(name: &str, password: Option<&str>) -> Result<Arc<Input>, Fail> {
        if name == "-" && crate::secret::stdin_is_password() {
            return Err(Fail::usage("standard input carried the password, so the PDF can't come from it too: give the PDF as a file, or the password with --password-file"));
        }
        crate::confine::read(name)?;
        Self::open_unconfined(name, password)
    }

    /// [`Input::open`] for a file the command wrote itself (a temporary file it checks).
    pub fn open_unconfined(name: &str, password: Option<&str>) -> Result<Arc<Input>, Fail> {
        let cache_key = (name != "-").then(|| {
            let meta = std::fs::metadata(name).ok();
            // The password's hash, not the password: the key holds nothing to wipe.
            (name.to_string(), meta.as_ref().map(|m| m.len()), meta.and_then(|m| m.modified().ok()), password.map(|p| <[u8; 32]>::from(sha2::Sha256::digest(p.as_bytes()))))
        });
        if let Some(k) = &cache_key
            && let Some(hit) = CACHE.lock().unwrap().as_ref().and_then(|c| c.get(k).cloned())
        {
            return Ok(hit);
        }
        let bytes = if name == "-" {
            let mut v = Vec::new();
            std::io::stdin().read_to_end(&mut v).map_err(|e| Fail::io(format!("reading stdin: {e}")))?;
            Bytes::Owned(v)
        } else {
            Bytes::from_file(open_regular(name)?, name).map_err(|e| Fail::from(e).hint("check the path; globs need quotes so the shell doesn't expand them"))?
        };
        let input = Arc::new(Input { name: name.to_string(), bytes: Arc::new(bytes), password: password.map(|p| zeroize::Zeroizing::new(p.to_string())), doc: OnceLock::new(), inspector: OnceLock::new() });
        if let Some(k) = cache_key
            && let Some(c) = CACHE.lock().unwrap().as_mut()
        {
            if c.len() > 64 {
                c.clear();
            }
            c.insert(k, input.clone());
        }
        Ok(input)
    }

    fn open_bytes(&self, pw: Option<&str>) -> Result<Document, Fail> {
        if self.name == "-" {
            Document::from_bytes_named(self.bytes.as_ref().as_ref().to_vec(), Some(&self.name), pw)
        } else {
            Document::open_file(open_regular(&self.name)?, &self.name, pw)
        }
        .map_err(|e| Fail::from(e).file(&self.name))
    }

    /// The document for text, rendering and page analysis.
    pub fn doc(&self) -> Result<&Document, Fail> {
        self.doc
            .get_or_init(|| {
                if let Some(Ok(insp)) = self.inspector.get() {
                    return Document::from_engine(insp.engine_pdf()).map_err(|e| Fail::from(e).file(&self.name));
                }
                let pw = self.password.as_deref().map(String::as_str);
                self.open_bytes(pw)
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    /// A document handle suitable for `mode`: when the input cache is active (`batch`/`mcp`) and
    /// OCR is enabled, returns a fresh `Document` sharing the parsed PDF engine so in-memory OCR
    /// overlays never leak across cached jobs with different OCR settings.
    pub fn doc_for_ocr(&self, mode: crate::cmd::ocr::OcrMode) -> Result<DocRef<'_>, Fail> {
        let base = self.doc()?;
        if mode == crate::cmd::ocr::OcrMode::Off || !cached() {
            return Ok(DocRef::Borrowed(base));
        }
        if let Some(pdf) = base.engine_pdf() {
            return Ok(DocRef::Owned(Document::from_engine(pdf).map_err(|e| Fail::from(e).file(&self.name))?));
        }
        let pw = self.password.as_deref().map(String::as_str);
        let fresh = self.open_bytes(pw)?;
        Ok(DocRef::Owned(fresh))
    }

    /// The structure inspector (fonts, annotations, forms...).
    pub fn inspector(&self) -> Result<&Inspector, Fail> {
        // Non-PDF formats are read by their own backend; only PDFs have this inspector.
        if let Some(Ok(doc)) = self.doc.get()
            && !doc.is_pdf()
        {
            return Err(inspect_needs_pdf(&self.name));
        }
        let raw = self.bytes.as_ref().as_ref();
        if !reader_core::format::has_pdf_header(raw)
            && (reader_core::FormatRegistry::global().accepts_path(std::path::Path::new(&self.name), false)
                || reader_core::FormatRegistry::global().probe_bytes(raw, Some(&self.name)).is_some())
        {
            return Err(inspect_needs_pdf(&self.name));
        }
        self.inspector
            .get_or_init(|| {
                if let Some(Ok(doc)) = self.doc.get()
                    && let Some(pdf) = doc.engine_pdf()
                {
                    return Ok(Inspector::from_engine(pdf));
                }
                Inspector::open(self.bytes.clone(), self.password.as_deref().map(String::as_str)).map_err(|e| Fail::from(e).file(&self.name))
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    pub fn page_count(&self) -> Result<usize, Fail> {
        match self.doc() {
            Ok(d) => Ok(d.page_count()),
            Err(_) => self.inspector().map(|i| i.page_count()),
        }
    }
}

/// Lay out every page of a reflowable document whose pagination is still provisional, so page
/// counts, page ranges and outline page numbers are exact. Other documents pass through unchanged.
pub fn settle(doc: Document) -> Result<Document, Fail> {
    if !matches!(doc.pagination_state(), PaginationState::Provisional { .. }) {
        return Ok(doc);
    }
    let next = doc.settle_pagination(&CancelToken::new()).map_err(Fail::from)?;
    Ok(next.unwrap_or(doc))
}

/// [`settle`] for a borrowed document: `None` when it is already exact.
pub fn settle_ref(doc: &Document) -> Result<Option<Document>, Fail> {
    if !matches!(doc.pagination_state(), PaginationState::Provisional { .. }) {
        return Ok(None);
    }
    settle(doc.clone()).map(Some)
}

/// A borrowed cached `Document` or an isolated owned handle sharing the parsed engine.
pub enum DocRef<'a> {
    Borrowed(&'a Document),
    Owned(Document),
}

impl std::ops::Deref for DocRef<'_> {
    type Target = Document;
    fn deref(&self) -> &Document {
        match self {
            DocRef::Borrowed(d) => d,
            DocRef::Owned(d) => d,
        }
    }
}

type CacheKey = (String, Option<u64>, Option<std::time::SystemTime>, Option<[u8; 32]>);

/// Open documents kept across jobs in `batch` and `mcp` (off for one-shot commands).
static CACHE: Mutex<Option<HashMap<CacheKey, Arc<Input>>>> = Mutex::new(None);

/// Documents stay open across jobs (batch, mcp).
pub fn cached() -> bool {
    CACHE.lock().unwrap().is_some()
}

pub fn enable_cache() {
    let mut c = CACHE.lock().unwrap();
    if c.is_none() {
        *c = Some(HashMap::new());
    }
}

fn inspect_needs_pdf(name: &str) -> Fail {
    Fail::unsupported("this command only inspects PDF files").hint("Run \"convert\" to create a PDF copy.").file(name)
}

/// Whether `path` in a directory listing is a PDF or an enabled non-PDF format: `.pdf`; an
/// extension a registered format claims; or no extension with a `%PDF-` header or a format probe.
fn is_dir_pdf(path: &std::path::Path) -> bool {
    if path.extension().is_some_and(|x| x.eq_ignore_ascii_case("pdf")) {
        return true;
    }
    if let Some(ext) = path.extension().and_then(|x| x.to_str()) {
        return reader_core::FormatRegistry::global().has_extension(ext, true);
    }
    use std::io::Read;
    let mut head = [0u8; 1024];
    let Ok(n) = std::fs::File::open(path).and_then(|mut f| f.read(&mut head)) else { return false };
    if head[..n].windows(5).any(|w| w == b"%PDF-") {
        return true;
    }
    reader_core::FormatRegistry::global().probe_bytes(&head[..n], path.to_str()).is_some_and(|(_, enabled)| enabled)
}

/// Expand paths, globs and directories, in the order given; matches of one glob sorted.
pub fn expand(patterns: &[String]) -> Result<Vec<String>, Fail> {
    let mut out = Vec::new();
    for p in patterns {
        if p == "-" {
            out.push(p.clone());
            continue;
        }
        let path = std::path::Path::new(p);
        if path.is_dir() {
            crate::confine::read(p)?;
            let mut v: Vec<String> = std::fs::read_dir(path)
                .map_err(|e| Fail::io(format!("{p}: {e}")))?
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|q| q.is_file() && is_dir_pdf(q))
                .map(|q| q.to_string_lossy().into_owned())
                .collect();
            v.sort();
            out.extend(v);
        } else if !path.exists() && p.contains(['*', '?', '[']) {
            let mut v: Vec<String> = glob::glob(p).map_err(|e| Fail::usage(format!("bad glob `{p}`: {e}")))?.filter_map(|r| r.ok()).filter(|q| q.is_file() && crate::confine::readable(q)).map(|q| q.to_string_lossy().into_owned()).collect();
            if v.is_empty() {
                return Err(Fail::usage(format!("no files match `{p}`")));
            }
            v.sort();
            out.extend(v);
        } else {
            out.push(p.clone());
        }
    }
    if out.iter().filter(|f| *f == "-").count() > 1 {
        return Err(Fail::usage("stdin (`-`) can be read only once"));
    }
    Ok(out)
}

/// Pages from a range spec, 0-based. Adds `odd` and `even` to reader-core's syntax and, with
/// `dups`, keeps repeats (`1,1,2` duplicates page 1).
pub fn parse_pages(spec: &str, count: usize, dups: bool) -> Result<Vec<usize>, Fail> {
    let mut out = Vec::new();
    let mut seen = vec![false; count];
    for part in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let got: Vec<usize> = match part.to_ascii_lowercase().as_str() {
            "odd" => (0..count).step_by(2).collect(),
            "even" => (1..count).step_by(2).collect(),
            _ => reader_core::parse_page_range(part, count).map_err(|e| Fail::from(e).hint(format!("the document has {count} pages; ranges look like 1-5,9 or 3- or last")))?,
        };
        for p in got {
            if dups || !seen[p] {
                seen[p] = true;
                out.push(p);
            }
        }
    }
    if out.is_empty() && spec.trim().is_empty() {
        out = (0..count).collect();
    }
    if out.is_empty() {
        return Err(Fail::usage(format!("`{spec}` selects no pages")));
    }
    Ok(out)
}

/// Flags of commands that read whole documents (no page selection).
#[derive(Args, Clone, Debug)]
pub struct Docs {
    /// PDF files: paths, quoted globs (`'docs/*.pdf'`), directories (their PDFs), or `-` for stdin.
    #[arg(required = true, num_args = 1.., value_name = "FILE")]
    pub files: Vec<String>,
    #[command(flatten)]
    pub password: crate::secret::PasswordArgs,
}

impl Docs {
    pub fn each(&self, json: bool, f: impl FnMut(&Input) -> Result<(), Fail>) -> Result<(), Fail> {
        each_file(&self.files, self.password.get()?, json, f)
    }
}

/// Open each input in turn and run `f`; a failing file is reported and the run goes on (the
/// exit status is the first failure's).
pub fn each_file(patterns: &[String], password: Option<&str>, json: bool, f: impl FnMut(&Input) -> Result<(), Fail>) -> Result<(), Fail> {
    each_input(&expand(patterns)?, password, json, f)
}

/// Use the same expanded list that the command checked its output paths against.
pub fn each_input(files: &[String], password: Option<&str>, json: bool, mut f: impl FnMut(&Input) -> Result<(), Fail>) -> Result<(), Fail> {
    if files.len() == 1 {
        let input = Input::open(&files[0], password)?;
        return f(&input).map_err(|e| e.file(&files[0]));
    }
    let mut fails = Failures::default();
    for name in files {
        let r = Input::open(name, password).and_then(|i| f(&i));
        if let Err(e) = r {
            if e.code == "broken_pipe" {
                return Err(e);
            }
            fails.add(e.file(name), json);
        }
    }
    fails.finish()
}

impl Common {
    pub fn inputs(&self) -> Result<Vec<String>, Fail> {
        expand(&self.files)
    }

    /// Open each input in turn and run `f`; a failing file is reported and the run goes on.
    pub fn each(&self, json: bool, f: impl FnMut(&Input) -> Result<(), Fail>) -> Result<(), Fail> {
        each_file(&self.files, self.password.get()?, json, f)
    }

    pub fn pages(&self, input: &Input) -> Result<Vec<usize>, Fail> {
        parse_pages(&self.pages, input.page_count()?, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expand_finds_extensionless_pdfs_and_skips_non_pdfs_in_directories() {
        let dir = std::env::temp_dir().join(format!("reader-cli-extless-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let extless_pdf = dir.join("quarterly-report");
        let extless_bad = dir.join("notes");
        let named_pdf = dir.join("doc.pdf");
        std::fs::write(&extless_pdf, b"%PDF-1.7
").unwrap();
        std::fs::write(&extless_bad, b"not a pdf").unwrap();
        std::fs::write(&named_pdf, b"%PDF-1.7
").unwrap();

        let direct = expand(&[extless_pdf.to_string_lossy().into_owned()]).unwrap();
        assert_eq!(direct, vec![extless_pdf.to_string_lossy().into_owned()]);

        let found = expand(&[dir.to_string_lossy().into_owned()]).unwrap();
        assert_eq!(found, vec![named_pdf.to_string_lossy().into_owned(), extless_pdf.to_string_lossy().into_owned()]);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
