// The OCR worker tear drives in place of the real one (tear/web/ocr.system.ts). It speaks the real
// worker's messages (init with progress and ready, recognise with result or error, cancel), and its
// scenario comes from its own URL, so a trial decides how each job behaves without touching
// production code. `models` downloads and verifies the real files through ocr-storage.js, which is
// what a corrupt or missing model is tested against.

import { loadFiles } from "./ocr-storage.js";

const params = new URL(import.meta.url).searchParams;
const scenario = params.get("scenario") ?? "normal";
// tear's clock holds OPFS's own promises, so this worker keeps models in memory: the download
// itself, and what it checks, is what these trials are about.
try {
  Object.defineProperty(globalThis.navigator, "storage", { value: undefined, configurable: true });
} catch {}
try {
  globalThis.caches = undefined;
} catch {}
const parts = scenario.split("-");
const kind = parts[0];
const delay = Number(parts[1] ?? params.get("delay") ?? 0) || 0;
const cancelled = new Set();
let engine = null;

const post = (message) => self.postMessage(message);

function layer(width, height, transform) {
  const t = Array.isArray(transform) ? transform : [1, 0, 0, 1, 0, 0];
  const [a, , c, , e, f] = t;
  const at = (x, y) => [a * x + c * y + e, t[1] * x + t[3] * y + f];
  const quad = [at(10, 10), at(90, 10), at(90, 30), at(10, 30)];
  return {
    schema: 1,
    engine: "stand-in",
    width,
    height,
    space: "page",
    transform: t,
    blocks: [
      {
        quad,
        direction: "ltr",
        lines: [
          {
            text: "hello",
            quad,
            confidence: 0.9,
            direction: "ltr",
            words: [{ text: "hello", quad, confidence: 0.9, range: [0, 5] }],
          },
        ],
      },
    ],
  };
}

// tear shims SubtleCrypto.digest for typed arrays, not Blobs; the real worker hashes in wasm.
function hasher() {
  const chunks = [];
  return {
    update(chunk) {
      chunks.push(chunk);
    },
    async digestHex() {
      const bytes = new Uint8Array(chunks.reduce((sum, chunk) => sum + chunk.byteLength, 0));
      let at = 0;
      for (const chunk of chunks) {
        bytes.set(chunk, at);
        at += chunk.byteLength;
      }
      const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));
      return [...digest].map((byte) => byte.toString(16).padStart(2, "0")).join("");
    },
  };
}

async function init(message) {
  if (kind === "hang-init") return;
  if (kind === "crash-init") throw new Error("the worker could not start");
  if (kind === "models" || kind === "corrupt" || kind === "offline") {
    const total = (message.files ?? []).reduce((sum, file) => sum + (file.bytes ?? 0), 0);
    let loaded = 0;
    try {
      await loadFiles(message.files ?? [], {
        baseUrl: message.baseUrl,
        createHasher: hasher,
        onProgress: (delta) => {
          loaded += delta;
          post({ type: "progress", id: message.id, loaded, total });
        },
      });
    } catch (error) {
      post({ type: "error", id: message.id, code: error?.code ?? "error", message: String(error?.message ?? error) });
      return;
    }
  }
  engine = { pack: message.pack };
  post({ type: "ready", id: message.id, modelName: "stand-in", memoryBytes: 1024 });
}

async function recognize(message) {
  if (kind === "hang" || kind === "hang-init") return;
  if (kind === "crash") {
    setTimeout(() => {
      throw new Error("the worker crashed");
    }, 0);
    return;
  }
  cancellable = kind !== "stubborn";
  await new Promise((resolve) => setTimeout(resolve, delay));
  if (cancellable && cancelled.delete(message.id)) {
    post({ type: "cancelled", id: message.id, memoryBytes: 1024 });
    return;
  }
  if (kind === "fail") {
    post({ type: "error", id: message.id, code: "page_failed", message: "the page could not be read" });
    return;
  }
  if (!engine) {
    post({ type: "error", id: message.id, code: "error", message: "no OCR engine is loaded" });
    return;
  }
  post({
    type: "result",
    id: message.id,
    json: JSON.stringify(layer(message.width, message.height, message.transform)),
    memoryBytes: kind === "memory" ? 1_000_000_000 : 2048,
  });
}

let cancellable = true;

self.onmessage = (event) => {
  const message = event.data;
  if (message?.type === "cancel") {
    cancelled.add(message.id);
    return;
  }
  const run = message?.type === "init" ? init(message) : message?.type === "recognize" ? recognize(message) : Promise.resolve();
  run.catch((error) => {
    post({ type: "error", id: message?.id, code: error?.code ?? "error", message: String(error?.message ?? error) });
  });
};