//! Browser plugin worker transport: one dedicated module Web Worker per plugin instance.
//!
//! The page's own wasm build carries no plugin engine; `crates/plugins-wasm` is loaded only inside
//! this worker, so a plugin's VM, shader and heap stay off the page's thread and out of
//! app_bg.wasm. The transport mirrors `native::Worker`: one request in flight, bounded inputs and
//! outputs, a sticky fault and a hard watchdog. Any error, timeout or drop terminates the worker.

use std::cell::{Cell, RefCell};

thread_local! { static LIVE: Cell<usize> = const { Cell::new(0) }; }
use std::collections::VecDeque;
use std::rc::Rc;

use js_sys::{Function, Object, Reflect, Uint8Array};
use wasm_bindgen::JsCast as _;
use wasm_bindgen::prelude::*;
use web_sys::{ErrorEvent, MessageEvent, Worker as BrowserWorker, WorkerOptions, WorkerType};
use web_time::{Duration, Instant};

use crate::{Capability, Event, Fault, Frame, MAX_ASSETS, Package, Storage};

const WORKER_PATH: &str = "./plugins/plugin-worker.js";
// A worker's module load plus first engine compile gets a generous deadline; once loaded, each
// dispatch must answer within 250 ms before the main thread retires the worker.
const LOAD_DEADLINE: Duration = Duration::from_secs(10);
const DISPATCH_WATCHDOG: Duration = Duration::from_millis(250);
// Package JSON carries no asset bytes (assets travel as one binary Uint8Array), so 64 KiB bounds
// the manifest, source and legacy shader escapes; assets have their own 512 KiB total cap.
const MAX_PACKAGE_JSON: usize = 64 * 1024;
const MAX_ASSET_BYTES: usize = 512 * 1024;
const MAX_ASSET_META_JSON: usize = 16 * 1024;
const MAX_GRANTS_JSON: usize = 1024;
const MAX_GRANTS: usize = 24;
// Mirrors the protocol's context, strokes and effect budgets, with room for JSON escaping.
const MAX_EVENT_JSON: usize = 128 * 1024;
const MAX_STORAGE_JSON: usize = 64 * 1024;
const MAX_FRAME_JSON: usize = 256 * 1024;
const MAX_TEXTURE_PIXELS: usize = 896 * 320;
const MAX_TEXTURE_RGBA_BYTES: usize = MAX_TEXTURE_PIXELS * 4;
const MAX_TEXTURE_PNG_BYTES: usize = 2 * 1024 * 1024;
const MAX_INBOX: usize = 8;

enum Inbound {
    Message(JsValue),
    Error,
}

#[derive(Default)]
struct Inbox {
    items: VecDeque<Inbound>,
    overflow: bool,
}

impl Inbox {
    fn push(&mut self, item: Inbound) {
        if self.items.len() >= MAX_INBOX {
            self.overflow = true;
        } else if !self.overflow {
            self.items.push_back(item);
        }
    }
}

struct InFlight {
    id: u32,
    started: Instant,
    loaded: bool,
}

enum Reply {
    Ready,
    Stale,
    Frame(Frame),
    Fault(Fault),
}

/// One plugin worker: a dedicated module Web Worker running `reader-plugins-wasm`.
pub struct Worker {
    worker: Option<BrowserWorker>,
    on_message: Option<Closure<dyn FnMut(MessageEvent)>>,
    on_error: Option<Closure<dyn FnMut(ErrorEvent)>>,
    inbox: Rc<RefCell<Inbox>>,
    in_flight: Option<InFlight>,
    next_id: u32,
    worker_ready: bool,
    closed: Option<Fault>,
}

impl Worker {
    /// Start a worker for `package` with `grants`. The worker loads its module and builds the
    /// engine on the first request; the page resolves the static same-origin worker asset relative
    /// to `document.baseURI`.
    pub fn new(mut package: Package, grants: Vec<Capability>) -> Result<Self, Fault> {
        if grants.len() > MAX_GRANTS {
            return Err(Fault::Limit);
        }
        let assets = std::mem::take(&mut package.assets);
        if assets.len() > MAX_ASSETS {
            return Err(Fault::Limit);
        }
        let package_json = serde_json::to_string(&package).map_err(|_| Fault::Package)?;
        if package_json.len() > MAX_PACKAGE_JSON {
            return Err(Fault::Limit);
        }
        let grants_json = serde_json::to_string(&grants).map_err(|_| Fault::Protocol)?;
        if grants_json.len() > MAX_GRANTS_JSON {
            return Err(Fault::Limit);
        }
        let mut layout = Vec::with_capacity(assets.len());
        let mut asset_bytes = Vec::new();
        for (name, bytes) in &assets {
            let total = asset_bytes.len().checked_add(bytes.len()).ok_or(Fault::Limit)?;
            if total > MAX_ASSET_BYTES {
                return Err(Fault::Limit);
            }
            layout.push((name.clone(), bytes.len()));
            asset_bytes.extend_from_slice(bytes);
        }
        let asset_meta = serde_json::to_string(&layout).map_err(|_| Fault::Protocol)?;
        if asset_meta.len() > MAX_ASSET_META_JSON {
            return Err(Fault::Limit);
        }

        let init = Object::new();
        set_property(&init, "type", &JsValue::from_str("init"))?;
        set_property(&init, "package", &JsValue::from_str(&package_json))?;
        set_property(&init, "grants", &JsValue::from_str(&grants_json))?;
        set_property(&init, "assetMeta", &JsValue::from_str(&asset_meta))?;
        let asset_array = Uint8Array::from(asset_bytes.as_slice());
        set_property(&init, "assets", &asset_array)?;

        let window = web_sys::window().ok_or(Fault::Unavailable)?;
        let document = window.document().ok_or(Fault::Unavailable)?;
        let base = base_uri(&document).ok_or(Fault::Unavailable)?;
        let url = web_sys::Url::new_with_base(WORKER_PATH, &base).map_err(|_| Fault::Unavailable)?;
        let document_url =
            web_sys::Url::new(&document.url().map_err(|_| Fault::Unavailable)?).map_err(|_| Fault::Unavailable)?;
        let origin = url.origin();
        if origin == "null" || origin != document_url.origin() {
            return Err(Fault::Denied);
        }

        let options = WorkerOptions::new();
        options.set_type(WorkerType::Module);
        if LIVE.get() >= 8 {
            return Err(Fault::Unavailable);
        }
        let browser_worker = BrowserWorker::new_with_options(&url.href(), &options).map_err(|_| Fault::Unavailable)?;

        let inbox = Rc::new(RefCell::new(Inbox::default()));
        let message_inbox = Rc::clone(&inbox);
        let message_callback: Box<dyn FnMut(MessageEvent)> = Box::new(move |event: MessageEvent| {
            message_inbox.borrow_mut().push(Inbound::Message(event.data()));
        });
        let on_message = Closure::<dyn FnMut(MessageEvent)>::wrap_assert_unwind_safe(message_callback);
        let error_inbox = Rc::clone(&inbox);
        let error_callback: Box<dyn FnMut(ErrorEvent)> = Box::new(move |_event: ErrorEvent| {
            error_inbox.borrow_mut().push(Inbound::Error);
        });
        let on_error = Closure::<dyn FnMut(ErrorEvent)>::wrap_assert_unwind_safe(error_callback);

        let message_handler: &Function = on_message.as_js_value().unchecked_ref();
        browser_worker.set_onmessage(Some(message_handler));
        let error_handler: &Function = on_error.as_js_value().unchecked_ref();
        browser_worker.set_onerror(Some(error_handler));

        let transfer = js_sys::Array::of1(&asset_array.buffer());
        if browser_worker.post_message_with_transfer(&init, &transfer).is_err() {
            browser_worker.set_onmessage(None);
            browser_worker.set_onerror(None);
            browser_worker.terminate();
            return Err(Fault::Unavailable);
        }

        LIVE.set(LIVE.get() + 1);
        Ok(Self {
            worker: Some(browser_worker),
            on_message: Some(on_message),
            on_error: Some(on_error),
            inbox,
            in_flight: None,
            next_id: 1,
            worker_ready: false,
            closed: None,
        })
    }

    /// Post one bounded event to the worker. A second request before polling the result is
    /// rejected rather than queued.
    pub fn send(&mut self, event: Event, storage: Storage) -> Result<(), Fault> {
        if let Some(fault) = self.closed {
            return Err(fault);
        }
        if self.in_flight.is_some() {
            return Err(Fault::Unavailable);
        }
        crate::protocol::validate_event(&event, &storage)?;
        let event_json = serde_json::to_string(&event).map_err(|_| Fault::Protocol)?;
        if event_json.len() > MAX_EVENT_JSON {
            return Err(Fault::Limit);
        }
        let storage_json = serde_json::to_string(&storage).map_err(|_| Fault::Protocol)?;
        if storage_json.len() > MAX_STORAGE_JSON {
            return Err(Fault::Limit);
        }

        let id = self.next_id;
        let Some(worker) = self.worker.as_ref() else {
            return Err(Fault::Unavailable);
        };
        let message = Object::new();
        set_property(&message, "type", &JsValue::from_str("run"))?;
        set_property(&message, "id", &JsValue::from(id))?;
        set_property(&message, "event", &JsValue::from_str(&event_json))?;
        set_property(&message, "storage", &JsValue::from_str(&storage_json))?;
        if worker.post_message(&message).is_err() {
            let fault = self.stop(Fault::Unavailable);
            return Err(fault);
        }
        self.next_id = if id == u32::MAX { 1 } else { id + 1 };
        self.in_flight = Some(InFlight {
            id,
            started: Instant::now(),
            loaded: self.worker_ready,
        });
        Ok(())
    }

    /// Take the current result if the worker has finished, without blocking. Checks the hard
    /// watchdog on every poll: first the cold-load deadline, then the 250 ms dispatch budget.
    pub fn poll(&mut self) -> Option<Result<Frame, Fault>> {
        if self.in_flight.is_none() {
            // Late messages from an already finished job are ignored.
            let mut inbox = self.inbox.borrow_mut();
            inbox.items.clear();
            inbox.overflow = false;
            return None;
        }
        if self.inbox.borrow().overflow {
            return Some(Err(self.stop(Fault::Protocol)));
        }
        loop {
            let next = self.inbox.borrow_mut().items.pop_front();
            let Some(next) = next else {
                break;
            };
            match next {
                Inbound::Error => return Some(Err(self.stop(Fault::Unavailable))),
                Inbound::Message(value) => {
                    let (expected, ready) = {
                        let request = self.in_flight.as_ref()?;
                        (request.id, self.worker_ready)
                    };
                    match read_reply(&value, expected, ready) {
                        Ok(Reply::Stale) => continue,
                        Ok(Reply::Ready) => {
                            self.worker_ready = true;
                            if let Some(request) = self.in_flight.as_mut()
                                && !request.loaded
                            {
                                request.loaded = true;
                                request.started = Instant::now();
                            }
                            continue;
                        }
                        Ok(Reply::Frame(frame)) => {
                            self.worker_ready = true;
                            self.in_flight = None;
                            return Some(Ok(frame));
                        }
                        Ok(Reply::Fault(fault)) => return Some(Err(self.stop(fault))),
                        Err(fault) => return Some(Err(self.stop(fault))),
                    }
                }
            }
        }
        let request = self.in_flight.as_ref()?;
        let deadline = if request.loaded {
            DISPATCH_WATCHDOG
        } else {
            LOAD_DEADLINE
        };
        if request.started.elapsed() < deadline {
            None
        } else {
            let fault = if request.loaded {
                Fault::Limit
            } else {
                Fault::Unavailable
            };
            Some(Err(self.stop(fault)))
        }
    }

    fn stop(&mut self, fault: Fault) -> Fault {
        self.in_flight = None;
        self.closed = Some(fault);
        self.retire();
        fault
    }

    fn retire(&mut self) {
        if let Some(worker) = self.worker.take() {
            LIVE.set(LIVE.get() - 1);
            worker.set_onmessage(None);
            worker.set_onerror(None);
            worker.terminate();
        }
        {
            let mut inbox = self.inbox.borrow_mut();
            inbox.items.clear();
            inbox.overflow = false;
        }
        self.on_message = None;
        self.on_error = None;
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.retire();
    }
}

fn base_uri(document: &web_sys::Document) -> Option<String> {
    let value = Reflect::get(document.unchecked_ref::<JsValue>(), &JsValue::from_str("baseURI")).ok()?;
    value.as_string()
}

fn set_property(object: &Object, key: &str, value: &JsValue) -> Result<(), Fault> {
    Reflect::set(object, &JsValue::from_str(key), value)
        .map(|_| ())
        .map_err(|_| Fault::Protocol)
}

fn property(value: &JsValue, key: &str) -> Option<JsValue> {
    let found = Reflect::get(value, &JsValue::from_str(key)).ok()?;
    (!found.is_undefined() && !found.is_null()).then_some(found)
}

fn string_property(value: &JsValue, key: &str) -> Option<String> {
    property(value, key)?.as_string()
}

fn response_id(value: &JsValue) -> Result<u32, Fault> {
    let raw = property(value, "id").ok_or(Fault::Protocol)?;
    let number = raw.as_f64().ok_or(Fault::Protocol)?;
    if !number.is_finite() || number.fract() != 0.0 || number < 1.0 || number > f64::from(u32::MAX) {
        return Err(Fault::Protocol);
    }
    Ok(number as u32)
}

fn read_reply(value: &JsValue, expected: u32, ready: bool) -> Result<Reply, Fault> {
    if !value.is_object() {
        return Err(Fault::Protocol);
    }
    let kind = string_property(value, "type").ok_or(Fault::Protocol)?;
    if kind == "ready" {
        return Ok(if ready { Reply::Stale } else { Reply::Ready });
    }
    if kind != "frame" && kind != "fault" {
        return Err(Fault::Protocol);
    }
    if response_id(value)? != expected {
        return Ok(Reply::Stale);
    }
    if kind == "fault" {
        let code = string_property(value, "fault").ok_or(Fault::Protocol)?;
        return Ok(Reply::Fault(fault_from_code(&code).unwrap_or(Fault::Protocol)));
    }
    parse_frame(value).map(Reply::Frame)
}

fn parse_frame(value: &JsValue) -> Result<Frame, Fault> {
    let metadata = string_property(value, "frame").ok_or(Fault::Protocol)?;
    if metadata.len() > MAX_FRAME_JSON {
        return Err(Fault::Limit);
    }
    let mut frame: Frame = serde_json::from_str(&metadata).map_err(|_| Fault::Protocol)?;
    if let Some(array) = property(value, "segments") {
        let stream = array.dyn_into::<js_sys::Float32Array>().map_err(|_| Fault::Protocol)?;
        let count = stream.length() as usize;
        if count > crate::MAX_POINTS * 8 || !count.is_multiple_of(8) {
            return Err(Fault::Limit);
        }
        frame.segments.resize(count / 8, [0.; 8]);
        stream.copy_to(frame.segments.as_flattened_mut());
    }
    if let Some(texture) = frame.texture.as_mut() {
        let width = texture.width as usize;
        let height = texture.height as usize;
        if width == 0 || height == 0 {
            return Err(Fault::Protocol);
        }
        let pixels = width.checked_mul(height).ok_or(Fault::Limit)?;
        if pixels > MAX_TEXTURE_PIXELS {
            return Err(Fault::Limit);
        }
        let expected = pixels.checked_mul(4).ok_or(Fault::Limit)?;
        if expected > MAX_TEXTURE_RGBA_BYTES {
            return Err(Fault::Limit);
        }
        let rgba_value = property(value, "rgba").ok_or(Fault::Protocol)?;
        let rgba = rgba_value.dyn_into::<Uint8Array>().map_err(|_| Fault::Protocol)?;
        if rgba.length() as usize != expected {
            return Err(Fault::Protocol);
        }
        texture.rgba = rgba.to_vec();
        // The full preview's RGBA is width x height; the PNG may be a cropped surface, so only
        // its byte bound is checked.
        let png_value = property(value, "png").ok_or(Fault::Protocol)?;
        let png = png_value.dyn_into::<Uint8Array>().map_err(|_| Fault::Protocol)?;
        if png.length() as usize > MAX_TEXTURE_PNG_BYTES {
            return Err(Fault::Limit);
        }
        texture.png = png.to_vec();
    } else if property(value, "rgba").is_some() || property(value, "png").is_some() {
        return Err(Fault::Protocol);
    }
    Ok(frame)
}

fn fault_from_code(code: &str) -> Option<Fault> {
    match code {
        "package" => Some(Fault::Package),
        "denied" => Some(Fault::Denied),
        "limit" => Some(Fault::Limit),
        "script" => Some(Fault::Script),
        "shader" => Some(Fault::Shader),
        "protocol" => Some(Fault::Protocol),
        "unavailable" => Some(Fault::Unavailable),
        _ => None,
    }
}
