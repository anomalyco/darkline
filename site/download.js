// Puts the visitor's platform first and makes its usual download the hero's button, with the copy
// buttons for the install commands. The page is complete without it: every download is a link.
(async () => {
  const ua = navigator.userAgent;
  const hint = navigator.userAgentData;
  const platform = (hint && hint.platform) || navigator.platform || "";
  const phone = /iPhone|iPad|iPod|Android/i.test(ua) || (hint && hint.mobile);
  const os = phone ? null
    : /Mac/i.test(platform) ? "mac"
    : /Win/i.test(platform) ? "windows"
    : /Linux|X11|CrOS/i.test(platform) ? "linux"
    : null;
  let arch = /aarch64|arm64/i.test(ua) ? "arm64" : "x64";
  if (hint && hint.getHighEntropyValues) {
    try {
      const v = await hint.getHighEntropyValues(["architecture"]);
      if (v.architecture === "arm") arch = "arm64";
    } catch {}
  }
  const names = { mac: "macOS", windows: "Windows", linux: "Linux" };
  if (os) {
    const card = document.getElementById(os);
    card.parentNode.prepend(card);
    card.classList.add("you");
    const links = [...card.querySelectorAll("a[data-primary]")];
    const link = links.find((a) => !a.dataset.arch || a.dataset.arch === arch) || links[0];
    const button = document.getElementById("primary");
    const build = button.dataset.build;
    button.href = link.href;
    document.getElementById("primary-label").textContent = "Download for " + names[os];
    const glyph = document.getElementById("primary-os");
    glyph.querySelector("use").setAttribute("href", "#i-" + os);
    glyph.removeAttribute("hidden");
    document.getElementById("primary-detail").textContent =
      [link.dataset.primary, link.dataset.size, build && "Build " + build].filter(Boolean).join(" · ");
  }
  if (!navigator.clipboard) return;
  for (const button of document.querySelectorAll(".copy")) {
    const label = button.querySelector("span");
    button.hidden = false;
    button.addEventListener("click", async () => {
      await navigator.clipboard.writeText(button.parentNode.querySelector("code").textContent);
      button.classList.add("done");
      label.textContent = "Copied!";
      clearTimeout(button.timer);
      button.timer = setTimeout(() => {
        button.classList.remove("done");
        label.textContent = "Copy";
      }, 1600);
    });
  }
})();