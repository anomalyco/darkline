// The first visit's notice (index.html's #notice): the app runs only in this browser and never
// uploads a document. A classic script in the page's head, not a module, so it runs before the
// first frame: a visit after the notice was dismissed never draws it, and a first visit draws it
// at once over the loading screen, then keeps the same card in the same place over the app once
// Rune's first frame is on screen, until it is dismissed.

(() => {
  // DESIGN.md: leaving may fade, a dialog in about .15 s.
  const FADE_MS = 150;

  let storage = null;
  let key = "";
  try {
    storage = globalThis.localStorage;
    // Beside the app's own entries (src/store/web.rs: `reader-app:<scope>:`).
    key = `reader-app:${new URL("./", document.baseURI).pathname}:notice:v1`;
    if (storage.getItem(key) !== null) return;
  } catch {
    // No storage (blocked, or a private window that refuses it): the notice shows on each visit
    // and dismissing it lasts for this one.
    storage = null;
  }

  const root = document.documentElement;
  root.classList.add("notice");

  let notice = null;
  let status = null;
  let button = null;
  let ready = false;
  let gone = false;

  function focusables() {
    return notice ? [...notice.querySelectorAll("a[href], button")] : [];
  }

  // On the window and capturing, so it comes before anything of the app's, whatever has focus.
  function onKey(event) {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      leave(true);
    } else if (event.key === "Tab") {
      // The keyboard stays in the card while it is up.
      const items = focusables();
      if (items.length === 0) return;
      event.preventDefault();
      event.stopPropagation();
      const at = items.indexOf(document.activeElement);
      const next = at === -1 ? 0 : (at + (event.shiftKey ? items.length - 1 : 1)) % items.length;
      items[next].focus();
    }
  }

  function present() {
    ready = true;
    if (!notice) return;
    notice.classList.add("ready");
    status.textContent = "Ready";
    if (!notice.contains(document.activeElement)) button.focus({ preventScroll: true, focusVisible: false });
  }

  /** Takes the notice away: dismissed (remembered), or because the page couldn't start, whose
   *  reason the loading screen under it has to show (not remembered). */
  function leave(remember) {
    if (gone) return;
    gone = true;
    removeEventListener("keydown", onKey, true);
    if (remember && storage !== null) {
      try {
        storage.setItem(key, "1");
      } catch {
        // Full or refused: it shows again next time, which is all that is lost.
      }
    }
    if (!notice) {
      root.classList.remove("notice");
      return;
    }
    notice.classList.add("leaving");
    setTimeout(() => {
      notice.remove();
      root.classList.remove("notice");
    }, FADE_MS + 50);
    // The keyboard goes back to the app: Rune's canvas once it is up.
    const canvas = ready ? document.querySelector("canvas[data-rune-canvas]") : null;
    if (canvas) canvas.focus({ preventScroll: true });
    else if (notice.contains(document.activeElement)) document.activeElement.blur();
  }

  function wire() {
    notice = document.getElementById("notice");
    status = document.getElementById("notice-status");
    button = document.getElementById("notice-go");
    if (!notice || !status || !button) return;
    button.addEventListener("click", () => leave(true));
    notice.addEventListener("click", (event) => {
      if (event.target === notice) leave(true);
    });
    // The loading screen's line (boot.js) says how the start is going; the card repeats it.
    const note = document.getElementById("note");
    if (note) {
      new MutationObserver(() => {
        if (!ready) status.textContent = note.textContent;
      }).observe(note, { childList: true, characterData: true, subtree: true });
    }
    const boot = document.getElementById("boot");
    if (boot) {
      new MutationObserver(() => {
        if (boot.classList.contains("failed")) leave(false);
      }).observe(boot, { attributes: true, attributeFilter: ["class"] });
    }
    if (ready) present();
    else button.focus({ preventScroll: true, focusVisible: false });
  }

  addEventListener("keydown", onKey, true);
  addEventListener("runepresent", present, { once: true });
  document.addEventListener("DOMContentLoaded", wire, { once: true });
})();