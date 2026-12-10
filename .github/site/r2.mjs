// R2's S3 API, for the deploy's wasm upload (upload-wasm.mjs) and prune (prune-wasm.mjs).
//
// The deploy's Cloudflare token holds "Workers R2 Storage Bucket Item Write" on this stage's
// bucket only, and a token scoped to buckets works only against R2's S3 endpoint: the REST API
// (api.cloudflare.com/.../r2/buckets/<bucket>/objects, which `wrangler r2 object put` calls)
// answers it 403 {"code":10000,"message":"Authentication error"}
// (https://developers.cloudflare.com/r2/platform/troubleshooting/). So this talks S3 to
// https://<account>.r2.cloudflarestorage.com, path-style, region `auto`, with the token's S3
// credentials, made as anomalyco/lichkey makes them for its Pulumi state
// (.github/release/cloudflare-token.sh and pulumi.sh there): the access key id is the token's id
// from /tokens/verify, the secret the hex SHA-256 of the token's value. cloudflare-token.sh
// here writes both as step outputs. Signing is AWS Signature Version 4 with node:crypto, and
// nothing is installed for it.

import { createHash, createHmac } from "node:crypto";

export const sha256Hex = (data) => createHash("sha256").update(data).digest("hex");
const md5 = (data) => createHash("md5").update(data);
const hmac = (key, data) => createHmac("sha256", key).update(data).digest();

/** RFC 3986 percent-encoding, as SigV4 defines it (encodeURIComponent leaves !'()* alone). */
const encode = (value) =>
  encodeURIComponent(value).replace(/[!'()*]/g, (c) => `%${c.charCodeAt(0).toString(16).toUpperCase()}`);

/** The S3 credentials of a Cloudflare API token, from its id and value (lichkey's rule). */
export function r2Credentials(tokenId, token) {
  if (!/^[0-9a-f]{32}$/.test(tokenId || "")) throw new Error("the R2 access key id must be the token's 32-character hex id");
  if (!token) throw new Error("no Cloudflare token to derive the R2 secret from");
  return { accessKeyId: tokenId, secretAccessKey: sha256Hex(token) };
}

/** The credentials cloudflare-token.sh wrote (`id` and `r2_secret`), checked for their shape. */
export function r2CredentialsFromEnv(env) {
  const accessKeyId = env.R2_ACCESS_KEY_ID || "";
  const secretAccessKey = env.R2_SECRET_ACCESS_KEY || "";
  if (!/^[0-9a-f]{32}$/.test(accessKeyId)) throw new Error("R2_ACCESS_KEY_ID is not a Cloudflare token id");
  if (!/^[0-9a-f]{64}$/.test(secretAccessKey)) throw new Error("R2_SECRET_ACCESS_KEY is not a SHA-256");
  return { accessKeyId, secretAccessKey };
}

const amzDate = (now) => now.toISOString().replace(/[-:]/g, "").replace(/\.\d{3}/, "");

/**
 * Signs a request with AWS Signature Version 4. `payloadHash` defaults to the SHA-256 of `body`;
 * `contentSha256` adds and signs x-amz-content-sha256, which S3 (and R2) require. Returns the
 * headers to send, Authorization included.
 */
export function sign({ method, url, headers = {}, body, payloadHash, credentials, region = "auto", service = "s3", now = new Date(), contentSha256 = true }) {
  url = new URL(url);
  const date = amzDate(now);
  const hash = payloadHash ?? sha256Hex(body ?? "");
  const all = new Map();
  for (const [name, value] of Object.entries(headers)) all.set(name.toLowerCase(), String(value).trim().replace(/\s+/g, " "));
  all.set("host", url.host);
  if (!all.has("x-amz-date")) all.set("x-amz-date", date);
  if (contentSha256) all.set("x-amz-content-sha256", hash);
  const names = [...all.keys()].sort();
  const path = url.pathname.split("/").map((s) => encode(decodeURIComponent(s))).join("/") || "/";
  const query = [...url.searchParams]
    .map(([k, v]) => [encode(k), encode(v)])
    .sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : a[1] < b[1] ? -1 : a[1] > b[1] ? 1 : 0))
    .map(([k, v]) => `${k}=${v}`)
    .join("&");
  const canonical = [method, path, query, names.map((n) => `${n}:${all.get(n)}\n`).join(""), names.join(";"), hash].join("\n");
  const day = all.get("x-amz-date").slice(0, 8);
  const scope = `${day}/${region}/${service}/aws4_request`;
  const toSign = ["AWS4-HMAC-SHA256", all.get("x-amz-date"), scope, sha256Hex(canonical)].join("\n");
  let key = hmac(`AWS4${credentials.secretAccessKey}`, day);
  for (const part of [region, service, "aws4_request"]) key = hmac(key, part);
  const signature = createHmac("sha256", key).update(toSign).digest("hex");
  const out = Object.fromEntries([...all].filter(([n]) => n !== "host"));
  out.authorization = `AWS4-HMAC-SHA256 Credential=${credentials.accessKeyId}/${scope}, SignedHeaders=${names.join(";")}, Signature=${signature}`;
  return out;
}

const unxml = (s) => s.replace(/&lt;/g, "<").replace(/&gt;/g, ">").replace(/&quot;/g, '"').replace(/&apos;/g, "'").replace(/&amp;/g, "&");
const toXml = (s) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;").replace(/'/g, "&apos;");
const tag = (xml, name) => {
  const m = new RegExp(`<${name}>([\\s\\S]*?)</${name}>`).exec(xml);
  return m ? unxml(m[1]) : undefined;
};
const blocks = (xml, name) => [...xml.matchAll(new RegExp(`<${name}>([\\s\\S]*?)</${name}>`, "g"))].map((m) => m[1]);

/** One page of a ListObjectsV2 answer. */
export function parseList(xml) {
  const objects = blocks(xml, "Contents").map((b) => ({ key: tag(b, "Key"), lastModified: tag(b, "LastModified"), size: Number(tag(b, "Size")) }));
  const next = tag(xml, "IsTruncated") === "true" ? tag(xml, "NextContinuationToken") : undefined;
  return { objects, next };
}

/** A bucket on R2's S3 endpoint. `fetchFn`, `now` and `endpoint` are for the tests. */
export function r2Bucket({ accountId, bucket, credentials, fetchFn = fetch, now = () => new Date(), endpoint }) {
  if (!/^[0-9a-f]{32}$/.test(accountId || "")) throw new Error(`not a Cloudflare account id: ${accountId}`);
  if (!/^[a-z0-9][a-z0-9-]{1,61}[a-z0-9]$/.test(bucket || "")) throw new Error(`not an R2 bucket name: ${bucket}`);
  const base = `${endpoint ?? `https://${accountId}.r2.cloudflarestorage.com`}/${bucket}`;
  const objectUrl = (key) => `${base}/${key.split("/").map(encode).join("/")}`;

  async function send(method, url, { headers = {}, body } = {}) {
    const signed = sign({ method, url, headers, body, credentials, now: now() });
    return fetchFn(url, { method, headers: signed, body });
  }
  async function fail(what, res) {
    const text = await res.text().catch(() => "");
    const err = new Error(`R2 ${what} failed: HTTP ${res.status} ${tag(text, "Code") ?? ""} ${tag(text, "Message") ?? ""}`.trim());
    err.status = res.status;
    throw err;
  }

  return {
    /** PutObject in one request (S3 takes up to 5 GiB that way), with R2 checking Content-MD5. */
    async put(key, body, { contentType, contentEncoding, cacheControl } = {}) {
      // fetch sets Content-Length itself (it's a header a caller can't set), so it isn't signed.
      const headers = { "content-md5": md5(body).digest("base64") };
      if (contentType) headers["content-type"] = contentType;
      if (contentEncoding) headers["content-encoding"] = contentEncoding;
      if (cacheControl) headers["cache-control"] = cacheControl;
      const res = await send("PUT", objectUrl(key), { headers, body });
      if (!res.ok) await fail(`PutObject ${key}`, res);
      await res.arrayBuffer();
      return { etag: (res.headers.get("etag") || "").replace(/"/g, "") };
    },
    /** HeadObject: what R2 kept, or null when there is no such object. */
    async head(key) {
      // identity: a HEAD that may be compressed comes back without Content-Length.
      const res = await send("HEAD", objectUrl(key), { headers: { "accept-encoding": "identity" } });
      if (res.status === 404) return null;
      if (!res.ok) await fail(`HeadObject ${key}`, res);
      const h = (n) => res.headers.get(n);
      // null when the answer carries no Content-Length (not 0, which Number(null) would give).
      const length = h("content-length");
      return { size: length === null ? null : Number(length), etag: (h("etag") || "").replace(/"/g, ""), contentType: h("content-type"), contentEncoding: h("content-encoding"), cacheControl: h("cache-control") };
    },
    /** ListObjectsV2, one page. */
    async listPage(prefix, continuationToken, maxKeys = 1000) {
      const url = new URL(base);
      url.searchParams.set("list-type", "2");
      url.searchParams.set("prefix", prefix);
      url.searchParams.set("max-keys", String(maxKeys));
      if (continuationToken) url.searchParams.set("continuation-token", continuationToken);
      const res = await send("GET", url.toString());
      if (!res.ok) await fail("ListObjectsV2", res);
      return parseList(await res.text());
    },
    /** Every object under `prefix`, following continuation tokens. */
    async list(prefix) {
      const objects = [];
      let next;
      for (let page = 0; page < 10000; page++) {
        const result = await this.listPage(prefix, next);
        objects.push(...result.objects);
        if (!result.next) return objects;
        next = result.next;
      }
      throw new Error("ListObjectsV2 did not end after 10000 pages");
    },
    /** DeleteObjects, up to 1000 keys a request. Throws when R2 reports any key it didn't delete. */
    async delete(keys) {
      if (keys.length === 0) return;
      if (keys.length > 1000) throw new Error("DeleteObjects takes at most 1000 keys");
      const body = `<?xml version="1.0" encoding="UTF-8"?><Delete><Quiet>true</Quiet>${keys.map((k) => `<Object><Key>${toXml(k)}</Key></Object>`).join("")}</Delete>`;
      const bytes = Buffer.from(body);
      const res = await send("POST", `${base}?delete`, {
        headers: { "content-type": "application/xml", "content-md5": md5(bytes).digest("base64") },
        body: bytes,
      });
      if (!res.ok) await fail("DeleteObjects", res);
      const errors = blocks(await res.text(), "Error").map((b) => `${tag(b, "Key")}: ${tag(b, "Code")} ${tag(b, "Message") ?? ""}`.trim());
      if (errors.length) throw new Error(`R2 DeleteObjects left ${errors.length} key(s): ${errors.slice(0, 5).join("; ")}`);
    },
  };
}

/**
 * R2 answers 401 to a just-minted token for a while, and not consistently: one request can pass
 * and the next fail. As lichkey's pulumi.sh does, wait for three answers in a row (up to two
 * minutes), retrying only on 401, before the first write.
 */
export async function waitForToken(bucket, { prefix = "wasm/", attempts = 24, delayMs = 5000, sleep = (ms) => new Promise((r) => setTimeout(r, ms)), log = console.log } = {}) {
  let ok = 0;
  for (let attempt = 1; attempt <= attempts; attempt++) {
    try {
      await bucket.listPage(prefix, undefined, 1);
      if (++ok >= 3) return;
    } catch (err) {
      if (err.status !== 401) throw err;
      ok = 0;
      log(`R2 does not accept the new token yet (attempt ${attempt})`);
    }
    await sleep(delayMs);
  }
  throw new Error("R2 kept refusing the new token");
}