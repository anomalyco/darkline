// The browser build's service worker, stamped by scripts/web.sh: the build's version and every
// file of it with its SHA-256. It keeps one build for offline use and brings the next without
// ever mixing the two (pwa.js is the page's side):
//   - install fetches every file, checks each against its SHA-256 (a file the server has moved on
//     from, a cut-short or failed download, and the install fails, leaving the build in charge as
//     it was), and only then puts them all in this build's own cache;
//   - a new build then waits: only the page's SKIP_WAITING, sent when the person picks Update now
//     and has answered for any unsaved changes, lets it take over (the first install, with no
//     build in charge, takes over at once, as the browser does);
//   - the page, app.js, app_bg.wasm and the rest are served from the cache of the build in
//     charge, never the network's newer files, so one load never mixes two builds and the app
//     starts offline;
//   - taking over deletes the older builds' caches.
// This file itself is never served from a cache, so the browser's update checks see the newest.

const VERSION = "%VERSION%";
/** Every file: its path from the scope ("./" is the page), SHA-256 and type. */
const FILES = %PRECACHE%;

const scope = new URL(self.registration.scope);
// One cache per build, named for the scope too, so another app under the same origin keeps its own.
const PREFIX = `reader-app:${scope.pathname}:`;
const CACHE = PREFIX + VERSION;
const BY_URL = new Map(FILES.map((file) => [new URL(file.path, scope).href, file]));

const hex = (bytes) => [...new Uint8Array(bytes)].map((b) => b.toString(16).padStart(2, "0")).join("");

/** One file, fetched and checked. Revalidated rather than reloaded: where the browser kept what the
 *  page has just downloaded (the host answers 304), the first install takes it rather than 20 MB
 *  again. The SHA-256 is what makes it this build's; a file that isn't is fetched once more past
 *  every cache before the install gives up. */
async function fetched(url, file) {
  for (const cache of ["no-cache", "reload"]) {
    const response = await fetch(url, { cache, credentials: "same-origin" });
    if (!response.ok) throw new Error(`${file.path}: ${response.status} ${response.statusText}`);
    const kept = response.clone();
    const bytes = await response.arrayBuffer();
    if (hex(await crypto.subtle.digest("SHA-256", bytes)) === file.sha256) {
      // The network's own response where it is what the build says, so Chromium keeps the code
      // it compiles from app_bg.wasm beside it in the cache (a response made here has nowhere to:
      // warm starts 117–135 ms with it, 167–205 ms without, measured in headless Chromium).
      // Otherwise one of its own: not a redirect's (the host sends index.html's address to the
      // folder's), and the type the build gives it, so app_bg.wasm still streams into the compiler.
      const type = (response.headers.get("content-type") ?? "").split(";")[0].trim().toLowerCase();
      if (!response.redirected && type === file.type.split(";")[0]) return kept;
      return new Response(bytes, { headers: { "content-type": file.type } });
    }
  }
  throw new Error(`${file.path} isn't build ${VERSION}'s`);
}

self.addEventListener("install", (event) => {
  event.waitUntil(
    (async () => {
      const responses = await Promise.all([...BY_URL].map(([url, file]) => fetched(url, file)));
      const cache = await caches.open(CACHE);
      try {
        await Promise.all([...BY_URL.keys()].map((url, i) => cache.put(url, responses[i])));
      } catch (error) {
        // Don't leave a half-populated build cache behind on quota errors.
        await caches.delete(CACHE);
        throw error;
      }
    })(),
  );
});

self.addEventListener("activate", (event) => {
  event.waitUntil(
    (async () => {
      for (const key of await caches.keys()) {
        if (key.startsWith(PREFIX) && key !== CACHE) await caches.delete(key);
      }
      // The first install takes the page that registered it, so the app works offline from its
      // first visit. A tab running an older build when a new one takes over gets it as its worker
      // anyway; pwa.js reloads only the tab that picked Update now.
      await self.clients.claim();
    })(),
  );
});

self.addEventListener("message", (event) => {
  if (event.data?.type === "SKIP_WAITING") self.skipWaiting();
  else if (event.data?.type === "GET_VERSION") event.ports[0]?.postMessage(VERSION);
});

self.addEventListener("fetch", (event) => {
  const request = event.request;
  if (request.method !== "GET") return;
  const url = new URL(request.url);
  if (url.origin !== scope.origin) return;
  // The build's files by their address alone: `?check=…` and the like ask for the same file.
  url.search = "";
  url.hash = "";
  let key = url.href;
  // The page, at the folder's address or as index.html; anything else in the scope is the host's.
  if (request.mode === "navigate") {
    if (key !== scope.href && key !== new URL("index.html", scope).href) return;
    key = scope.href;
  }
  if (!BY_URL.has(key)) return;
  event.respondWith(
    (async () => {
      try {
        const hit = await (await caches.open(CACHE)).match(key);
        if (hit) return hit;
      } catch {
        // CacheStorage error (corrupt store, storage pressure): fall through to network.
      }
      // A build's cache is written whole at install; a miss means the browser evicted part or all
      // of it. Drop the remainder in parallel with the network fetch so this load does not mix
      // stale cached files from this build with live files from a newer one.
      const net = fetch(request);
      net.catch(() => {});
      await caches.delete(CACHE).catch(() => {});
      return net;
    })(),
  );
});