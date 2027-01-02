//! An open document: the engine plus lazily built, bounded text and analysis caches.

use crate::backend::{Backend, DocInfo, HiddenBy, PageContent};
use crate::error::{Error, ErrorKind, Result};
use crate::format::{AttachmentMeta, DocLocation, DocSource, FormatCapabilities, FormatId, NotePreview, OpenOptions, PaginationState, ReflowOptions, SealInfo};
use crate::geom::{Rect, Size};
use crate::hayro::HayroBackend;
use crate::layers::{LayerCatalog, LayerId, LayerSnapshot, LayerToggleResult, OcgStateOp, SetOcgStateAction};
use crate::ocr::{OcrPage, OcrRegion, Recognizer};
use crate::outline::OutlineItem;
use crate::render::{Bitmap, CancelToken, RenderRequest};
use crate::search::{PageText, Query, Scratch, SearchHit, SearchOptions, SearchSnippet, TextMatch};
use crate::selection::Selection;
use crate::text::TextPage;
use crate::text_index::{FindEvent, FindRequest, FindSummary, TextIndex};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Text pages kept in memory per document; older ones are rebuilt on demand.
const TEXT_CACHE_PAGES: usize = 48;
/// Per-page metadata caches, bounded so a long read or many open tabs cannot grow without end.
const ANNOT_CACHE_PAGES: usize = 128;
const MEDIA_CACHE_PAGES: usize = 256;
const REGION_CACHE_PAGES: usize = 256;
const ANALYSIS_CACHE_PAGES: usize = 512;
const SEMANTICS_CACHE_PAGES: usize = 16;

/// Wraps shared bytes so a resolved file can be handed to the PDF engine without copying.
struct SharedPdfData(crate::format::SharedBytes);

impl AsRef<[u8]> for SharedPdfData {
    fn as_ref(&self) -> &[u8] {
        self.0.as_ref().as_ref()
    }
}

fn shared_pdf_data(bytes: crate::format::SharedBytes) -> hayro_interpret::hayro_syntax::PdfData {
    hayro_interpret::hayro_syntax::PdfData::from(std::sync::Arc::new(SharedPdfData(bytes)))
}

fn open_options_with_password(base: &OpenOptions, password: Option<&str>) -> OpenOptions {
    OpenOptions {
        password: password.map(str::to_string),
        reflow: base.reflow.clone(),
        eager: base.eager,
        cancel: base.cancel.clone(),
    }
}

/// What a page is made of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum PageKind {
    /// Has text (visible or an invisible OCR layer).
    Text,
    /// No text and mostly covered by images: a scan. OCR it to select text.
    ImageOnly,
    /// No text, drawn with vector paths (or small images).
    Graphics,
    /// Draws nothing.
    Empty,
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct PageAnalysis {
    pub kind: PageKind,
    pub chars: usize,
    pub images: usize,
    /// Fraction of the page area covered by images (0..=1, overlaps counted once per image).
    pub image_coverage: f32,
    pub paths: usize,
    /// The page's text includes OCR words.
    pub ocr: bool,
}

fn analyze(size: Size, c: &PageContent) -> PageAnalysis {
    let chars = c.glyphs.iter().filter(|g| !g.text.trim().is_empty()).count();
    let page = Rect::new(0.0, 0.0, size.w, size.h);
    let covered: f32 = c.images.iter().map(|q| q.bbox().intersect(&page).area()).sum();
    let image_coverage = if page.area() > 0.0 { (covered / page.area()).clamp(0.0, 1.0) } else { 0.0 };
    let kind = if chars > 0 {
        PageKind::Text
    } else if image_coverage > 0.5 {
        PageKind::ImageOnly
    } else if c.paths > 0 || !c.images.is_empty() {
        PageKind::Graphics
    } else {
        PageKind::Empty
    };
    PageAnalysis { kind, chars, images: c.images.len(), image_coverage, paths: c.paths, ocr: false }
}

struct TextCache {
    pages: HashMap<usize, (Arc<TextPage>, u64)>,
    tick: u64,
}

/// A page-keyed cache bounded by entry count, least recently used evicted first.
struct PageLru<V> {
    map: HashMap<usize, (V, u64)>,
    tick: u64,
}

impl<V> Default for PageLru<V> {
    fn default() -> Self {
        Self { map: HashMap::new(), tick: 0 }
    }
}

impl<V> PageLru<V> {
    fn get(&mut self, page: usize) -> Option<&V> {
        self.tick += 1;
        let tick = self.tick;
        self.map.get_mut(&page).map(|(value, used)| {
            *used = tick;
            &*value
        })
    }

    fn get_mut(&mut self, page: usize) -> Option<&mut V> {
        self.tick += 1;
        let tick = self.tick;
        self.map.get_mut(&page).map(|(value, used)| {
            *used = tick;
            value
        })
    }

    fn insert(&mut self, page: usize, value: V, cap: usize) {
        self.tick += 1;
        let tick = self.tick;
        self.map.insert(page, (value, tick));
        if self.map.len() > cap
            && let Some(old) = self.map.iter().min_by_key(|(_, (_, used))| *used).map(|(k, _)| *k)
        {
            self.map.remove(&old);
        }
    }

    fn remove(&mut self, page: usize) -> Option<V> {
        self.map.remove(&page).map(|(value, _)| value)
    }

    fn clear(&mut self) {
        self.map = HashMap::new();
        self.tick = 0;
    }

    fn retain(&mut self, mut f: impl FnMut(&usize) -> bool) {
        let before = self.map.len();
        self.map.retain(|page, _| f(page));
        if self.map.len() != before {
            if self.map.is_empty() {
                self.map = HashMap::new();
            } else {
                self.map.shrink_to_fit();
            }
        }
    }
}

/// Retain only `keep` pages in a page map, releasing its bucket table when emptied.
fn retain_pages<V>(map: &mut HashMap<usize, V>, keep: &std::ops::Range<usize>) {
    let before = map.len();
    map.retain(|page, _| keep.contains(page));
    if map.len() != before {
        if map.is_empty() {
            *map = HashMap::new();
        } else {
            map.shrink_to_fit();
        }
    }
}

/// A page's media, read once. `None` is the negative cache: a page without media pays one
/// annotation-list read and no allocation on every ask after it.
enum MediaEntry {
    None,
    Some(Arc<[crate::media::PageMedia]>),
}

struct SemanticEntry {
    value: Arc<crate::a11y::PageSemantics>,
    layer: u64,
    text: u64,
}

struct Inner {
    backend: Box<dyn Backend>,
    path: Option<PathBuf>,
    id: u64,
    text: Mutex<TextCache>,
    analysis: Mutex<PageLru<PageAnalysis>>,
    /// What OCR would recognise on each analysed page (from its own text and images).
    regions: Mutex<PageLru<Vec<OcrRegion>>>,
    ocr: Mutex<HashMap<usize, Arc<OcrPage>>>,
    /// Each page's annotations, as read once (`Document::annots`): a document never changes, and
    /// an edit shows a new one.
    annots: Mutex<PageLru<Arc<[crate::outline::PageAnnot]>>>,
    has_media: std::sync::OnceLock<bool>,
    media: Mutex<PageLru<MediaEntry>>,
    semantics: Mutex<PageLru<SemanticEntry>>,
    /// Bumped whenever OCR changes a page's text layer; semantic caches key on it.
    text_epoch: std::sync::atomic::AtomicU64,
    index: TextIndex,
    /// BLAKE3 of the file's bytes, for the OCR cache (worked out on first use, or in the
    /// background: `hash_file_in_background`).
    #[cfg(feature = "ocr")]
    file_hash: std::sync::OnceLock<Option<[u8; 32]>>,
    /// The hash is being worked out in the background: OCR doesn't wait for it.
    #[cfg(feature = "ocr")]
    hashing: std::sync::atomic::AtomicBool,
}

/// A document handle that doesn't keep it open (background work holds this).
#[derive(Clone)]
#[cfg_attr(not(feature = "threads"), allow(dead_code, reason = "the background index build is threads only"))]
pub(crate) struct WeakDocument(std::sync::Weak<Inner>);

impl WeakDocument {
    #[cfg_attr(not(feature = "threads"), allow(dead_code, reason = "the background index build is threads only"))]
    pub fn upgrade(&self) -> Option<Document> {
        self.0.upgrade().map(|inner| Document { inner })
    }
}

/// How to recognise a page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OcrParams {
    /// Recognise the whole page even when it has text and no large images.
    pub force: bool,
    /// Resolution to render at (whole pages are capped at `OCR_MAX_SIDE` pixels).
    pub dpi: f32,
}

impl Default for OcrParams {
    fn default() -> Self {
        Self { force: false, dpi: 300.0 }
    }
}

/// Files up to this size are read into memory when opened; bigger ones are memory-mapped
/// (security audit L-5: a mapped file truncated underneath faults, a crash). 4 MiB reads
/// in about a millisecond and covers most documents.
pub const MAP_ABOVE: u64 = 4 << 20;

/// Documents up to this many pages read every page's size at once (under ~2 ms).
const QUICK_SIZES_MAX: usize = 500;

/// An open PDF. Cheap to clone and safe to share across threads.
#[derive(Clone)]
pub struct Document {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Document {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Document({}, {} pages)", self.inner.id, self.page_count())
    }
}

impl Document {
    /// Open a file. Parses only the cross-reference table and page tree; pages, text and
    /// pixels come later, on demand.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with_options(path, &OpenOptions::default())
    }

    pub fn open_with_password(path: impl AsRef<Path>, password: Option<&str>) -> Result<Self> {
        Self::open_path(path.as_ref(), None, password, &OpenOptions::default())
    }

    pub fn open_with_options(path: impl AsRef<Path>, opts: &OpenOptions) -> Result<Self> {
        Self::open_path(path.as_ref(), None, opts.password.as_deref(), opts)
    }

    pub fn open_with_registry(path: impl AsRef<Path>, registry: &crate::format::FormatRegistry, opts: &OpenOptions) -> Result<Self> {
        Self::open_path(path.as_ref(), Some(registry), opts.password.as_deref(), opts)
    }

    fn open_path(
        path: &Path,
        registry: Option<&crate::format::FormatRegistry>,
        password: Option<&str>,
        opts: &OpenOptions,
    ) -> Result<Self> {
        let file = std::fs::File::open(path).map_err(|e| Error::new(ErrorKind::Io, format!("{}: {e}", path.display())))?;
        Self::open_file_inner(file, &path.display().to_string(), Some(path), registry, password, opts)
    }

    /// Open a file already open (one another process handed over, as Android does for its
    /// content:// documents), from its start; `name` is for messages.
    pub fn open_file(file: std::fs::File, name: &str, password: Option<&str>) -> Result<Self> {
        Self::open_file_inner(file, name, None, None, password, &OpenOptions::default())
    }

    fn open_file_inner(
        mut file: std::fs::File,
        name: &str,
        path: Option<&Path>,
        registry: Option<&crate::format::FormatRegistry>,
        password: Option<&str>,
        opts: &OpenOptions,
    ) -> Result<Self> {
        enum FileSource {
            Bytes(Vec<u8>),
            Mapped(memmap2::Mmap),
        }
        let io = |e: std::io::Error| Error::new(ErrorKind::Io, format!("{name}: {e}"));
        std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(0)).map_err(io)?;
        let len = file.metadata().map(|m| m.len()).unwrap_or(u64::MAX);
        let read = |file: &mut std::fs::File| -> Result<Vec<u8>> {
            let mut v = Vec::with_capacity(len.min(MAP_ABOVE) as usize);
            std::io::Read::read_to_end(file, &mut v).map_err(io)?;
            Ok(v)
        };
        // A small file is read (a file cut short underneath a mapping faults: SIGBUS, a crash);
        // a big one is memory-mapped, so a 500 MB scan opens without reading it, or read when it
        // can't be.
        let source = if len <= MAP_ABOVE {
            FileSource::Bytes(read(&mut file)?)
        } else {
            // SAFETY: the map is read-only; a big file truncated by another process while open
            // can fault, the same trade every mmap-based reader makes.
            #[allow(unsafe_code)]
            match unsafe { memmap2::Mmap::map(&file) } {
                Ok(m) => FileSource::Mapped(m),
                Err(_) => FileSource::Bytes(read(&mut file)?),
            }
        };
        let is_pdf = {
            let bytes: &[u8] = match &source {
                FileSource::Bytes(v) => v,
                FileSource::Mapped(m) => m,
            };
            crate::format::has_pdf_header(bytes)
        };
        if is_pdf {
            let data = match source {
                FileSource::Bytes(v) => hayro_interpret::hayro_syntax::PdfData::from(v),
                FileSource::Mapped(m) => crate::hayro::mapped_data(m, file),
            };
            let backend = crate::error::contained(ErrorKind::InvalidPdf, "reading the document", || {
                HayroBackend::open(data, password)
            })?;
            let mut doc = Self::from_backend(Box::new(backend));
            Arc::get_mut(&mut doc.inner).expect("fresh").path = path.map(|p| p.to_path_buf());
            return Ok(doc);
        }
        let registry = match registry {
            Some(registry) => registry,
            None => crate::format::FormatRegistry::global(),
        };
        if registry.is_empty() {
            let data = match source {
                FileSource::Bytes(v) => hayro_interpret::hayro_syntax::PdfData::from(v),
                FileSource::Mapped(m) => crate::hayro::mapped_data(m, file),
            };
            let backend = crate::error::contained(ErrorKind::InvalidPdf, "reading the document", || {
                HayroBackend::open(data, password)
            })?;
            let mut doc = Self::from_backend(Box::new(backend));
            Arc::get_mut(&mut doc.inner).expect("fresh").path = path.map(|p| p.to_path_buf());
            return Ok(doc);
        }
        let shared: crate::format::SharedBytes = match source {
            FileSource::Bytes(v) => std::sync::Arc::new(v),
            FileSource::Mapped(m) => std::sync::Arc::new(m),
        };
        let name = (!name.is_empty()).then_some(name);
        let plugin_opts = open_options_with_password(opts, password);
        Self::open_shared_non_pdf(shared, name, path, registry, &plugin_opts)
    }

    fn open_shared_non_pdf(
        shared: crate::format::SharedBytes,
        name: Option<&str>,
        path: Option<&Path>,
        registry: &crate::format::FormatRegistry,
        opts: &OpenOptions,
    ) -> Result<Self> {
        let mut source = DocSource::from_shared(shared.clone());
        if let Some(name) = name {
            source = source.with_name(name);
        }
        if let Some(path) = path {
            source = source.with_path(path);
        }
        if let Some(res) = registry.open_non_pdf(source, opts) {
            let backend = res?;
            let mut doc = Self::from_backend(backend);
            Arc::get_mut(&mut doc.inner).expect("fresh").path = path.map(|p| p.to_path_buf());
            return Ok(doc);
        }
        // No plugin recognised it: fall through to the PDF engine, which reports invalid_pdf.
        let data = shared_pdf_data(shared);
        let backend = crate::error::contained(ErrorKind::InvalidPdf, "reading the document", || {
            HayroBackend::open(data, opts.password.as_deref())
        })?;
        let mut doc = Self::from_backend(Box::new(backend));
        Arc::get_mut(&mut doc.inner).expect("fresh").path = path.map(|p| p.to_path_buf());
        Ok(doc)
    }

    /// Open an already-shared buffer with its name, path and open options, checking the PDF
    /// header first so callers holding an opened Arc never reopen the file by path.
    pub fn from_shared_with(
        shared: crate::format::SharedBytes,
        name: Option<&str>,
        path: Option<&Path>,
        registry: &crate::format::FormatRegistry,
        opts: &OpenOptions,
    ) -> Result<Self> {
        if crate::format::has_pdf_header(shared.as_ref().as_ref()) {
            let data = shared_pdf_data(shared);
            let backend = crate::error::contained(ErrorKind::InvalidPdf, "reading the document", || {
                HayroBackend::open(data, opts.password.as_deref())
            })?;
            let mut doc = Self::from_backend(Box::new(backend));
            Arc::get_mut(&mut doc.inner).expect("fresh").path = path.map(|p| p.to_path_buf());
            return Ok(doc);
        }
        Self::open_shared_non_pdf(shared, name, path, registry, opts)
    }

    /// Open from bytes (stdin, network).
    pub fn from_bytes(bytes: Vec<u8>, password: Option<&str>) -> Result<Self> {
        if crate::format::has_pdf_header(&bytes) {
            return Self::open_pdf_bytes(bytes, password);
        }
        let registry = crate::format::FormatRegistry::global();
        if registry.is_empty() {
            return Self::open_pdf_bytes(bytes, password);
        }
        let opts = OpenOptions { password: password.map(str::to_string), ..OpenOptions::default() };
        Self::open_shared_non_pdf(std::sync::Arc::new(bytes), None, None, registry, &opts)
    }

    /// Open bytes with a name (for messages and plugin extension hints) and a borrowed password,
    /// keeping the PDF path free of registry initialisation and copies.
    pub fn from_bytes_named(bytes: Vec<u8>, name: Option<&str>, password: Option<&str>) -> Result<Self> {
        if crate::format::has_pdf_header(&bytes) {
            return Self::open_pdf_bytes(bytes, password);
        }
        let registry = crate::format::FormatRegistry::global();
        if registry.is_empty() {
            return Self::open_pdf_bytes(bytes, password);
        }
        let opts = OpenOptions { password: password.map(str::to_string), ..OpenOptions::default() };
        Self::open_shared_non_pdf(std::sync::Arc::new(bytes), name, None, registry, &opts)
    }

    fn open_pdf_bytes(bytes: Vec<u8>, password: Option<&str>) -> Result<Self> {
        let backend = crate::error::contained(ErrorKind::InvalidPdf, "reading the document", || {
            HayroBackend::open(bytes.into(), password)
        })?;
        Ok(Self::from_backend(Box::new(backend)))
    }

    pub fn from_bytes_with(
        bytes: Vec<u8>,
        name: Option<&str>,
        registry: &crate::format::FormatRegistry,
        opts: &OpenOptions,
    ) -> Result<Self> {
        if crate::format::has_pdf_header(&bytes) {
            let backend = crate::error::contained(ErrorKind::InvalidPdf, "reading the document", || {
                HayroBackend::open(bytes.into(), opts.password.as_deref())
            })?;
            return Ok(Self::from_backend(Box::new(backend)));
        }
        if registry.is_empty() {
            let backend = crate::error::contained(ErrorKind::InvalidPdf, "reading the document", || {
                HayroBackend::open(bytes.into(), opts.password.as_deref())
            })?;
            return Ok(Self::from_backend(Box::new(backend)));
        }
        Self::open_shared_non_pdf(std::sync::Arc::new(bytes), name, None, registry, opts)
    }

    /// A file already parsed (an editor's: `reader-ops`'s sources), shared, not read again.
    pub fn from_engine(pdf: std::sync::Arc<hayro_interpret::hayro_syntax::Pdf>) -> Result<Self> {
        let backend = crate::error::contained(ErrorKind::InvalidPdf, "reading the document", || HayroBackend::from_engine(pdf))?;
        Ok(Self::from_backend(Box::new(backend)))
    }

    /// This document with an edit's objects in place of (or beside) its own (`reader-ops`'s
    /// `EditDoc::overlay`), for showing the edit without writing the file. The file's bytes and
    /// parsed structure are shared; text, OCR and rendered pages start afresh (it is another
    /// document, with its own `id`). Previews of further edits are made from the original
    /// document, not from a preview.
    pub fn with_overlay(&self, overlay: crate::backend::Overlay) -> Result<Self> {
        let backend = self.inner.backend.with_overlay(overlay).ok_or_else(|| Error::new(ErrorKind::Unsupported, format!("the {} engine can't show edits", self.engine())))??;
        let mut doc = Self::from_backend(backend);
        Arc::get_mut(&mut doc.inner).expect("fresh").path = self.inner.path.clone();
        Ok(doc)
    }

    /// Wrap any backend.
    pub fn from_backend(backend: Box<dyn Backend>) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let pages = backend.page_count();
        Document {
            inner: Arc::new(Inner {
                backend,
                path: None,
                id: NEXT.fetch_add(1, Ordering::Relaxed),
                text: Mutex::new(TextCache { pages: HashMap::new(), tick: 0 }),
                analysis: Mutex::new(PageLru::default()),
                regions: Mutex::new(PageLru::default()),
                ocr: Mutex::new(HashMap::new()),
                annots: Mutex::new(PageLru::default()),
                has_media: std::sync::OnceLock::new(),
                media: Mutex::new(PageLru::default()),
                semantics: Mutex::new(PageLru::default()),
                text_epoch: std::sync::atomic::AtomicU64::new(0),
                index: TextIndex::new(pages),
                #[cfg(feature = "ocr")]
                file_hash: std::sync::OnceLock::new(),
                #[cfg(feature = "ocr")]
                hashing: std::sync::atomic::AtomicBool::new(false),
            }),
        }
    }

    /// A process-unique id, for cache keys.
    pub fn id(&self) -> u64 {
        self.inner.id
    }
    /// Internal render-cache key for backends that share the process-wide raster caches.
    pub(crate) fn cache_id(&self) -> Option<u64> {
        self.inner.backend.cache_id()
    }
    pub fn path(&self) -> Option<&Path> {
        self.inner.path.as_deref()
    }
    pub fn engine(&self) -> &'static str {
        self.inner.backend.name()
    }
    pub fn format(&self) -> FormatId {
        self.inner.backend.format()
    }
    pub fn is_pdf(&self) -> bool {
        self.format().is_pdf()
    }
    pub fn capabilities(&self) -> FormatCapabilities {
        self.inner.backend.capabilities()
    }
    pub fn is_editable(&self) -> bool {
        self.capabilities().is_editable()
    }
    pub fn format_version(&self) -> Option<String> {
        self.inner.backend.format_version()
    }
    pub fn reflow_options(&self) -> Option<&ReflowOptions> {
        self.inner.backend.reflow_options()
    }
    /// Re-lay out a reflowable document with `opts`; the result shares its bytes and gets a
    /// fresh document id.
    pub fn reflow(&self, opts: &ReflowOptions, cancel: &CancelToken) -> Result<Self> {
        let backend = self
            .inner
            .backend
            .reflow(opts, cancel)
            .ok_or_else(|| Error::new(ErrorKind::Unsupported, "reflow is not supported for this document"))??;
        let mut doc = Self::from_backend(backend);
        Arc::get_mut(&mut doc.inner).expect("fresh").path = self.inner.path.clone();
        Ok(doc)
    }
    pub fn pagination_state(&self) -> PaginationState {
        self.inner.backend.pagination_state()
    }
    pub fn settle_pagination(&self, cancel: &CancelToken) -> Result<Option<Self>> {
        let Some(res) = self.inner.backend.settle_pagination(cancel) else { return Ok(None) };
        let mut doc = Self::from_backend(res?);
        Arc::get_mut(&mut doc.inner).expect("fresh").path = self.inner.path.clone();
        Ok(Some(doc))
    }
    pub fn anchor_at(&self, page: usize, top: Option<f32>) -> DocLocation {
        self.inner.backend.anchor_at(page, top)
    }
    pub fn locate(&self, loc: &DocLocation) -> Option<(usize, Option<f32>)> {
        self.inner.backend.locate(loc)
    }
    pub fn note_preview(&self, page: usize, link_index: usize) -> Option<NotePreview> {
        self.inner.backend.note_preview(page, link_index)
    }
    pub fn seals(&self) -> &[SealInfo] {
        self.inner.backend.seals()
    }
    pub fn text_source(&self) -> crate::text::TextSource {
        self.inner.backend.text_source()
    }
    pub fn attachments_meta(&self) -> Vec<AttachmentMeta> {
        self.inner.backend.attachments_meta()
    }
    pub fn read_attachment(&self, index: usize, max_bytes: usize) -> Result<Vec<u8>> {
        self.inner.backend.read_attachment(index, max_bytes)
    }
    pub fn page_count(&self) -> usize {
        self.inner.backend.page_count()
    }
    pub fn page_size(&self, page: usize) -> Result<Size> {
        self.inner.backend.page_size(page)
    }
    /// Every page's size. On a long document whose sizes aren't known yet this reads every
    /// page (30-40 ms for 10k pages): see `page_sizes_quick`.
    pub fn page_sizes(&self) -> Vec<Size> {
        self.inner.backend.page_sizes()
    }

    /// Page sizes without reading every page: exact (`true`) when they are known, else
    /// provisional (`false`): every page the size of the first, except `exact` pages, read
    /// one by one. Lay out with them, then re-lay out with `page_sizes` (from a worker).
    pub fn page_sizes_quick(&self, exact: &[usize]) -> (Vec<Size>, bool) {
        let n = self.page_count();
        if self.inner.backend.page_sizes_known() || n <= QUICK_SIZES_MAX {
            return (self.page_sizes(), true);
        }
        let first = self.page_size(0).unwrap_or_default();
        let mut sizes = vec![first; n];
        for &i in exact {
            if let (Some(s), Ok(v)) = (sizes.get_mut(i), self.page_size(i)) {
                *s = v;
            }
        }
        (sizes, false)
    }

    /// Whether every page's size is known without reading pages.
    pub fn page_sizes_known(&self) -> bool {
        self.inner.backend.page_sizes_known()
    }

    /// Supply page sizes from an earlier open (an index cache); see `Backend::seed_page_sizes`.
    pub fn seed_page_sizes(&self, sizes: Vec<Size>) -> bool {
        self.inner.backend.seed_page_sizes(sizes)
    }
    /// The engine's open file as it was read (none for one showing an edit, whose objects aren't
    /// the file's), for reader-ops' editor to edit without reading it again.
    #[doc(hidden)]
    pub fn engine_file(&self) -> Option<std::sync::Arc<hayro_interpret::hayro_syntax::Pdf>> {
        self.inner.backend.bytes()?;
        self.inner.backend.engine_pdf()
    }

    /// The engine's open file, for a crate that reads it with the engine itself (reader-ops'
    /// Inspector): what's been read and decrypted shared, the same objects the pages are drawn
    /// from, edits included. None from an engine that isn't hayro.
    #[doc(hidden)]
    pub fn engine_pdf(&self) -> Option<std::sync::Arc<hayro_interpret::hayro_syntax::Pdf>> {
        self.inner.backend.engine_pdf()
    }

    /// The engine's current optional-content (layer) visibility, so inspection of drawn page
    /// content sees the exact layers currently shown.
    #[doc(hidden)]
    pub fn engine_ocg_visibility(&self) -> Option<std::sync::Arc<hayro_interpret::OcgVisibility>> {
        self.inner.backend.engine_ocg_visibility()
    }

    pub fn info(&self) -> DocInfo {
        self.inner.backend.info()
    }

    /// What the catalog says about scripts, read when the document opened (a few dictionary
    /// lookups): a scriptless document is known to be one without reading a page or a stream.
    pub fn js_probe(&self) -> crate::action::JsProbe {
        self.inner.backend.js_probe()
    }
    /// What reading the file has needed repairing so far, in memory (none for a sound file): the
    /// file on disk is untouched. Cheap: nothing is read to answer.
    pub fn repairs(&self) -> Vec<crate::backend::Repair> {
        self.inner.backend.repairs()
    }

    /// Whether the file is encrypted (opened with its password, or the empty one), also when it
    /// was read repaired. Its text is then never cached on disk.
    pub fn is_encrypted(&self) -> bool {
        self.inner.backend.is_encrypted()
    }
    pub fn outline(&self) -> Vec<OutlineItem> {
        self.inner.backend.outline()
    }
    /// Page `page`'s links to places in the document and to URIs (read from the file each time:
    /// cache them).
    /// The headings of the document's structure tree (none when untagged).
    pub fn structure_headings(&self) -> Vec<crate::backend::StructHeading> {
        self.inner.backend.structure_headings()
    }
    /// The structure tree's headings on page `page` (from its marked content; none when untagged).
    pub fn page_headings(&self, page: usize) -> Vec<crate::backend::StructHeading> {
        self.inner.backend.page_headings(page)
    }

    /// Bumped whenever OCR changes a page's text layer.
    pub fn text_epoch(&self) -> u64 {
        self.inner.text_epoch.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The page's semantic structure: the tagged structure tree when the document has one for
    /// this page, else paragraphs and links in reading order. Cached per page until the layer
    /// state or OCR text changes.
    pub fn page_semantics(&self, page: usize) -> Result<Arc<crate::a11y::PageSemantics>> {
        self.page_size(page)?;
        let layer = self.layer_generation();
        let epoch = self.text_epoch();
        {
            let mut cache = self.inner.semantics.lock().unwrap();
            if let Some(entry) = cache.get(page) {
                if entry.layer == layer && entry.text == epoch {
                    return Ok(entry.value.clone());
                }
                cache.remove(page);
            }
        }
        let links = self.links(page);
        let semantics = match self.inner.backend.page_semantics(page, &links) {
            Some(semantics) => semantics,
            None => {
                let text = self.text_page(page)?;
                let contents = self.inner.backend.link_contents(page);
                crate::a11y::reading_order(page, &text, &links, &contents, &|p| self.page_label(p))
            }
        };
        let value = Arc::new(semantics);
        if self.layer_generation() == layer && self.text_epoch() == epoch {
            self.inner.semantics.lock().unwrap().insert(page, SemanticEntry { value: value.clone(), layer, text: epoch }, SEMANTICS_CACHE_PAGES);
        }
        Ok(value)
    }

    /// Page `page`'s label from the catalog's `/PageLabels` tree, when the file defines one.
    pub fn page_label(&self, page: usize) -> Option<String> {
        self.inner.backend.page_label(page)
    }

    pub fn links(&self, page: usize) -> Vec<crate::outline::PageLink> {
        self.inner.backend.links(page)
    }

    /// The actions of the form widget whose annotation object is `annot_obj` on `page`: its
    /// `/A`, else its `/AA /U`, with each `/Next` target. A push button with no script still
    /// acts through these.
    pub fn widget_actions(&self, page: usize, annot_obj: u32) -> Vec<crate::outline::LinkTarget> {
        self.inner.backend.widget_actions(page, annot_obj)
    }

    /// Whether the document has optional content (layers) at all.
    pub fn has_ocgs(&self) -> bool {
        self.inner.backend.has_ocgs()
    }

    /// Whether the layers panel has anything to show (a group in `/Order`).
    pub fn has_layers(&self) -> bool {
        self.inner.backend.has_layers()
    }

    /// Bumped on every change to the layer state: tile keys carry it.
    pub fn layer_generation(&self) -> u64 {
        self.inner.backend.layer_generation()
    }

    /// The document's layers, or none.
    pub fn layers(&self) -> Option<Arc<LayerCatalog>> {
        self.inner.backend.layers()
    }

    /// The layer state at one moment (which groups are off), for a panel that draws it.
    pub fn layer_snapshot(&self) -> Option<LayerSnapshot> {
        self.inner.backend.layer_snapshot()
    }

    /// Turn a layer on or off from the layers panel. A `/Locked` group doesn't move.
    pub fn set_layer_visible(&self, id: LayerId, visible: bool) -> LayerToggleResult {
        let result = self.inner.backend.set_layer_visible(id, visible);
        if matches!(result, LayerToggleResult::Changed { .. }) {
            self.layers_changed();
        }
        result
    }

    /// Back to the document's default layer state.
    pub fn reset_layers(&self) -> bool {
        let changed = self.inner.backend.reset_layers();
        if changed {
            self.layers_changed();
        }
        changed
    }

    /// Run a `SetOCGState` action (a link or an outline item).
    pub fn apply_set_ocg_state(&self, action: &SetOcgStateAction) -> bool {
        let changed = self.inner.backend.apply_set_ocg_state(action);
        if changed {
            self.layers_changed();
        }
        changed
    }

    /// Run an action's state changes, resolving each name against this document's groups (by id,
    /// object number or exact name).
    pub fn apply_ocg_state_changes(&self, changes: &[crate::action::OcgStateChange], preserve_rb: bool) -> bool {
        use crate::action::OcgStateChange;
        let Some(catalog) = self.layers() else { return false };
        let resolve = |names: &[String]| names.iter().filter_map(|name| catalog.resolve_name_or_id(name)).collect::<Vec<LayerId>>();
        let ops = changes
            .iter()
            .map(|change| match change {
                OcgStateChange::On(names) => OcgStateOp::On(resolve(names)),
                OcgStateChange::Off(names) => OcgStateOp::Off(resolve(names)),
                OcgStateChange::Toggle(names) => OcgStateOp::Toggle(resolve(names)),
            })
            .collect();
        self.apply_set_ocg_state(&SetOcgStateAction { ops, preserve_rb })
    }

    /// What a layer change makes stale: text, analysis, OCR regions and annotations were read
    /// with the old layer state, and the text index's pages with it.
    fn layers_changed(&self) {
        self.inner.text.lock().unwrap().pages = HashMap::new();
        self.inner.analysis.lock().unwrap().clear();
        self.inner.regions.lock().unwrap().clear();
        self.inner.annots.lock().unwrap().clear();
        self.inner.semantics.lock().unwrap().clear();
        self.inner.index.invalidate_all();
    }

    /// The page's `/Trans` and `/Dur` (neither inheritable). Empty past the last page.
    pub fn page_presentation(&self, page: usize) -> crate::transition::PagePresentation {
        if page < self.page_count() { self.inner.backend.page_presentation(page) } else { crate::transition::PagePresentation::default() }
    }

    /// The page's drawing scale from its `/VP` measurement viewports (ISO 32000-1), or `None`.
    pub fn page_scale(&self, page: usize) -> Option<crate::measure::Scale> {
        self.inner.backend.page_scale(page)
    }

    /// A named destination as a page (0-based) and the destination's top in page space.
    pub fn resolve_named_dest(&self, name: &str) -> Option<(usize, Option<f32>)> {
        self.inner.backend.resolve_named_dest(name)
    }

    /// Resolve a `/GoToR` destination against this (target) document: clamps an explicit 0-based
    /// page and converts its user-space `top` into page space, or looks up a named destination.
    pub fn resolve_remote_dest(&self, dest: &crate::gotor::RemoteDest) -> Option<(usize, Option<f32>)> {
        self.inner.backend.resolve_remote_dest(dest)
    }

    /// Page `page`'s annotations a click could pick, bottom to top, for hit-testing (no editor
    /// needed): read from its `/Annots` once, then kept. A few microseconds.
    pub fn annots(&self, page: usize) -> Arc<[crate::outline::PageAnnot]> {
        if let Some(a) = self.inner.annots.lock().unwrap().get(page) {
            return a.clone();
        }
        let a: Arc<[crate::outline::PageAnnot]> = if page < self.page_count() { self.inner.backend.annots(page).into() } else { Arc::new([]) };
        self.inner.annots.lock().unwrap().insert(page, a.clone(), ANNOT_CACHE_PAGES);
        a
    }

    /// The topmost annotation under page point `pt` of page `page` (`PageAnnot::under`).
    pub fn annot_at(&self, page: usize, pt: [f32; 2]) -> Option<crate::outline::PageAnnot> {
        crate::outline::PageAnnot::under(&self.annots(page), pt).cloned()
    }

    /// The page's 3D annotations (`/Subtype /3D`), in `/Annots` order. Dictionaries only: a
    /// page without 3D is empty and no artwork stream is decoded.
    pub fn models_3d(&self, page: usize) -> Vec<crate::pdf3d::Model3DInfo> {
        if page < self.page_count() { self.inner.backend.models_3d(page) } else { Vec::new() }
    }

    /// Decode one 3D annotation (see [`Document::models_3d`]). The scene is shared: the same
    /// model decoded again while alive is an `Arc` clone, and a `Weak` cache on the document
    /// lets `trim_caches(true)` release it.
    pub fn decode_model_3d(&self, page: usize, index: usize, limits: &reader_3d::Limits, cancel: &CancelToken) -> Result<(Arc<reader_3d::Scene>, crate::pdf3d::Model3DInfo)> {
        crate::error::contained(ErrorKind::Unsupported, "decoding a 3D model", || self.inner.backend.decode_model_3d(page, index, limits, cancel))
    }

    /// A viewer on a 3D annotation, opening on its resolved `/3DV` (or the stream's default).
    pub fn open_viewer_3d(&self, page: usize, index: usize, limits: &reader_3d::Limits, cancel: &CancelToken) -> Result<reader_3d::Viewer3D> {
        self.decode_model_3d(page, index, limits, cancel).map(|(scene, info)| crate::pdf3d::viewer_for(scene, &info))
    }

    /// Whether page `page` has annotations other than links, form fields and popups: something a
    /// click could pick. Cheap: it reads the page's annotation list, no more.
    pub fn has_markup(&self, page: usize) -> bool {
        self.inner.backend.has_markup(page)
    }

    /// How many form fields' boxes (widget annotations) page `page` has. Cheap, as
    /// [`Document::has_markup`].
    pub fn form_fields(&self, page: usize) -> usize {
        self.inner.backend.form_fields(page)
    }

    /// Whether the document contains any playable audio or video (Sound, Movie, Screen or
    /// RichMedia annotations, or sound/rendition actions). The first query may visit every page; opening
    /// a document or asking about one page need not pay for that scan.
    pub fn has_media(&self) -> bool {
        *self.inner.has_media.get_or_init(|| self.inner.backend.has_media())
    }

    /// The document's media on `page`, read once and kept (a page without media is remembered
    /// as such, at no allocation). Dictionaries only: no clip is decoded.
    pub fn media(&self, page: usize) -> Arc<[crate::media::PageMedia]> {
        if let Some(entry) = self.inner.media.lock().unwrap().get(page) {
            return match entry {
                MediaEntry::None => Arc::new([]),
                MediaEntry::Some(list) => list.clone(),
            };
        }
        let list: Arc<[crate::media::PageMedia]> = if page < self.page_count() { self.inner.backend.media(page).into() } else { Arc::new([]) };
        let entry = if list.is_empty() { MediaEntry::None } else { MediaEntry::Some(list.clone()) };
        self.inner.media.lock().unwrap().insert(page, entry, MEDIA_CACHE_PAGES);
        list
    }

    /// Whether `page` has a media annotation: the page's media read once, then answered from
    /// that cache with no allocation (the viewer asks every frame). Not from `annots`, which
    /// leaves media out by design: asked after the notes had read the page, that said no.
    pub fn has_media_on_page(&self, page: usize) -> bool {
        if let Some(entry) = self.inner.media.lock().unwrap().get(page) {
            return matches!(entry, MediaEntry::Some(_));
        }
        !self.media(page).is_empty()
    }

    /// The standard security handler's `/P` bits, `None` when the file isn't encrypted.
    pub fn permissions(&self) -> Option<u32> {
        self.inner.backend.permissions()
    }

    /// What the document's encryption allows (for `/P /TF` and copying clips out).
    pub fn rights(&self) -> crate::media::DocRights {
        crate::media::DocRights { encrypted: self.is_encrypted(), owner: self.inner.backend.is_owner_authenticated(), permissions: self.inner.backend.permissions() }
    }

    /// Open one media source as a random-access stream. A compressed or encrypted clip at most
    /// the in-memory cap is decoded into RAM; a larger one goes to a private spill file only
    /// when `temp_file` and `rights` permit, and fails with `Unsupported` when they don't.
    pub fn open_media_stream(&self, source: &crate::media::MediaSource, rights: crate::media::DocRights, temp_file: crate::media::TempFile) -> Result<crate::media::MediaStream> {
        self.inner.backend.open_media_stream(source, rights, temp_file)
    }

    /// Write one media source's bytes to `w` (filters applied, a legacy `/Sound` as a WAV).
    pub fn write_media(&self, source: &crate::media::MediaSource, w: &mut dyn std::io::Write, rights: crate::media::DocRights, temp_file: crate::media::TempFile) -> Result<u64> {
        self.inner.backend.write_media(source, w, rights, temp_file)
    }

    /// Open the media at `index` of `page` (its place in [`Document::media`]) with the document's
    /// own rights and its declared `/P /TF`.
    pub fn open_page_media(&self, page: usize, index: usize, rights: crate::media::DocRights) -> Result<crate::media::MediaStream> {
        let media = self.media(page);
        let entry = media.get(index).ok_or_else(|| Error::new(ErrorKind::InvalidArgument, format!("page {page} has no media at {index}")))?;
        self.open_media_stream(&entry.source, rights, entry.temp_file)
    }

    /// Write the media at `index` of `page` to `w`.
    pub fn write_page_media(&self, page: usize, index: usize, w: &mut dyn std::io::Write, rights: crate::media::DocRights) -> Result<u64> {
        let media = self.media(page);
        let entry = media.get(index).ok_or_else(|| Error::new(ErrorKind::InvalidArgument, format!("page {page} has no media at {index}")))?;
        self.write_media(&entry.source, w, rights, entry.temp_file)
    }

    /// An outline made from the contents pages' links or the headings (see
    /// [`crate::outline::generate_from`]), to offer when it has none (or a poor one).
    pub fn generate_outline(&self, from: crate::outline::GenerateFrom, cancel: &CancelToken) -> Result<crate::outline::Generated> {
        crate::outline::generate_from(self, from, cancel)
    }

    pub(crate) fn backend(&self) -> &dyn Backend {
        self.inner.backend.as_ref()
    }

    /// Rasterise a page region. Call from any thread.
    pub fn render(&self, req: &RenderRequest, cancel: &CancelToken) -> Result<Bitmap> {
        crate::error::contained(ErrorKind::Render, "drawing the page", || self.inner.backend.rasterizer().render(req, cancel))
    }

    /// Rasterise for output: fail rather than return a partially drawn page.
    pub fn render_complete(&self, req: &RenderRequest, cancel: &CancelToken) -> Result<Bitmap> {
        self.render(req, cancel)?.require_complete(req.page)
    }

    /// Rasterise a page region with `turn_on` then `turn_off` applied to the document's default
    /// layer state, without changing the document's own state (a print, a preview).
    pub fn render_with_layers(&self, req: &RenderRequest, turn_on: &[LayerId], turn_off: &[LayerId], preserve_rb: bool, cancel: &CancelToken) -> Result<Bitmap> {
        crate::error::contained(ErrorKind::Render, "drawing the page", || self.inner.backend.render_with_layers(req, turn_on, turn_off, preserve_rb, cancel))
    }

    /// Rasterise a page region straight into the caller's `pixels` (premultiplied RGBA8, rows
    /// `stride` pixels apart, room for the region's rows; see `Rasterizer::render_into`): no
    /// bitmap of its own, no copy. The bitmap returned describes the region drawn, without data.
    pub fn render_into(&self, req: &RenderRequest, pixels: &mut [u8], stride: u32, cancel: &CancelToken) -> Result<Bitmap> {
        crate::error::contained(ErrorKind::Render, "drawing the page", || self.inner.backend.rasterizer().render_into(req, pixels, stride, cancel))
    }

    /// The page's display list at `scale`, interpreted once and cached with the CPU tiles'
    /// lists, for a rasteriser outside the core (`reader-render-gpu`). `None` when the page
    /// can't be recorded (soft masks, pattern stencils, past the size or drawing budget): draw
    /// it with [`Document::render`] instead. Blocks while the page is interpreted.
    pub fn display_list(&self, page: usize, scale: f32, opts: crate::display::ListOptions) -> Option<crate::display::PageList> {
        let _tag = crate::memtag::scope(crate::memtag::Tag::Record);
        self.inner.backend.display_list(page, scale, opts)
    }

    /// Forget the display lists of `pages` with glyphs as outlines (`vector`: what GPU scenes are
    /// encoded from, not needed once they are) or as bitmaps (CPU tiles', once the GPU draws the
    /// pages); recorded again if asked for.
    pub fn forget_lists(&self, pages: std::ops::Range<usize>, vector: bool) {
        self.inner.backend.forget_lists(pages, vector);
    }

    fn build(&self, page: usize) -> Result<(TextPage, PageAnalysis)> {
        let size = self.page_size(page)?;
        let content = self.inner.backend.content(page)?;
        let mut analysis = analyze(size, &content);
        let mut tp = TextPage::from_glyphs(page, size, &content.glyphs);
        tp.source = self.inner.backend.text_source();
        let images: Vec<Rect> = content.images.iter().map(|q| q.bbox()).collect();
        let invisible: Vec<(Rect, &str)> = content.glyphs.iter().filter(|g| g.invisible && !g.text.trim().is_empty()).map(|g| (g.quad.bbox(), g.text.as_str())).collect();
        self.inner
            .regions
            .lock()
            .unwrap()
            .insert(page, crate::ocr::plan(size, &tp, &images, &invisible), REGION_CACHE_PAGES);
        if let Some(ocr) = self.inner.ocr.lock().unwrap().get(&page).cloned() {
            tp = tp.with_ocr(&ocr);
            analysis.ocr = ocr.word_count() > 0;
        }
        Ok((tp, analysis))
    }

    /// One page's text without its analysis or OCR plan, for transient reads: the plan would
    /// stay in `Inner::regions` for every page of a one-shot scan.
    fn build_transient(&self, page: usize) -> Result<TextPage> {
        let size = self.page_size(page)?;
        let content = self.inner.backend.content(page)?;
        let mut tp = TextPage::from_glyphs(page, size, &content.glyphs);
        tp.source = self.inner.backend.text_source();
        if let Some(ocr) = self.inner.ocr.lock().unwrap().get(&page).cloned() {
            tp = tp.with_ocr(&ocr);
        }
        Ok(tp)
    }

    /// The page read with styles, for conversion (`reader-export`): its text layer with each
    /// character's style (`TextPage::from_content`, plus OCR words once [`Document::set_ocr`]
    /// gave them), and what it draws, with fonts and ruling lines. Not cached; slower than
    /// [`Document::text_page`], which it doesn't touch.
    pub fn styled_page(&self, page: usize) -> Result<(TextPage, PageContent)> {
        let size = self.page_size(page)?;
        let content = self.inner.backend.content_styled(page)?;
        let mut tp = TextPage::from_content(page, size, &content);
        tp.source = self.inner.backend.text_source();
        if let Some(ocr) = self.inner.ocr.lock().unwrap().get(&page).cloned() {
            tp = tp.with_ocr(&ocr);
        }
        Ok((tp, content))
    }

    /// The text the page holds and doesn't show, by reason, each laid out as a page of its own.
    /// Text that is also shown at the same place isn't listed. Not cached. Text drawn in the
    /// colour of what's under it, or under a picture, isn't found: that takes its pixels.
    pub fn hidden_text(&self, page: usize) -> Result<Vec<(HiddenBy, TextPage)>> {
        let size = self.page_size(page)?;
        let hidden = self.inner.backend.hidden_glyphs(page)?;
        let source = self.inner.backend.text_source();
        Ok(hidden
            .into_iter()
            .map(|(by, glyphs)| {
                let mut tp = TextPage::from_glyphs(page, size, &glyphs);
                tp.source = source;
                (by, tp)
            })
            .filter(|(_, tp)| !tp.lines.is_empty())
            .collect())
    }

    /// The page's text layer (PDF text, plus OCR words once [`Document::set_ocr`] gave them).
    pub fn text_page(&self, page: usize) -> Result<Arc<TextPage>> {
        {
            let mut c = self.inner.text.lock().unwrap();
            c.tick += 1;
            let tick = c.tick;
            if let Some((tp, t)) = c.pages.get_mut(&page) {
                *t = tick;
                return Ok(tp.clone());
            }
        }
        let (tp, analysis) = self.build(page)?;
        let tp = Arc::new(tp);
        self.inner.analysis.lock().unwrap().insert(page, analysis, ANALYSIS_CACHE_PAGES);
        let mut c = self.inner.text.lock().unwrap();
        let tick = c.tick;
        c.pages.insert(page, (tp.clone(), tick));
        if c.pages.len() > TEXT_CACHE_PAGES
            && let Some(old) = c.pages.iter().min_by_key(|(_, (_, t))| *t).map(|(k, _)| *k)
        {
            c.pages.remove(&old);
        }
        Ok(tp)
    }

    /// The page's text layer without adding it to the text cache or the analysis and OCR region
    /// caches (a cached copy is reused), for work that walks many pages.
    pub fn text_page_transient(&self, page: usize) -> Result<Arc<TextPage>> {
        let cached = self.inner.text.lock().unwrap().pages.get(&page).map(|(t, _)| t.clone());
        match cached {
            Some(t) => Ok(t),
            None => Ok(Arc::new(self.build_transient(page)?)),
        }
    }

    /// The page's text as the file holds it, without OCR words: a comparison compares the files,
    /// whatever has been recognised on either side so far.
    pub(crate) fn text_page_pdf(&self, page: usize) -> Result<Arc<TextPage>> {
        let recognised = self.inner.ocr.lock().unwrap().get(&page).is_some_and(|o| o.word_count() > 0);
        if !recognised {
            return self.text_page_transient(page);
        }
        let content = self.inner.backend.content(page)?;
        let mut tp = TextPage::from_glyphs(page, self.page_size(page)?, &content.glyphs);
        tp.source = self.inner.backend.text_source();
        Ok(Arc::new(tp))
    }

    #[cfg_attr(not(feature = "threads"), allow(dead_code, reason = "the background index build is threads only"))]
    pub(crate) fn text_index(&self) -> &TextIndex {
        &self.inner.index
    }

    #[cfg_attr(not(feature = "threads"), allow(dead_code, reason = "the background index build is threads only"))]
    pub(crate) fn downgrade(&self) -> WeakDocument {
        WeakDocument(Arc::downgrade(&self.inner))
    }

    /// What the page is made of (text, scan, graphics). Interprets the page once.
    pub fn analyze(&self, page: usize) -> Result<PageAnalysis> {
        if let Some(a) = self.inner.analysis.lock().unwrap().get(page).copied() {
            return Ok(a);
        }
        self.text_page(page)?;
        if let Some(a) = self.inner.analysis.lock().unwrap().get(page).copied() {
            return Ok(a);
        }
        // Evicted while the page's text stayed cached: build the analysis again.
        let (_, a) = self.build(page)?;
        self.inner.analysis.lock().unwrap().insert(page, a, ANALYSIS_CACHE_PAGES);
        Ok(a)
    }

    /// The page's analysis if it has been computed (never interprets the page).
    pub fn cached_analysis(&self, page: usize) -> Option<PageAnalysis> {
        self.inner.analysis.lock().unwrap().get(page).copied()
    }

    /// The OCR hook: words recognised on `page`, in page space, become part of its text
    /// layer (whole page if it has no text, else only where it has none).
    pub fn set_ocr(&self, page: usize, ocr: OcrPage) -> Result<()> {
        self.page_size(page)?;
        self.inner.ocr.lock().unwrap().insert(page, Arc::new(ocr));
        self.inner.text.lock().unwrap().pages.remove(&page);
        self.inner.analysis.lock().unwrap().remove(page);
        self.inner.semantics.lock().unwrap().remove(page);
        self.inner.text_epoch.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.inner.index.invalidate(page);
        Ok(())
    }

    /// What automatic OCR recognises on `page` ([`crate::ocr::plan`]): the whole page for a scan
    /// (mostly image, no usable text of its own), nothing otherwise.
    pub fn ocr_regions(&self, page: usize) -> Result<Vec<OcrRegion>> {
        if let Some(r) = self.inner.regions.lock().unwrap().get(page) {
            return Ok(r.clone());
        }
        self.text_page(page)?;
        if let Some(r) = self.inner.regions.lock().unwrap().get(page) {
            return Ok(r.clone());
        }
        // Cached text outlived its plan (an eviction): rebuild both from the page.
        let (_, _) = self.build(page)?;
        Ok(self.inner.regions.lock().unwrap().get(page).cloned().unwrap_or_default())
    }

    /// [`Document::ocr_regions`] if the page has been analysed already, without analysing it.
    pub fn ocr_regions_known(&self, page: usize) -> Option<Vec<OcrRegion>> {
        self.inner.regions.lock().unwrap().get(page).cloned()
    }

    /// The recognised text of `page`, if it has been recognised.
    pub fn ocr_page(&self, page: usize) -> Option<Arc<OcrPage>> {
        self.inner.ocr.lock().unwrap().get(&page).cloned()
    }

    /// Recognise `page` (its [`Document::ocr_regions`], or all of it with `force`) and join the
    /// words to its text layer, so text, selection and search include them. Pages with nothing
    /// to recognise get an empty result. Already-recognised pages return the stored result, unless
    /// `force` asks for the page again (another recogniser may read it better: Windows' own, then
    /// PP-OCR once its models are here); the cache still answers for the same recogniser.
    pub fn recognize(&self, page: usize, r: &dyn Recognizer, params: OcrParams, cancel: &CancelToken) -> Result<Arc<OcrPage>> {
        self.recognize_cached(page, r, params, None, cancel)
    }

    /// [`Document::recognize`], first looking in `cache` (keyed by this file's bytes, the
    /// page, `params` and the recogniser's [`Recognizer::cache_id`]) and storing a new
    /// result there. An encrypted document's pages skip the cache: their text would be on disk
    /// in clear, readable without the password. Blocks on disk: call it off the UI thread.
    #[allow(unused_variables)]
    pub fn recognize_cached(&self, page: usize, r: &dyn Recognizer, params: OcrParams, cache: Option<&crate::ocr::OcrCacheRef>, cancel: &CancelToken) -> Result<Arc<OcrPage>> {
        let cache = cache.filter(|_| !self.is_encrypted());
        if let Some(done) = self.ocr_page(page)
            && !params.force
        {
            return Ok(done);
        }
        #[cfg(feature = "ocr")]
        let key = || {
            cache?;
            let id = r.cache_id()?;
            let file = self.file_hash()?;
            let settings = format!("force={} dpi={}", params.force, params.dpi);
            Some(crate::ocr::OcrCache::key(&file, page, &settings, &id))
        };
        #[cfg(feature = "ocr")]
        let before = key();
        #[cfg(feature = "ocr")]
        if let (Some(c), Some(k)) = (cache, &before)
            && let Some(hit) = c.get(k)
        {
            return Ok(self.store_ocr(page, hit));
        }
        let out = self.recognize_now(page, r, params, cancel)?;
        // Stored under the key as soon as there is one (the hash may have come in meanwhile).
        #[cfg(feature = "ocr")]
        if let (Some(c), Some(k)) = (cache, before.or_else(key)) {
            c.put(&k, &out);
        }
        Ok(self.store_ocr(page, out))
    }

    /// The file's hash for the OCR cache: worked out here, unless it is being worked out in the
    /// background (`None` until it's done: the page is recognised without the cache).
    #[cfg(feature = "ocr")]
    fn file_hash(&self) -> Option<[u8; 32]> {
        if let Some(h) = self.inner.file_hash.get() {
            return *h;
        }
        if self.inner.hashing.load(std::sync::atomic::Ordering::Acquire) {
            return None;
        }
        *self.inner.file_hash.get_or_init(|| self.inner.backend.bytes().map(|b| *blake3::hash(b).as_bytes()))
    }

    /// Work out the file's hash for the OCR cache on a background thread, so the first pages
    /// recognised don't wait for it (half a second for a 500 MB scan). Pages recognised before
    /// it's done skip the cache lookup, and are stored once it's done. Does nothing the second
    /// time, or without OCR.
    pub fn hash_file_in_background(&self) {
        #[cfg(feature = "ocr")]
        if self.inner.file_hash.get().is_none() && !self.inner.hashing.swap(true, std::sync::atomic::Ordering::AcqRel) {
            let weak = self.downgrade();
            let _ = std::thread::Builder::new().name("ocr-file-hash".into()).spawn(move || {
                if let Some(d) = weak.upgrade() {
                    d.inner.file_hash.get_or_init(|| d.inner.backend.bytes().map(|b| *blake3::hash(b).as_bytes()));
                }
            });
        }
    }

    fn store_ocr(&self, page: usize, out: OcrPage) -> Arc<OcrPage> {
        let out = Arc::new(out);
        self.inner.ocr.lock().unwrap().insert(page, out.clone());
        self.inner.text.lock().unwrap().pages.remove(&page);
        self.inner.semantics.lock().unwrap().remove(page);
        self.inner.text_epoch.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // What the page draws is the same: only whether its text has recognised words changes.
        if let Some(a) = self.inner.analysis.lock().unwrap().get_mut(page) {
            a.ocr = out.word_count() > 0;
        }
        self.inner.index.invalidate(page);
        out
    }

    fn recognize_now(&self, page: usize, r: &dyn Recognizer, params: OcrParams, cancel: &CancelToken) -> Result<OcrPage> {
        let t0 = crate::par::Instant::now();
        let size = self.page_size(page)?;
        let regions = if params.force {
            vec![OcrRegion { rect: Rect::new(0.0, 0.0, size.w, size.h), whole_page: true }]
        } else {
            self.ocr_regions(page)?
        };
        let mut out = OcrPage { regions: regions.clone(), ..Default::default() };
        for (n, region) in regions.iter().enumerate() {
            if cancel.is_cancelled() {
                return Err(Error::cancelled());
            }
            let long = region.rect.width().max(region.rect.height()).max(1.0);
            let scale = (params.dpi / 72.0).min(crate::ocr::OCR_MAX_SIDE / long);
            let mut req = RenderRequest { annotations: false, ..RenderRequest::page(page, scale) };
            if !region.whole_page {
                req = req.region(crate::geom::PixelRect::covering(region.rect, scale));
            }
            let image = self.render_complete(&req, cancel)?;
            let mut got = r.recognize(&image, cancel)?;
            for l in &mut got.lines {
                l.block += 1000 * n as u32;
            }
            out.engine = got.engine;
            out.lines.extend(got.lines);
        }
        out.ms = t0.elapsed().as_secs_f32() * 1000.0;
        Ok(out)
    }

    /// Search the document on all cores through its text index (see `text_index.rs`): pages in
    /// `req`'s order from its start page, `on` called on this thread with each page's matches
    /// in that order and with progress, until it returns false. Pages not yet indexed are
    /// interpreted and indexed on the way; with `build_index` the rest are indexed in the
    /// background. A query that narrows a recent one (one more letter typed) only searches the
    /// pages where that one matched. Returns `cancelled` within milliseconds of `cancel`.
    pub fn find(&self, req: &FindRequest, cancel: &CancelToken, mut on: impl FnMut(FindEvent) -> bool) -> Result<FindSummary> {
        self.inner.index.find(self, req, cancel, &mut on)
    }

    /// One page's matches of `query` (up to `limit` offsets) and their count, from the index
    /// when the page is in it.
    pub fn find_on_page(&self, page: usize, query: &Query, limit: usize) -> Result<(usize, Vec<TextMatch>)> {
        self.page_size(page)?;
        let (pt, _) = self.inner.index.page_text(self, page)?;
        let mut out = Vec::new();
        let n = query.find_in(&pt, &mut Scratch::default(), &mut out, limit);
        Ok((n, out))
    }

    /// Search the document and deliver each hit page's hits (rectangles included) on this
    /// thread in search order, like [`Document::find`]. A page already in the index has its
    /// hits resolved lazily, only if its hits are delivered.
    pub fn search_hits(&self, req: &FindRequest, cancel: &CancelToken, mut on_hit: impl FnMut(usize, Vec<SearchHit>) -> bool) -> Result<()> {
        self.inner.index.search_hits(self, req, cancel, &mut on_hit)
    }

    /// Search one page without keeping its text or search text in a cache: extracts the page
    /// (or reuses its cached text layer), returns up to `max_matches` matches as hits with
    /// rectangles, and the page's text layer for context. For one-shot scans over many pages.
    pub fn search_page_transient(&self, page: usize, query: &Query, max_matches: usize) -> Result<(Arc<TextPage>, Vec<SearchHit>)> {
        let tp = self.text_page_transient(page)?;
        if max_matches == 0 {
            return Ok((tp, Vec::new()));
        }
        let pt = PageText::build(&tp);
        let mut matches = Vec::new();
        query.find_in(&pt, &mut Scratch::default(), &mut matches, max_matches);
        let hits = tp.hits_for(&matches);
        Ok((tp, hits))
    }

    /// Caret ranges and highlight rectangles for matches on `page` (from `find`), from the
    /// page's text layer: call it for pages whose hits are shown.
    pub fn resolve_matches(&self, page: usize, matches: &[TextMatch]) -> Result<Vec<SearchHit>> {
        Ok(self.text_page(page)?.hits_for(matches))
    }

    /// Surrounding text snippets for every match of `query` on `page`, without computing
    /// highlight rectangles or retaining the page in the text-page cache.
    pub fn search_snippets(&self, page: usize, query: &Query, context: usize) -> Result<Vec<SearchSnippet>> {
        // `find_on_page`, keeping the text layer when the page had to be extracted for it, so it
        // isn't extracted twice ("the" on the PDF spec's first 200 pages: 343 -> 175 ms).
        self.page_size(page)?;
        let (pt, _, extracted) = self.inner.index.page_text_inner(self, page, true)?;
        let mut matches = Vec::new();
        query.find_in(&pt, &mut Scratch::default(), &mut matches, usize::MAX);
        if matches.is_empty() {
            return Ok(Vec::new());
        }
        let tp = extracted.map_or_else(|| self.text_page_transient(page), Ok)?;
        Ok(tp.snippets_for(&matches, context))
    }

    /// The text index's byte budget for this document (default `text_index::DEFAULT_BUDGET`).
    pub fn set_text_index_budget(&self, bytes: usize) {
        self.inner.index.set_budget(bytes);
    }

    /// Hand memory freed by a pass over many pages back to the system (glibc keeps freed
    /// buffers in per-thread arenas): call it every few hundred pages of a one-shot scan.
    pub fn release_memory(&self) {
        self.inner.semantics.lock().unwrap().clear();
        crate::text_index::release_memory();
    }

    /// Let go of the pages' text and per-page metadata kept for selection, search and notes
    /// (memory pressure, with `trim_caches`): extracted again when asked for; searches extract
    /// the pages no longer indexed, and the index isn't built up again. Recognised OCR words stay.
    pub fn trim_text(&self) {
        self.inner.text.lock().unwrap().pages = HashMap::new();
        self.inner.analysis.lock().unwrap().clear();
        self.inner.regions.lock().unwrap().clear();
        self.inner.annots.lock().unwrap().clear();
        self.inner.media.lock().unwrap().clear();
        self.inner.semantics.lock().unwrap().clear();
        let budget = self.inner.index.budget();
        self.inner.index.set_budget(0);
        self.inner.index.set_budget(budget);
    }

    /// Let go of the per-page caches (text, analysis, OCR regions, annotations, media) outside
    /// `keep` pages, shrinking their maps. The search index and recognised OCR words stay.
    pub fn trim_page_caches(&self, keep: std::ops::Range<usize>) {
        {
            let mut c = self.inner.text.lock().unwrap();
            retain_pages(&mut c.pages, &keep);
        }
        self.inner.analysis.lock().unwrap().retain(|page| keep.contains(page));
        self.inner.regions.lock().unwrap().retain(|page| keep.contains(page));
        self.inner.annots.lock().unwrap().retain(|page| keep.contains(page));
        self.inner.media.lock().unwrap().retain(|page| keep.contains(page));
        self.inner.semantics.lock().unwrap().retain(|page| keep.contains(page));
    }

    /// Search `pages` in order, calling `on_hit` (on this thread, in page order) for each page
    /// with hits, rectangles included; stops early when `cancel` is set or `on_hit` returns
    /// false. Runs on `find` (parallel, indexed), computing each hit page's rectangles from the
    /// same extraction that searched it; `find` with `resolve_matches` for the pages on screen
    /// avoids computing rectangles for every hit.
    pub fn search(
        &self,
        query: &str,
        opts: SearchOptions,
        pages: impl IntoIterator<Item = usize>,
        cancel: &CancelToken,
        mut on_hit: impl FnMut(usize, Vec<SearchHit>) -> bool,
    ) -> Result<()> {
        let Ok(query) = Query::new(query, opts) else { return Ok(()) };
        let req = FindRequest { pages: Some(pages.into_iter().collect()), max_matches: usize::MAX, ..FindRequest::new(query) };
        self.search_hits(&req, cancel, &mut on_hit)
    }

    /// The text a selection covers, pages joined by a newline.
    pub fn selection_text(&self, sel: &Selection) -> Result<String> {
        let (a, b) = sel.range();
        let mut out = String::new();
        for p in a.page..=b.page.min(self.page_count().saturating_sub(1)) {
            let tp = self.text_page(p)?;
            if let Some(r) = sel.page_range(p, tp.chars.len()) {
                let s = tp.text_range(r);
                if !s.is_empty() {
                    if !out.is_empty() {
                        out.push('\n');
                    }
                    out.push_str(&s);
                }
            }
        }
        Ok(out)
    }
}
