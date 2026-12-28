/**
 * The browser build's module-import recovery (apps/desktop/assets/web/boot.js), under tear:
 * deploy skew (when a new deploy replaces wasm-bindgen's hashed snippet paths mid-load) and
 * transient edge/network 404s on app.js or its static snippet imports.
 *
 * The page is the real index.html + boot.js, stamped with build-version 0.0.0+v1. Tear's switch
 * serves app.js, its static import snippet-v1.js, the live page HTML (v1 or v2), and app_bg.wasm
 * from a stand-in site, choosing whether the site stays on v1 with a transient or permanent 404,
 * or moves to v2 mid-load so snippet-v1.js 404s. Every order must:
 *   - recover transparently via ?retry=1 when a v1 module or snippet fails once and the retry works,
 *   - trigger a single guarded reload (never flashing the failure screen) on proven v1 -> v2 skew,
 *   - refuse to loop when the skew-reload stamp is already in sessionStorage, and
 *   - show the failure screen without reloading when v1 fails permanently.
 *
 *   tear/web/run.sh --test web-boot-skew
 *   tear/web/run.sh --test web-boot-skew --plant-bug
 *   tear/web/run.sh --test web-boot-skew --bug-name no-skew-reload
 */
import { readFileSync } from "node:fs";
import { assert, choice, test, type Choice } from "@anomaly/tear/mbt";
import { browser } from "@anomaly/tear-browser";

const repo = (path: string) => new URL("../../" + path, import.meta.url);
const read = (path: string) => readFileSync(repo(path), "utf8");

const WASM = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]);
const CORS = { "access-control-allow-origin": "*" };

// Stand-in app.js served by the page host: its top-level await fetches its build-specific
// dependency from Tear's site service (mirroring wasm-bindgen's hashed snippet + app.data fetch)
// so Tear's switch controls 404s and deploy skew without bypassing Tear's fetch interceptor.
const APP_JS = `const dep = await fetch(new URL("snippet-v1.js" + new URL(import.meta.url).search, globalThis.__siteUrl).href);
if (!dep.ok) throw new TypeError("Failed to fetch dynamically imported module: " + import.meta.url);
const tag = await dep.text();
globalThis.__standIn = { started: false, presented: false, tag };
export default async function init(options) {
  globalThis.__standIn = { started: true, presented: false, tag };
  const source = options?.module_or_path ?? options;
  const wasm =
    source instanceof Response
      ? await WebAssembly.instantiateStreaming(source)
      : await WebAssembly.instantiate(source instanceof ArrayBuffer ? source : await source);
  const canvas = document.createElement("canvas");
  canvas.style.cssText = "position:fixed;inset:0;width:100%;height:100%";
  document.body.append(canvas);
  requestAnimationFrame(() => {
    globalThis.__standIn = { started: true, presented: true, tag };
    canvas.dispatchEvent(new CustomEvent("runepresent", { bubbles: true }));
  });
  return wasm.instance.exports;
}
`;
const SNIPPET_JS = "v1";

function pageFor(boot: string): string {
  const name = /^pub const NAME: &str = "(.*)";/m.exec(read("apps/desktop/src/brand.rs"))?.[1];
  if (name === undefined) throw new Error("apps/desktop/src/brand.rs no longer spells NAME");
  const icon = readFileSync(repo("apps/desktop/assets/icon/png/icon-128.png")).toString("base64");
  return read("apps/desktop/assets/web/index.html")
    .replaceAll("%NAME%", name)
    .replace("%ICON%", "data:image/png;base64," + icon)
    .replace("%WASM_BYTES%", String(WASM.length))
    .replace("%WASM_PATH%", "./app_bg.wasm")
    .replace("%GOOGLE_CLIENT_ID%", "")
    .replace("%MODULES%", "")
    .replace("%VERSION%", "0.0.0+v1")
    .replace('"./boot.js"', JSON.stringify(boot));
}

const BUGS: Record<string, { why: string; from: string; to: string }> = {
  "no-module-retry": {
    why: "boot.js never retries a transient app.js / snippet import failure",
    from: '    const retry = new URL(appUrl);\n    retry.searchParams.set("retry", "1");\n    return await import(retry.href);',
    to: "    throw error;",
  },
  "no-skew-reload": {
    why: "boot.js does not reload when the server moved to a newer build-version",
    from: "    if (live && live !== pageVersion) {\n      if (reloadOnceForSkew(live)) return new Promise(() => {});\n      throw error;\n    }",
    to: "    // skew ignored",
  },
  "no-reload-guard": {
    why: "boot.js reloads without checking sessionStorage, causing a reload loop behind a stale proxy",
    from: "    if (sessionStorage.getItem(key) === stamp) return false;",
    to: "    // guard skipped",
  },
};

function bootFor(bug: string | null): string {
  const boot = read("apps/desktop/assets/web/boot.js");
  if (bug === null) return boot;
  const plant = BUGS[bug];
  if (plant === undefined) throw new Error("unknown planted bug " + bug);
  if (!boot.includes(plant.from)) throw new Error("bug " + bug + " no longer applies: " + plant.why);
  return boot.replace(plant.from, plant.to);
}

const files: Record<string, string | Uint8Array> = {
  "index.html": pageFor("./boot.js"),
  "boot.js": bootFor(null),
  "app.js": APP_JS,
  "appearance.js": read("apps/desktop/assets/web/appearance.js"),
  "notice.js": read("apps/desktop/assets/web/notice.js"),
  "pwa.js": read("apps/desktop/assets/web/pwa.js"),
  "icon-16.png": new Uint8Array(readFileSync(repo("apps/desktop/assets/icon/png/icon-16.png"))),
  "icon-32.png": new Uint8Array(readFileSync(repo("apps/desktop/assets/icon/png/icon-32.png"))),
  "apple-touch-icon.png": new Uint8Array(readFileSync(repo("apps/desktop/assets/icon/png/apple-touch-icon.png"))),
};
for (const bug of Object.keys(BUGS)) {
  files[bug + ".html"] = pageFor("./" + bug + ".boot.js");
  files[bug + ".boot.js"] = bootFor(bug);
}

interface Snap {
  presented: boolean;
  failed: boolean;
  detail: string;
  reloadedTo: string[];
  guardStamp: string | null;
}

function makeHost(preseedGuard: boolean) {
  return browser<void, never, Snap>({
    files,
    url: (ctx) => (ctx.bug === null ? "/" : "/" + ctx.bug + ".html"),
    viewport: { width: 1280, height: 800 },
    initScript: (ctx) => {
      const base = new URL(preseedGuard ? "stale/" : "fresh/", ctx.urls["site"]).href;
      const preseed = preseedGuard
        ? 'try { sessionStorage.setItem("reader-app:/:skew-reload", "0.0.0+v1->0.0.0+v2"); } catch {}'
        : "";
      return [
        preseed,
        "globalThis.__reloadedTo = [];",
        "globalThis.__webAppReload = (next) => { globalThis.__reloadedTo.push(next); };",
        "globalThis.__siteUrl = " + JSON.stringify(base) + ";",
        "globalThis.__webAppWasmUrl = " + JSON.stringify(new URL("app_bg.wasm", base).href) + ";",
        "globalThis.__webAppPageUrl = " + JSON.stringify(base) + ";",
      ].join("\n");
    },
    observe: (p) =>
      p.evaluate(() => {
        const app = (globalThis as { __standIn?: { presented: boolean } }).__standIn;
        const el = document.getElementById("boot");
        let guardStamp: string | null = null;
        try {
          guardStamp = sessionStorage.getItem("reader-app:/:skew-reload");
        } catch {}
        return {
          presented: app?.presented ?? false,
          failed: el?.classList.contains("failed") ?? false,
          detail: document.getElementById("fail-detail")?.textContent ?? "",
          reloadedTo: [...((globalThis as { __reloadedTo?: string[] }).__reloadedTo ?? [])],
          guardStamp,
        };
      }),
  });
}

const page = makeHost(false);
const stale = makeHost(true);

type Act =
  | { site: { call: string; mode: "ok" | "fail404" } }
  | { env: { kind: "advance"; ms: number; deploy?: 2 } };

interface State {
  deployed: 1 | 2;
  /** Number of module/snippet calls that failed per host (fresh vs stale-guarded). */
  freshModuleFails: number;
  staleModuleFails: number;
  freshRetrySucceeded: boolean;
  freshSkewChecked: boolean;
  staleSkewChecked: boolean;
}

function settled(s: Snap | undefined): boolean {
  return s !== undefined && (s.presented || s.failed || s.reloadedTo.length > 0);
}

export default test<Act, State, { page: typeof page; stale: typeof stale }, ["site"]>({
  id: "web-boot-skew",
  description: "boot.js recovery across deploy skew, transient module 404s, and reload-loop guard",
  maxSteps: 28,
  bug: "no-module-retry",
  hosts: { page, stale },
  services: ["site"],
  links: { page: ["site"], stale: ["site"] },
  state: () => ({
    deployed: 1,
    freshModuleFails: 0,
    staleModuleFails: 0,
    freshRetrySucceeded: false,
    freshSkewChecked: false,
    staleSkewChecked: false,
  }),
  choices(w): Choice<Act>[] {
    const out: Choice<Act>[] = [];
    if (w.state.deployed === 1 && w.calls.length > 0) {
      out.push(choice({ env: { kind: "advance" as const, ms: 1, deploy: 2 as const } }, 3));
    }
    for (const call of w.calls) {
      if (call.service !== "site") continue;
      const rel = new URL(call.path, "http://site/").pathname.replace(/^\/(fresh|stale)\//, "/");
      if (rel === "/app_bg.wasm" || rel === "/") {
        out.push(choice({ site: { call: call.id, mode: "ok" as const } }, 12));
      } else if (rel === "/snippet-v1.js" && w.state.deployed === 2) {
        // After deploy v2, Workers Static Assets immediately 404s v1 snippet hashes.
        out.push(choice({ site: { call: call.id, mode: "fail404" as const } }, 12));
      } else {
        out.push(choice({ site: { call: call.id, mode: "ok" as const } }, 6));
        out.push(choice({ site: { call: call.id, mode: "fail404" as const } }, 4));
      }
    }
    if (!settled(w.snapshots.page) || !settled(w.snapshots.stale)) {
      out.push(choice({ env: { kind: "advance" as const, ms: 50 } }, 4));
    }
    return out;
  },
  act(w, action) {
    if ("env" in action) {
      if (action.env.deploy === 2) w.state.deployed = 2;
      w.env.advance(action.env.ms);
      return;
    }
    const { call, mode } = action.site;
    const open = w.calls.find((c) => c.id === call);
    if (open === undefined) throw new Error("missing call " + call);
    const url = new URL(open.path, "http://site/");
    const isFresh = url.pathname.startsWith("/fresh/");
    const pathname = url.pathname.replace(/^\/(fresh|stale)\//, "/");
    if (pathname === "/app_bg.wasm") {
      w.services.site.reply(call, {
        status: 200,
        text: "\x00asm\x01\x00\x00\x00",
        headers: { "content-type": "application/wasm", ...CORS },
      });
      return;
    }
    if (pathname === "/") {
      const ver = w.state.deployed === 2 ? "0.0.0+v2" : "0.0.0+v1";
      if (w.state.deployed === 2) {
        if (isFresh) w.state.freshSkewChecked = true;
        else w.state.staleSkewChecked = true;
      }
      w.services.site.reply(call, {
        status: 200,
        text: `<!doctype html><meta name="build-version" content="${ver}">`,
        headers: { "content-type": "text/html; charset=utf-8", ...CORS },
      });
      return;
    }
    if (mode === "fail404") {
      if (isFresh) w.state.freshModuleFails += 1;
      else w.state.staleModuleFails += 1;
      w.services.site.reply(call, {
        status: 404,
        text: "<html>404</html>",
        headers: { "content-type": "text/html", ...CORS },
      });
      return;
    }
    if (pathname === "/app.js") {
      if (isFresh && url.searchParams.get("retry") === "1") w.state.freshRetrySucceeded = true;
      w.services.site.reply(call, {
        status: 200,
        text: APP_JS,
        headers: { "content-type": "text/javascript; charset=utf-8", ...CORS },
      });
      return;
    }
    if (pathname === "/snippet-v1.js") {
      w.services.site.reply(call, {
        status: 200,
        text: SNIPPET_JS,
        headers: { "content-type": "text/javascript; charset=utf-8", ...CORS },
      });
      return;
    }
    w.services.site.reply(call, { status: 404, text: "not found", headers: CORS });
  },
  check(w) {
    const fresh = w.snapshots.page;
    const guarded = w.snapshots.stale;
    const freshOpen = w.calls.some((c) => new URL(c.path, "http://site/").pathname.startsWith("/fresh/"));
    const staleOpen = w.calls.some((c) => new URL(c.path, "http://site/").pathname.startsWith("/stale/"));
    if (fresh !== undefined) {
      // Never reload more than once, and never reload when the site is still on v1.
      assert(fresh.reloadedTo.length <= 1, "at-most-one-skew-reload");
      if (w.state.deployed === 1) {
        assert(fresh.reloadedTo.length === 0, "never-reloads-without-skew");
      }
      // On proven v1 -> v2 skew (v2 seen by liveVersion), boot.js must reload instead of failing.
      if (w.state.freshSkewChecked && !freshOpen) {
        assert(!fresh.failed, "reloads-instead-of-failing-on-skew");
        if (settled(fresh)) {
          assert(fresh.reloadedTo.length === 1 && fresh.reloadedTo[0] === "0.0.0+v2", "reloads-once-on-deploy-skew");
          assert(fresh.guardStamp === "0.0.0+v1->0.0.0+v2", "records-skew-guard-stamp");
        }
      }
      // If a single transient failure occurred on v1 and no second failure happened, it must not
      // fail the screen once settled.
      if (w.state.deployed === 1 && w.state.freshModuleFails === 1 && !freshOpen && settled(fresh)) {
        assert(fresh.presented && !fresh.failed, "recovers-from-transient-module-failure");
      }
      // If both initial attempt and retry failed on v1, show the failure screen cleanly.
      if (w.state.deployed === 1 && w.state.freshModuleFails >= 2 && !freshOpen && settled(fresh)) {
        assert(fresh.failed && fresh.reloadedTo.length === 0, "fails-cleanly-on-permanent-module-error");
      }
    }
    if (guarded !== undefined) {
      // With the v1->v2 reload stamp already in sessionStorage, boot.js must NEVER reload again.
      assert(guarded.reloadedTo.length === 0, "never-reload-loops-on-stale-proxy");
      if (w.state.staleSkewChecked && !staleOpen && settled(guarded)) {
        assert(guarded.failed, "fails-cleanly-after-guarded-skew");
      }
    }
  },
});