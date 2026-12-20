const ctx = event.context ?? {};
const t = ctx.table ?? {};
const rawHeading = t.heading || t.label || "Table";
const heading = rawHeading.length > 24 ? "Chart" : rawHeading;
const h = event.values.height ?? 120;
const raw = event.values.whatif ?? 100;
const wf = raw - raw % 1;
const color = event.values.color ?? 0x107965;
const names = t.labels ?? [];
const ratios = t.ratios ?? [];
if (ratios.length === 0) {
  return {controls:[{kind:"label",text:"Open a page with a numeric table."}]};
}
const unit = (h - 32) * 0.0065 * wf;
const base = h;
const y0 = base - (ratios[0] ?? 0) * unit;
const y1 = base - (ratios[1] ?? 0) * unit;
const y2 = base - (ratios[2] ?? 0) * unit;
const y3 = base - (ratios[3] ?? 0) * unit;
const y4 = base - (ratios[4] ?? 0) * unit;
const cx = 36;
const rh = h + 30;
const cy = (ctx.height ?? 792) > rh + 80 ? (ctx.height ?? 792) - rh - 56 : 36;
const call = {kind: "add_callout", rect: [cx, cy + 12, 200, 30], text: "Table: " + heading + " at " + wf + "%", color: color};
const overlays = [
  {kind: "card", rect: [cx, cy, 260, rh], text: heading + " · " + (t.rows ? t.rows.length : 0) + " rows", color: color},
  {kind: "dimension", rect: [cx, cy, 260, rh], text: "Chart", color: 0x2b6cb0}
];
const recipe = {
  rect: [cx, cy, 260, rh],
  items: [
    {path: [
      ["M", 18, base], ["L", 18, y0], ["L", 48, y0], ["L", 48, base], ["Z"],
      ["M", 65, base], ["L", 65, y1], ["L", 95, y1], ["L", 95, base], ["Z"],
      ["M", 112, base], ["L", 112, y2], ["L", 142, y2], ["L", 142, base], ["Z"],
      ["M", 159, base], ["L", 159, y3], ["L", 189, y3], ["L", 189, base], ["Z"],
      ["M", 206, base], ["L", 206, y4], ["L", 236, y4], ["L", 236, base], ["Z"]
    ], fill: color},
    {path: [["M", 12, 28], ["L", 12, base], ["L", 244, base]], stroke: 0x26322e, width: 0.7},
    {text: heading + " · " + wf + "%", x: 12, y: 8, size: 10, fill: 0x15221e},
    {text: names[0] ?? "-", x: 18, y: h+5, size: 6, fill: 0x26322e},
    {text: names[1] ?? "-", x: 65, y: h+5, size: 6, fill: 0x26322e},
    {text: names[2] ?? "-", x: 112, y: h+5, size: 6, fill: 0x26322e},
    {text: names[3] ?? "-", x: 159, y: h+5, size: 6, fill: 0x26322e},
    {text: names[4] ?? "-", x: 206, y: h+5, size: 6, fill: 0x26322e}
  ]
};
const effects = event.action === "callout"
  ? {overlays: overlays, edits: [call]}
  : {overlays: overlays, vector: recipe};
return {
  controls: [
    {kind: "label", text: "Table chart · " + wf + "%"},
    {kind: "slider", id: "height", label: "Chart height", min: 60, max: 180, value: h},
    {kind: "slider", id: "whatif", label: "What-if %", min: 50, max: 150, value: wf},
    {kind: "swatches", id: "color", label: "Chart colour", colors: [0x107965, 0x2f6fed, 0xd97706, 0x8b3dff], value: color},
    {kind: "button", id: "insert-chart", label: "Preview chart"},
    {kind: "button", id: "callout", label: "Preview callout"}
  ],
  effects: effects
};
