//! Plugin package manifests, capability declarations and package validation.

use std::collections::{BTreeMap, HashSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::Fault;

/// Maximum size of a serialized plugin package in bytes.
pub const MAX_PACKAGE_BYTES: usize = 32_768;
/// Maximum source script size in bytes.
pub const MAX_SOURCE_BYTES: usize = 8_192;
/// Maximum legacy shader source size in bytes.
pub const MAX_SHADER_BYTES: usize = 512;
/// Maximum number of contributions across every category.
pub const MAX_CONTRIBUTIONS: usize = 8;
/// Maximum size of one asset file in bytes.
pub const MAX_ASSET_BYTES: usize = 128 * 1024;
/// Maximum combined size of all asset files in bytes, independent of the text package cap.
pub const MAX_ASSETS_BYTES: usize = 512 * 1024;
/// Maximum number of declared asset files.
pub const MAX_ASSETS: usize = 32;
/// Maximum number of entries in one shader graph list.
pub const MAX_GRAPH_ENTRIES: usize = 32;
/// The only supported manifest API version.
pub const API_VERSION: u32 = 1;
/// The only supported entry script.
pub const ENTRY: &str = "main.js";

const MAX_ID_CHARS: usize = 64;
const MAX_NAME_CHARS: usize = 64;
const MAX_VERSION_CHARS: usize = 32;
const MAX_FILENAME_CHARS: usize = 128;

/// A permission a plugin can request. Enabling a plugin grants every capability
/// it lists; effects outside the granted set are denied by the runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Capability {
    #[serde(rename = "document.read")]
    DocumentRead,
    #[serde(rename = "document.edit")]
    DocumentEdit,
    #[serde(rename = "ui.surface")]
    UiSurface,
    #[serde(rename = "canvas.shader")]
    CanvasShader,
    #[serde(rename = "gpu.offscreen")]
    GpuOffscreen,
    #[serde(rename = "storage.local")]
    StorageLocal,
    /// Legacy spelling of export text; kept so existing packages keep their grant.
    #[serde(rename = "output.text")]
    TextOutput,
    #[serde(rename = "annotations.read")]
    AnnotationsRead,
    #[serde(rename = "outline.read")]
    OutlineRead,
    #[serde(rename = "page.text")]
    PageText,
    #[serde(rename = "links.resolve")]
    LinksResolve,
    #[serde(rename = "page.preview")]
    PagePreview,
    #[serde(rename = "export.text")]
    ExportText,
    #[serde(rename = "export.image")]
    ExportImage,
    #[serde(rename = "metadata.propose")]
    MetadataPropose,
    #[serde(rename = "ocr.request")]
    OcrRequest,
    #[serde(rename = "page.shader")]
    PageShader,
    #[serde(rename = "pdf.query")]
    PdfQuery,
    #[serde(rename = "page.overlay")]
    PageOverlay,
    #[serde(rename = "vector.recipe")]
    VectorRecipe,
    #[serde(rename = "table.compute")]
    TableCompute,
}

impl Capability {
    /// Stable wire and display code.
    pub const fn code(self) -> &'static str {
        match self {
            Self::DocumentRead => "document.read",
            Self::DocumentEdit => "document.edit",
            Self::UiSurface => "ui.surface",
            Self::CanvasShader => "canvas.shader",
            Self::GpuOffscreen => "gpu.offscreen",
            Self::StorageLocal => "storage.local",
            Self::TextOutput => "output.text",
            Self::AnnotationsRead => "annotations.read",
            Self::OutlineRead => "outline.read",
            Self::PageText => "page.text",
            Self::LinksResolve => "links.resolve",
            Self::PagePreview => "page.preview",
            Self::ExportText => "export.text",
            Self::ExportImage => "export.image",
            Self::MetadataPropose => "metadata.propose",
            Self::OcrRequest => "ocr.request",
            Self::PageShader => "page.shader",
            Self::PdfQuery => "pdf.query",
            Self::PageOverlay => "page.overlay",
            Self::VectorRecipe => "vector.recipe",
            Self::TableCompute => "table.compute",
        }
    }

    /// Fluent key for the permission description.
    pub const fn i18n_key(self) -> &'static str {
        match self {
            Self::DocumentRead => "plugins-read",
            Self::DocumentEdit => "plugins-edit",
            Self::UiSurface => "plugins-ui",
            Self::CanvasShader => "plugins-shader",
            Self::GpuOffscreen => "plugins-gpu",
            Self::StorageLocal => "plugins-storage",
            Self::TextOutput => "plugins-output",
            Self::AnnotationsRead => "plugins-annotations-read",
            Self::OutlineRead => "plugins-outline-read",
            Self::PageText => "plugins-page-text",
            Self::LinksResolve => "plugins-links-resolve",
            Self::PagePreview => "plugins-page-preview",
            Self::ExportText => "plugins-export-text",
            Self::ExportImage => "plugins-export-image",
            Self::MetadataPropose => "plugins-metadata-propose",
            Self::OcrRequest => "plugins-ocr-request",
            Self::PageShader => "plugins-page-shader",
            Self::PdfQuery => "plugins-pdf-query",
            Self::PageOverlay => "plugins-page-overlay",
            Self::VectorRecipe => "plugins-vector-recipe",
            Self::TableCompute => "plugins-table-compute",
        }
    }
}

impl fmt::Display for Capability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

/// Contribution points a plugin advertises to the host.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Contributes {
    #[serde(default)]
    pub commands: Vec<String>,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub panels: Vec<String>,
    #[serde(default)]
    pub signature_styles: Vec<String>,
    #[serde(default)]
    pub export_actions: Vec<String>,
    #[serde(default)]
    pub selection_actions: Vec<String>,
}

/// Ordered shader pipeline lists. Pass names refer to manifest asset keys; the WGSL
/// itself is validated by the host when the graph is used.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ShaderGraph {
    pub passes: Vec<String>,
    pub hands: Vec<String>,
    pub tabs: Vec<String>,
    pub materials: Vec<String>,
}

/// Plugin manifest. Every field is data; nothing here grants an effect on its own.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub api_version: u32,
    pub id: String,
    pub name: String,
    pub version: String,
    pub entry: String,
    pub capabilities: Vec<Capability>,
    #[serde(default)]
    pub contributes: Contributes,
    /// Logical asset names mapped to flat file names in the plugin directory.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub assets: BTreeMap<String, String>,
    /// New shader graph; the legacy single-source shader stays in Package.shader.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shader: Option<ShaderGraph>,
}

impl Manifest {
    /// Whether the manifest requests `capability`. Legacy output.text and export.text
    /// are the same grant so old packages and old hosts agree.
    pub fn has(&self, capability: Capability) -> bool {
        if matches!(capability, Capability::TextOutput | Capability::ExportText) {
            return self
                .capabilities
                .iter()
                .any(|capability| matches!(*capability, Capability::TextOutput | Capability::ExportText));
        }
        self.capabilities.contains(&capability)
    }

    fn validate(&self) -> Result<(), Fault> {
        if self.api_version != API_VERSION {
            return Err(Fault::Package);
        }
        if self.entry != ENTRY {
            return Err(Fault::Package);
        }
        if !valid_identifier(&self.id) || !valid_name(&self.name) || !valid_version(&self.version) {
            return Err(Fault::Package);
        }

        let mut seen_capabilities = HashSet::new();
        for capability in &self.capabilities {
            let canonical = match *capability {
                Capability::TextOutput => Capability::ExportText,
                other => other,
            };
            if !seen_capabilities.insert(canonical) {
                return Err(Fault::Package);
            }
        }

        if self.has(Capability::GpuOffscreen) && !self.has(Capability::CanvasShader) {
            return Err(Fault::Denied);
        }

        let groups = [
            &self.contributes.commands,
            &self.contributes.tools,
            &self.contributes.panels,
            &self.contributes.signature_styles,
            &self.contributes.export_actions,
            &self.contributes.selection_actions,
        ];
        let total = groups.iter().fold(0usize, |sum, group| sum.saturating_add(group.len()));
        if total > MAX_CONTRIBUTIONS {
            return Err(Fault::Limit);
        }

        if (!self.contributes.selection_actions.is_empty() && !self.has(Capability::DocumentRead))
            || (!self.contributes.panels.is_empty() && !self.has(Capability::UiSurface))
            || (!self.contributes.export_actions.is_empty() && !self.has(Capability::ExportText))
        {
            return Err(Fault::Denied);
        }
        // The event uses a single action namespace. A name cannot mean something else in
        // another menu, or shadow an automatic lifecycle event.
        let mut seen = HashSet::from(["open", "clear", "draw"]);
        for group in groups {
            for item in group {
                if !valid_identifier(item) || !seen.insert(item.as_str()) {
                    return Err(Fault::Package);
                }
            }
        }

        if self.assets.len() > MAX_ASSETS {
            return Err(Fault::Limit);
        }
        let mut asset_names = 0usize;
        for (name, filename) in &self.assets {
            if !valid_asset_name(name) || !valid_flat_filename(filename) {
                return Err(Fault::Package);
            }
            asset_names = asset_names
                .checked_add(name.len())
                .and_then(|sum| sum.checked_add(filename.len()))
                .ok_or(Fault::Limit)?;
            if asset_names > MAX_PACKAGE_BYTES {
                return Err(Fault::Limit);
            }
        }

        if let Some(shader) = &self.shader {
            if !self.has(Capability::CanvasShader) && !self.has(Capability::PageShader) {
                return Err(Fault::Denied);
            }
            let lists = [&shader.passes, &shader.hands, &shader.tabs, &shader.materials];
            if lists.iter().any(|list| list.len() > MAX_GRAPH_ENTRIES) {
                return Err(Fault::Limit);
            }
            let mut seen_passes = HashSet::new();
            for pass in &shader.passes {
                if !self.assets.contains_key(pass) || !seen_passes.insert(pass.as_str()) {
                    return Err(Fault::Package);
                }
            }
            let mut graph_chars = 0usize;
            for hand in &shader.hands {
                if !valid_asset_name(hand) || !self.assets.contains_key(hand) {
                    return Err(Fault::Package);
                }
                graph_chars = graph_chars.checked_add(hand.len()).ok_or(Fault::Limit)?;
                if graph_chars > MAX_PACKAGE_BYTES {
                    return Err(Fault::Limit);
                }
            }
            for tab in &shader.tabs {
                if !matches!(tab.as_str(), "type" | "draw") {
                    return Err(Fault::Package);
                }
                graph_chars = graph_chars.checked_add(tab.len()).ok_or(Fault::Limit)?;
                if graph_chars > MAX_PACKAGE_BYTES {
                    return Err(Fault::Limit);
                }
            }
            for material in &shader.materials {
                if !valid_graph_name(material) {
                    return Err(Fault::Package);
                }
                graph_chars = graph_chars.checked_add(material.len()).ok_or(Fault::Limit)?;
                if graph_chars > MAX_PACKAGE_BYTES {
                    return Err(Fault::Limit);
                }
            }
        }

        Ok(())
    }
}

/// A validated plugin package: manifest, entry script, legacy optional shader and assets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Package {
    pub manifest: Manifest,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shader: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub assets: BTreeMap<String, Vec<u8>>,
}

impl Package {
    /// Build a package from a plugin.toml manifest and its script and optional legacy shader.
    pub fn new(manifest_toml: &str, source: &str, shader: Option<&str>) -> Result<Self, Fault> {
        let total = manifest_toml
            .len()
            .saturating_add(source.len())
            .saturating_add(shader.map_or(0, str::len));
        if total > MAX_PACKAGE_BYTES {
            return Err(Fault::Limit);
        }
        let manifest: Manifest = toml::from_str(manifest_toml).map_err(|_| Fault::Package)?;
        let package = Self {
            manifest,
            source: source.to_owned(),
            shader: shader.map(str::to_owned),
            assets: BTreeMap::new(),
        };
        package.validate()?;
        Ok(package)
    }

    /// Build a package with in-memory assets keyed by the names declared in manifest.assets.
    pub fn with_assets(manifest_toml: &str, source: &str, assets: BTreeMap<String, Vec<u8>>) -> Result<Self, Fault> {
        let total = manifest_toml.len().saturating_add(source.len());
        if total > MAX_PACKAGE_BYTES {
            return Err(Fault::Limit);
        }
        check_asset_limits(assets.values().map(Vec::len))?;
        let manifest: Manifest = toml::from_str(manifest_toml).map_err(|_| Fault::Package)?;
        let package = Self {
            manifest,
            source: source.to_owned(),
            shader: None,
            assets,
        };
        package.validate()?;
        Ok(package)
    }

    /// A self-contained plugin.toml has the same manifest, plus source and optionally a legacy
    /// shader as top-level TOML strings. A [shader] table is the manifest shader graph.
    pub fn parse(bytes: &[u8]) -> Result<Self, Fault> {
        if bytes.len() > MAX_PACKAGE_BYTES {
            return Err(Fault::Limit);
        }
        let text = std::str::from_utf8(bytes).map_err(|_| Fault::Package)?;
        let mut table: toml::Table = toml::from_str(text).map_err(|_| Fault::Package)?;
        let string = |v: toml::Value| -> Result<String, Fault> {
            match v {
                toml::Value::String(s) => Ok(s),
                _ => Err(Fault::Package),
            }
        };
        let source = string(table.remove("source").ok_or(Fault::Package)?)?;
        let shader = match table.remove("shader") {
            None => None,
            Some(toml::Value::String(s)) => Some(s),
            Some(value @ toml::Value::Table(_)) => {
                table.insert("shader".to_owned(), value);
                None
            }
            Some(_) => return Err(Fault::Package),
        };
        let manifest: Manifest = table.try_into().map_err(|_| Fault::Package)?;
        let package = Self {
            manifest,
            source,
            shader,
            assets: BTreeMap::new(),
        };
        package.validate()?;
        Ok(package)
    }

    /// Load a local plugin directory. Only plugin.toml, main.js, the legacy optional
    /// shade.wgsl and the flat files declared by manifest.assets are read. Symlinks, other
    /// file types and paths escaping the directory are rejected.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn from_dir(dir: &std::path::Path) -> Result<Self, Fault> {
        let metadata = std::fs::symlink_metadata(dir).map_err(|_| Fault::Package)?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() || reparse_point(&metadata) {
            return Err(Fault::Package);
        }

        let manifest_bytes = read_bounded_file(&dir.join("plugin.toml"), MAX_PACKAGE_BYTES)?;
        let mut text_total = manifest_bytes.len();
        let manifest_toml = std::str::from_utf8(&manifest_bytes).map_err(|_| Fault::Package)?;
        let manifest: Manifest = toml::from_str(manifest_toml).map_err(|_| Fault::Package)?;
        manifest.validate()?;

        let remaining = MAX_PACKAGE_BYTES.checked_sub(text_total).ok_or(Fault::Limit)?;
        let source_bytes = read_bounded_file(&dir.join("main.js"), remaining.min(MAX_SOURCE_BYTES))?;
        text_total = text_total.checked_add(source_bytes.len()).ok_or(Fault::Limit)?;
        if text_total > MAX_PACKAGE_BYTES {
            return Err(Fault::Limit);
        }
        let source = std::str::from_utf8(&source_bytes)
            .map_err(|_| Fault::Package)?
            .to_owned();

        let mut assets = BTreeMap::new();
        let mut assets_total = 0usize;
        for (name, filename) in &manifest.assets {
            let remaining = MAX_ASSETS_BYTES.checked_sub(assets_total).ok_or(Fault::Limit)?;
            let bytes = read_bounded_file(&dir.join(filename), remaining.min(MAX_ASSET_BYTES))?;
            assets_total = assets_total.checked_add(bytes.len()).ok_or(Fault::Limit)?;
            assets.insert(name.clone(), bytes);
        }

        let mut shader = None;
        let uses_legacy_shader = manifest.shader.is_none()
            && manifest.has(Capability::CanvasShader)
            && !manifest.assets.values().any(|filename| filename == "shade.wgsl");
        if uses_legacy_shader {
            let path = dir.join("shade.wgsl");
            match std::fs::symlink_metadata(&path) {
                Ok(_) => {
                    let remaining = MAX_PACKAGE_BYTES.checked_sub(text_total).ok_or(Fault::Limit)?;
                    let bytes = read_bounded_file(&path, remaining.min(MAX_SHADER_BYTES))?;
                    shader = Some(String::from_utf8(bytes).map_err(|_| Fault::Package)?);
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(Fault::Package),
            }
        }

        let package = Self {
            manifest,
            source,
            shader,
            assets,
        };
        package.validate()?;
        Ok(package)
    }

    /// Validate manifest structure, identifiers, contributions, script, shader and assets.
    pub fn validate(&self) -> Result<(), Fault> {
        self.manifest.validate()?;

        if self.source.trim().is_empty() {
            return Err(Fault::Package);
        }
        if self.source.len() > MAX_SOURCE_BYTES {
            return Err(Fault::Limit);
        }
        if !valid_body_text(&self.source) {
            return Err(Fault::Package);
        }

        if self.manifest.shader.is_some() && self.shader.is_some() {
            return Err(Fault::Package);
        }
        if let Some(shader) = &self.shader {
            if !self.manifest.has(Capability::CanvasShader) {
                return Err(Fault::Denied);
            }
            if shader.len() > MAX_SHADER_BYTES {
                return Err(Fault::Limit);
            }
            if shader.trim().is_empty() || !valid_body_text(shader) {
                return Err(Fault::Package);
            }
        }

        if self.assets.len() > MAX_ASSETS {
            return Err(Fault::Limit);
        }
        if self.assets.len() != self.manifest.assets.len()
            || self.assets.keys().any(|name| !self.manifest.assets.contains_key(name))
        {
            return Err(Fault::Package);
        }
        check_asset_limits(self.assets.values().map(Vec::len))?;
        let text_total = self
            .source
            .len()
            .saturating_add(self.shader.as_ref().map_or(0, String::len));
        if text_total > MAX_PACKAGE_BYTES {
            return Err(Fault::Limit);
        }

        Ok(())
    }
}

fn check_asset_limits(lengths: impl Iterator<Item = usize>) -> Result<(), Fault> {
    let mut total = 0usize;
    for len in lengths {
        if len > MAX_ASSET_BYTES {
            return Err(Fault::Limit);
        }
        total = total.checked_add(len).ok_or(Fault::Limit)?;
        if total > MAX_ASSETS_BYTES {
            return Err(Fault::Limit);
        }
    }
    Ok(())
}

#[cfg(all(not(target_arch = "wasm32"), windows))]
fn reparse_point(metadata: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(all(not(target_arch = "wasm32"), not(windows)))]
fn reparse_point(_metadata: &std::fs::Metadata) -> bool {
    false
}

/// Read one regular file up to `cap` bytes without following symlinks or Windows
/// reparse points, and without blocking on special files.
#[cfg(not(target_arch = "wasm32"))]
pub fn read_bounded_file(path: &std::path::Path, cap: usize) -> Result<Vec<u8>, Fault> {
    use std::io::Read;
    let metadata = std::fs::symlink_metadata(path).map_err(|_| Fault::Package)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() || reparse_point(&metadata) {
        return Err(Fault::Package);
    }
    if metadata.len() > cap as u64 {
        return Err(Fault::Limit);
    }
    let mut file = open_nofollow(path).map_err(|_| Fault::Package)?;
    let opened = file.metadata().map_err(|_| Fault::Package)?;
    if opened.file_type().is_symlink() || !opened.is_file() || reparse_point(&opened) {
        return Err(Fault::Package);
    }
    if opened.len() > cap as u64 {
        return Err(Fault::Limit);
    }
    let capacity = usize::try_from(opened.len()).unwrap_or(cap).min(cap);
    let mut bytes = Vec::with_capacity(capacity);
    file.by_ref()
        .take((cap as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| Fault::Package)?;
    if bytes.len() > cap {
        return Err(Fault::Limit);
    }
    Ok(bytes)
}

#[cfg(all(not(target_arch = "wasm32"), unix))]
fn open_nofollow(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
}

#[cfg(all(not(target_arch = "wasm32"), windows))]
fn open_nofollow(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

#[cfg(all(not(target_arch = "wasm32"), not(unix), not(windows)))]
fn open_nofollow(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new().read(true).open(path)
}

fn valid_identifier(value: &str) -> bool {
    let len = value.chars().count();
    if len == 0 || len > MAX_ID_CHARS {
        return false;
    }
    let Some(first) = value.chars().next() else {
        return false;
    };
    let Some(last) = value.chars().last() else {
        return false;
    };
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    if !(last.is_ascii_lowercase() || last.is_ascii_digit()) {
        return false;
    }
    if has_path(value) {
        return false;
    }
    value
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.'))
}

fn valid_asset_name(value: &str) -> bool {
    let len = value.chars().count();
    if len == 0 || len > MAX_ID_CHARS || has_path(value) {
        return false;
    }
    let Some(first) = value.chars().next() else {
        return false;
    };
    let Some(last) = value.chars().last() else {
        return false;
    };
    if !first.is_ascii_alphanumeric() || !last.is_ascii_alphanumeric() {
        return false;
    }
    value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn valid_flat_filename(value: &str) -> bool {
    let len = value.chars().count();
    if len == 0 || len > MAX_FILENAME_CHARS || value.trim() != value || has_path(value) {
        return false;
    }
    let Some(first) = value.chars().next() else {
        return false;
    };
    if first == '.' {
        return false;
    }
    !value
        .chars()
        .any(|c| forbidden_char(c) || matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|'))
}

fn valid_graph_name(value: &str) -> bool {
    let len = value.chars().count();
    if len == 0 || len > MAX_NAME_CHARS || value.trim() != value {
        return false;
    }
    !value.chars().any(forbidden_char)
}

fn valid_version(value: &str) -> bool {
    let len = value.chars().count();
    if len == 0 || len > MAX_VERSION_CHARS {
        return false;
    }
    let Some(first) = value.chars().next() else {
        return false;
    };
    let Some(last) = value.chars().last() else {
        return false;
    };
    if !first.is_ascii_alphanumeric() || !last.is_ascii_alphanumeric() || has_path(value) {
        return false;
    }
    value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
}

fn valid_name(value: &str) -> bool {
    let len = value.chars().count();
    if len == 0 || len > MAX_NAME_CHARS || value.trim() != value || has_path(value) {
        return false;
    }
    value.chars().any(|c| c.is_alphanumeric())
        && value.chars().all(|c| {
            !forbidden_char(c)
                && (c.is_alphanumeric() || c == ' ' || (c.is_ascii_punctuation() && c != '/' && c != '\\'))
        })
}

fn has_path(value: &str) -> bool {
    value.contains('/') || value.contains('\\') || value.contains("..")
}

fn valid_body_text(value: &str) -> bool {
    value
        .chars()
        .all(|c| matches!(c, '\n' | '\r' | '\t') || !forbidden_char(c))
}

fn forbidden_char(c: char) -> bool {
    matches!(
        c as u32,
        0x00..=0x1F
            | 0x7F..=0x9F
            | 0x061C
            | 0x180E
            | 0x200B..=0x200F
            | 0x2028..=0x202E
            | 0x2060..=0x206F
            | 0xFEFF
    )
}
