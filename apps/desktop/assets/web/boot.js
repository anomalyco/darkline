// The browser build's loading screen (index.html beside this file): the app's icon at rest, a
// progress line once the download is still going after 150 ms, and nothing left the moment Rune
// puts its first frame on screen. Rune's own page is a bare "Loading…", so scripts/web.sh builds
// with web-build.sh --no-html and writes these two files instead.
//
// The download is handed to wasm-bindgen as the network's own Response, so the browser compiles
// the module while it streams and keeps what it compiled for the next start; a copy of it is
// counted as it arrives.

// DESIGN.md: keep the current view up to 150 ms while the next gets ready; only then show
// progress, never a flash of placeholders. A warm cache gets further than this before it shows.
const PROGRESS_AFTER_MS = 150;
// DESIGN.md: leaving may fade, a dialog in about .15 s.
const FADE_MS = 150;
// Past this a start that is still going has gone wrong somewhere the page cannot see (no WebGL,
// a device out of memory), so say what to do rather than leave a screen that looks stuck.
const SLOW_START_MS = 20000;
const MIB = 1024 * 1024;

const screen = document.getElementById("boot");
const bar = document.getElementById("bar");
const fill = document.getElementById("fill");
const note = document.getElementById("note");

// Where app_bg.wasm comes from: beside this module in the build. tear's web test (tear/web) points
// it at tear's switch instead, which then decides the download's chunks, so the states this screen
// goes through are driven the way a slow network drives them.
const stampedPath = document.querySelector('meta[name="wasm-path"]')?.content;
const wasmUrl =
  globalThis.__webAppWasmUrl ??
  new URL(stampedPath && !stampedPath.startsWith("%") ? stampedPath : "app_bg.wasm", import.meta.url).href;
const appUrl = new URL("./app.js", import.meta.url).href;
const pageUrl = globalThis.__webAppPageUrl ?? new URL("./", import.meta.url).href;
const pageVersion = document.querySelector('meta[name="build-version"]')?.content ?? "";
// What the build says app_bg.wasm weighs: the number of bytes the body yields, whether or not the
// server compressed it on the way.
const stamped = Number(document.querySelector('meta[name="wasm-bytes"]')?.content) || 0;

// The app's other files, started now so their download overlaps app_bg.wasm's instead of waiting
// for the first frame: the interface's words for the person's language (English is in the module),
// the fourteen standard fonts a PDF may rely on, and the cmaps of a CJK PDF without its own. The
// app reads them from __webAssets, before its first words where they have arrived (src/web_assets.rs
// installs them); each stores itself the moment it resolves, and nothing here can fail the start.
const assets = (globalThis.__webAssets = { locale: null, cmaps: null, standardFonts: null, ready: null });
// The tags with a locale file beside the page; English has none (crates/i18n/build.rs).
const LOCALES = ["ar", "de", "es", "fr", "hi", "id", "it", "ja", "ko", "pt-BR", "ru", "tr", "zh-Hans", "zh-Hant"];

/** The tag one of our files uses for a browser or stored tag, or null (`reader_i18n::pick`'s
 *  rules: a script or region tells the Chinese, `pt` is Brazilian, Java's `in` is `id`). */
function matchTag(tag) {
  if (typeof tag !== "string") return null;
  const bare = tag.split(/[.@]/)[0];
  const parts = bare.split(/[-_]/);
  const language = (parts.shift() ?? "").toLowerCase();
  if (language === "" || language === "c" || language === "posix") return null;
  const rest = parts.map((p) => p.toLowerCase());
  const script = rest.find((p) => p.length === 4);
  const region = rest.find((p) => p.length === 2 || (p.length === 3 && /^[0-9]+$/.test(p)));
  if (language === "en") return "en";
  let want = language;
  if (language === "zh") want = script === "hant" || (!script && ["tw", "hk", "mo"].includes(region)) ? "zh-Hant" : "zh-Hans";
  else if (language === "pt") want = "pt-BR";
  else if (language === "in") want = "id";
  return LOCALES.find((tag) => tag.toLowerCase() === want.toLowerCase()) ?? null;
}

/** Settings' language, from `localStorage["reader-app:<scope>:settings:v1"]` (src/store/web.rs). */
function storedLanguage() {
  try {
    const storage = globalThis.localStorage;
    if (!storage) return null;
    const base = globalThis.document?.baseURI || globalThis.location?.href;
    const scope = base ? new URL("./", base).pathname : "/";
    let text = storage.getItem(`reader-app:${scope}:settings:v1`);
    if (text == null) {
      // The site moved: the last stored settings entry has the choice.
      for (let i = 0; i < storage.length; i++) {
        const key = storage.key(i);
        if (key?.startsWith("reader-app:") && key.endsWith(":settings:v1")) {
          text = storage.getItem(key);
          break;
        }
      }
    }
    const found = text && /^\s*language\s*=\s*"([^"]*)"/m.exec(text);
    return found ? found[1] : null;
  } catch {
    return null;
  }
}

/** The locale file to fetch: Settings' choice, else the first of the browser's languages we
 *  have; null for English. */
function preferredLocale() {
  const chosen = storedLanguage();
  const tags = chosen ? [chosen] : Array.isArray(navigator?.languages) && navigator.languages.length > 0 ? navigator.languages : [navigator?.language];
  for (const tag of tags) {
    const match = matchTag(tag);
    if (match !== null) return match === "en" ? null : match;
  }
  return null;
}

const fetchAsset = (url) =>
  fetch(url)
    .then((response) => {
      if (!response.ok) throw new Error(`${response.status} ${response.statusText}`);
      return response.arrayBuffer();
    })
    .then((buffer) => new Uint8Array(buffer));

const locale = preferredLocale();
const loaded = [];
if (locale !== null) {
  loaded.push(
    fetchAsset(new URL(`./locales/${locale}.bin`, import.meta.url).href)
      .then((bytes) => {
        assets.locale = { tag: locale, bytes };
      })
      .catch(() => null),
  );
}
loaded.push(
  fetchAsset(new URL("./assets/cmaps.brotli", import.meta.url).href)
    .then((bytes) => {
      assets.cmaps = bytes;
    })
    .catch(() => null),
);
loaded.push(
  fetchAsset(new URL("./assets/standard-fonts.bin", import.meta.url).href)
    .then((bytes) => {
      assets.standardFonts = bytes;
    })
    .catch(() => null),
);
assets.ready = Promise.all(loaded);

let phase = "download";
let got = 0;
let total = 0;
let slow = false;
let frame = 0;

/** The download's length in bytes, or 0 when nothing can measure it. */
function lengthOf(response) {
  if (stamped > 0) return stamped;
  // A compressed response's Content-Length counts the compressed bytes while the body yields the
  // decompressed ones, so it cannot measure this download.
  if (response.headers.get("content-encoding")) return 0;
  const said = Number(response.headers.get("content-length"));
  return Number.isFinite(said) && said > 0 ? said : 0;
}

const mib = (bytes) => (bytes / MIB).toFixed(1);

function draw() {
  frame = 0;
  if (phase === "download" && total > 0) {
    const part = Math.min(1, got / total);
    // The first real length arrives after the line has been sweeping: step to what has actually
    // arrived in one frame, rather than let the transition slide the line backwards.
    if (screen.classList.contains("sliding")) {
      screen.classList.remove("sliding");
      fill.style.transition = "none";
      fill.style.width = "0";
      void fill.offsetWidth;
      fill.style.transition = "";
    }
    fill.style.width = `${(part * 100).toFixed(2)}%`;
    bar.setAttribute("aria-valuenow", String(Math.round(part * 100)));
    note.textContent = `Loading ${mib(got)} of ${mib(total)} MB`;
  } else if (phase === "download") {
    screen.classList.add("sliding");
    bar.removeAttribute("aria-valuenow");
    note.textContent = got > 0 ? `Loading ${mib(got)} MB` : "Loading";
  } else if (phase === "start") {
    screen.classList.add("sliding");
    bar.removeAttribute("aria-valuenow");
    note.textContent = slow ? "Starting — if nothing appears, reload the page" : "Starting";
  }
}

/** Coalesces the chunks' progress into one write a frame. */
function soon() {
  if (frame === 0) frame = requestAnimationFrame(draw);
}

function starting() {
  if (phase !== "download") return;
  phase = "start";
  soon();
}

function failed(what, todo, detail) {
  phase = "failed";
  document.getElementById("fail-what").textContent = what;
  document.getElementById("fail-do").textContent = todo;
  document.getElementById("fail-detail").textContent = detail;
  screen.classList.remove("sliding");
  screen.classList.add("failed", "working");
  console.error(detail);
}

function skewReloadKey() {
  const base = globalThis.document?.baseURI || globalThis.location?.href;
  const scope = base ? new URL("./", base).pathname : "/";
  return `reader-app:${scope}:skew-reload`;
}

/** Rune's first frame is on screen: the screen fades out and goes, leaving the page to the app. */
function present() {
  if (phase === "done") return;
  phase = "done";
  clearTimeout(showing);
  clearTimeout(slowly);
  if (frame !== 0) cancelAnimationFrame(frame);
  try {
    sessionStorage.removeItem(skewReloadKey());
  } catch {}
  screen.classList.add("gone");
  setTimeout(() => screen.remove(), FADE_MS + 50);
}

const showing = setTimeout(() => {
  screen.classList.add("working");
  draw();
}, PROGRESS_AFTER_MS);
const slowly = setTimeout(() => {
  slow = true;
  soon();
}, SLOW_START_MS);
addEventListener("runepresent", present, { once: true });

/** The download, still the network's Response, so the browser streams it into
 *  WebAssembly.instantiateStreaming instead of waiting for the whole module, and keeps the code it
 *  compiled: Chromium files it under the Response's URL, which a Response made of a stream of
 *  ours hasn't got, and a start without it compiled the module afresh (warm starts 253 ms rather
 *  than 150 ms, measured in headless Chromium on Linux). Its clone is what's counted. */
function counted(response) {
  if (!response.body) {
    return response.arrayBuffer().then((bytes) => {
      got = bytes.byteLength;
      starting();
      return bytes;
    });
  }
  const reader = response.clone().body.getReader();
  (async () => {
    for (let part = await reader.read(); !part.done; part = await reader.read()) {
      got += part.value.byteLength;
      soon();
    }
    starting();
  })().catch(() => {
    // A download cut short: the compile fails too, and says so below.
  });
  // The streaming compiler takes only application/wasm. A host that calls it something else
  // still gets it streamed, as a Response with that type, but not kept.
  const type = response.headers.get("content-type") ?? "";
  if (type.split(";")[0].trim().toLowerCase() === "application/wasm") return response;
  return new Response(response.body, { headers: { "content-type": "application/wasm" } });
}

/** The build-version currently served at pageUrl, or null if unreachable or unstamped. */
async function liveVersion() {
  if (!pageVersion || pageVersion.startsWith("%")) return null;
  try {
    const response = await fetch(pageUrl, { cache: "no-store" });
    if (!response.ok) return null;
    const doc = new DOMParser().parseFromString(await response.text(), "text/html");
    const next = doc.querySelector('meta[name="build-version"]')?.content ?? "";
    return next && !next.startsWith("%") ? next : null;
  } catch {
    return null;
  }
}

/** Reloads once when a newer deploy replaced this build's snippet hashes mid-load. Guarded in
 *  sessionStorage so a stale proxy or broken deploy can never reload in a loop. */
function reloadOnceForSkew(nextVersion) {
  if (!nextVersion || nextVersion === pageVersion) return false;
  try {
    const key = skewReloadKey();
    const stamp = `${pageVersion}->${nextVersion}`;
    if (sessionStorage.getItem(key) === stamp) return false;
    sessionStorage.setItem(key, stamp);
  } catch {
    return false;
  }
  if (typeof globalThis.__webAppReload === "function") globalThis.__webAppReload(nextVersion);
  else location.reload();
  return true;
}

/** Fetches app_bg.wasm, retrying once on transient gateway errors (502/503/504). */
async function fetchWasm() {
  const response = await fetch(wasmUrl);
  if (response.status === 502 || response.status === 503 || response.status === 504) {
    response.body?.cancel?.().catch(() => {});
    return fetch(wasmUrl);
  }
  return response;
}

/** Loads app.js, recovering from deploy skew (snippet paths changed between deploys) with a single
 *  guarded reload, or from a transient fetch/edge-propagation blip with one cache-busted retry. */
async function loadApp(first) {
  try {
    return await first;
  } catch (error) {
    if (navigator.onLine === false) throw error;
    const live = await liveVersion();
    if (live && live !== pageVersion) {
      if (reloadOnceForSkew(live)) return new Promise(() => {});
      throw error;
    }
    const retry = new URL(appUrl);
    retry.searchParams.set("retry", "1");
    return await import(retry.href);
  }
}

// app.js is fetched beside the wasm, not after it. It is awaited below, once the download is in
// hand; the catch only says so now, so that a page whose files are all missing reports the
// download rather than an unhandled rejection on the way.
const app = import(appUrl);
app.catch(() => {});
try {
  const response = await fetchWasm();
  if (!response.ok) throw new Error(`${response.status} ${response.statusText}`);
  total = lengthOf(response);
  soon();
  const init = (await loadApp(app)).default;
  await init({ module_or_path: counted(response) });
} catch (error) {
  let reloading = false;
  if (error instanceof WebAssembly.LinkError && navigator.onLine !== false) {
    const live = await liveVersion();
    if (live && live !== pageVersion) reloading = reloadOnceForSkew(live);
  }
  if (!reloading) {
    const detail = String(error?.stack ?? error);
    if (phase === "download") {
      failed("The app could not be downloaded.", "Check your connection and reload the page.", detail);
    } else {
      failed(
        "The app could not start.",
        "Reload the page. It needs a browser with WebAssembly: Chrome, Edge, Firefox, or Safari 15 or newer.",
        detail,
      );
    }
  }
}
