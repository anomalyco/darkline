// worker.js serves the .br it reads from R2 as it is. A Response whose body is already Brotli
// needs encodeBody: "manual"; with the default the runtime compresses it again and the page gets
// Brotli inside Brotli (#308 shipped that: in workerd 2026-10-23 the default answers br(br(wasm))).
// Response here is a stand-in that records its init, since node's Response ignores encodeBody.
import { test, beforeEach } from "node:test";
import assert from "node:assert/strict";

const made = [];
class RecordingResponse {
  constructor(body, init = {}) {
    this.body = body;
    this.status = init.status ?? 200;
    this.headers = new Headers(init.headers);
    this.encodeBody = init.encodeBody ?? "automatic";
    made.push(this);
  }
}
globalThis.Response = RecordingResponse;
const { default: worker } = await import("../worker.js");

const SHA = "a".repeat(64);
const PATH = `/darkline/app/wasm/${SHA}/app_bg.wasm`;
const bytes = (s) => new Blob([s]).stream();
const env = {
  STAGE: "dev",
  WASM: {
    async get(key) { return key.endsWith(".br") ? { body: bytes("BROTLI"), size: 6, httpEtag: '"b"', uploaded: new Date(0) } : { body: bytes("WASM"), size: 4, httpEtag: '"r"', uploaded: new Date(0) }; },
    async head(key) { return { size: key.endsWith(".br") ? 6 : 4, httpEtag: '"b"', uploaded: new Date(0) }; },
  },
};
const store = new Map();
globalThis.caches = { default: {
  async match(req) { return store.get(req.url); },
  async put(req, res) { store.set(req.url, res); },
} };
const ctx = { pending: [], waitUntil(p) { this.pending.push(p); } };
const get = (ae = "gzip, br") => worker.fetch(new Request(`https://dev.anoma.ly${PATH}?check=1`, { headers: { "accept-encoding": ae } }), env, ctx);

beforeEach(() => { made.length = 0; store.clear(); ctx.pending.length = 0; });

test("a miss sends the .br as it is, and caches it with no Content-Encoding", async () => {
  const res = await get();
  await Promise.all(ctx.pending);
  assert.equal(res.headers.get("content-encoding"), "br");
  assert.equal(res.encodeBody, "manual");
  const [cached] = store.values();
  assert.equal(cached.headers.get("content-encoding"), null);
  assert.equal(cached.headers.get("x-wasm-cached-encoding"), "br");
  assert.equal(cached.encodeBody, "automatic");
});

test("a hit is rebuilt as the miss answered: br, manual, Vary", async () => {
  await get();
  await Promise.all(ctx.pending);
  const res = await get();
  assert.equal(res.headers.get("content-encoding"), "br");
  assert.equal(res.headers.get("x-wasm-cached-encoding"), null);
  assert.equal(res.headers.get("vary"), "Accept-Encoding");
  assert.equal(res.encodeBody, "manual");
});

test("the raw wasm, when br isn't accepted, is left to the runtime", async () => {
  const res = await get("identity");
  assert.equal(res.headers.get("content-encoding"), null);
  assert.equal(res.encodeBody, "automatic");
});