//! The browser OCR worker's engine: PP-OCR through `reader-ocr`, over the wasm-bindgen boundary.
//!
//! The page's own module carries no OCR. A worker instantiated on demand loads this module,
//! fetches the models itself (checking each file's SHA-256 before use), and recognises a page in
//! two stages so a cancel can land between detection and recognition.

use std::fmt::Write as _;

use reader_ocr::paddle::{DetectedPage, Detector, Orientation, PaddleEngine, Recognizer};
use reader_ocr::{finish_text_layer, Affine, CancelToken, Engine as _, GrayImage, ImageRef, OcrOptions, PixelRect};
use sha2::Digest as _;
use wasm_bindgen::prelude::*;

fn js_err(e: impl std::fmt::Display) -> JsValue {
    JsValue::from_str(&e.to_string())
}

/// The wasm module's linear memory, in bytes; 0 where there is none (a native check build).
#[wasm_bindgen(js_name = wasmMemoryBytes)]
pub fn wasm_memory_bytes() -> f64 {
    #[cfg(target_arch = "wasm32")]
    {
        core::arch::wasm32::memory_size(0) as f64 * 65536.0
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        0.0
    }
}

/// An incremental SHA-256 over the bytes a model download streams in, hex at the end.
#[wasm_bindgen]
pub struct Sha256Hasher {
    hasher: sha2::Sha256,
}

#[wasm_bindgen]
impl Sha256Hasher {
    #[wasm_bindgen(constructor)]
    pub fn new() -> Self {
        Sha256Hasher { hasher: sha2::Sha256::new() }
    }

    pub fn update(&mut self, chunk: &[u8]) {
        self.hasher.update(chunk);
    }

    /// The digest as 64 lowercase hex characters. Consumes the hasher.
    #[wasm_bindgen(js_name = finalizeHex)]
    pub fn finalize_hex(self) -> String {
        let digest = self.hasher.finalize();
        let mut out = String::with_capacity(64);
        for byte in digest {
            let _ = write!(out, "{byte:02x}");
        }
        out
    }
}

impl Default for Sha256Hasher {
    fn default() -> Self {
        Self::new()
    }
}

/// One page's detection: what stage 1 found and everything stage 2 needs, so the caller can do
/// other work (answer a cancel) between them without the image or options crossing back in.
#[wasm_bindgen]
pub struct DetectedHandle {
    detected: Option<DetectedPage>,
    gray: Option<GrayImage>,
    region: PixelRect,
    options: OcrOptions,
    transform: Option<Affine>,
    engine_name: String,
}

#[wasm_bindgen]
impl DetectedHandle {
    #[wasm_bindgen(js_name = boxCount)]
    pub fn box_count(&self) -> u32 {
        self.detected.as_ref().map_or(0, |d| d.box_count() as u32)
    }

    /// Nothing to read: blank paper, or the detector found no line.
    #[wasm_bindgen(js_name = isBlank)]
    pub fn is_blank(&self) -> bool {
        self.detected.as_ref().is_none_or(DetectedPage::is_empty)
    }
}

/// The PP-OCR engine, built from the models the worker fetched.
#[wasm_bindgen]
pub struct Engine {
    engine: PaddleEngine,
}

#[wasm_bindgen]
impl Engine {
    /// Build from the bytes of a detection and a recognition model and their YAML.
    #[wasm_bindgen(constructor)]
    pub fn new(det_onnx: &[u8], det_yml: &str, rec_onnx: &[u8], rec_yml: &str) -> Result<Engine, JsValue> {
        let engine = PaddleEngine::from_model_bytes(det_onnx.to_vec(), det_yml, rec_onnx.to_vec(), rec_yml).map_err(js_err)?;
        Ok(Engine { engine })
    }

    /// Add a script-specific recogniser (Arabic, Korean, Cyrillic, ...).
    #[wasm_bindgen(js_name = addRecognizer)]
    pub fn add_recognizer(&mut self, onnx: &[u8], yml: &str, langs: Vec<String>) -> Result<(), JsValue> {
        let langs: Vec<&str> = langs.iter().map(String::as_str).collect();
        let recognizer = Recognizer::from_bytes(onnx.to_vec(), yml, &langs).map_err(js_err)?;
        self.engine.push_recognizer(recognizer);
        Ok(())
    }

    /// Add the page orientation classifier, for pages turned 90 or 270 degrees.
    #[wasm_bindgen(js_name = setOrientation)]
    pub fn set_orientation(&mut self, onnx: &[u8]) -> Result<(), JsValue> {
        let orientation = Orientation::from_bytes(onnx.to_vec()).map_err(js_err)?;
        self.engine.set_orientation(orientation);
        Ok(())
    }

    /// Use these models for `Quality::Fast`.
    #[wasm_bindgen(js_name = setFast)]
    pub fn set_fast(&mut self, det_onnx: &[u8], det_yml: &str, rec_onnx: &[u8], rec_yml: &str) -> Result<(), JsValue> {
        let det = Detector::from_bytes(det_onnx.to_vec(), det_yml).map_err(js_err)?;
        let rec = Recognizer::from_bytes(rec_onnx.to_vec(), rec_yml, &[]).map_err(js_err)?;
        self.engine.set_fast(det, rec);
        Ok(())
    }

    #[wasm_bindgen(js_name = modelName)]
    pub fn model_name(&self) -> String {
        self.engine.name()
    }

    /// Stage 1: crop, blank check and detect. Exactly what `Ocr::recognize_cancellable` does
    /// before recognition (crates/ocr/src/lib.rs), so the worker's layer is the app's, byte for
    /// byte.
    #[wasm_bindgen(js_name = detectPage)]
    pub fn detect_page(
        &self,
        rgba: &[u8],
        width: u32,
        height: u32,
        options_json: Option<String>,
        transform_json: Option<String>,
    ) -> Result<DetectedHandle, JsValue> {
        let options = options_from_json(options_json)?;
        let transform = transform_from_json(transform_json)?;
        let image = ImageRef::new(rgba, width, height, width as usize * 4).map_err(js_err)?;
        let region = crop_region(image, &options)?;
        let sub = image.crop(region);
        // One grayscale copy serves the blank check and box refinement.
        let gray = sub.to_gray();
        let blank = options.skip_blank && gray.is_blank(px_per_mm(transform));
        let detected = if blank {
            None
        } else {
            Some(self.engine.detect_page(sub, &options, &CancelToken::new()).map_err(js_err)?)
        };
        // Box refinement is the only stage-2 use; without it the copy is dropped here, as it is
        // in `recognize_cancellable`.
        let gray = options.refine_boxes.then_some(gray);
        let engine_name = self.engine.name_for(&options);
        Ok(DetectedHandle { detected, gray, region, options, transform, engine_name })
    }

    /// Stage 2: recognise what stage 1 detected, put it in reading order and return the
    /// [`reader_ocr::TextLayer`] as JSON. Consumes `handle`.
    #[wasm_bindgen(js_name = finishPage)]
    pub fn finish_page(&self, rgba: &[u8], width: u32, height: u32, handle: DetectedHandle) -> Result<String, JsValue> {
        let DetectedHandle { detected, gray, region, options, transform, engine_name } = handle;
        let image = ImageRef::new(rgba, width, height, width as usize * 4).map_err(js_err)?;
        // Detection's boxes are in the cropped image, as recognition's would be.
        let sub = image.crop(region);
        let raw = match &detected {
            Some(detected) if !detected.is_empty() => {
                self.engine.recognize_detected(sub, detected, &options, &CancelToken::new()).map_err(js_err)?
            }
            _ => Vec::new(),
        };
        let layer = finish_text_layer(image, gray.as_ref(), region, raw, &options, transform, engine_name);
        Ok(layer.to_json())
    }

    /// Both stages at once, for callers that do not need to cancel between them.
    #[wasm_bindgen(js_name = recognizeJson)]
    pub fn recognize_json(
        &self,
        rgba: &[u8],
        width: u32,
        height: u32,
        options_json: Option<String>,
        transform_json: Option<String>,
    ) -> Result<String, JsValue> {
        let handle = self.detect_page(rgba, width, height, options_json, transform_json)?;
        self.finish_page(rgba, width, height, handle)
    }
}

fn options_from_json(json: Option<String>) -> Result<OcrOptions, JsValue> {
    match json.as_deref().map(str::trim) {
        Some(s) if !s.is_empty() && s != "null" => serde_json::from_str(s).map_err(|e| JsValue::from_str(&format!("options: {e}"))),
        _ => Ok(OcrOptions::default()),
    }
}

fn transform_from_json(json: Option<String>) -> Result<Option<Affine>, JsValue> {
    match json.as_deref().map(str::trim) {
        Some(s) if !s.is_empty() && s != "null" => {
            let matrix: [f32; 6] = serde_json::from_str(s).map_err(|e| JsValue::from_str(&format!("transform: {e}")))?;
            Ok(Some(Affine::from(matrix)))
        }
        _ => Ok(None),
    }
}

/// The pixels a request looks at: its region, clamped to the image
/// (`Ocr::recognize_cancellable`).
fn crop_region(image: ImageRef<'_>, options: &OcrOptions) -> Result<PixelRect, JsValue> {
    let region = match options.region {
        Some(r) => {
            let x0 = r.x.max(0.0).floor() as u32;
            let y0 = r.y.max(0.0).floor() as u32;
            let x1 = (r.right().ceil() as u32).min(image.width());
            let y1 = (r.bottom().ceil() as u32).min(image.height());
            if x1 <= x0 || y1 <= y0 {
                return Err(JsValue::from_str("invalid image: region is outside the image"));
            }
            PixelRect { x: x0, y: y0, width: x1 - x0, height: y1 - y0 }
        }
        None => PixelRect { x: 0, y: 0, width: image.width(), height: image.height() },
    };
    Ok(region)
}

/// Image pixels per mm, from the pixel-to-page transform (page space in points); with none, 100
/// dpi, the blank check's most cautious guess (`Ocr::recognize_cancellable`).
fn px_per_mm(transform: Option<Affine>) -> f32 {
    let px_per_pt = match transform {
        Some(t) => {
            let s = (t.a * t.d - t.b * t.c).abs().sqrt();
            if s > 0.0 { 1.0 / s } else { 100.0 / 72.0 }
        }
        None => 100.0 / 72.0,
    };
    px_per_pt * 72.0 / 25.4
}