// Serves Darkline's content-addressed browser WebAssembly module from R2 on the
// same origin (`/darkline/app/wasm/<sha256>/app_bg.wasm`), bypassing Workers Static
// Assets' 25 MiB per-file limit while keeping every other asset on Static Assets.
//
// `wrangler.json` sets `assets.run_worker_first: ["/darkline/app/wasm/*"]`, so only
// requests under that prefix invoke this Worker. Objects are immutable (keyed by
// SHA-256 of the raw `.wasm`), cached per-colo in `caches.default`, and served
// pre-compressed with Brotli (`.wasm.br`) when the client accepts `br`.

const WASM_PATH = /^\/darkline\/app\/wasm\/([0-9a-f]{64})\/app_bg\.wasm$/;
const IMMUTABLE_CACHE = "public, max-age=31536000, immutable";
// How a body kept in caches.default is encoded (see the miss path below); never sent to a client.
const CACHED_ENCODING = "x-wasm-cached-encoding";
const APP_CSP =
  "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; worker-src 'self'; img-src 'self' data:; media-src 'self' blob:; style-src 'unsafe-inline'; connect-src 'self' https://anoma.ly; frame-ancestors 'none'";

function acceptsBrotli(request) {
  const header = request.headers.get("accept-encoding") || "";
  return header.split(",").some((part) => {
    const [enc, ...params] = part.trim().toLowerCase().split(";");
    if (enc !== "br") return false;
    const q = params.find((p) => p.trim().startsWith("q="));
    return !q || Number(q.split("=")[1]) !== 0;
  });
}

function etagMatches(header, etag) {
  if (!header || !etag) return false;
  const bare = etag.replace(/^W\//, "");
  return header.split(",").some((part) => {
    const v = part.trim();
    return v === "*" || v.replace(/^W\//, "") === bare;
  });
}

function wasmHeaders(env, object, brotli) {
  const headers = new Headers({
    "content-type": "application/wasm",
    "cache-control": IMMUTABLE_CACHE,
    vary: "Accept-Encoding",
    etag: object.httpEtag,
    "last-modified": object.uploaded.toUTCString(),
    "x-content-type-options": "nosniff",
    "content-security-policy": APP_CSP,
  });
  if (brotli) headers.set("content-encoding", "br");
  if (env.STAGE === "dev") headers.set("x-robots-tag", "noindex, nofollow");
  return headers;
}

async function getObject(bucket, sha, wantBr, head) {
  const brKey = `wasm/${sha}/app_bg.wasm.br`;
  const rawKey = `wasm/${sha}/app_bg.wasm`;
  if (wantBr) {
    const obj = head ? await bucket.head(brKey) : await bucket.get(brKey);
    if (obj) return { obj, brotli: true };
  }
  const obj = head ? await bucket.head(rawKey) : await bucket.get(rawKey);
  return obj ? { obj, brotli: false } : null;
}

export default {
  async fetch(request, env, ctx) {
    const url = new URL(request.url);
    const match = WASM_PATH.exec(url.pathname);
    if (!match) {
      return env.ASSETS.fetch(request);
    }

    if (request.method !== "GET" && request.method !== "HEAD") {
      return new Response("Method Not Allowed", {
        status: 405,
        headers: { allow: "GET, HEAD" },
      });
    }

    const sha = match[1];
    const wantBr = acceptsBrotli(request);
    const head = request.method === "HEAD";

    // Key the edge cache by canonical path (ignoring `?check=...` cache-busters) and
    // encoding variant so brotli and identity responses never collide in `caches.default`.
    const cache = typeof caches !== "undefined" ? caches.default : null;
    const cacheUrl = `${url.origin}${url.pathname}?enc=${wantBr ? "br" : "raw"}`;
    const cacheReq = new Request(cacheUrl, { method: "GET" });

    if (!head && cache) {
      const hit = await cache.match(cacheReq);
      if (hit) {
        const headers = new Headers(hit.headers);
        const brotli = headers.get(CACHED_ENCODING) === "br";
        headers.delete(CACHED_ENCODING);
        headers.set("vary", "Accept-Encoding");
        if (brotli) headers.set("content-encoding", "br");
        if (etagMatches(request.headers.get("if-none-match"), headers.get("etag"))) {
          if (hit.body) await hit.body.cancel();
          return new Response(null, { status: 304, headers });
        }
        return new Response(hit.body, { status: 200, headers, encodeBody: brotli ? "manual" : "automatic" });
      }
    }

    const found = await getObject(env.WASM, sha, wantBr, head);
    if (!found) {
      return new Response("Not Found", {
        status: 404,
        headers: { "cache-control": "no-store", "x-content-type-options": "nosniff" },
      });
    }

    const { obj, brotli } = found;
    const headers = wasmHeaders(env, obj, brotli);

    if (etagMatches(request.headers.get("if-none-match"), obj.httpEtag)) {
      if (!head && obj.body) await obj.body.cancel();
      return new Response(null, { status: 304, headers });
    }

    headers.set("content-length", String(obj.size));
    if (head) {
      return new Response(null, { status: 200, headers });
    }

    // The .br object is already Brotli: "manual" sends its bytes as they are. The default,
    // "automatic", compresses a body to match its Content-Encoding, so the page would get Brotli
    // inside Brotli. encodeBody has no getter and a rebuilt Response loses it, so every Response
    // carrying the .br below sets it. The edge cache keeps the bytes with no Content-Encoding at
    // all (the encoding rides in CACHED_ENCODING), so nothing between put and match can decode or
    // re-encode them, and a hit is rebuilt exactly as this miss answers.
    const init = { status: 200, headers, encodeBody: brotli ? "manual" : "automatic" };
    if (cache && ctx && typeof obj.body?.tee === "function") {
      const [clientBody, cacheBody] = obj.body.tee();
      const cacheKey = `${url.origin}${url.pathname}?enc=${brotli ? "br" : "raw"}`;
      const stored = new Headers(headers);
      stored.delete("content-encoding");
      stored.delete("vary");
      if (brotli) stored.set(CACHED_ENCODING, "br");
      ctx.waitUntil(
        cache
          .put(new Request(cacheKey, { method: "GET" }), new Response(cacheBody, { status: 200, headers: stored }))
          .catch(() => {}),
      );
      return new Response(clientBody, init);
    }

    return new Response(obj.body, init);
  },
};
