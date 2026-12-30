/**
 * The browser build's loading screen, under tear.
 *
 * The page is the real one: apps/desktop/assets/web/index.html and boot.js, put together the way
 * scripts/web.sh puts them together for a build. Only what it loads is stood in for — a module
 * small enough to watch arrive (stand-in/app.js and the wasm below) — and the download comes from
 * a stand-in service, so tear's switch decides when each chunk of it reaches the page, and where
 * the screen's own 150 ms timer falls among them. Every order it tries has to leave the screen
 * honest: the icon never moves, the line never slides backwards, the screen is there until the
 * app has a frame on screen and gone once it has, and a download that fails says so.
 *
 *   tear/web/run.sh                                        # the orders it can find
 *   tear/web/run.sh --plant-bug                            # and what they catch
 *   tear/web/run.sh --bug-name stays-after-the-first-frame
 */
import { readFileSync } from "node:fs";
import { assert, choice, test, type Choice } from "@anomaly/tear/mbt";
import { browser } from "@anomaly/tear-browser";

const repo = (path: string) => new URL("../../" + path, import.meta.url);
const read = (path: string) => readFileSync(repo(path), "utf8");

/** The whole download, in bytes, and how much of it one chunk carries. */
const SIZE = 480_000;
const CHUNK = 96_000;
const MIB = 1024 * 1024;

/**
 * A WebAssembly module a browser instantiates for real: the header, then a custom section nothing
 * reads, padded to SIZE so the download takes several chunks.
 */
function padded(size: number): Uint8Array {
  const name = "tear";
  const out = new Uint8Array(size);
  out.set([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]); // "\0asm", version 1
  // A custom section (id 0) over the whole rest: its length in LEB128, three bytes wide here.
  const body = size - 12;
  out.set([0x00, (body & 0x7f) | 0x80, ((body >> 7) & 0x7f) | 0x80, (body >> 14) & 0x7f], 8);
  out.set([name.length, ...[...name].map((c) => c.charCodeAt(0))], 12);
  return out;
}
const WASM = padded(SIZE);
const CHUNKS = Math.ceil(WASM.length / CHUNK);

/** One chunk of the download, framed as HTTP/1.1 chunked transfer encoding. */
function framed(n: number): number[] {
  const part = WASM.subarray(n * CHUNK, Math.min((n + 1) * CHUNK, WASM.length));
  const head = new TextEncoder().encode(part.length.toString(16) + "\r\n");
  const out = new Uint8Array(head.length + part.length + 2);
  out.set(head);
  out.set(part, head.length);
  out.set([0x0d, 0x0a], head.length + part.length);
  return [...out];
}

/**
 * The page as scripts/web.sh writes it: the template, the app's name from where it is spelled,
 * the icon inline, what the wasm beside it weighs, and a build's version.
 */
function pageFor(boot: string): string {
  const name = /^pub const NAME: &str = "(.*)";/m.exec(read("apps/desktop/src/brand.rs"))?.[1];
  if (name === undefined) throw new Error("apps/desktop/src/brand.rs no longer spells NAME the way scripts/brand.sh reads it");
  const icon = readFileSync(repo("apps/desktop/assets/icon/png/icon-128.png")).toString("base64");
  const page = read("apps/desktop/assets/web/index.html")
    .replaceAll("%NAME%", name)
    .replace("%ICON%", "data:image/png;base64," + icon)
    .replace("%WASM_BYTES%", String(WASM.length))
    .replace("%WASM_PATH%", "./app_bg.wasm")
    .replace("%GOOGLE_CLIENT_ID%", "")
    .replace("%MODULES%", '<link rel="modulepreload" href="./app.js">')
    .replace("%VERSION%", "0.0.0+tear")
    .replace('"./boot.js"', JSON.stringify(boot));
  const left = /%[A-Z_]+%/.exec(page);
  if (left !== null) throw new Error(left[0] + " is in the page and this test doesn't fill it in, as scripts/web.sh does");
  return page;
}

/**
 * The bugs --plant-bug and --bug-name plant: one edit each to the real boot.js, served to the
 * page in its place. Each is a mistake the loading screen could plausibly have made.
 */
const BUGS: Record<string, { why: string; from: string; to: string }> = {
  // Without the step to what has arrived, the line keeps the width the sweep left it at and its
  // transition walks it back down: progress that goes backwards, and only in the orders where the
  // 150 ms timer fires before the first chunk lands.
  "progress-slides-back": {
    why: "the line isn't stepped to what has arrived when the length becomes known",
    from: [
      '    if (screen.classList.contains("sliding")) {',
      '      screen.classList.remove("sliding");',
      '      fill.style.transition = "none";',
      '      fill.style.width = "0";',
      "      void fill.offsetWidth;",
      '      fill.style.transition = "";',
      "    }",
    ].join("\n"),
    to: '    screen.classList.remove("sliding");',
  },
  // The screen stays over the app, forever.
  "stays-after-the-first-frame": {
    why: "the page never listens for Rune's first frame",
    from: 'addEventListener("runepresent", present, { once: true });',
    to: "// the page never hears about the first frame",
  },
  // Without retrying a transient 504 on app_bg.wasm, a single cold-colo gateway timeout fails the load.
  "no-wasm-504-retry": {
    why: "boot.js does not retry transient 502/503/504 responses on app_bg.wasm",
    from: "  if (response.status === 502 || response.status === 503 || response.status === 504) {",
    to: "  if (false && (response.status === 502 || response.status === 503 || response.status === 504)) {",
  },
};

function bootFor(bug: string | null): string {
  const boot = read("apps/desktop/assets/web/boot.js");
  if (bug === null) return boot;
  const plant = BUGS[bug];
  if (plant === undefined) throw new Error("there is no planted bug called " + bug + ": " + Object.keys(BUGS).join(", "));
  if (!boot.includes(plant.from)) throw new Error("the bug " + bug + " no longer applies to boot.js: " + plant.why);
  return boot.replace(plant.from, plant.to);
}

/** What the page is served: the build's own files, and one page per planted bug beside them. */
const files: Record<string, string | Uint8Array> = {
  "index.html": pageFor("./boot.js"),
  "boot.js": bootFor(null),
  "appearance.js": read("apps/desktop/assets/web/appearance.js"),
  // The first visit's notice over the screen: a card of its own, which leaves #boot as it was.
  "notice.js": read("apps/desktop/assets/web/notice.js"),
  // The installed app's side of the page: nothing of it runs until the app starts it, and the
  // stand-in never does (sw.system.ts covers its worker).
  "pwa.js": read("apps/desktop/assets/web/pwa.js"),
  // The module a build writes beside the wasm; here, the little of it the screen uses.
  "app.js": readFileSync(new URL("stand-in/app.js", import.meta.url), "utf8"),
  "favicon.svg": read("apps/desktop/assets/icon/favicon.svg"),
  "icon-16.png": new Uint8Array(readFileSync(repo("apps/desktop/assets/icon/png/icon-16.png"))),
  "icon-32.png": new Uint8Array(readFileSync(repo("apps/desktop/assets/icon/png/icon-32.png"))),
  "apple-touch-icon.png": new Uint8Array(readFileSync(repo("apps/desktop/assets/icon/png/apple-touch-icon.png"))),
};
for (const bug of Object.keys(BUGS)) {
  files[bug + ".html"] = pageFor("./" + bug + ".boot.js");
  files[bug + ".boot.js"] = bootFor(bug);
}

// Recreate the first-visit card using its tall layout even in a short desktop window.
files["notice-action-clipped.html"] = files["index.html"].toString().replace("@media (max-height: 460px)", "@media (pointer: coarse) and (max-height: 460px)");

// Put the diagnostic back in the initial view, below the recovery instructions.
files["failure-details-clipped.html"] = files["index.html"].toString().replace("<details>", "<details open>");

/** What the screen looks like, read from the page and from the app standing in behind it. */
interface Snap {
  /** The page's own clock, in milliseconds since it was asked for. */
  now: number;
  /** The stand-in app has been started, and has put a frame on screen. */
  started: boolean;
  presented: boolean;
  noticeFits: boolean;
  screen: null | {
    showing: boolean;
    definite: boolean;
    failed: boolean;
    leaving: boolean;
    note: string;
    percent: number | null;
    width: number;
    icon: string;
    why: string;
    recoveryFits: boolean;
  };
}

const page = browser<void, never, Snap>({
  files,
  url: (ctx) => (ctx.bug === null ? "/" : "/" + ctx.bug + ".html"),
  viewport: { width: 480, height: 360 },
  // Where app_bg.wasm comes from: the stand-in service, so the switch times its chunks. In a
  // build it is the file beside the page, which is what boot.js looks for when nothing says
  // otherwise.
  initScript: (ctx) => "globalThis.__webAppWasmUrl = " + JSON.stringify(new URL("app_bg.wasm", ctx.urls["cdn"]).href) + ";",
  observe: (p) =>
    p.evaluate(() => {
      const app = (globalThis as { __standIn?: { started: boolean; presented: boolean } }).__standIn;
      const el = document.getElementById("boot");
      const card = document.getElementById("notice-card")?.getBoundingClientRect();
      const go = document.getElementById("notice-go")?.getBoundingClientRect();
      // Failed downloads dismiss the notice so the recovery instructions can be read.
      const noticeFits = el?.classList.contains("failed") === true || (!!card && !!go &&
        card.top >= 0 && card.bottom <= innerHeight && card.left >= 0 && card.right <= innerWidth &&
        go.height > 0 && go.width > 0 && go.top >= card.top && go.bottom <= card.bottom && go.left >= card.left && go.right <= card.right);
      const seen = { noticeFits, now: Math.round(performance.now()), started: app?.started ?? false, presented: app?.presented ?? false };
      if (el === null) return { ...seen, screen: null };
      const said = document.getElementById("bar")!.getAttribute("aria-valuenow");
      const box = el.querySelector("img")!.getBoundingClientRect();
      const work = document.getElementById("work")!;
      // On screen: laid out (a failure takes it out of the layout) and not merely held invisible.
      const showing = work.getBoundingClientRect().width > 0 && getComputedStyle(work).visibility === "visible";
      const filled = parseFloat(getComputedStyle(document.getElementById("fill")!).width);
      return {
        ...seen,
        screen: {
          showing,
          definite: !el.classList.contains("sliding"),
          failed: el.classList.contains("failed"),
          leaving: el.classList.contains("gone"),
          note: document.getElementById("note")!.textContent ?? "",
          percent: said === null ? null : Number(said),
          width: Number.isFinite(filled) ? Math.round(filled * 10) / 10 : 0,
          icon: [Math.round(box.x), Math.round(box.y), Math.round(box.width)].join(","),
          why: document.getElementById("fail-what")!.textContent ?? "",
          recoveryFits: document.getElementById("fail")!.getBoundingClientRect().bottom <= innerHeight,
        },
      };
    }),
});

/** One thing the stand-in service does with the download the page asked it for, or a wait. */
type Act = { cdn: { call: string; part: "head" | "typed" | "chunk" | "end" | "cut" | "missing" | "gateway" } } | { env: { kind: "advance"; ms: number } };

interface State {
  /** The chunks sent so far, and whether the response has started, ended or broken. */
  sent: number;
  started: boolean;
  ended: boolean;
  broken: boolean;
  retriedGateway: boolean;
  /** Where the icon was when the page first drew it, and the line's last definite width. */
  icon: string | null;
  width: number | null;
}

export default test<Act, State, { page: typeof page }, ["cdn"]>({
  id: "web-boot",
  description: "the browser build's loading screen, over every order its download can arrive in",
  maxSteps: 24,
  bug: "progress-slides-back",
  hosts: { page },
  services: ["cdn"],
  links: { page: ["cdn"] },
  state: () => ({ sent: 0, started: false, ended: false, broken: false, retriedGateway: false, icon: null, width: null }),
  choices(w): Choice<Act>[] {
    const out: Choice<Act>[] = [];
    for (const call of w.calls) {
      if (call.service !== "cdn") continue;
      const cdn = (part: "head" | "typed" | "chunk" | "end" | "cut" | "missing" | "gateway") => ({ cdn: { call: call.id, part } });
      if (!w.state.started) {
        out.push(choice(cdn("head"), 4));
        out.push(choice(cdn("typed"), 4));
        out.push(choice(cdn("missing"), 1));
        if (!w.state.retriedGateway) out.push(choice(cdn("gateway"), 2));
      } else if (w.state.sent < CHUNKS) {
        out.push(choice(cdn("chunk"), 8));
      } else if (!w.state.ended) {
        out.push(choice(cdn("end"), 8));
      }
      if (w.state.started && !w.state.ended) out.push(choice(cdn("cut"), 1));
    }
    // Nothing more to send, and the page still has something to do: let it get on with it.
    const snap = w.snapshots.page;
    if (snap !== undefined && snap.screen !== null && !snap.presented) out.push(choice({ env: { kind: "advance" as const, ms: 120 } }, 4));
    return out;
  },
  act(w, action) {
    // The screen as the page left it last step, to compare this step's against.
    const was = w.snapshots.page;
    if (was?.screen != null) {
      w.state.icon ??= was.screen.icon;
      if (was.screen.definite && was.screen.showing) w.state.width = was.screen.width;
    }
    if ("env" in action) {
      w.env.advance(action.env.ms);
      return;
    }
    const { call, part } = action.cdn;
    switch (part) {
      case "head":
      case "typed":
        w.state.started = true;
        // Chunked, and called application/wasm as a build's host calls it (the page hands that
        // Response on as it came, counting its clone), or not (the page makes a Response of that
        // type, so what the download is called on the way doesn't decide whether it streams into
        // the compiler).
        w.services.cdn.reply(call, {
          kind: "send",
          text: `HTTP/1.1 200 OK\r\ncontent-type: ${part === "typed" ? "application/wasm" : "application/octet-stream"}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n`,
        });
        return;
      case "chunk":
        w.services.cdn.reply(call, { kind: "send", bytes: framed(w.state.sent) });
        w.state.sent += 1;
        return;
      case "end":
        w.state.ended = true;
        w.services.cdn.reply(call, { kind: "end" });
        return;
      case "cut":
        w.state.broken = true;
        w.state.ended = true;
        w.services.cdn.reply(call, { kind: "cut" });
        return;
      case "gateway":
        w.state.retriedGateway = true;
        w.services.cdn.reply(call, { status: 504, text: "gateway timeout" });
        return;
      case "missing":
        w.state.started = true;
        w.state.broken = true;
        w.state.ended = true;
        w.services.cdn.reply(call, { status: 404, text: "no such file" });
        return;
    }
  },
  check(w) {
    const snap = w.snapshots.page;
    if (snap === undefined) return;
    assert(snap.noticeFits, "first-visit-action-in-view");
    const screen = snap.screen;
    // The app is up: the screen has gone, or is going.
    if (snap.presented) {
      assert(screen === null || screen.leaving, "goes-once-the-app-is-up");
      return;
    }
    // Nothing else takes the screen away: it is what the page shows until there is a frame.
    assert(screen !== null, "stays-until-the-app-is-up");
    // DESIGN.md: the icon is where it is from the first frame, and nothing moves as it loads.
    assert(w.state.icon === null || screen.icon === w.state.icon, "icon-never-moves");
    // DESIGN.md: up to 150 ms the page keeps what it has rather than show a placeholder.
    assert(snap.now >= 150 || !screen.showing, "nothing-shows-before-150ms");
    if (screen.percent !== null) {
      assert(screen.percent >= 0 && screen.percent <= 100, "progress-stays-in-its-bounds");
      const arrived = Number(/Loading ([\d.]+) of ([\d.]+) MB/.exec(screen.note)?.[1] ?? NaN);
      assert(arrived <= WASM.length / MIB + 0.05, "never-more-than-the-whole-download");
      assert(arrived <= (w.state.sent * CHUNK) / MIB + 0.05, "never-more-than-what-was-sent");
    }
    // A line with a length to count against only grows.
    if (screen.definite && screen.showing && w.state.width !== null) {
      assert(screen.width >= w.state.width - 0.2, "progress-never-goes-backwards");
    }
    // A download that failed says so, and says what to do about it.
    if (w.state.broken && w.calls.length === 0) {
      assert(screen.failed, "says-when-the-download-fails");
      assert(screen.why.length > 0, "says-what-failed");
      assert(screen.recoveryFits, "recovery-in-view");
    }
    assert(!screen.failed || w.state.broken, "fails-only-when-the-download-failed");
  },
});
