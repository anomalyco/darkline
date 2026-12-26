// The installed web app's side of the page, beside boot.js: the service worker that keeps this
// build for offline use and brings the next one (sw.js, which scripts/web.sh stamps with the
// build's files), and the PDFs an installed copy is opened with (the manifest's file_handlers,
// through the browser's launch queue). The app reads and drives it through
// globalThis.__readerPwa (src/pwa.rs, src/updater/web.rs) and hears of every change through the
// one listener it gives, which wakes its window.
//
// A new build never replaces the running one by itself. Its worker installs beside this one,
// every file fetched and checked against the build's own list, and waits until the person picks
// Update now, which asks about unsaved changes first; then it takes over and this page reloads
// into it. So the page, app.js and app_bg.wasm always come from one build.

const version = document.querySelector('meta[name="build-version"]')?.content ?? "";
// A check the browser doesn't make by itself: when the page comes back into view this long after
// the last one. The browser checks on every load of the page too.
const RECHECK_MS = 30 * 60 * 1000;
// Update now reloads once the new worker has taken over; past this, it reloads anyway, into
// whichever build is in charge by then.
const APPLY_MS = 10_000;
// How long a worker gets to say which build it is.
const ASK_MS = 3000;

/** What the app reads: `phase` is idle, checking, downloading, available, applying, current or
 *  failed; `next` the new build's version once known; `error` "offline", "incomplete" (the new
 *  build's install failed) or the browser's words. */
const state = { phase: "idle", version, next: null, error: null };
let listener = null;
let registration = null;
let started = false;
let dirty = false;
let reloading = false;
let lastCheck = 0;
const launched = [];
const versions = new WeakMap();

function tell() {
  listener?.();
}

function set(phase, fields = {}) {
  Object.assign(state, { phase, error: null }, fields);
  tell();
}

/** The build a worker serves, as its stamp says (null if it doesn't answer).
 *  Timed-out or empty replies are evicted from the cache so a slow worker can answer later. */
function versionOf(worker) {
  if (!worker) return Promise.resolve(null);
  if (!versions.has(worker)) {
    const pending = new Promise((resolve) => {
      const channel = new MessageChannel();
      const forget = () => {
        if (versions.get(worker) === pending) versions.delete(worker);
      };
      const late = setTimeout(() => {
        channel.port1.onmessage = null;
        forget();
        resolve(null);
      }, ASK_MS);
      channel.port1.onmessage = (event) => {
        clearTimeout(late);
        const reply = typeof event.data === "string" ? event.data : null;
        if (reply === null) forget();
        resolve(reply);
      };
      try {
        worker.postMessage({ type: "GET_VERSION" }, [channel.port2]);
      } catch {
        clearTimeout(late);
        forget();
        resolve(null);
      }
    });
    versions.set(worker, pending);
  }
  return versions.get(worker);
}

/** Where the service worker is, as a phase: a new build downloading, waiting, or in charge in
 *  another tab's stead; else up to date (after a check the person asked for) or as it was. */
async function look(asked) {
  if (reloading) return;
  const reg = registration;
  const controller = navigator.serviceWorker.controller;
  // A worker installing while none is in charge is this build, kept for offline use; only one
  // installing over another is a new build.
  if (reg?.installing && controller) {
    const worker = reg.installing;
    const next = await versionOf(worker);
    if (next !== version) {
      // The worker can finish or fail while GET_VERSION is in flight; check its current state
      // before waiting on statechange so the UI can't stick in "downloading".
      if (worker.state === "redundant") {
        if (asked) return set("failed", { error: "incomplete" });
      } else if (worker.state === "installing") {
        set("downloading", { next });
        worker.addEventListener("statechange", () => {
          if (worker.state !== "installed" && worker.state !== "redundant") return;
          // An install that failed (cut short, or a file that isn't the build's) leaves this build
          // as it is; the browser tries again at the next check.
          if (worker.state === "redundant" && asked) set("failed", { error: "incomplete" });
          else look(asked);
        });
        return;
      }
    }
  }
  const waiting = await versionOf(reg?.waiting);
  if (waiting !== null && waiting !== version) return set("available", { next: waiting });
  // Another tab picked Update now: the new build is in charge here too, and a reload takes it.
  const active = await versionOf(controller);
  if (active !== null && active !== version) return set("available", { next: active });
  if (asked) set("current");
  else if (state.phase === "downloading") set("idle");
}

/** Without a service worker: the page on the server, to see whether its build is still this one. */
async function compare() {
  const response = await fetch(new URL("./", location.href), { cache: "no-store" });
  if (!response.ok) throw new Error(`${response.status} ${response.statusText}`);
  const page = new DOMParser().parseFromString(await response.text(), "text/html");
  const next = page.querySelector('meta[name="build-version"]')?.content ?? "";
  if (next && next !== version) set("available", { next });
  else set("current");
}

async function check() {
  if (["checking", "downloading", "applying"].includes(state.phase)) return;
  lastCheck = Date.now();
  if (!navigator.onLine) return set("failed", { error: "offline" });
  set("checking");
  try {
    if (registration) {
      await registration.update();
      await look(true);
    } else {
      await compare();
    }
  } catch (error) {
    set("failed", { error: navigator.onLine ? String(error?.message ?? error) : "offline" });
  }
}

/** Update now, once the app has asked about unsaved changes: the waiting build takes over and the
 *  page reloads into it. Another tab's reload, a new build already in charge or no service worker
 *  at all: a reload alone. */
function apply() {
  if (state.phase !== "available" || dirty) return false;
  reloading = true;
  set("applying");
  const waiting = registration?.waiting;
  if (!waiting) {
    location.reload();
    return true;
  }
  navigator.serviceWorker.addEventListener("controllerchange", () => location.reload(), { once: true });
  waiting.postMessage({ type: "SKIP_WAITING" });
  setTimeout(() => location.reload(), APPLY_MS);
  return true;
}

/** After the app's first page is up (DESIGN.md: slow work starts after the first frame): the
 *  service worker, which downloads the build once more into its cache the first time. */
async function start() {
  if (started || !navigator.serviceWorker) return;
  started = true;
  try {
    // The worker's script is never taken from the HTTP cache, so each check sees the newest.
    registration = await navigator.serviceWorker.register("./sw.js", { scope: "./", updateViaCache: "none" });
  } catch (error) {
    // Checks compare the server's page instead (`compare`).
    console.warn("no service worker:", error);
    return;
  }
  if (!registration) return;
  registration.addEventListener("updatefound", () => look(false));
  // A tab that didn't pick Update now keeps running its build, unsaved work and all, and offers
  // Update now (a reload) from then on; only the tab that picked it reloads (`apply`).
  navigator.serviceWorker.addEventListener("controllerchange", () => look(false));
  look(false);
}

document.addEventListener("visibilitychange", () => {
  if (document.visibilityState !== "visible" || !registration || Date.now() - lastCheck < RECHECK_MS) return;
  lastCheck = Date.now();
  registration.update().catch(() => {});
});

// Leaving with unsaved changes asks, as the browser asks; Update now's reload has asked already.
addEventListener("beforeunload", (event) => {
  if (dirty && !reloading) event.preventDefault();
});

// The PDFs an installed copy is opened with, read whole and kept until the app takes them: they
// can arrive before the app has started.
if ("launchQueue" in globalThis) {
  globalThis.launchQueue.setConsumer(async (params) => {
    for (const handle of params.files ?? []) {
      try {
        const file = await handle.getFile();
        launched.push([file.name, new Uint8Array(await file.arrayBuffer())]);
      } catch (error) {
        console.warn("couldn't read a file the app was opened with:", error);
      }
    }
    tell();
  });
}

globalThis.__readerPwa = {
  state: () => ({ ...state }),
  /** One listener, the app's: called whenever the state changes or files arrive. */
  listen(fn) {
    listener = fn;
    if (launched.length > 0) fn();
  },
  start,
  check,
  apply,
  /** Whether a document has unsaved changes (or a save is still being written). */
  setDirty(value) {
    dirty = Boolean(value);
  },
  /** The files the app was opened with since the last call, as [name, bytes] pairs. */
  takeLaunched: () => launched.splice(0),
};