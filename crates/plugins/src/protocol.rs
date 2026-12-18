//! Wire types and validation for the plugin protocol.

use std::collections::BTreeMap;
#[cfg(any(feature = "engine", target_arch = "wasm32"))]
use std::collections::HashSet;

use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize};

use crate::Fault;
#[cfg(any(feature = "engine", target_arch = "wasm32"))]
use crate::manifest::{Capability, Manifest};

/// Maximum number of controls one response may show.
pub const MAX_CONTROLS: usize = 8;
/// Maximum UTF-8 byte length of a control label.
pub const MAX_LABEL_BYTES: usize = 128;
/// Maximum UTF-8 byte length of a snapshot title.
pub const MAX_TITLE_BYTES: usize = 256;
/// Maximum UTF-8 byte length of a snapshot selection.
pub const MAX_SELECTION_BYTES: usize = 1024;
/// Maximum number of strokes in a draw event.
pub const MAX_STROKES: usize = 64;
/// Maximum number of points across all strokes in a draw event.
pub const MAX_POINTS: usize = 1024;
/// Maximum number of keys in plugin storage.
pub const MAX_STORAGE_KEYS: usize = 16;
/// Maximum total UTF-8 byte length of plugin storage keys and values.
pub const MAX_STORAGE_BYTES: usize = 4096;
/// Maximum number of colors in a swatches control.
pub const MAX_SWATCHES: usize = 16;
/// Maximum number of numeric values in an event.
pub const MAX_VALUES: usize = 64;

#[cfg(any(feature = "engine", target_arch = "wasm32"))]
const MAX_IDENTIFIER_BYTES: usize = 64;

/// Plugin storage is an opaque string map scoped to one plugin by the host.
pub type Storage = BTreeMap<String, String>;

/// A host event delivered to the plugin script.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Event {
    pub action: String,
    pub values: BTreeMap<String, f64>,
    pub strokes: Vec<Vec<[f32; 2]>>,
    pub document: Option<Snapshot>,
}

/// A bounded description of the open document.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Snapshot {
    pub pages: usize,
    pub page: usize,
    pub width: f32,
    pub height: f32,
    pub title: String,
    pub selection: String,
}

/// A declarative control returned by a plugin.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum Control {
    Label {
        text: String,
    },
    Slider {
        id: String,
        label: String,
        min: f64,
        max: f64,
        value: f64,
    },
    Toggle {
        id: String,
        label: String,
        value: bool,
    },
    Swatches {
        id: String,
        label: String,
        #[serde(deserialize_with = "deserialize_colors")]
        colors: Vec<u32>,
        #[serde(deserialize_with = "deserialize_color")]
        value: u32,
    },
    Button {
        id: String,
        label: String,
    },
}

/// Ink surface parameters for a canvas response.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Canvas {
    #[serde(deserialize_with = "deserialize_color")]
    pub color: u32,
    pub radius: f32,
    pub gloss: f32,
    pub drip: f32,
}

/// The only edit effect a plugin may request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Edit {
    Signature,
}

/// The object a plugin script returns.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Response {
    pub controls: Vec<Control>,
    pub canvas: Option<Canvas>,
    pub edit: Option<Edit>,
    pub storage: Option<Storage>,
    /// Plain text for preview. Only the host's own Copy or Save gesture can deliver it.
    pub output: Option<String>,
}

/// A rendered raster texture. The binary payloads stay out of band; JSON carries only metadata.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Texture {
    pub width: u32,
    pub height: u32,
    /// Top left of the cropped stamp in the full preview, computed by the renderer.
    pub origin: [u32; 2],
    #[serde(skip)]
    pub rgba: Vec<u8>,
    #[serde(skip)]
    pub png: Vec<u8>,
}

impl Texture {
    /// Validate the cropped PNG's header and placement without decoding it on the UI thread.
    pub fn ink_rect(&self) -> Option<[u32; 4]> {
        if !self.png.starts_with(b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR") {
            return None;
        }
        let [x, y] = self.origin;
        let w = u32::from_be_bytes(self.png.get(16..20)?.try_into().ok()?);
        let h = u32::from_be_bytes(self.png.get(20..24)?.try_into().ok()?);
        (w > 0 && h > 0 && x.checked_add(w)? <= self.width && y.checked_add(h)? <= self.height).then_some([x, y, w, h])
    }
}

/// The validated output of one plugin run.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Frame {
    pub controls: Vec<Control>,
    pub texture: Option<Texture>,
    pub edit: Option<Edit>,
    pub storage: Option<Storage>,
    /// Plain text for preview. Only the host's own Copy or Save gesture can deliver it.
    pub output: Option<String>,
}

/// Validate plugin storage size, key count and text.
pub fn validate_storage(storage: &Storage) -> Result<(), Fault> {
    if storage.len() > MAX_STORAGE_KEYS {
        return Err(Fault::Limit);
    }
    let mut total = 0usize;
    for (key, value) in storage {
        check_text(key, 64, false)?;
        check_text(value, MAX_STORAGE_BYTES, true)?;
        total = total
            .checked_add(key.len())
            .and_then(|sum| sum.checked_add(value.len()))
            .ok_or(Fault::Limit)?;
        if total > MAX_STORAGE_BYTES {
            return Err(Fault::Limit);
        }
    }
    Ok(())
}

/// Validate an event and the host storage snapshot it arrives with.
#[cfg(any(feature = "engine", target_arch = "wasm32"))]
pub(crate) fn validate_event(event: &Event, storage: &Storage) -> Result<(), Fault> {
    validate_identifier(&event.action)?;
    if event.values.len() > MAX_VALUES {
        return Err(Fault::Limit);
    }
    for (key, value) in &event.values {
        validate_identifier(key)?;
        if !value.is_finite() {
            return Err(Fault::Protocol);
        }
    }

    if let Some(document) = &event.document {
        validate_snapshot(document)?;
    }

    if event.strokes.len() > MAX_STROKES {
        return Err(Fault::Limit);
    }
    let mut total_points = 0usize;
    for stroke in &event.strokes {
        if stroke.is_empty() {
            return Err(Fault::Protocol);
        }
        total_points = total_points.checked_add(stroke.len()).ok_or(Fault::Limit)?;
        if total_points > MAX_POINTS {
            return Err(Fault::Limit);
        }
        for point in stroke {
            if !point[0].is_finite() || !point[1].is_finite() {
                return Err(Fault::Protocol);
            }
            if !(0.0..=1.0).contains(&point[0]) || !(0.0..=1.0).contains(&point[1]) {
                return Err(Fault::Protocol);
            }
        }
    }

    validate_storage(storage)
}

#[cfg(feature = "engine")]
pub(crate) fn validate_response(manifest: &Manifest, response: &Response) -> Result<(), Fault> {
    surface(
        manifest,
        &response.controls,
        response.edit.as_ref(),
        response.storage.as_ref(),
        response.output.as_deref(),
    )?;
    if let Some(canvas) = &response.canvas {
        if !manifest.has(Capability::CanvasShader) {
            return Err(Fault::Denied);
        }
        validate_canvas(canvas)?;
    } else if response.edit.is_some() {
        return Err(Fault::Protocol);
    }
    Ok(())
}

// The UI also checks the decoded message independently of the execution environment.
#[cfg(any(feature = "engine", target_arch = "wasm32"))]
pub(crate) fn validate_frame(manifest: &Manifest, frame: &Frame) -> Result<(), Fault> {
    surface(
        manifest,
        &frame.controls,
        frame.edit.as_ref(),
        frame.storage.as_ref(),
        frame.output.as_deref(),
    )?;
    if let Some(texture) = &frame.texture {
        if !manifest.has(Capability::CanvasShader) {
            return Err(Fault::Denied);
        }
        if (texture.width, texture.height) != (896, 320)
            || texture.rgba.len() != 896 * 320 * 4
            || texture.png.len() > 2 << 20
            || texture.ink_rect().is_none()
        {
            return Err(Fault::Protocol);
        }
    }
    Ok(())
}

#[cfg(any(feature = "engine", target_arch = "wasm32"))]
fn surface(
    manifest: &Manifest,
    controls: &[Control],
    edit: Option<&Edit>,
    storage: Option<&Storage>,
    output: Option<&str>,
) -> Result<(), Fault> {
    if let Some(text) = output {
        if !manifest.has(Capability::TextOutput) {
            return Err(Fault::Denied);
        }
        check_text(text, 4096, false)?;
    }
    if controls.len() > MAX_CONTROLS {
        return Err(Fault::Limit);
    }
    if !controls.is_empty() && !manifest.has(Capability::UiSurface) {
        return Err(Fault::Denied);
    }
    let mut ids = HashSet::new();
    for control in controls {
        validate_control(control, &mut ids)?;
    }
    if edit.is_some() {
        if !manifest.has(Capability::DocumentEdit) || !manifest.has(Capability::CanvasShader) {
            return Err(Fault::Denied);
        }
        if manifest.contributes.signature_styles.is_empty() {
            return Err(Fault::Protocol);
        }
    }
    if let Some(storage) = storage {
        if !manifest.has(Capability::StorageLocal) {
            return Err(Fault::Denied);
        }
        validate_storage(storage)?;
    }
    Ok(())
}

#[cfg(any(feature = "engine", target_arch = "wasm32"))]
fn validate_snapshot(document: &Snapshot) -> Result<(), Fault> {
    if document.pages == 0 || document.page == 0 || document.page > document.pages {
        return Err(Fault::Protocol);
    }
    if !document.width.is_finite() || document.width <= 0.0 || !document.height.is_finite() || document.height <= 0.0 {
        return Err(Fault::Protocol);
    }
    check_text(&document.title, MAX_TITLE_BYTES, true)?;
    check_text(&document.selection, MAX_SELECTION_BYTES, true)?;
    Ok(())
}

#[cfg(any(feature = "engine", target_arch = "wasm32"))]
fn validate_control(control: &Control, ids: &mut HashSet<String>) -> Result<(), Fault> {
    match control {
        Control::Label { text } => check_text(text, MAX_LABEL_BYTES, false),
        Control::Slider {
            id,
            label,
            min,
            max,
            value,
        } => {
            validate_control_id(id, ids)?;
            check_text(label, MAX_LABEL_BYTES, false)?;
            if !min.is_finite() || !max.is_finite() || !value.is_finite() {
                return Err(Fault::Protocol);
            }
            if min >= max
                || value < min
                || value > max
                || min.abs() > 1e6
                || max.abs() > 1e6
                || *min as f32 >= *max as f32
            {
                return Err(Fault::Protocol);
            }
            Ok(())
        }
        Control::Toggle { id, label, .. } => {
            validate_control_id(id, ids)?;
            check_text(label, MAX_LABEL_BYTES, false)
        }
        Control::Swatches {
            id,
            label,
            colors,
            value,
        } => {
            validate_control_id(id, ids)?;
            check_text(label, MAX_LABEL_BYTES, false)?;
            if colors.is_empty() {
                return Err(Fault::Protocol);
            }
            if colors.len() > MAX_SWATCHES {
                return Err(Fault::Limit);
            }
            for color in colors {
                validate_color(*color)?;
            }
            validate_color(*value)?;
            if !colors.contains(value) {
                return Err(Fault::Protocol);
            }
            Ok(())
        }
        Control::Button { id, label } => {
            validate_control_id(id, ids)?;
            check_text(label, MAX_LABEL_BYTES, false)
        }
    }
}

#[cfg(any(feature = "engine", target_arch = "wasm32"))]
fn validate_control_id(id: &str, ids: &mut HashSet<String>) -> Result<(), Fault> {
    validate_identifier(id)?;
    if !ids.insert(id.to_owned()) {
        return Err(Fault::Protocol);
    }
    Ok(())
}

#[cfg(feature = "engine")]
fn validate_canvas(canvas: &Canvas) -> Result<(), Fault> {
    validate_color(canvas.color)?;
    if !canvas.radius.is_finite() || !(1.0..=16.0).contains(&canvas.radius) {
        return Err(Fault::Protocol);
    }
    if !canvas.gloss.is_finite() || !(0.0..=1.0).contains(&canvas.gloss) {
        return Err(Fault::Protocol);
    }
    if !canvas.drip.is_finite() || !(0.0..=1.0).contains(&canvas.drip) {
        return Err(Fault::Protocol);
    }
    Ok(())
}

#[cfg(any(feature = "engine", target_arch = "wasm32"))]
fn validate_color(color: u32) -> Result<(), Fault> {
    if color > 0xFF_FFFF {
        return Err(Fault::Protocol);
    }
    Ok(())
}

#[cfg(any(feature = "engine", target_arch = "wasm32"))]
fn validate_identifier(value: &str) -> Result<(), Fault> {
    if value.is_empty() || value.len() > MAX_IDENTIFIER_BYTES {
        return Err(if value.is_empty() {
            Fault::Protocol
        } else {
            Fault::Limit
        });
    }
    if !value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(Fault::Protocol);
    }
    Ok(())
}

fn check_text(value: &str, max_bytes: usize, allow_empty: bool) -> Result<(), Fault> {
    if !allow_empty && value.is_empty() {
        return Err(Fault::Protocol);
    }
    if value.len() > max_bytes {
        return Err(Fault::Limit);
    }
    if value.chars().any(forbidden_char) {
        return Err(Fault::Protocol);
    }
    Ok(())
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

// The interpreter represents all JS numbers as doubles, even integer colour literals.
fn color<E: de::Error>(number: f64) -> Result<u32, E> {
    if (0.0..=16_777_215.0).contains(&number) && number.fract() == 0.0 {
        Ok(number as u32)
    } else {
        Err(E::custom("expected a 24-bit RGB value"))
    }
}

fn deserialize_colors<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u32>, D::Error> {
    Vec::<f64>::deserialize(d)?.into_iter().map(color).collect()
}

fn deserialize_color<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    color(f64::deserialize(d)?)
}
