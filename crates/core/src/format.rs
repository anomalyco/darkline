#![forbid(unsafe_code)]
//! The format-plugin seam: what a document format is, how it is recognised and opened, and the
//! optional capabilities a backend can expose beside PDF.

use crate::error::{Error, ErrorKind};
use crate::render::CancelToken;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, RwLock};

/// File bytes shared by a document and its source without copying.
pub type SharedBytes = Arc<dyn AsRef<[u8]> + Send + Sync>;

/// How many leading bytes are searched for a PDF header. The header is allowed within the first
/// 1024 bytes by ISO 32000-1, and files with a small prefix before it occur in practice.
pub const PDF_HEADER_SNIFF_LEN: usize = 1024;

/// Whether the bytes carry a PDF header (at the start or within the sniff window).
pub fn has_pdf_header(bytes: &[u8]) -> bool {
    if bytes.starts_with(b"%PDF-") {
        return true;
    }
    let head = &bytes[..bytes.len().min(PDF_HEADER_SNIFF_LEN)];
    memchr::memmem::find(head, b"%PDF-").is_some()
}

/// The stable identity of a document format.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum FormatId {
    Pdf,
    Epub,
    Djvu,
    Ofd,
    Other(&'static str),
}

impl FormatId {
    /// Stable machine-readable code used in error messages and settings.
    pub const fn code(self) -> &'static str {
        match self {
            Self::Pdf => "pdf",
            Self::Epub => "epub",
            Self::Djvu => "djvu",
            Self::Ofd => "ofd",
            Self::Other(s) => s,
        }
    }

    /// Human-readable format name.
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Pdf => "PDF",
            Self::Epub => "EPUB",
            Self::Djvu => "DjVu",
            Self::Ofd => "OFD",
            Self::Other(s) => s,
        }
    }

    pub const fn is_pdf(self) -> bool {
        matches!(self, Self::Pdf)
    }

    /// Stable number for FFI callers.
    pub const fn ffi_code(self) -> u32 {
        match self {
            Self::Pdf => 0,
            Self::Epub => 1,
            Self::Djvu => 2,
            Self::Ofd => 3,
            Self::Other(_) => 255,
        }
    }

    /// The enabled-formats mask bit for a format with one (PDF is always enabled).
    pub const fn mask_bit(self) -> Option<u32> {
        match self {
            Self::Epub => Some(FormatRegistry::FORMAT_BIT_EPUB),
            Self::Djvu => Some(FormatRegistry::FORMAT_BIT_DJVU),
            Self::Ofd => Some(FormatRegistry::FORMAT_BIT_OFD),
            Self::Pdf | Self::Other(_) => None,
        }
    }

    /// Parse a stable code, including a registered format's settings id.
    pub fn from_code(code: &str) -> Option<Self> {
        match code {
            "pdf" => Some(Self::Pdf),
            "epub" => Some(Self::Epub),
            "djvu" => Some(Self::Djvu),
            "ofd" => Some(Self::Ofd),
            _ => FormatRegistry::global().find_by_settings_id(code).map(|m| m.id),
        }
    }
}

/// What a format can do, as a small bit set (manual so the core keeps no external dependency).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct FormatCapabilities(pub u32);

impl FormatCapabilities {
    pub const EMPTY: Self = Self(0);
    pub const FIXED_PAGE: Self = Self(1 << 0);
    pub const REFLOWABLE: Self = Self(1 << 1);
    pub const EDITABLE: Self = Self(1 << 2);
    pub const TEXT: Self = Self(1 << 3);
    pub const OUTLINE: Self = Self(1 << 4);
    pub const LINKS: Self = Self(1 << 5);
    pub const FORMS: Self = Self(1 << 6);
    pub const LAYERS: Self = Self(1 << 7);
    pub const ANNOTATIONS: Self = Self(1 << 8);
    pub const SIGNATURES: Self = Self(1 << 9);
    pub const VISUAL_SEALS: Self = Self(1 << 10);
    pub const ATTACHMENTS: Self = Self(1 << 11);
    pub const MEDIA: Self = Self(1 << 12);
    pub const MODEL_3D: Self = Self(1 << 13);
    pub const SCRIPTS: Self = Self(1 << 14);
    pub const DISPLAY_LIST: Self = Self(1 << 15);
    pub const OCR_CANDIDATE: Self = Self(1 << 16);
    pub const CONVERT_TO_PDF: Self = Self(1 << 17);
    pub const SYNCTEX: Self = Self(1 << 18);

    const ALL_BITS: u32 = Self::EMPTY.0
        | Self::FIXED_PAGE.0
        | Self::REFLOWABLE.0
        | Self::EDITABLE.0
        | Self::TEXT.0
        | Self::OUTLINE.0
        | Self::LINKS.0
        | Self::FORMS.0
        | Self::LAYERS.0
        | Self::ANNOTATIONS.0
        | Self::SIGNATURES.0
        | Self::VISUAL_SEALS.0
        | Self::ATTACHMENTS.0
        | Self::MEDIA.0
        | Self::MODEL_3D.0
        | Self::SCRIPTS.0
        | Self::DISPLAY_LIST.0
        | Self::OCR_CANDIDATE.0
        | Self::CONVERT_TO_PDF.0
        | Self::SYNCTEX.0;

    /// What a PDF backend offers.
    pub const PDF_DEFAULT: Self = Self(
        Self::ALL_BITS & !(Self::REFLOWABLE.0 | Self::VISUAL_SEALS.0 | Self::CONVERT_TO_PDF.0),
    );

    pub const fn from_bits(bits: u32) -> Self {
        Self(bits)
    }
    pub const fn bits(self) -> u32 {
        self.0
    }
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }
    pub const fn is_read_only(self) -> bool {
        !self.is_editable()
    }
    pub const fn is_editable(self) -> bool {
        self.contains(Self::EDITABLE)
    }
    pub const fn is_reflowable(self) -> bool {
        self.contains(Self::REFLOWABLE)
    }
    pub const fn is_fixed_page(self) -> bool {
        self.contains(Self::FIXED_PAGE)
    }
    pub const fn can_convert_to_pdf(self) -> bool {
        self.contains(Self::CONVERT_TO_PDF)
    }
    pub const fn supports_ocr(self) -> bool {
        self.contains(Self::OCR_CANDIDATE)
    }

    /// Feature names in a stable order, for CLI and MCP JSON.
    pub fn names(self) -> Vec<&'static str> {
        const TABLE: [(FormatCapabilities, &str); 19] = [
            (FormatCapabilities::FIXED_PAGE, "fixed_page"),
            (FormatCapabilities::REFLOWABLE, "reflowable"),
            (FormatCapabilities::EDITABLE, "editable"),
            (FormatCapabilities::TEXT, "text"),
            (FormatCapabilities::OUTLINE, "outline"),
            (FormatCapabilities::LINKS, "links"),
            (FormatCapabilities::FORMS, "forms"),
            (FormatCapabilities::LAYERS, "layers"),
            (FormatCapabilities::ANNOTATIONS, "annotations"),
            (FormatCapabilities::SIGNATURES, "signatures"),
            (FormatCapabilities::VISUAL_SEALS, "visual_seals"),
            (FormatCapabilities::ATTACHMENTS, "attachments"),
            (FormatCapabilities::MEDIA, "media"),
            (FormatCapabilities::MODEL_3D, "model_3d"),
            (FormatCapabilities::SCRIPTS, "scripts"),
            (FormatCapabilities::DISPLAY_LIST, "display_list"),
            (FormatCapabilities::OCR_CANDIDATE, "ocr_candidate"),
            (FormatCapabilities::CONVERT_TO_PDF, "convert_to_pdf"),
            (FormatCapabilities::SYNCTEX, "synctex"),
        ];
        TABLE.iter().filter(|(flag, _)| self.contains(*flag)).map(|(_, name)| *name).collect()
    }
}

impl std::ops::BitOr for FormatCapabilities {
    type Output = Self;
    fn bitor(self, other: Self) -> Self {
        self.union(other)
    }
}

/// A stable place in a document: a page and optional top, a block in a reflowable flow, or a
/// named location.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum DocLocation {
    Page { page: usize, top: Option<f32> },
    Flow { spine: u32, block: u32, char_offset: u32, anchor: Option<String> },
    Named(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum ReflowFont {
    Publisher,
    Serif,
    Sans,
    Mono,
    Named(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum ReflowAlign {
    Publisher,
    Start,
    Justify,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum PaginationMode {
    Paginated,
    ContinuousChapter,
}

/// Options for a reflowable layout. Defaults are A5 with publisher-like margins.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ReflowOptions {
    pub page_width_pt: f32,
    pub page_height_pt: f32,
    pub font: ReflowFont,
    pub font_size_pt: f32,
    pub line_height: f32,
    pub margin_horizontal_pt: f32,
    pub margin_vertical_pt: f32,
    pub align: ReflowAlign,
    pub hyphenate: bool,
    pub publisher_styles: bool,
    pub pagination: PaginationMode,
    pub eager: bool,
}

impl Default for ReflowOptions {
    fn default() -> Self {
        Self {
            page_width_pt: 420.0,
            page_height_pt: 595.0,
            font: ReflowFont::Publisher,
            font_size_pt: 12.0,
            line_height: 1.45,
            margin_horizontal_pt: 48.0,
            margin_vertical_pt: 42.0,
            align: ReflowAlign::Publisher,
            hyphenate: true,
            publisher_styles: true,
            pagination: PaginationMode::Paginated,
            eager: false,
        }
    }
}

/// Whether every page of a reflowable document has been laid out yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum PaginationState {
    Exact,
    Provisional { laid_out: usize, total_spine: usize },
}

#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct NotePreview {
    pub title: Option<String>,
    pub text: String,
    pub page: Option<usize>,
    pub top: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum SealStatus {
    NotVerified,
    Verified,
    Invalid,
}

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SealInfo {
    pub id: String,
    pub name: String,
    pub signer: Option<String>,
    pub signed_at: Option<String>,
    pub page: usize,
    pub rect: [f32; 4],
    pub status: SealStatus,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AttachmentMeta {
    pub name: String,
    pub description: Option<String>,
    pub mime_type: Option<String>,
    pub size: u64,
}

/// Bytes to open, with the file's name and path when known.
#[derive(Clone)]
pub struct DocSource {
    data: SharedBytes,
    name: Option<String>,
    path: Option<PathBuf>,
}

impl DocSource {
    pub fn from_shared(data: SharedBytes) -> Self {
        Self { data, name: None, path: None }
    }
    pub fn from_bytes(bytes: impl Into<Vec<u8>>) -> Self {
        let bytes: Vec<u8> = bytes.into();
        Self::from_shared(Arc::new(bytes))
    }
    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }
    pub fn with_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.path = Some(path.into());
        self
    }
    pub fn bytes(&self) -> &[u8] {
        self.data.as_ref().as_ref()
    }
    pub fn head(&self, n: usize) -> &[u8] {
        let bytes = self.bytes();
        &bytes[..bytes.len().min(n)]
    }
    pub fn shared(&self) -> SharedBytes {
        self.data.clone()
    }
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }
    /// Extension (without a dot), preferring the path and falling back to the name.
    pub fn extension(&self) -> Option<&str> {
        let path_ext = self.path.as_ref().and_then(|p| p.extension()).and_then(|e| e.to_str());
        path_ext.or_else(|| self.name.as_deref().and_then(|n| Path::new(n).extension()).and_then(|e| e.to_str()))
    }
}

/// How to open a document.
#[derive(Clone, Debug, Default)]
pub struct OpenOptions {
    pub password: Option<String>,
    pub reflow: Option<ReflowOptions>,
    pub eager: bool,
    pub cancel: Option<CancelToken>,
}

/// What a format plugin declares about itself.
#[derive(Clone, Copy, Debug)]
pub struct FormatMeta {
    pub id: FormatId,
    pub settings_id: &'static str,
    pub display_name: &'static str,
    pub extensions: &'static [&'static str],
    pub mime_types: &'static [&'static str],
    pub ut_types: &'static [&'static str],
    pub capabilities: FormatCapabilities,
}

/// A format implementation registered with FormatRegistry.
pub trait FormatPlugin: Send + Sync {
    fn meta(&self) -> &'static FormatMeta;
    /// Confidence 0..=255 that these bytes are this format; 0 declines.
    fn probe(&self, bytes: &[u8], ext: Option<&str>) -> u8;
    fn open(&self, source: DocSource, opts: &OpenOptions) -> crate::Result<Box<dyn crate::backend::Backend>>;
}

/// Which formats the user has enabled. PDF cannot be disabled.
#[derive(Clone, Debug, Default)]
pub struct EnabledFormats {
    disabled: BTreeSet<String>,
}

impl EnabledFormats {
    pub fn is_enabled(&self, id: FormatId) -> bool {
        id.is_pdf() || !self.disabled.contains(id.code())
    }
    pub fn set(&mut self, id: FormatId, enabled: bool) {
        if id.is_pdf() {
            return;
        }
        if enabled {
            self.disabled.remove(id.code());
        } else {
            self.disabled.insert(id.code().to_string());
        }
    }
    pub fn set_by_code(&mut self, code: &str, enabled: bool) {
        if code == FormatId::Pdf.code() {
            return;
        }
        if enabled {
            self.disabled.remove(code);
        } else {
            self.disabled.insert(code.to_string());
        }
    }
    pub fn set_mask(&mut self, mask: u32) {
        for id in [FormatId::Epub, FormatId::Djvu, FormatId::Ofd] {
            let bit = id.mask_bit().unwrap_or(0);
            self.set(id, mask & bit != 0);
        }
        #[cfg(any(test, feature = "test-format"))]
        self.set(
            crate::formats::test_format::FORMAT_ID,
            mask & FormatRegistry::FORMAT_BIT_TEST != 0,
        );
    }
    pub fn mask(&self) -> u32 {
        let mut mask = FormatRegistry::FORMAT_MASK_ALL;
        for id in [FormatId::Epub, FormatId::Djvu, FormatId::Ofd] {
            if let Some(bit) = id.mask_bit()
                && !self.is_enabled(id)
            {
                mask &= !bit;
            }
        }
        #[cfg(any(test, feature = "test-format"))]
        if !self.is_enabled(crate::formats::test_format::FORMAT_ID) {
            mask &= !FormatRegistry::FORMAT_BIT_TEST;
        }
        mask
    }
    pub fn reset(&mut self) {
        self.disabled.clear();
    }
}

struct RegistryInner {
    plugins: Vec<Arc<dyn FormatPlugin>>,
    enabled: EnabledFormats,
}

/// The process-wide (or custom) set of format plugins and the enabled-format mask.
pub struct FormatRegistry {
    has_plugins: AtomicBool,
    inner: RwLock<RegistryInner>,
}

impl FormatRegistry {
    pub const FORMAT_BIT_EPUB: u32 = 1 << 0;
    pub const FORMAT_BIT_DJVU: u32 = 1 << 1;
    pub const FORMAT_BIT_OFD: u32 = 1 << 2;
    #[cfg(any(test, feature = "test-format"))]
    pub const FORMAT_BIT_TEST: u32 = 1 << 30;
    pub const FORMAT_MASK_ALL: u32 = !0u32;

    pub fn new() -> Self {
        Self {
            has_plugins: AtomicBool::new(false),
            inner: RwLock::new(RegistryInner { plugins: Vec::new(), enabled: EnabledFormats::default() }),
        }
    }

    pub fn with_builtins() -> Self {
        let registry = Self::new();
        #[cfg(feature = "format-epub")]
        registry.register(Box::new(crate::formats::epub::EpubFormatPlugin::new()));
        #[cfg(any(test, feature = "test-format"))]
        registry.register(Box::new(crate::formats::test_format::TestFormatPlugin::new()));
        registry
    }

    pub fn global() -> &'static Self {
        static GLOBAL: LazyLock<FormatRegistry> = LazyLock::new(FormatRegistry::with_builtins);
        &GLOBAL
    }

    pub fn register(&self, plugin: Box<dyn FormatPlugin>) {
        let plugin: Arc<dyn FormatPlugin> = Arc::from(plugin);
        let settings_id = plugin.meta().settings_id;
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = inner.plugins.iter_mut().find(|p| p.meta().settings_id == settings_id) {
            *existing = plugin;
        } else {
            inner.plugins.push(plugin);
        }
        self.has_plugins.store(true, Ordering::Release);
    }

    pub fn is_empty(&self) -> bool {
        !self.has_plugins.load(Ordering::Acquire)
    }

    pub fn set_enabled(&self, id: FormatId, enabled: bool) {
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
        inner.enabled.set(id, enabled);
    }

    pub fn set_enabled_by_settings_id(&self, id: &str, enabled: bool) {
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
        let format = inner
            .plugins
            .iter()
            .map(|p| p.meta())
            .find(|m| m.settings_id == id)
            .map(|m| m.id)
            .or(match id {
                "epub" => Some(FormatId::Epub),
                "djvu" => Some(FormatId::Djvu),
                "ofd" => Some(FormatId::Ofd),
                _ => None,
            });
        if let Some(format) = format {
            inner.enabled.set(format, enabled);
        } else {
            inner.enabled.set_by_code(id, enabled);
        }
    }

    pub fn set_enabled_mask(&self, mask: u32) {
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
        inner.enabled.set_mask(mask);
    }

    pub fn enabled_mask(&self) -> u32 {
        let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
        inner.enabled.mask()
    }

    pub fn registered_mask(&self) -> u32 {
        let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
        let mut mask = 0u32;
        for plugin in &inner.plugins {
            let meta = plugin.meta();
            if let Some(bit) = meta.id.mask_bit() {
                mask |= bit;
            }
            #[cfg(any(test, feature = "test-format"))]
            if meta.id == crate::formats::test_format::FORMAT_ID {
                mask |= Self::FORMAT_BIT_TEST;
            }
        }
        mask
    }

    pub fn reset_enabled(&self) {
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
        inner.enabled.reset();
    }

    pub fn is_enabled(&self, id: FormatId) -> bool {
        if id.is_pdf() {
            return true;
        }
        let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
        inner.enabled.is_enabled(id)
    }

    pub fn all_meta(&self) -> Vec<&'static FormatMeta> {
        let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
        inner.plugins.iter().map(|p| p.meta()).collect()
    }

    pub fn enabled_meta(&self) -> Vec<&'static FormatMeta> {
        let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
        inner.plugins.iter().map(|p| p.meta()).filter(|m| inner.enabled.is_enabled(m.id)).collect()
    }

    pub fn find_by_settings_id(&self, id: &str) -> Option<&'static FormatMeta> {
        let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
        inner.plugins.iter().map(|p| p.meta()).find(|m| m.settings_id == id)
    }

    pub fn display_name(&self, id: FormatId) -> &'static str {
        let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
        inner
            .plugins
            .iter()
            .map(|p| p.meta())
            .find(|m| m.id == id)
            .map_or(id.display_name(), |m| m.display_name)
    }

    pub fn has_extension(&self, ext: &str, enabled_only: bool) -> bool {
        let ext = ext.trim_start_matches('.');
        let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
        inner.plugins.iter().any(|p| {
            let meta = p.meta();
            (!enabled_only || inner.enabled.is_enabled(meta.id))
                && meta.extensions.iter().any(|e| e.eq_ignore_ascii_case(ext))
        })
    }

    /// Every file extension the enabled formats accept, starting with PDF's.
    pub fn enabled_extensions(&self) -> Vec<&'static str> {
        let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
        let mut out = vec!["pdf"];
        for plugin in &inner.plugins {
            let meta = plugin.meta();
            if inner.enabled.is_enabled(meta.id) {
                for &ext in meta.extensions {
                    push_unique(&mut out, ext);
                }
            }
        }
        out
    }

    /// Every registered format's file extensions, enabled or not, starting with PDF's.
    pub fn all_extensions(&self) -> Vec<&'static str> {
        let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
        let mut out = vec!["pdf"];
        for plugin in &inner.plugins {
            for &ext in plugin.meta().extensions {
                push_unique(&mut out, ext);
            }
        }
        out
    }

    /// Every MIME type the enabled formats accept, starting with PDF's.
    pub fn enabled_mime_types(&self) -> Vec<&'static str> {
        let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
        let mut out = vec!["application/pdf"];
        for plugin in &inner.plugins {
            let meta = plugin.meta();
            if inner.enabled.is_enabled(meta.id) {
                for &mime in meta.mime_types {
                    push_unique(&mut out, mime);
                }
            }
        }
        out
    }

    /// Every Unix file type the enabled formats accept, starting with PDF's.
    pub fn enabled_ut_types(&self) -> Vec<&'static str> {
        let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
        let mut out = vec!["com.adobe.pdf"];
        for plugin in &inner.plugins {
            let meta = plugin.meta();
            if inner.enabled.is_enabled(meta.id) {
                for &ut in meta.ut_types {
                    push_unique(&mut out, ut);
                }
            }
        }
        out
    }

    /// The format owning an extension (a leading dot ignored, ASCII case-insensitive), and
    /// whether it is enabled.
    pub fn find_by_extension(&self, ext: &str) -> Option<(&'static FormatMeta, bool)> {
        let ext = ext.trim_start_matches('.');
        let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
        inner
            .plugins
            .iter()
            .map(|p| p.meta())
            .find(|m| m.extensions.iter().any(|e| e.eq_ignore_ascii_case(ext)))
            .map(|m| (m, inner.enabled.is_enabled(m.id)))
    }

    /// The format owning a MIME type (parameters after `;` ignored, ASCII case-insensitive), and
    /// whether it is enabled.
    pub fn find_by_mime(&self, mime: &str) -> Option<(&'static FormatMeta, bool)> {
        let mime = mime.split(';').next().unwrap_or("").trim();
        let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
        inner
            .plugins
            .iter()
            .map(|p| p.meta())
            .find(|m| m.mime_types.iter().any(|t| t.eq_ignore_ascii_case(mime)))
            .map(|m| (m, inner.enabled.is_enabled(m.id)))
    }

    /// Whether a path's extension is a PDF, or one a registered format owns (an enabled one
    /// when `enabled_only`).
    pub fn accepts_path(&self, path: &Path, enabled_only: bool) -> bool {
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            return false;
        };
        ext.eq_ignore_ascii_case("pdf") || self.has_extension(ext, enabled_only)
    }

    fn probe_with_ext(&self, bytes: &[u8], ext: Option<&str>) -> Option<(&'static FormatMeta, bool)> {
        if !self.has_plugins.load(Ordering::Acquire) {
            return None;
        }
        let (plugins, enabled): (Vec<Arc<dyn FormatPlugin>>, EnabledFormats) = {
            let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
            (inner.plugins.clone(), inner.enabled.clone())
        };
        let mut best: Option<(u8, &'static FormatMeta)> = None;
        for plugin in plugins {
            let confidence = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| plugin.probe(bytes, ext))).unwrap_or(0);
            if confidence > 0 && best.is_none_or(|(c, _)| confidence > c) {
                best = Some((confidence, plugin.meta()));
            }
        }
        best.map(|(_, meta)| (meta, enabled.is_enabled(meta.id)))
    }

    pub fn probe_bytes(&self, bytes: &[u8], name: Option<&str>) -> Option<(&'static FormatMeta, bool)> {
        let ext = name.and_then(|n| Path::new(n).extension()).and_then(|e| e.to_str());
        self.probe_with_ext(bytes, ext)
    }

    pub fn probe(&self, source: &DocSource) -> Option<(&'static FormatMeta, bool)> {
        self.probe_with_ext(source.bytes(), source.extension())
    }

    pub(crate) fn open_non_pdf(
        &self,
        source: DocSource,
        opts: &OpenOptions,
    ) -> Option<crate::Result<Box<dyn crate::backend::Backend>>> {
        if !self.has_plugins.load(Ordering::Acquire) {
            return None;
        }
        let (plugin, meta, enabled) = {
            let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
            let bytes = source.bytes();
            let ext = source.extension();
            let mut best: Option<(u8, usize)> = None;
            for (i, plugin) in inner.plugins.iter().enumerate() {
                let confidence = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| plugin.probe(bytes, ext))).unwrap_or(0);
                if confidence > 0 && best.is_none_or(|(c, _)| confidence > c) {
                    best = Some((confidence, i));
                }
            }
            if let Some((_, index)) = best {
                let plugin = inner.plugins[index].clone();
                let meta = plugin.meta();
                let enabled = inner.enabled.is_enabled(meta.id);
                (Some(plugin), meta, enabled)
            } else {
                // Unrecognised bytes with a known format's extension: report that format's
                // error instead of falling through to the PDF engine.
                let meta = ext.and_then(|ext| {
                    inner
                        .plugins
                        .iter()
                        .map(|p| p.meta())
                        .find(|m| m.extensions.iter().any(|e| e.eq_ignore_ascii_case(ext)))
                })?;
                let enabled = inner.enabled.is_enabled(meta.id);
                (None, meta, enabled)
            }
        };
        if !enabled {
            return Some(Err(Error::format_disabled(meta.id)));
        }
        let Some(plugin) = plugin else {
            return Some(Err(Error::invalid_document(meta.id, "file is damaged or incomplete")));
        };
        Some(crate::error::contained(ErrorKind::InvalidDocument, "reading the document", || plugin.open(source, opts)))
    }
}

impl Default for FormatRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// Append `value` when no entry matches it ASCII case-insensitively.
fn push_unique(list: &mut Vec<&'static str>, value: &'static str) {
    if !list.iter().any(|v| v.eq_ignore_ascii_case(value)) {
        list.push(value);
    }
}