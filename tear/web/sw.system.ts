/**
 * The browser build's service worker (apps/desktop/assets/web/sw.js), under tear: what it does
 * with a build while the site moves on to the next one.
 *
 * The worker is the real one, stamped the way scripts/web.sh stamps it, for two builds of a little
 * app (its page, app.js and app_bg.wasm, each saying which build it is). The page stands in for
 * the browser around it, and only for what the browser itself does: it installs a worker of the
 * build the site has at the time, activates the first one at once and a later one only on Update
 * now (the page's SKIP_WAITING), and loads the app through the worker in charge. Its fetches and
 * its hashing are the browser's own; its caches are kept in the page's memory, since tear's clock
 * holds the browser's cache writes (a put never settles under it). The files come from a stand-in
 * host, so tear's switch decides
 * when the site moves to build 2 and what each request gets: that build's file, a failure, or a
 * connection cut short. Every order has to keep the app whole: a load never mixes two builds, it
 * gets the build in charge and needs no network for it, a cache only ever holds one whole build,
 * nothing takes over before Update now, and an older build's files go once a newer one has.
 *
 *   tear/web/run.sh --test web-sw                                  # the orders it can find
 *   tear/web/run.sh --test web-sw --plant-bug                      # and what they catch
 *   tear/web/run.sh --test web-sw --bug-name takes-over-at-once
 */
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { assert, choice, test, type Choice } from "@anomaly/tear/mbt";
import { browser } from "@anomaly/tear-browser";

const repo = (path: string) => new URL("../../" + path, import.meta.url);

/** The app's files, as the worker's list names them ("./" is the page). */
const PATHS = ["./", "app.js", "app_bg.wasm"] as const;
const TYPES: Record<string, string> = { "./": "text/html; charset=utf-8", "app.js": "text/javascript; charset=utf-8", "app_bg.wasm": "application/wasm" };
const BUILDS = [1, 2] as const;
type Build = (typeof BUILDS)[number];

/** What a file of a build holds: enough to say whose it is. */
const body = (build: number, path: string) => `build ${build}: ${path}`;
const versionOf = (build: number) => `0.0.0+build${build}`;
/** The build a file's body, or a cache's name, says it is. */
const buildIn = (text: string) => Number(/build ?(\d+)/.exec(text)?.[1] ?? NaN);

/**
 * The bugs --plant-bug and --bug-name plant: one edit each to the real sw.js. Each is a mistake the
 * worker could plausibly have made.
 */
const BUGS: Record<string, { why: string; from: string; to: string }> = {
  // Without the check, an install that runs while the site moves to the next build keeps some of
  // each: a load then starts one build's page with the other's app.
  "keeps-what-it-fetched": {
    why: "the install keeps what it fetched without checking it is the build's",
    from: 'if (hex(await crypto.subtle.digest("SHA-256", bytes)) === file.sha256) {',
    to: "if (bytes) {",
  },
  // A new build that takes over as soon as it's installed: a page running the old one reloads, or
  // loads what's left of it, under the new one's files, mid-edit.
  "takes-over-at-once": {
    why: "the install takes over at once instead of waiting for Update now",
    from: "      const cache = await caches.open(CACHE);\n",
    to: "      const cache = await caches.open(CACHE);\n      self.skipWaiting();\n",
  },
  // Leaving the rest of an evicted cache behind makes the load serve new HTML from the network
  // and stale app.js from cache, mixing two builds.
  "keeps-partial-cache": {
    why: "a cache miss leaves stale entries from the partially evicted build in CacheStorage",
    from: "      await caches.delete(CACHE).catch(() => {});",
    to: "      // stale partial cache left behind",
  },
  // Without catching CacheStorage errors, a corrupt store rejects respondWith instead of falling
  // back to the network.
  "uncaught-cache-error": {
    why: "caches.open rejection breaks respondWith instead of falling back to fetch",
    from: "      try {\n        const hit = await (await caches.open(CACHE)).match(key);\n        if (hit) return hit;\n      } catch {",
    to: "      const hit = await (await caches.open(CACHE)).match(key);\n      if (hit) return hit;\n      try {\n      } catch {",
  },
};

/** The worker for `build`, stamped as scripts/web.sh stamps it, with `bug` planted. */
function workerFor(build: number, bug: string | null): string {
  let source = readFileSync(repo("apps/desktop/assets/web/sw.js"), "utf8");
  const files = PATHS.map((path) => ({ path, sha256: createHash("sha256").update(body(build, path)).digest("hex"), type: TYPES[path] }));
  source = source.replace("%VERSION%", versionOf(build)).replace("%PRECACHE%", JSON.stringify(files, null, 2));
  const left = /%[A-Z_]+%/.exec(source);
  if (left !== null) throw new Error(left[0] + " is in sw.js and this test doesn't fill it in, as scripts/web.sh does");
  if (bug === null) return source;
  const plant = BUGS[bug];
  if (plant === undefined) throw new Error("there is no planted bug called " + bug + ": " + Object.keys(BUGS).join(", "));
  if (!source.includes(plant.from)) throw new Error("the bug " + bug + " no longer applies to sw.js: " + plant.why);
  return source.replace(plant.from, plant.to);
}

/**
 * The browser around the worker, as little of it as the worker meets: a scope for each worker it
 * installs (its registration, its events, skipWaiting and clients.claim), the order of install,
 * activate and fetch events the browser keeps, and a load of the app through the worker in charge.
 * Everything else the worker uses is the page's own, fetch and crypto, but for the caches: the
 * calls the worker makes (open, put, match, keys, delete) on a store in memory, as CacheStorage keeps
 * them, since under tear's clock the browser's own put never settles.
 */
function harness(bug: string | null): string {
  const sources = Object.fromEntries(BUILDS.map((b) => [b, workerFor(b, bug)]));
  return `<!doctype html><meta charset="utf-8"><script>
const SOURCES = ${JSON.stringify(sources).replace(/</g, "\\u003c")};
const PATHS = ${JSON.stringify(PATHS)};
const versionOf = (build) => "0.0.0+build" + build;
const h = { workers: [], active: null, loads: [], caches: {} };
// The load a worker's fetch belongs to, when one is being served: any fetch it makes then, whether
// its handler answers with it or not, means the load went to the network.
let loading = null;
const netFetch = (input, init) => {
  if (loading !== null) loading.network = true;
  return fetch(input, init);
};
const store = new Map();
let failNextOpen = false;
const keyOf = (request) => String(request.url ?? request);
const caches = {
  async open(name) {
    if (failNextOpen) {
      failNextOpen = false;
      throw new DOMException("storage I/O error", "UnknownError");
    }
    if (!store.has(name)) store.set(name, new Map());
    const entries = store.get(name);
    return {
      async put(request, response) {
        entries.set(keyOf(request), { bytes: await response.arrayBuffer(), headers: [...response.headers] });
      },
      async match(request) {
        const entry = entries.get(keyOf(request));
        return entry && new Response(entry.bytes, { headers: entry.headers });
      },
      async keys() {
        return [...entries.keys()].map((url) => new Request(url));
      },
    };
  },
  async keys() {
    return [...store.keys()];
  },
  async delete(name) {
    return store.delete(name);
  },
};
// The stand-in site's address, which tear's init script gives the page first.
const scope = globalThis.__siteScope;
function extendable(extra) {
  const waits = [];
  return Object.assign({ waitUntil: (p) => waits.push(p), done: () => Promise.all(waits) }, extra);
}
/** The caches as they are when an install or an activation finishes. Copied into the page's view
 *  then, so a look at the page shows the caches and the workers' states as of that moment (a
 *  cache doesn't change between them). */
async function seeCaches() {
  const out = {};
  for (const key of await caches.keys()) {
    const cache = await caches.open(key);
    out[key] = (await Promise.all((await cache.keys()).map(async (r) => (await cache.match(r)).text()))).sort();
  }
  return out;
}
function activate(w) {
  w.state = "activating";
  const event = extendable();
  w.on.activate(event);
  event.done().then(async () => {
    const seen = await seeCaches();
    w.first = h.active === null;
    if (h.active !== null) h.workers[h.active].state = "redundant";
    w.state = "activated";
    h.active = w.id;
    h.caches = seen;
  });
}
// A worker of the build the site has now: the browser found its script.
h.install = (build) => {
  const w = { id: h.workers.length, build, state: "installing", on: {}, told: false, early: false, first: false };
  h.workers.push(w);
  const self = {
    registration: { scope },
    addEventListener: (type, fn) => { w.on[type] = fn; },
    skipWaiting: () => { if (!w.told) w.early = true; return Promise.resolve(); },
    clients: { claim: async () => {} },
  };
  new Function("self", "caches", "fetch", SOURCES[build])(self, caches, netFetch);
  const event = extendable();
  w.on.install(event);
  event.done().then(
    async () => {
      h.caches = await seeCaches();
      w.state = "installed";
      // The first worker takes over at once, as the browser has it; a later one waits, unless
      // it asked to take over (skipWaiting), when the browser lets it.
      if (h.active === null || w.early) activate(w);
    },
    async () => {
      h.caches = await seeCaches();
      w.state = "redundant";
    },
  );
};
// Update now: the page tells the waiting worker, which takes over.
h.updateNow = (id) => {
  const w = h.workers[id];
  w.told = true;
  w.on.message({ data: { type: "SKIP_WAITING" }, ports: [] });
  activate(w);
};
// The app loaded through the worker in charge: the page first, then app.js (with a query, as a
// cache-busting retry might) and app_bg.wasm — matching a browser's navigation -> module order.
// Fault modes exercise partial cache eviction ("evict") and CacheStorage I/O errors ("cacheError").
h.load = (fault = null) => {
  const w = h.workers[h.active];
  const load = { by: w.id, build: w.build, got: null, network: false, fault, failed: false };
  h.loads.push(load);
  loading = load;
  const done = () => { if (loading === load) loading = null; };
  if (fault === "evict") {
    for (const [name, entries] of store) {
      if (name.endsWith(versionOf(w.build))) entries.delete(scope);
    }
  } else if (fault === "cacheError") {
    failNextOpen = true;
  }
  const ask = (request) => {
    let answer = null;
    w.on.fetch({ request, respondWith: (p) => { answer = p; } });
    if (answer === null) load.network = true;
    return (answer ?? netFetch(String(request.url))).then((r) => {
      if (!r.ok) throw new Error("HTTP " + r.status);
      return r.text();
    });
  };
  const pageReq = { url: scope, method: "GET", mode: "navigate", toString() { return this.url; } };
  const restReqs = [new Request(scope + "app.js?v=1"), new Request(scope + "app_bg.wasm")];
  (async () => {
    const first = await ask(pageReq);
    const rest = await Promise.all(restReqs.map(ask));
    load.got = [first, ...rest];
    h.caches = await seeCaches();
    done();
  })().catch(async () => {
    load.got = [];
    load.failed = true;
    h.caches = await seeCaches();
    done();
  });
};
h.view = () => ({
  workers: h.workers.map(({ id, build, state, told, early, first }) => ({ id, build, state, told, early, first })),
  active: h.active,
  loads: h.loads,
  caches: h.caches,
});
window.__h = h;
</script>`;
}

const files: Record<string, string> = { "index.html": harness(null) };
for (const bug of Object.keys(BUGS)) files[bug + ".html"] = harness(bug);

interface Snap {
  workers: { id: number; build: Build; state: string; told: boolean; early: boolean; first: boolean }[];
  active: number | null;
  loads: { by: number; build: Build; got: string[] | null; network: boolean; fault: "evict" | "cacheError" | null; failed: boolean }[];
  caches: Record<string, string[]>;
}

type Do = { kind: "install"; arg: Build } | { kind: "updateNow"; arg: number } | { kind: "load"; arg: null | "evict" | "cacheError" };

const page = browser<void, Do, Snap>({
  files,
  url: (ctx) => (ctx.bug === null ? "/" : "/" + ctx.bug + ".html"),
  initScript: (ctx) => "globalThis.__siteScope = " + JSON.stringify(ctx.urls["site"].replace(/\/?$/, "/")) + ";",
  act: (p, action) => p.evaluate((a) => void (window as unknown as { __h: Record<string, (x: unknown) => void> }).__h[a.kind](a.arg), action),
  observe: (p) => p.evaluate(() => JSON.parse(JSON.stringify((window as unknown as { __h: { view(): unknown } }).__h.view())) as Snap),
});

/** The site is another origin than the page here, as it isn't in a build. */
const CORS = { "access-control-allow-origin": "*" };

/** One thing the site does with a request the page made, the site moving on, or one the page does. */
type Act = { site: { call: string; part: "file" | "fail" | "cut" } } | { env: { kind: "advance"; ms: number; deploy?: Build } } | { page: Do };

interface State {
  /** The build the site serves now. */
  deployed: Build;
  /** Whether the currently active worker's cache was dropped by a fault-injection load. */
  cacheDropped: boolean;
  /** Per-load metadata, indexed to match snap.loads. */
  loadMeta: { cacheWasDropped: boolean; deployFlippedInFlight: boolean }[];
}

export default test<Act, State, { page: typeof page }, ["site"]>({
  id: "web-sw",
  description: "the browser build's service worker, while the site moves from one build to the next",
  maxSteps: 32,
  bug: "keeps-what-it-fetched",
  hosts: { page },
  services: ["site"],
  links: { page: ["site"] },
  state: () => ({ deployed: 1, cacheDropped: false, loadMeta: [] }),
  choices(w): Choice<Act>[] {
    const out: Choice<Act>[] = [];
    for (const call of w.calls) {
      if (call.service !== "site") continue;
      out.push(choice({ site: { call: call.id, part: "file" as const } }, 16));
      out.push(choice({ site: { call: call.id, part: "fail" as const } }, 1));
      out.push(choice({ site: { call: call.id, part: "cut" as const } }, 1));
    }
    // The site moves to build 2, at a moment of the switch's choosing (an environment change, as
    // far as tear's routes go).
    if (w.state.deployed === 1) out.push(choice({ env: { kind: "advance" as const, ms: 1, deploy: 2 as const } }, 2));
    const snap = w.snapshots.page;
    if (snap === undefined) return out;
    const active = snap.active === null ? null : snap.workers[snap.active];
    const busy = snap.workers.some((x) => x.state === "installing" || x.state === "activating");
    // The page still working (checking what it fetched, writing its caches, a load): let it get on.
    if (busy || snap.loads.some((l) => l.got === null)) out.push(choice({ env: { kind: "advance" as const, ms: 50 } }, 4));
    const waiting = snap.workers.find((x) => x.state === "installed");
    // The browser looks for a new worker at a load or a check: one of the build the site has, when
    // that isn't the build in charge or one already waiting.
    if (!busy && active?.build !== w.state.deployed && waiting?.build !== w.state.deployed) {
      out.push(choice({ page: { kind: "install" as const, arg: w.state.deployed } }, 4));
    }
    if (!busy && waiting !== undefined && active !== null) out.push(choice({ page: { kind: "updateNow" as const, arg: waiting.id } }, 3));
    if (active !== null && snap.loads.every((l) => l.got !== null)) {
      if (!w.state.cacheDropped) {
        out.push(choice({ page: { kind: "load" as const, arg: null } }, 3));
        out.push(choice({ page: { kind: "load" as const, arg: "evict" as const } }, 2));
        out.push(choice({ page: { kind: "load" as const, arg: "cacheError" as const } }, 2));
      } else {
        out.push(choice({ page: { kind: "load" as const, arg: null } }, 2));
      }
    }
    return out;
  },
  act(w, action) {
    if ("env" in action) {
      if (action.env.deploy !== undefined && action.env.deploy !== w.state.deployed) {
        const snap = w.snapshots.page;
        if (snap !== undefined) {
          for (let i = 0; i < snap.loads.length; i++) {
            if (snap.loads[i].got === null && w.state.loadMeta[i]) {
              w.state.loadMeta[i].deployFlippedInFlight = true;
            }
          }
        }
      }
      w.state.deployed = action.env.deploy ?? w.state.deployed;
      w.env.advance(action.env.ms);
      return;
    }
    if ("page" in action) {
      if (action.page.kind === "load") {
        if (action.page.arg !== null) w.state.cacheDropped = true;
        w.state.loadMeta.push({ cacheWasDropped: w.state.cacheDropped, deployFlippedInFlight: false });
      } else if (action.page.kind === "updateNow") {
        w.state.cacheDropped = false;
      }
      w.hosts.page.send(action.page);
      return;
    }
    const { call, part } = action.site;
    const open = w.calls.find((c) => c.id === call);
    if (open === undefined) throw new Error("the site has no request " + call + " to answer");
    const path = new URL(open.path, "http://site/").pathname.replace(/^\//, "") || "./";
    switch (part) {
      case "file":
        if (!(PATHS as readonly string[]).includes(path)) {
          w.services.site.reply(call, { status: 404, text: "no such file", headers: CORS });
        } else {
          w.services.site.reply(call, { status: 200, text: body(w.state.deployed, path), headers: { "content-type": TYPES[path], ...CORS } });
        }
        return;
      case "fail":
        w.services.site.reply(call, { status: 503, text: "unavailable", headers: CORS });
        return;
      case "cut":
        w.services.site.reply(call, { kind: "cut" });
        return;
    }
  },
  check(w) {
    const snap = w.snapshots.page;
    if (snap === undefined) return;
    for (let i = 0; i < snap.loads.length; i++) {
      const load = snap.loads[i];
      if (load.got === null) continue;
      const meta = w.state.loadMeta[i];
      if (!meta?.cacheWasDropped) {
        // What the build in charge kept is all a load needs: no network, and so no newer files.
        assert(!load.network, "loads-without-the-network");
        const builds = new Set(load.got.map(buildIn));
        assert(builds.size === 1, "one-build-per-load");
        assert(builds.has(load.build), "serves-the-build-in-charge");
      } else if (load.got.length > 0) {
        // After partial cache eviction or a CacheStorage error, the load falls back cleanly to the
        // network and never mixes stale cached files with live files from a newer build.
        if (!meta.deployFlippedInFlight) {
          const builds = new Set(load.got.map(buildIn));
          assert(builds.size === 1, "one-build-per-load");
        }
      } else if (load.fault === "cacheError" && load.failed && !load.network) {
        // When caches.open rejects, sw.js must catch it and fall through to fetch(request)
        // rather than rejecting respondWith without ever trying the network.
        assert(false, "falls-back-on-cache-error");
      }
    }
    for (const [name, texts] of Object.entries(snap.caches)) {
      const build = buildIn(name);
      assert(texts.length === PATHS.length && texts.every((t) => buildIn(t) === build), "a-cache-holds-one-whole-build");
      // A cache is the build in charge's, or one installed and waiting for Update now: an install
      // that failed keeps nothing, and a build that was replaced goes.
      const owner = snap.workers.find((x) => x.build === build && (x.state === "activated" || x.state === "installed" || x.state === "activating"));
      assert(owner !== undefined, "keeps-only-builds-in-use");
    }
    for (const worker of snap.workers) assert(!worker.early, "waits-for-update-now");
    // A build in charge stays in charge until Update now: a failed or waiting install doesn't touch it.
    const activated = snap.workers.filter((x) => x.state === "activated");
    assert(activated.length <= 1, "one-build-in-charge");
    if (activated.length === 1) assert(activated[0].first || activated[0].told, "only-update-now-replaces-a-build");
  },
});