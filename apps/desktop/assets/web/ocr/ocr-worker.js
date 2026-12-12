// The browser OCR worker: loads the OCR module and one model set on demand, then recognises one
// page at a time in two stages (detect, then recognise) so a cancel can land between them. Off
// the page's thread, so a long page never holds up drawing.

import init, { Engine, Sha256Hasher, wasmMemoryBytes } from "./ocr.js";
import { DEFAULT_MODEL_BASE, clearStorage, getStorageTier, hasFiles, loadFiles, resolvePack, seedMemory } from "./ocr-storage.js";

let engine = null;
let starting = null;
const cancelled = new Set();
let download = null;

const post = (message) => self.postMessage(message);

function memory() {
  try {
    return wasmMemoryBytes();
  } catch {
    return 0;
  }
}

function failure(error) {
  if (error?.name === "AbortError") return { code: "cancelled", message: "cancelled" };
  return { code: error?.code ?? "error", message: String(error?.message ?? error) };
}

function plan(msg) {
  return resolvePack({
    pack: msg.pack,
    files: msg.files,
    extraPacks: msg.extraPacks,
    orientation: msg.orientation,
    baseUrl: msg.baseUrl ?? DEFAULT_MODEL_BASE,
  });
}

function text(bytes, file) {
  if (!bytes) throw new Error(`${file.filename} is missing`);
  return new TextDecoder().decode(bytes);
}

async function check(msg) {
  const files = plan(msg).files;
  post({ type: "checked", id: msg.id, cached: await hasFiles(files), storageTier: await getStorageTier() });
}

async function start(msg) {
  const files = plan(msg);
  if (!starting) {
    starting = init({ module_or_path: msg.wasmModule ?? msg.wasmUrl ?? new URL("./ocr_bg.wasm", import.meta.url) }).catch((error) => {
      starting = null;
      throw error;
    });
  }
  await starting;
  const total = files.files.reduce((sum, file) => sum + (file.bytes ?? 0), 0);
  let loaded = 0;
  let lastProgress = 0;
  const controller = new AbortController();
  download = { id: msg.id, controller };
  if (msg.modelBytes) seedMemory(msg.modelBytes);
  let bytes;
  try {
    bytes = await loadFiles(files.files, {
      baseUrl: msg.baseUrl ?? DEFAULT_MODEL_BASE,
      signal: controller.signal,
      createHasher: () => new Sha256Hasher(),
      onProgress: (delta) => {
        loaded += delta;
        const now = performance.now();
        if (loaded >= total || now - lastProgress >= 65) {
          lastProgress = now;
          post({ type: "progress", id: msg.id, loaded, total });
        }
      },
    });
  } finally {
    if (download?.id === msg.id) download = null;
  }
  if (cancelled.delete(msg.id)) {
    post({ type: "cancelled", id: msg.id, memoryBytes: memory() });
    return;
  }
  const get = (file) => {
    const found = bytes.get(file.key);
    if (!found) throw new Error(`${file.filename} is missing`);
    return found;
  };
  if (engine) {
    engine.free();
    engine = null;
  }
  engine = new Engine(get(files.det.onnx), text(get(files.det.yml), files.det.yml), get(files.rec.onnx), text(get(files.rec.yml), files.rec.yml));
  for (const extra of files.extra) engine.addRecognizer(get(extra.onnx), text(get(extra.yml), extra.yml), extra.languages);
  if (files.orientation) engine.setOrientation(get(files.orientation));
  const storageTier = await getStorageTier();
  const ready = { type: "ready", id: msg.id, modelName: engine.modelName(), storageTier, memoryBytes: memory() };
  if (storageTier === "memory" && msg.returnModelBytes) {
    ready.modelBytes = Object.fromEntries(bytes);
  }
  post(ready);
}

async function recognize(msg) {
  if (cancelled.delete(msg.id)) {
    post({ type: "cancelled", id: msg.id, memoryBytes: memory() });
    return;
  }
  if (!engine) throw new Error("no OCR engine is loaded");
  const rgba = msg.rgba instanceof Uint8Array ? msg.rgba : new Uint8Array(msg.rgba);
  const options = typeof msg.options === "string" ? msg.options : msg.options ? JSON.stringify(msg.options) : undefined;
  const transform = typeof msg.transform === "string" ? msg.transform : msg.transform ? JSON.stringify(msg.transform) : undefined;
  const handle = engine.detectPage(rgba, msg.width, msg.height, options, transform);
  // Let a pending cancel message run before the expensive recognition stage.
  await new Promise((resolve) => setTimeout(resolve, 0));
  if (cancelled.delete(msg.id)) {
    handle.free();
    post({ type: "cancelled", id: msg.id, memoryBytes: memory() });
    return;
  }
  const json = engine.finishPage(rgba, msg.width, msg.height, handle);
  post({ type: "result", id: msg.id, json, memoryBytes: memory() });
}

function cancel(id) {
  cancelled.add(id);
  if (download?.id === id) download.controller.abort();
}

self.onmessage = (event) => {
  const msg = event.data;
  const id = msg?.id;
  const run = async () => {
    switch (msg?.type) {
      case "check":
        await check(msg);
        break;
      case "init":
        await start(msg);
        break;
      case "recognize":
        await recognize(msg);
        break;
      case "cancel":
        cancel(id);
        break;
      case "clearCache":
        await clearStorage();
        post({ type: "cleared", id });
        break;
      default:
        throw new Error(`unknown message ${msg?.type}`);
    }
  };
  run().catch((error) => {
    const { code, message } = failure(error);
    if (code === "cancelled") {
      cancelled.delete(id);
      post({ type: "cancelled", id, memoryBytes: memory() });
    } else {
      post({ type: "error", id, code, message, memoryBytes: memory() });
    }
  });
};