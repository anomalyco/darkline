// The page around the app (the loading screen, the notice, an installed copy's window bar) in the
// appearance chosen in Settings (src/appearance.rs): "light", "dark", or "" for the system's. A
// classic script in the page's head, so a choice other than the system's is there from the first
// frame. The app calls __webAppearance again when the choice changes.

(() => {
  const root = document.documentElement;
  const bars = [...document.querySelectorAll('meta[name="theme-color"]')].map((meta) => ({ meta, media: meta.media, dark: meta.media.includes("dark") }));

  globalThis.__webAppearance = (value) => {
    const chosen = value === "light" || value === "dark" ? value : "";
    if (chosen) root.dataset.appearance = chosen;
    else delete root.dataset.appearance;
    // The bar's colour is the first one whose media matches: the chosen one's always does.
    for (const { meta, media, dark } of bars) meta.media = chosen ? (dark === (chosen === "dark") ? "all" : "not all") : media;
  };

  try {
    // The touch view keeps a choice of its own (src/mobile_web.rs, whose mobileSelected this is).
    const view = new URLSearchParams(location.search).get("view");
    const touch = matchMedia("(pointer: coarse)").matches || (navigator.maxTouchPoints > 0 && Math.min(innerWidth, innerHeight) <= 1024);
    if (view === "mobile" || (view !== "desktop" && touch)) return;
    // Settings, as src/store/web.rs keeps them; a top-level key, so before any table.
    const text = localStorage.getItem(`reader-app:${new URL("./", document.baseURI).pathname}:settings:v1`) ?? "";
    const found = /^\s*appearance\s*=\s*["']([^"']*)["']/m.exec(text.split(/^\s*\[/m)[0]);
    globalThis.__webAppearance(found ? found[1] : "");
  } catch {
    // No storage: the system's.
  }
})();
