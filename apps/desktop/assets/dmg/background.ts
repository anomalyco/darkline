// Draws the installer window's background, 660×400 pt, into $OUT/background@1x.png and @2x.png
// for render.sh: warm paper (#f3eee4, matching the site and app icon, deepening gently to its
// edges), an ink-muted arrow from the app (left) to Applications (right), and the caption in
// soft ink. Finder draws the icons and their labels on top at layout.py's positions: (170, 178)
// and (490, 178), 128 pt.
//
// Finder always draws icon labels in black over a background picture, in both Light and Dark
// appearance. A light paper surface keeps those labels legible everywhere (>16:1) without
// fixed-position label chips, which miss the text whenever Finder uses a smaller icon size, a
// localised Applications name, or moved icons.
import { Resvg } from "@resvg/resvg-js"
import { join } from "node:path"

const name = process.env.NAME!, font = process.env.FONT || "", out = process.env.OUT!
const W = 660, H = 400

/** The arrow, 48 pt long and centred between the icons, in round-capped 4 pt strokes. */
const arrow = `<path d="M${W / 2 - 24} 178H${W / 2 + 22}M${W / 2 + 10} 166L${W / 2 + 22} 178L${W / 2 + 10} 190"/>`

const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="${W}" height="${H}" viewBox="0 0 ${W} ${H}">
  <defs><radialGradient id="bg" cx="50%" cy="45%" r="75%"><stop offset="0" stop-color="#f3eee4"/><stop offset="1" stop-color="#e8e1d3"/></radialGradient></defs>
  <rect width="${W}" height="${H}" fill="url(#bg)"/>
  <g fill="none" stroke="#968f83" stroke-width="4" stroke-linecap="round" stroke-linejoin="round">${arrow}</g>
  <text x="${W / 2}" y="336" text-anchor="middle" font-family="Inter, Helvetica Neue, Helvetica, Arial" font-size="13" font-weight="500" fill="#635e59">Drag ${name} to Applications</text>
</svg>`

for (const scale of [1, 2]) {
  const png = new Resvg(svg, {
    fitTo: { mode: "width", value: W * scale },
    font: { fontFiles: font ? [font] : [], loadSystemFonts: true, defaultFontFamily: font ? "Inter" : "Helvetica Neue" },
  }).render().asPng()
  await Bun.write(join(out, `background@${scale}x.png`), png)
}
