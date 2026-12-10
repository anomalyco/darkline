// Uploads this build's app_bg.wasm and its Brotli copy to the stage's R2 bucket under
// wasm/<sha256>/, before `wrangler deploy` ships a page that names them, through R2's S3 API
// (r2.mjs says why not the REST API). Each object is checked against the build before it goes
// and read back after: the key is exactly wasm/<WASM_DIGEST>/app_bg.wasm, the file's SHA-256 is
// that digest, the .br decompresses to the same bytes, and R2 reports each object's size, MD5,
// type, encoding and caching as sent.

import { readFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { brotliDecompressSync } from "node:zlib";
import { r2Bucket, r2CredentialsFromEnv, sha256Hex, waitForToken } from "./r2.mjs";

const IMMUTABLE = "public, max-age=31536000, immutable";

/** The two objects to upload for a build, checked against its digest. */
export function wasmObjects({ digest, path, raw, br }) {
  if (!/^[0-9a-f]{64}$/.test(digest || "")) throw new Error(`bad wasm digest: ${digest}`);
  if (path !== `wasm/${digest}/app_bg.wasm`) throw new Error(`bad wasm path: ${path}`);
  if (sha256Hex(raw) !== digest) throw new Error(`${path} does not hash to its digest`);
  if (!brotliDecompressSync(br).equals(raw)) throw new Error(`${path}.br does not decompress to ${path}`);
  return [
    { key: path, body: raw, meta: { contentType: "application/wasm", cacheControl: IMMUTABLE } },
    { key: `${path}.br`, body: br, meta: { contentType: "application/wasm", contentEncoding: "br", cacheControl: IMMUTABLE } },
  ];
}

export async function uploadWasm(bucket, objects, { log = console.log } = {}) {
  for (const { key, body, meta } of objects) {
    await bucket.put(key, body, meta);
    const got = await bucket.head(key);
    const md5 = createHash("md5").update(body).digest("hex");
    const want = { size: body.length, etag: md5, contentType: meta.contentType, contentEncoding: meta.contentEncoding ?? null, cacheControl: meta.cacheControl };
    // A HEAD without Content-Length leaves the size to the ETag, the MD5 of every byte sent.
    if (got && got.size === null) delete want.size;
    for (const [field, value] of Object.entries(want)) {
      if (!got || got[field] !== value) throw new Error(`R2 has ${key} with ${field} ${got ? got[field] : "(missing)"}, not ${value}`);
    }
    log(`R2: ${key}, ${body.length} bytes, MD5 ${md5}`);
  }
}

if (import.meta.url === `file://${process.argv[1]}`) {
  const env = process.env;
  const dir = env.WASM_DIR || "wasm-r2";
  const objects = wasmObjects({
    digest: env.WASM_DIGEST,
    path: env.WASM_PATH,
    raw: readFileSync(`${dir}/${env.WASM_PATH}`),
    br: readFileSync(`${dir}/${env.WASM_PATH}.br`),
  });
  const bucket = r2Bucket({ accountId: env.CLOUDFLARE_ACCOUNT_ID, bucket: env.R2_BUCKET, credentials: r2CredentialsFromEnv(env) });
  await waitForToken(bucket);
  await uploadWasm(bucket, objects);
}