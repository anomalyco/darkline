//! The browser plugin worker's engine: `reader_plugins::Engine` over the wasm-bindgen boundary.
//!
//! The page's own module carries no plugin engine. A dedicated module worker loads this module on
//! the first run of one plugin, then exchanges JSON metadata and transfers the raster texture's
//! RGBA and PNG buffers separately so the frame's binary payload never enters JSON.

#![forbid(unsafe_code)]

use js_sys::{Object, Reflect, Uint8Array};
use reader_plugins::{Capability, Engine as CoreEngine, Event, Fault, Frame, Package, Storage};
use wasm_bindgen::prelude::*;

const MAX_PACKAGE_BYTES: usize = 32_768;
const MAX_GRANTS_JSON: usize = 1024;
const MAX_EVENT_JSON: usize = 64 * 1024;
const MAX_STORAGE_JSON: usize = 64 * 1024;
const MAX_FRAME_JSON: usize = 64 * 1024;
const MAX_TEXTURE_PIXELS: usize = 896 * 320;
const MAX_TEXTURE_RGBA_BYTES: usize = MAX_TEXTURE_PIXELS * 4;
const MAX_TEXTURE_PNG_BYTES: usize = 4 * 1024 * 1024;

fn fault_code(fault: Fault) -> &'static str {
    match fault {
        Fault::Package => "package",
        Fault::Denied => "denied",
        Fault::Limit => "limit",
        Fault::Script => "script",
        Fault::Shader => "shader",
        Fault::Protocol => "protocol",
        Fault::Unavailable => "unavailable",
    }
}

fn js_fault(fault: Fault) -> JsValue {
    JsValue::from_str(fault_code(fault))
}

fn set_property(object: &Object, key: &str, value: &JsValue) -> Result<(), JsValue> {
    Reflect::set(object, &JsValue::from_str(key), value).map(|_| ())
}

/// One plugin's engine, built from the package JSON and granted capability codes the worker sent.
#[wasm_bindgen]
pub struct Engine {
    engine: CoreEngine,
}

#[wasm_bindgen]
impl Engine {
    #[wasm_bindgen(constructor)]
    pub fn new(package_json: &str, grants_json: &str) -> Result<Engine, JsValue> {
        if package_json.len() > MAX_PACKAGE_BYTES || grants_json.len() > MAX_GRANTS_JSON {
            return Err(js_fault(Fault::Limit));
        }
        // Internal typed worker transport, never a second format for imported packages.
        let package: Package = serde_json::from_str(package_json).map_err(|_| js_fault(Fault::Package))?;
        let grants: Vec<Capability> = serde_json::from_str(grants_json).map_err(|_| js_fault(Fault::Protocol))?;
        let engine = CoreEngine::new(package, &grants).map_err(js_fault)?;
        Ok(Engine { engine })
    }

    /// Run one bounded event. Returns `{ frame: string, rgba?: Uint8Array, png?: Uint8Array }`;
    /// the frame metadata is JSON with the texture's binary fields skipped.
    pub fn run(&mut self, event_json: &str, storage_json: &str) -> Result<JsValue, JsValue> {
        if event_json.len() > MAX_EVENT_JSON || storage_json.len() > MAX_STORAGE_JSON {
            return Err(js_fault(Fault::Limit));
        }
        let event: Event = serde_json::from_str(event_json).map_err(|_| js_fault(Fault::Protocol))?;
        let storage: Storage = serde_json::from_str(storage_json).map_err(|_| js_fault(Fault::Protocol))?;
        let frame = self.engine.run(event, storage).map_err(js_fault)?;
        frame_to_js(frame)
    }
}

fn frame_to_js(frame: Frame) -> Result<JsValue, JsValue> {
    if let Some(texture) = &frame.texture {
        let width = texture.width as usize;
        let height = texture.height as usize;
        if width == 0 || height == 0 {
            return Err(js_fault(Fault::Protocol));
        }
        let pixels = width.checked_mul(height).ok_or_else(|| js_fault(Fault::Limit))?;
        if pixels > MAX_TEXTURE_PIXELS {
            return Err(js_fault(Fault::Limit));
        }
        let rgba_len = pixels.checked_mul(4).ok_or_else(|| js_fault(Fault::Limit))?;
        if rgba_len > MAX_TEXTURE_RGBA_BYTES || texture.rgba.len() != rgba_len {
            return Err(js_fault(Fault::Protocol));
        }
        if texture.png.len() > MAX_TEXTURE_PNG_BYTES {
            return Err(js_fault(Fault::Limit));
        }
    }
    let metadata = serde_json::to_string(&frame).map_err(|_| js_fault(Fault::Protocol))?;
    if metadata.len() > MAX_FRAME_JSON {
        return Err(js_fault(Fault::Limit));
    }
    let object = Object::new();
    set_property(&object, "frame", &JsValue::from_str(&metadata)).map_err(|_| js_fault(Fault::Protocol))?;
    if let Some(texture) = frame.texture {
        let rgba = Uint8Array::from(texture.rgba.as_slice());
        let png = Uint8Array::from(texture.png.as_slice());
        set_property(&object, "rgba", &rgba).map_err(|_| js_fault(Fault::Protocol))?;
        set_property(&object, "png", &png).map_err(|_| js_fault(Fault::Protocol))?;
    }
    Ok(object.into())
}
