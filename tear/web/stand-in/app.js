// Stands in for app.js, the module wasm-bindgen writes beside the wasm in a real build
// (scripts/web.sh), while tear drives the loading screen beside it (../boot.system.ts). It keeps
// the two things the screen depends on and nothing else:
//   - a default `init({ module_or_path })` that takes the download and starts the app, and
//   - Rune's `runepresent` on its canvas at the first frame it puts on screen.
// The download it is handed is instantiated for real, so the screen's Response — its type, its
// stream, the bytes it counted on the way past — has to be a module a browser accepts.

/** What the page has seen of the app, for tear to read in `observe`. */
globalThis.__standIn = { started: false, presented: false };

export default async function init(options) {
  globalThis.__standIn = { started: true, presented: false };
  const source = options?.module_or_path ?? options;
  const wasm =
    source instanceof Response
      ? await WebAssembly.instantiateStreaming(source)
      : await WebAssembly.instantiate(source instanceof ArrayBuffer ? source : await source);
  // Rune's canvas: the page's, not the loading screen's, and under it.
  const canvas = document.createElement("canvas");
  canvas.style.cssText = "position:fixed;inset:0;width:100%;height:100%";
  document.body.append(canvas);
  // A frame is drawn on the next one, as Rune's first is.
  requestAnimationFrame(() => {
    globalThis.__standIn = { started: true, presented: true };
    canvas.dispatchEvent(new CustomEvent("runepresent", { bubbles: true }));
  });
  return wasm.instance.exports;
}
