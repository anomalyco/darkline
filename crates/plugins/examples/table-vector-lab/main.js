const ctx = event.context ?? {};
const t = ctx.table ?? {};
const vals = t.values ?? [];
const h = event.values.height ?? 120;
const gap = event.values.gap ?? 12;
const color = event.values.color ?? 0x2f6fed;
const calloutOn = (event.values.callout ?? 1) !== 0;
const v0 = vals[0] ?? 0;
const v1 = vals[1] ?? 0;
const v2 = vals[2] ?? 0;
const v3 = vals[3] ?? 0;
const a0 = v0 > 0 ? v0 : 0;
const a1 = v1 > 0 ? v1 : 0;
const a2 = v2 > 0 ? v2 : 0;
const a3 = v3 > 0 ? v3 : 0;
const m1 = a0 > a1 ? a0 : a1;
const m2 = m1 > a2 ? m1 : a2;
const m3 = m2 > a3 ? m2 : a3;
const max = m3 > 0 ? m3 : 1;
const f = max > 100000 ? 0.0000001 : (max > 10000 ? 0.00001 : (max > 1000 ? 0.0001 : (max > 100 ? 0.001 : (max > 10 ? 0.01 : 0.1))));
const plot = h - 24;
const bw = (228 - gap * 3) * 0.25;
const step = bw + gap;
const base = h;
const y0 = base - (a0 > 0 ? a0 * f * plot + 2 : 0);
const y1 = base - (a1 > 0 ? a1 * f * plot + 2 : 0);
const y2 = base - (a2 > 0 ? a2 * f * plot + 2 : 0);
const y3 = base - (a3 > 0 ? a3 * f * plot + 2 : 0);
const x1 = 16 + step;
const x2 = x1 + step;
const x3 = x2 + step;
const cx = 36;
const rh = h + 30;
const cy = (ctx.height ?? 792) > rh + 80 ? (ctx.height ?? 792) - rh - 56 : 36;
const label = t.label || "Table";
const call = {kind: "add_callout", rect: [cx, cy > 44 ? cy - 36 : cy + rh + 6, 200, 30], text: "Table: " + label + " peak " + max, color: color};
const overlays = [
  {kind: "card", rect: [cx, cy, 260, rh], text: label + " · " + (t.rows ? t.rows.length : 0) + " rows", color: color},
  {kind: "dimension", rect: [cx, cy, 260, rh], text: "Chart", color: 0x2b6cb0}
];
const recipe = {
  rect: [cx, cy, 260, rh],
  items: [
    {path: [
      ["M", 16, base], ["L", 16, y0], ["L", 16 + bw, y0], ["L", 16 + bw, base], ["Z"],
      ["M", x1, base], ["L", x1, y1], ["L", x1 + bw, y1], ["L", x1 + bw, base], ["Z"],
      ["M", x2, base], ["L", x2, y2], ["L", x2 + bw, y2], ["L", x2 + bw, base], ["Z"],
      ["M", x3, base], ["L", x3, y3], ["L", x3 + bw, y3], ["L", x3 + bw, base], ["Z"]
    ], fill: color},
    {path: [["M", 16, base], ["L", 244, base]], stroke: 0x1b1b1f, width: 1},
    {text: "Chart", x: 16, y: 11, size: 11, fill: 0x1b1b1f}
  ]
};
const effects = event.action === "callout"
  ? {overlays: overlays, edits: [call]}
  : calloutOn
  ? {overlays: overlays, vector: recipe, edits: [call]}
  : {overlays: overlays, vector: recipe};
return {
  controls: [
    {kind: "label", text: "Table chart"},
    {kind: "slider", id: "height", label: "Chart height", min: 60, max: 180, value: h},
    {kind: "slider", id: "gap", label: "Bar gap", min: 4, max: 24, value: gap},
    {kind: "swatches", id: "color", label: "Chart colour", colors: [0x2f6fed, 0x0f9d76, 0xd97706, 0x8b3dff], value: color},
    {kind: "toggle", id: "include-callout", label: "Include callout", value: calloutOn},
    {kind: "button", id: "insert-chart", label: "Insert chart"},
    {kind: "button", id: "callout", label: "Add callout"}
  ],
  effects: effects
};
