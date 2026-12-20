const ctx = event.context ?? {};
const t = ctx.table ?? {};
const series = t.series ?? t.values ?? [];
const rawHeading = t.heading || t.label || "Table";
const heading = rawHeading.length > 24 ? "Chart" : rawHeading;
const h = event.values.height ?? 120;
const wf = event.values.whatif ?? 100;
const color = event.values.color ?? 0x2f6fed;
const v0 = series[0] ?? 0;
const v1 = series[1] ?? 0;
const v2 = series[2] ?? 0;
const v3 = series[3] ?? 0;
const a0 = v0 > 0 ? v0 : 0;
const a1 = v1 > 0 ? v1 : 0;
const a2 = v2 > 0 ? v2 : 0;
const a3 = v3 > 0 ? v3 : 0;
const m1 = a0 > a1 ? a0 : a1;
const m2 = m1 > a2 ? m1 : a2;
const m3 = m2 > a3 ? m2 : a3;
const max = m3 > 0 ? m3 : 1;
const g = max > 100000 ? 0.0000001 : (max > 10000 ? 0.00001 : (max > 1000 ? 0.0001 : (max > 100 ? 0.001 : (max > 10 ? 0.01 : 0.1))));
const r1 = g * (2 - max * g);
const r2 = r1 * (2 - max * r1);
const r3 = r2 * (2 - max * r2);
const r4 = r3 * (2 - max * r3);
const r5 = r4 * (2 - max * r4);
const r6 = r5 * (2 - max * r5);
const plot = h - 24;
const unit = r6 * plot * 0.006 * wf;
const base = h;
const y0 = base - a0 * unit;
const y1 = base - a1 * unit;
const y2 = base - a2 * unit;
const y3 = base - a3 * unit;
const cx = 36;
const rh = h + 30;
const cy = (ctx.height ?? 792) > rh + 80 ? (ctx.height ?? 792) - rh - 56 : 36;
const call = {kind: "add_callout", rect: [cx, cy > 44 ? cy - 36 : cy + rh + 6, 200, 30], text: "Table: " + heading + " peak " + max + " at " + wf + "%", color: color};
const overlays = [
  {kind: "card", rect: [cx, cy, 260, rh], text: heading + " · " + (t.rows ? t.rows.length : 0) + " rows", color: color},
  {kind: "dimension", rect: [cx, cy, 260, rh], text: "Chart", color: 0x2b6cb0}
];
const recipe = {
  rect: [cx, cy, 260, rh],
  items: [
    {path: [
      ["M", 16, base], ["L", 16, y0], ["L", 64, y0], ["L", 64, base], ["Z"],
      ["M", 76, base], ["L", 76, y1], ["L", 124, y1], ["L", 124, base], ["Z"],
      ["M", 136, base], ["L", 136, y2], ["L", 184, y2], ["L", 184, base], ["Z"],
      ["M", 196, base], ["L", 196, y3], ["L", 244, y3], ["L", 244, base], ["Z"]
    ], fill: color},
    {path: [["M", 16, base], ["L", 244, base]], stroke: 0x1b1b1f, width: 1},
    {text: heading, x: 16, y: 11, size: 11, fill: 0x1b1b1f}
  ]
};
const effects = event.action === "callout"
  ? {overlays: overlays, edits: [call]}
  : {overlays: overlays, vector: recipe, edits: [call]};
return {
  controls: [
    {kind: "label", text: "Table chart · " + wf + "%"},
    {kind: "slider", id: "height", label: "Chart height", min: 60, max: 180, value: h},
    {kind: "slider", id: "whatif", label: "What-if %", min: 50, max: 150, value: wf},
    {kind: "swatches", id: "color", label: "Chart colour", colors: [0x2f6fed, 0x0f9d76, 0xd97706, 0x8b3dff], value: color},
    {kind: "button", id: "insert-chart", label: "Insert chart"},
    {kind: "button", id: "callout", label: "Add callout"}
  ],
  effects: effects
};
