// The browser plugin worker: one dedicated module worker per enabled plugin. It loads the plugin
// wasm module on the first run, executes one event at a time, and transfers the raster texture's
// binary payloads back to the page separately from the JSON frame metadata.
//
// Protocol (crates/plugins/src/web.rs is the page end):
//   page -> worker: { type: "init", package: <JSON>, grants: <JSON>,
//                    assetMeta: <JSON>, assets: <Uint8Array> }
//                   { type: "run", id: <u32>, event: <JSON>, storage: <JSON> }
//   worker -> page: { type: "frame", id, frame: <JSON>, rgba?: Uint8Array, png?: Uint8Array }
//                   { type: "fault", id, fault: <Fault code> }
// All lengths are bounded on both sides; the page allows one request in flight and owns the hard
// watchdog (terminating this worker on timeout or fault).

import init, { Engine } from "./plugins.js";

// Keep these equal to crates/plugins/src/web.rs and crates/plugins-wasm/src/lib.rs. Package JSON
// excludes asset bytes, which arrive as one binary Uint8Array described by assetMeta.
const MAX_PACKAGE_JSON = 64 * 1024;
const MAX_ASSET_BYTES = 512 * 1024;
const MAX_ASSET_META_JSON = 16 * 1024;
const MAX_GRANTS_JSON = 1024;
const MAX_EVENT_JSON = 128 * 1024;
const MAX_STORAGE_JSON = 64 * 1024;
const MAX_FRAME_JSON = 256 * 1024;
const MAX_TEXTURE_PIXELS = 896 * 320;
const MAX_RGBA_BYTES = MAX_TEXTURE_PIXELS * 4;
const MAX_PNG_BYTES = 2 * 1024 * 1024;
const FAULTS = new Set(["package", "denied", "limit", "script", "shader", "protocol", "unavailable"]);

let boot = null;
let config = null;
let engine = null;
let queue = Promise.resolve();

function faultCode(error, fallback) {
  const value = typeof error === "string" ? error : error?.message;
  return typeof value === "string" && FAULTS.has(value) ? value : fallback;
}

function post(message, transfer) {
  if (transfer && transfer.length > 0) self.postMessage(message, transfer);
  else self.postMessage(message);
}

async function open() {
  if (!boot) boot = init({ module_or_path: new URL("./plugins_bg.wasm", import.meta.url) });
  await boot;
}

async function handle(message) {
  if (message?.type === "init") {
    if (config !== null) return;
    if (typeof message.package !== "string" || typeof message.grants !== "string") {
      config = { fault: "protocol" };
    } else if (
      (message.assetMeta !== undefined && typeof message.assetMeta !== "string") ||
      (message.assets !== undefined && !(message.assets instanceof Uint8Array))
    ) {
      config = { fault: "protocol" };
    } else if (
      message.package.length > MAX_PACKAGE_JSON ||
      message.grants.length > MAX_GRANTS_JSON ||
      (message.assetMeta?.length ?? 0) > MAX_ASSET_META_JSON ||
      (message.assets?.byteLength ?? 0) > MAX_ASSET_BYTES
    ) {
      config = { fault: "limit" };
    } else {
      config = {
        package: message.package,
        grants: message.grants,
        assetMeta: typeof message.assetMeta === "string" ? message.assetMeta : "[]",
        assets: message.assets instanceof Uint8Array ? message.assets : new Uint8Array(0),
        fault: null,
      };
    }
    return;
  }
  if (message?.type !== "run") {
    post({ type: "fault", id: null, fault: "protocol" });
    return;
  }
  const validId =
    typeof message.id === "number" && Number.isInteger(message.id) && message.id >= 1 && message.id <= 0xffffffff;
  const id = validId ? message.id : null;
  if (id === null) {
    post({ type: "fault", id: null, fault: "protocol" });
    return;
  }
  if (config === null) {
    post({ type: "fault", id, fault: "protocol" });
    return;
  }
  if (config.fault !== null) {
    post({ type: "fault", id, fault: config.fault });
    return;
  }
  if (typeof message.event !== "string" || typeof message.storage !== "string") {
    post({ type: "fault", id, fault: "protocol" });
    return;
  }
  if (message.event.length > MAX_EVENT_JSON || message.storage.length > MAX_STORAGE_JSON) {
    post({ type: "fault", id, fault: "limit" });
    return;
  }
  try {
    if (!engine) {
      await open();
      engine = new Engine(config.package, config.grants, config.assetMeta, config.assets);
      // The page gives module load and first compile a cold-load deadline; once ready, every
      // dispatch must answer within its 250 ms watchdog.
      post({ type: "ready" });
    }
    const result = engine.run(message.event, message.storage);
    if (!result || typeof result.frame !== "string" || result.frame.length > MAX_FRAME_JSON) {
      post({ type: "fault", id, fault: "protocol" });
      return;
    }
    const hasRgba = result.rgba instanceof Uint8Array;
    const hasPng = result.png instanceof Uint8Array;
    if (hasRgba !== hasPng) {
      post({ type: "fault", id, fault: "protocol" });
      return;
    }
    if (result.segments !== undefined) {
      const segments = result.segments;
      if (hasRgba || !(segments instanceof Float32Array) || segments.length > 8192 || segments.length % 8 !== 0) {
        post({ type: "fault", id, fault: "protocol" });
        return;
      }
      post({type: "frame", id, frame: result.frame, segments}, [segments.buffer]);
      return;
    }
    if (!hasRgba) {
      post({ type: "frame", id, frame: result.frame });
      return;
    }
    if (result.rgba.byteLength > MAX_RGBA_BYTES || result.png.byteLength > MAX_PNG_BYTES) {
      post({ type: "fault", id, fault: "limit" });
      return;
    }
    const own = (bytes) =>
      bytes.byteOffset === 0 && bytes.byteLength === bytes.buffer.byteLength ? bytes : new Uint8Array(bytes);
    const rgba = own(result.rgba);
    const png = own(result.png);
    post({ type: "frame", id, frame: result.frame, rgba, png }, [rgba.buffer, png.buffer]);
  } catch (error) {
    post({ type: "fault", id, fault: faultCode(error, "unavailable") });
  }
}

self.onmessage = (event) => {
  const message = event.data;
  queue = queue.then(() => handle(message)).catch(() => {
    post({ type: "fault", id: typeof message?.id === "number" ? message.id : null, fault: "unavailable" });
  });
};
