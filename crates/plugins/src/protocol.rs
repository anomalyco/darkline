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
/// Maximum UTF-8 byte length of an event's signature text.
pub const MAX_TEXT_BYTES: usize = 256;
/// Maximum UTF-8 byte length of exported text.
///
/// The script VM caps one result at 32 KiB of JSON, so 24 KiB leaves room for effects
/// alongside a full page of plain text while staying meaningful for export.
pub const MAX_OUTPUT_BYTES: usize = 24 * 1024;
/// Maximum UTF-8 byte length of a navigate target.
pub const MAX_NAVIGATE_BYTES: usize = 256;
/// Maximum number of direct edits in one response.
pub const MAX_EDITS: usize = 16;
/// Maximum UTF-8 byte length of an edit's text.
pub const MAX_EDIT_TEXT_BYTES: usize = 512;
/// Maximum number of overlays in one response.
pub const MAX_OVERLAYS: usize = 32;
/// Maximum UTF-8 byte length of an overlay's text.
pub const MAX_OVERLAY_TEXT_BYTES: usize = 256;
/// Maximum serialized byte size of a vector recipe.
pub const MAX_VECTOR_BYTES: usize = 16 * 1024;
/// Maximum number of items in a vector recipe.
pub const MAX_VECTOR_ITEMS: usize = 64;
/// Maximum number of path commands in one vector item.
pub const MAX_VECTOR_COMMANDS: usize = 256;
/// Maximum UTF-8 byte length of a vector text item.
pub const MAX_VECTOR_TEXT_BYTES: usize = 256;
/// Maximum serialized byte size of proposed metadata.
pub const MAX_METADATA_BYTES: usize = 4 * 1024;
/// Maximum UTF-8 byte length of one metadata string.
pub const MAX_METADATA_STRING_BYTES: usize = 512;
/// Maximum serialized byte size of the host context sent with an event.
pub const MAX_CONTEXT_BYTES: usize = 32 * 1024;
#[cfg(any(feature = "engine", target_arch = "wasm32"))]
const MAX_CONTEXT_STRING_BYTES: usize = 2048;
#[cfg(any(feature = "engine", target_arch = "wasm32"))]
const MAX_CONTEXT_ITEMS: usize = 1024;
#[cfg(any(feature = "engine", target_arch = "wasm32"))]
const MAX_METADATA_ITEMS: usize = 32;
#[cfg(any(feature = "engine", target_arch = "wasm32"))]
const MAX_JSON_DEPTH: usize = 8;
#[cfg(any(feature = "engine", target_arch = "wasm32"))]
const MAX_COORD: f64 = 1_000_000.0;
const MAX_LENS: u8 = 4;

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
    /// Bounded, capability-filtered host sample. Never raw document bytes, paths or ids.
    pub context: serde_json::Value,
    /// Typed signature text, only filled by the host's signature gesture.
    pub text: String,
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

/// Proposed effects a plugin can return for the host to apply after validation.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Effects {
    pub edits: Vec<serde_json::Value>,
    pub overlays: Vec<serde_json::Value>,
    pub vector: Option<serde_json::Value>,
    pub metadata: Option<serde_json::Value>,
    pub navigate: Option<String>,
    pub image: bool,
    pub ocr: bool,
    #[serde(deserialize_with = "deserialize_lens")]
    pub lens: Option<u8>,
}

/// The object a plugin script returns.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Response {
    pub controls: Vec<Control>,
    pub canvas: Option<Canvas>,
    pub edit: Option<Edit>,
    pub storage: Option<Storage>,
    /// Plain text for preview or export. Only the host's own gesture can deliver it.
    pub output: Option<String>,
    pub effects: Effects,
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
    /// Two xy-radius-time endpoints per segment. Transferred outside the JSON object.
    #[serde(skip)]
    pub segments: Vec<[f32; 8]>,
    pub controls: Vec<Control>,
    pub texture: Option<Texture>,
    pub edit: Option<Edit>,
    pub storage: Option<Storage>,
    /// Plain text for preview or export. Only the host's own gesture can deliver it.
    pub output: Option<String>,
    pub effects: Effects,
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

    check_text(&event.text, MAX_TEXT_BYTES, true)?;
    validate_context(&event.context)?;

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

/// Strip host inputs the package has not been granted before either the transport or the engine
/// sees them. Direct headless use must not depend on a host having filtered the snapshot first.
#[cfg(any(feature = "engine", target_arch = "wasm32"))]
pub(crate) fn redact_event(manifest: &Manifest, event: &mut Event) {
    if !manifest.has(Capability::DocumentRead) {
        event.document = None;
    }
    if !(manifest.has(Capability::DocumentEdit) && !manifest.contributes.signature_styles.is_empty()) {
        event.text.clear();
    }
    let Some(object) = event.context.as_object_mut() else {
        event.context = serde_json::Value::Null;
        return;
    };
    let base = manifest.has(Capability::DocumentRead);
    let remove: Vec<String> = object
        .keys()
        .filter(|key| !match key.as_str() {
            "revision" | "page" | "width" | "height" => base,
            "annotations" => manifest.has(Capability::AnnotationsRead),
            "outline" => manifest.has(Capability::OutlineRead),
            "lines" => manifest.has(Capability::PageText),
            "anchor" => manifest.has(Capability::LinksResolve),
            "preview" => manifest.has(Capability::PagePreview),
            "query" => manifest.has(Capability::PdfQuery),
            "table" => manifest.has(Capability::TableCompute),
            _ => false,
        })
        .cloned()
        .collect();
    for key in remove {
        object.remove(&key);
    }
    if object.is_empty() {
        event.context = serde_json::Value::Null;
    }
}

#[cfg(feature = "engine")]
pub(crate) fn validate_response(manifest: &Manifest, response: &Response) -> Result<(), Fault> {
    surface(
        manifest,
        &response.controls,
        response.edit.as_ref(),
        response.storage.as_ref(),
        response.output.as_deref(),
        &response.effects,
    )?;
    if let Some(canvas) = &response.canvas {
        if !manifest.has(Capability::CanvasShader) {
            return Err(Fault::Denied);
        }
        validate_canvas(canvas)?;
    } else if response.edit.is_some() && manifest.shader.is_none() {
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
        &frame.effects,
    )?;
    if !frame.segments.is_empty() {
        if frame.edit != Some(Edit::Signature) || manifest.shader.is_none() || frame.texture.is_some() {
            return Err(Fault::Denied);
        }
        if frame.segments.len() > MAX_POINTS
            || frame.segments.iter().any(|pair| {
                pair.as_chunks::<4>().0.iter().any(|&[x, y, r, t]| {
                    !(0.0..=448.).contains(&x)
                        || !(0.0..=160.).contains(&y)
                        || !(0.0..=16.).contains(&r)
                        || !(0.0..=1.).contains(&t)
                })
            })
        {
            return Err(Fault::Protocol);
        }
    }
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
    effects: &Effects,
) -> Result<(), Fault> {
    if let Some(text) = output {
        if !manifest.has(Capability::ExportText) && !manifest.has(Capability::TextOutput) {
            return Err(Fault::Denied);
        }
        check_text_with(text, MAX_OUTPUT_BYTES, false, true)?;
    }
    validate_effects(manifest, effects)?;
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

#[cfg(any(feature = "engine", target_arch = "wasm32"))]
fn validate_context(context: &serde_json::Value) -> Result<(), Fault> {
    if context.is_null() {
        return Ok(());
    }
    let object = context.as_object().ok_or(Fault::Protocol)?;
    const KEYS: &[&str] = &[
        "revision",
        "page",
        "width",
        "height",
        "annotations",
        "outline",
        "lines",
        "anchor",
        "preview",
        "query",
        "table",
    ];
    if object.keys().any(|key| !KEYS.contains(&key.as_str())) {
        return Err(Fault::Protocol);
    }
    let bounds = JsonBounds {
        max_bytes: MAX_CONTEXT_BYTES,
        max_depth: MAX_JSON_DEPTH,
        max_items: MAX_CONTEXT_ITEMS,
        max_string: MAX_CONTEXT_STRING_BYTES,
        layout: true,
    };
    let mut bytes = 0;
    check_json(context, &bounds, 0, &mut bytes)?;
    if let Some(revision) = object.get("revision") {
        let value = revision.as_str().ok_or(Fault::Protocol)?;
        check_text(value, 64, false)?;
    }
    if let Some(page) = object.get("page") {
        let value = number_value(page)?;
        if value < 1.0 || value > MAX_COORD || value.fract() != 0.0 {
            return Err(Fault::Protocol);
        }
    }
    for key in ["width", "height"] {
        if let Some(value) = object.get(key) {
            let value = number_value(value)?;
            if value <= 0.0 || value > MAX_COORD {
                return Err(Fault::Protocol);
            }
        }
    }
    Ok(())
}

#[cfg(any(feature = "engine", target_arch = "wasm32"))]
fn validate_effects(manifest: &Manifest, effects: &Effects) -> Result<(), Fault> {
    if !effects.edits.is_empty() {
        if !manifest.has(Capability::DocumentEdit) {
            return Err(Fault::Denied);
        }
        if effects.edits.len() > MAX_EDITS {
            return Err(Fault::Limit);
        }
        for edit in &effects.edits {
            validate_edit(edit)?;
        }
    }
    if !effects.overlays.is_empty() {
        if !manifest.has(Capability::PageOverlay) {
            return Err(Fault::Denied);
        }
        if effects.overlays.len() > MAX_OVERLAYS {
            return Err(Fault::Limit);
        }
        for overlay in &effects.overlays {
            validate_overlay(overlay)?;
        }
    }
    if let Some(vector) = &effects.vector {
        if !manifest.has(Capability::VectorRecipe) {
            return Err(Fault::Denied);
        }
        validate_vector(vector)?;
    }
    if let Some(metadata) = &effects.metadata {
        if !manifest.has(Capability::MetadataPropose) {
            return Err(Fault::Denied);
        }
        validate_metadata(metadata)?;
    }
    if let Some(navigate) = &effects.navigate {
        if !manifest.has(Capability::LinksResolve) {
            return Err(Fault::Denied);
        }
        check_text(navigate, MAX_NAVIGATE_BYTES, false)?;
    }
    if effects.image && !manifest.has(Capability::ExportImage) {
        return Err(Fault::Denied);
    }
    if effects.ocr && !manifest.has(Capability::OcrRequest) {
        return Err(Fault::Denied);
    }
    if let Some(lens) = effects.lens {
        if !manifest.has(Capability::PageShader) {
            return Err(Fault::Denied);
        }
        if lens > MAX_LENS {
            return Err(Fault::Protocol);
        }
    }
    Ok(())
}

#[cfg(any(feature = "engine", target_arch = "wasm32"))]
fn validate_edit(value: &serde_json::Value) -> Result<(), Fault> {
    let object = json_object(value)?;
    only_keys(object, &["kind", "rect", "text", "color"])?;
    let kind = json_string(object.get("kind").ok_or(Fault::Protocol)?)?;
    if !matches!(kind, "add_highlight" | "add_note" | "add_callout" | "add_stamp") {
        return Err(Fault::Protocol);
    }
    validate_rect(object.get("rect").ok_or(Fault::Protocol)?, true)?;
    if let Some(text) = object.get("text") {
        check_text_with(json_string(text)?, MAX_EDIT_TEXT_BYTES, true, true)?;
    }
    if let Some(color) = object.get("color") {
        validate_json_color(color)?;
    }
    Ok(())
}

#[cfg(any(feature = "engine", target_arch = "wasm32"))]
fn validate_overlay(value: &serde_json::Value) -> Result<(), Fault> {
    let object = json_object(value)?;
    only_keys(object, &["kind", "rect", "text", "color"])?;
    let kind = json_string(object.get("kind").ok_or(Fault::Protocol)?)?;
    if !matches!(kind, "squiggle" | "crosshair" | "dimension" | "card") {
        return Err(Fault::Protocol);
    }
    // A crosshair or point marker can have a zero side; edits and recipes cannot.
    validate_rect(object.get("rect").ok_or(Fault::Protocol)?, false)?;
    if let Some(text) = object.get("text") {
        check_text_with(json_string(text)?, MAX_OVERLAY_TEXT_BYTES, true, true)?;
    }
    if let Some(color) = object.get("color") {
        validate_json_color(color)?;
    }
    Ok(())
}

#[cfg(any(feature = "engine", target_arch = "wasm32"))]
fn validate_vector(value: &serde_json::Value) -> Result<(), Fault> {
    let bounds = JsonBounds {
        max_bytes: MAX_VECTOR_BYTES,
        max_depth: MAX_JSON_DEPTH,
        max_items: MAX_VECTOR_COMMANDS,
        max_string: MAX_VECTOR_TEXT_BYTES.max(64),
        layout: true,
    };
    let mut bytes = 0;
    check_json(value, &bounds, 0, &mut bytes)?;
    let object = json_object(value)?;
    only_keys(object, &["rect", "items"])?;
    validate_rect(object.get("rect").ok_or(Fault::Protocol)?, true)?;
    let items = object
        .get("items")
        .ok_or(Fault::Protocol)?
        .as_array()
        .ok_or(Fault::Protocol)?;
    if items.len() > MAX_VECTOR_ITEMS {
        return Err(Fault::Limit);
    }
    for item in items {
        let item = json_object(item)?;
        let has_path = item.contains_key("path");
        let has_text = item.contains_key("text");
        if has_path == has_text {
            return Err(Fault::Protocol);
        }
        if has_path {
            only_keys(item, &["path", "fill", "stroke", "width"])?;
            validate_path(item.get("path").ok_or(Fault::Protocol)?)?;
            if let Some(fill) = item.get("fill") {
                validate_json_color(fill)?;
            }
            if let Some(stroke) = item.get("stroke") {
                validate_json_color(stroke)?;
            }
            if let Some(width) = item.get("width") {
                let width = number_value(width)?;
                if width <= 0.0 || width > 1000.0 {
                    return Err(Fault::Protocol);
                }
            }
        } else {
            only_keys(item, &["text", "x", "y", "size", "fill"])?;
            let text = json_string(item.get("text").ok_or(Fault::Protocol)?)?;
            check_text_with(text, MAX_VECTOR_TEXT_BYTES, false, true)?;
            validate_number(item.get("x").ok_or(Fault::Protocol)?)?;
            validate_number(item.get("y").ok_or(Fault::Protocol)?)?;
            let size = number_value(item.get("size").ok_or(Fault::Protocol)?)?;
            if size <= 0.0 || size > 1000.0 {
                return Err(Fault::Protocol);
            }
            validate_json_color(item.get("fill").ok_or(Fault::Protocol)?)?;
        }
    }
    Ok(())
}

#[cfg(any(feature = "engine", target_arch = "wasm32"))]
fn validate_path(value: &serde_json::Value) -> Result<(), Fault> {
    let commands = value.as_array().ok_or(Fault::Protocol)?;
    if commands.is_empty() {
        return Err(Fault::Protocol);
    }
    if commands.len() > MAX_VECTOR_COMMANDS {
        return Err(Fault::Limit);
    }
    for command in commands {
        let command = command.as_array().ok_or(Fault::Protocol)?;
        let op = json_string(command.first().ok_or(Fault::Protocol)?)?;
        let arity = match op {
            "M" | "L" => 2,
            "Q" => 4,
            "C" => 6,
            "Z" => 0,
            _ => return Err(Fault::Protocol),
        };
        if command.len() != 1 + arity {
            return Err(Fault::Protocol);
        }
        for coordinate in &command[1..] {
            validate_number(coordinate)?;
        }
    }
    Ok(())
}

#[cfg(any(feature = "engine", target_arch = "wasm32"))]
fn validate_metadata(value: &serde_json::Value) -> Result<(), Fault> {
    let object = json_object(value)?;
    for key in object.keys() {
        validate_identifier(key)?;
    }
    let bounds = JsonBounds {
        max_bytes: MAX_METADATA_BYTES,
        max_depth: MAX_JSON_DEPTH.min(4),
        max_items: MAX_METADATA_ITEMS,
        max_string: MAX_METADATA_STRING_BYTES,
        layout: true,
    };
    let mut bytes = 0;
    check_json(value, &bounds, 0, &mut bytes)
}

#[cfg(any(feature = "engine", target_arch = "wasm32"))]
struct JsonBounds {
    max_bytes: usize,
    max_depth: usize,
    max_items: usize,
    max_string: usize,
    layout: bool,
}

#[cfg(any(feature = "engine", target_arch = "wasm32"))]
fn check_json(value: &serde_json::Value, bounds: &JsonBounds, depth: usize, bytes: &mut usize) -> Result<(), Fault> {
    use serde_json::Value;
    if depth > bounds.max_depth {
        return Err(Fault::Limit);
    }
    match value {
        Value::Null | Value::Bool(_) => add_bytes(bytes, 4, bounds.max_bytes),
        Value::Number(number) => {
            if !number.as_f64().is_some_and(f64::is_finite) {
                return Err(Fault::Protocol);
            }
            add_bytes(bytes, 24, bounds.max_bytes)
        }
        Value::String(text) => {
            check_text_with(text, bounds.max_string, true, bounds.layout)?;
            add_bytes(bytes, text.len(), bounds.max_bytes)
        }
        Value::Array(items) => {
            if items.len() > bounds.max_items {
                return Err(Fault::Limit);
            }
            add_bytes(bytes, 2, bounds.max_bytes)?;
            for item in items {
                check_json(item, bounds, depth + 1, bytes)?;
            }
            Ok(())
        }
        Value::Object(map) => {
            if map.len() > bounds.max_items {
                return Err(Fault::Limit);
            }
            add_bytes(bytes, 2, bounds.max_bytes)?;
            for (key, item) in map {
                check_text(key, 64, false)?;
                add_bytes(bytes, key.len(), bounds.max_bytes)?;
                check_json(item, bounds, depth + 1, bytes)?;
            }
            Ok(())
        }
    }
}

#[cfg(any(feature = "engine", target_arch = "wasm32"))]
fn add_bytes(bytes: &mut usize, add: usize, max: usize) -> Result<(), Fault> {
    *bytes = bytes.checked_add(add).ok_or(Fault::Limit)?;
    if *bytes > max {
        return Err(Fault::Limit);
    }
    Ok(())
}

#[cfg(any(feature = "engine", target_arch = "wasm32"))]
fn json_object(value: &serde_json::Value) -> Result<&serde_json::Map<String, serde_json::Value>, Fault> {
    value.as_object().ok_or(Fault::Protocol)
}

#[cfg(any(feature = "engine", target_arch = "wasm32"))]
fn json_string(value: &serde_json::Value) -> Result<&str, Fault> {
    value.as_str().ok_or(Fault::Protocol)
}

#[cfg(any(feature = "engine", target_arch = "wasm32"))]
fn only_keys(object: &serde_json::Map<String, serde_json::Value>, allowed: &[&str]) -> Result<(), Fault> {
    if object.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(Fault::Protocol);
    }
    Ok(())
}

#[cfg(any(feature = "engine", target_arch = "wasm32"))]
fn number_value(value: &serde_json::Value) -> Result<f64, Fault> {
    match value {
        serde_json::Value::Number(number) => number
            .as_f64()
            .filter(|number| number.is_finite())
            .ok_or(Fault::Protocol),
        _ => Err(Fault::Protocol),
    }
}

#[cfg(any(feature = "engine", target_arch = "wasm32"))]
fn validate_number(value: &serde_json::Value) -> Result<(), Fault> {
    let number = number_value(value)?;
    if number.abs() > MAX_COORD {
        return Err(Fault::Protocol);
    }
    Ok(())
}

#[cfg(any(feature = "engine", target_arch = "wasm32"))]
fn validate_rect(value: &serde_json::Value, positive: bool) -> Result<(), Fault> {
    let rect = value.as_array().ok_or(Fault::Protocol)?;
    if rect.len() != 4 {
        return Err(Fault::Protocol);
    }
    for value in rect {
        validate_number(value)?;
    }
    let width = number_value(&rect[2])?;
    let height = number_value(&rect[3])?;
    if width < 0.0 || height < 0.0 || (positive && (width == 0.0 || height == 0.0)) {
        return Err(Fault::Protocol);
    }
    Ok(())
}

#[cfg(any(feature = "engine", target_arch = "wasm32"))]
fn validate_json_color(value: &serde_json::Value) -> Result<(), Fault> {
    let number = number_value(value)?;
    if !(0.0..=16_777_215.0).contains(&number) || number.fract() != 0.0 {
        return Err(Fault::Protocol);
    }
    Ok(())
}

fn check_text(value: &str, max_bytes: usize, allow_empty: bool) -> Result<(), Fault> {
    check_text_with(value, max_bytes, allow_empty, false)
}

fn check_text_with(value: &str, max_bytes: usize, allow_empty: bool, layout: bool) -> Result<(), Fault> {
    if !allow_empty && value.is_empty() {
        return Err(Fault::Protocol);
    }
    if value.len() > max_bytes {
        return Err(Fault::Limit);
    }
    if value.chars().any(|c| forbidden_char(c, layout)) {
        return Err(Fault::Protocol);
    }
    Ok(())
}

fn forbidden_char(c: char, layout: bool) -> bool {
    if layout && matches!(c, '\n' | '\r' | '\t') {
        return false;
    }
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

// Psychoscript represents every JS number as a double, including integer lens indices.
fn deserialize_lens<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u8>, D::Error> {
    let Some(number) = Option::<f64>::deserialize(d)? else {
        return Ok(None);
    };
    if !number.is_finite() || number.fract() != 0.0 || !(0.0..=f64::from(MAX_LENS)).contains(&number) {
        return Err(de::Error::custom("expected a lens index from 0 to 4"));
    }
    Ok(Some(number as u8))
}

fn deserialize_colors<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u32>, D::Error> {
    Vec::<f64>::deserialize(d)?.into_iter().map(color).collect()
}

fn deserialize_color<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    color(f64::deserialize(d)?)
}
