// An in-memory S3 bucket behind a fetch function, for the prune and upload tests: it answers
// ListObjectsV2 in pages, DeleteObjects, PutObject and HeadObject the way R2 does, checks every
// request is signed for the bucket's endpoint, and records what it was asked.
import { createHash } from "node:crypto";

export const ACCOUNT = "0123456789abcdef0123456789abcdef";
export const CREDENTIALS = { accessKeyId: "fedcba9876543210fedcba9876543210", secretAccessKey: "b".repeat(64) };

export function mockR2({ bucket = "darkline-dev-web-assets", objects = [], pageSize = 1000, failFirst = [] } = {}) {
  const store = new Map(objects.map((o) => [o.key, { ...o, body: Buffer.alloc(0), meta: {} }]));
  const calls = [];
  const statuses = [...failFirst];
  const host = `${ACCOUNT}.r2.cloudflarestorage.com`;
  const xml = (s) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;");
  const fetchFn = async (input, init = {}) => {
    const url = new URL(input);
    const method = init.method || "GET";
    const headers = init.headers || {};
    calls.push({ method, url, headers, body: init.body });
    if (url.host !== host) throw new Error(`request to ${url.host}`);
    if (!/^AWS4-HMAC-SHA256 Credential=fedcba9876543210fedcba9876543210\/\d{8}\/auto\/s3\/aws4_request, SignedHeaders=[^,]*host[^,]*, Signature=[0-9a-f]{64}$/.test(headers.authorization || ""))
      return new Response("<Error><Code>AccessDenied</Code></Error>", { status: 403 });
    if (statuses.length) return new Response("<Error><Code>Unauthorized</Code></Error>", { status: statuses.shift() });
    const prefix = `/${bucket}`;
    if (!url.pathname.startsWith(prefix)) return new Response("<Error><Code>NoSuchBucket</Code></Error>", { status: 404 });
    const key = decodeURIComponent(url.pathname.slice(prefix.length + 1));
    if (method === "GET" && url.searchParams.get("list-type") === "2") {
      const keys = [...store.keys()].filter((k) => k.startsWith(url.searchParams.get("prefix") || "")).sort();
      const max = Math.min(Number(url.searchParams.get("max-keys") || 1000), pageSize);
      const start = Number(url.searchParams.get("continuation-token") || 0);
      const page = keys.slice(start, start + max);
      const more = start + max < keys.length;
      const contents = page.map((k) => `<Contents><Key>${xml(k)}</Key><LastModified>${store.get(k).lastModified}</LastModified><Size>${store.get(k).body.length}</Size></Contents>`).join("");
      return new Response(`<ListBucketResult><IsTruncated>${more}</IsTruncated>${contents}${more ? `<NextContinuationToken>${start + max}</NextContinuationToken>` : ""}</ListBucketResult>`);
    }
    if (method === "POST" && url.searchParams.has("delete")) {
      const body = Buffer.from(init.body);
      if (headers["content-md5"] !== createHash("md5").update(body).digest("base64")) return new Response("<Error><Code>BadDigest</Code></Error>", { status: 400 });
      const keys = [...body.toString().matchAll(/<Key>(.*?)<\/Key>/g)].map((m) => m[1]);
      if (keys.length > 1000) return new Response("<Error><Code>MalformedXML</Code></Error>", { status: 400 });
      for (const k of keys) store.delete(k);
      return new Response("<DeleteResult></DeleteResult>");
    }
    if (method === "PUT") {
      const body = Buffer.from(init.body);
      if (headers["content-md5"] !== createHash("md5").update(body).digest("base64")) return new Response("<Error><Code>BadDigest</Code></Error>", { status: 400 });
      if (headers["x-amz-content-sha256"] !== createHash("sha256").update(body).digest("hex")) return new Response("<Error><Code>XAmzContentSHA256Mismatch</Code></Error>", { status: 400 });
      store.set(key, { key, lastModified: new Date().toISOString(), body, meta: { "content-type": headers["content-type"], "content-encoding": headers["content-encoding"], "cache-control": headers["cache-control"] } });
      return new Response(null, { status: 200, headers: { etag: `"${createHash("md5").update(body).digest("hex")}"` } });
    }
    if (method === "HEAD") {
      const o = store.get(key);
      if (!o) return new Response(null, { status: 404 });
      const h = { "content-length": String(o.body.length), etag: `"${createHash("md5").update(o.body).digest("hex")}"` };
      for (const [n, v] of Object.entries(o.meta)) if (v) h[n] = v;
      return new Response(null, { status: 200, headers: h });
    }
    return new Response("<Error><Code>NotImplemented</Code></Error>", { status: 501 });
  };
  return { fetchFn, store, calls, bucket };
}