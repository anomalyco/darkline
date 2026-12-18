//! Plugin package manifests, capability declarations and package validation.

use std::collections::HashSet;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::Fault;

/// Maximum size of a serialized plugin package in bytes.
pub const MAX_PACKAGE_BYTES: usize = 32_768;
/// Maximum source script size in bytes.
pub const MAX_SOURCE_BYTES: usize = 8_192;
/// Maximum shader source size in bytes.
pub const MAX_SHADER_BYTES: usize = 512;
/// Maximum number of contributions across every category.
pub const MAX_CONTRIBUTIONS: usize = 8;
/// The only supported manifest API version.
pub const API_VERSION: u32 = 1;
/// The only supported entry script.
pub const ENTRY: &str = "main.js";

const MAX_ID_CHARS: usize = 64;
const MAX_NAME_CHARS: usize = 64;
const MAX_VERSION_CHARS: usize = 32;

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
    #[serde(rename = "output.text")]
    TextOutput,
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
}

impl Manifest {
    /// Whether the manifest requests `capability`.
    pub fn has(&self, capability: Capability) -> bool {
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
            if !seen_capabilities.insert(*capability) {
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
            || (!self.contributes.export_actions.is_empty() && !self.has(Capability::TextOutput))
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

        Ok(())
    }
}

/// A validated plugin package: manifest, entry script and optional shader.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Package {
    pub manifest: Manifest,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shader: Option<String>,
}

impl Package {
    /// Build a package from a plugin.toml manifest and its script and shader.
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
        };
        package.validate()?;
        Ok(package)
    }

    /// A self-contained plugin.toml has the same manifest, plus source and optionally
    /// shader as top-level TOML strings. Never interpret a manifest field as a file path.
    pub fn parse(bytes: &[u8]) -> Result<Self, Fault> {
        if bytes.len() > MAX_PACKAGE_BYTES {
            return Err(Fault::Limit);
        }
        let text = std::str::from_utf8(bytes).map_err(|_| Fault::Package)?;
        let mut table: toml::Table = toml::from_str(text).map_err(|_| Fault::Package)?;
        let string = |v| match v {
            toml::Value::String(s) => Ok(s),
            _ => Err(Fault::Package),
        };
        let source = string(table.remove("source").ok_or(Fault::Package)?)?;
        let shader = table.remove("shader").map(string).transpose()?;
        let manifest = table.try_into().map_err(|_| Fault::Package)?;
        let package = Self {
            manifest,
            source,
            shader,
        };
        package.validate()?;
        Ok(package)
    }

    /// Validate manifest structure, identifiers, contributions, script and shader limits.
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

        Ok(())
    }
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
