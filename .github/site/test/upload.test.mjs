// upload-wasm.mjs: what it checks before it uploads, what it sends, and that it reads each
// object back; and the wait for a just-minted token, against an in-memory S3 bucket.
import { test } from "node:test";
import assert from "node:assert/strict";
import { brotliCompressSync } from "node:zlib";
import { r2Bucket, sha256Hex, waitForToken } from "../r2.mjs";
import { uploadWasm, wasmObjects } from "../upload-wasm.mjs";
import { ACCOUNT, CREDENTIALS, mockR2 } from "./mock-r2.mjs";

const raw = Buffer.from("\0asm\x01\0\0\0 not really a module");
const br = brotliCompressSync(raw);
const digest = sha256Hex(raw);
const path = `wasm/${digest}/app_bg.wasm`;

test("checks the key, the digest and the .br before anything goes", () => {
  assert.equal(wasmObjects({ digest, path, raw, br }).length, 2);
  assert.throws(() => wasmObjects({ digest, path: `wasm/${digest}/other.wasm`, raw, br }), /bad wasm path/);
  assert.throws(() => wasmObjects({ digest: "abc", path, raw, br }), /bad wasm digest/);
  assert.throws(() => wasmObjects({ digest: sha256Hex("x"), path: `wasm/${sha256Hex("x")}/app_bg.wasm`, raw, br }), /does not hash/);
  assert.throws(() => wasmObjects({ digest, path, raw, br: brotliCompressSync("other") }), /does not decompress/);
});

test("puts both objects with their type, encoding and caching, and reads them back", async () => {
  const r2 = mockR2();
  const bucket = r2Bucket({ accountId: ACCOUNT, bucket: r2.bucket, credentials: CREDENTIALS, fetchFn: r2.fetchFn });
  await uploadWasm(bucket, wasmObjects({ digest, path, raw, br }), { log: () => {} });
  assert.deepEqual(r2.calls.map((c) => `${c.method} ${c.url.pathname}`), [
    `PUT /${r2.bucket}/${path}`, `HEAD /${r2.bucket}/${path}`, `PUT /${r2.bucket}/${path}.br`, `HEAD /${r2.bucket}/${path}.br`,
  ]);
  assert.deepEqual(r2.store.get(path).meta, { "content-type": "application/wasm", "content-encoding": undefined, "cache-control": "public, max-age=31536000, immutable" });
  assert.deepEqual(r2.store.get(`${path}.br`).meta, { "content-type": "application/wasm", "content-encoding": "br", "cache-control": "public, max-age=31536000, immutable" });
  assert.ok(r2.store.get(`${path}.br`).body.equals(br));
});

test("fails when R2 kept something other than what was sent", async () => {
  const r2 = mockR2();
  const fetchFn = async (url, init) => {
    const res = await r2.fetchFn(url, init);
    if (init.method !== "HEAD") return res;
    const headers = new Headers(res.headers);
    headers.set("cache-control", "no-store");
    return new Response(null, { status: res.status, headers });
  };
  const bucket = r2Bucket({ accountId: ACCOUNT, bucket: r2.bucket, credentials: CREDENTIALS, fetchFn });
  await assert.rejects(uploadWasm(bucket, wasmObjects({ digest, path, raw, br }), { log: () => {} }), /cacheControl no-store/);
});

test("waits out a just-minted token's 401s for three answers in a row", async () => {
  const r2 = mockR2({ failFirst: [401, 401] });
  const bucket = r2Bucket({ accountId: ACCOUNT, bucket: r2.bucket, credentials: CREDENTIALS, fetchFn: r2.fetchFn });
  const slept = [];
  await waitForToken(bucket, { sleep: async (ms) => slept.push(ms), log: () => {} });
  assert.equal(r2.calls.length, 5);
  assert.equal(slept.length, 4);
});

test("stops at once on anything but a 401", async () => {
  const r2 = mockR2({ failFirst: [403] });
  const bucket = r2Bucket({ accountId: ACCOUNT, bucket: r2.bucket, credentials: CREDENTIALS, fetchFn: r2.fetchFn });
  await assert.rejects(waitForToken(bucket, { sleep: async () => {}, log: () => {} }), /HTTP 403/);
  assert.equal(r2.calls.length, 1);
});

test("gives up after two minutes of 401s", async () => {
  const r2 = mockR2({ failFirst: Array(24).fill(401) });
  const bucket = r2Bucket({ accountId: ACCOUNT, bucket: r2.bucket, credentials: CREDENTIALS, fetchFn: r2.fetchFn });
  await assert.rejects(waitForToken(bucket, { sleep: async () => {}, log: () => {} }), /kept refusing/);
});