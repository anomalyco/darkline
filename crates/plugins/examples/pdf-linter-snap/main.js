const ctx = event.context ?? {};
const q = ctx.query ?? {};
const issues = q.issues ?? [];
const action = event.action;
const sens = event.values.sensitivity ?? 0.75;
const pick = event.values.issue ?? 0;
const last = issues.length > 0 ? issues.length - 1 : 0;
const floor = pick < 0 ? 0 : pick - pick % 1;
const idx = floor > last ? last : floor;
const issue = issues.length > 0 ? issues[idx] : null;
const rect = issue ? issue.rect : [0, 0, 1, 1];
const x = rect[0];
const y = rect[1];
const rw = rect[2];
const rh = rect[3];
const w = ctx.width ?? 612;
const h = ctx.height ?? 792;
const flagged = issues.length > 0 && rw * rh >= (1 - sens) * w * h * 0.002;
const msg = issue && issue.message ? issue.message : "No issues on this page";
const px = event.values.cursorX ?? (x + rw * 0.5);
const py = event.values.cursorY ?? (y + rh * 0.5);
const dimsOn = (event.values.dimensions ?? 1) !== 0;
const verts = q.vertices ?? [];
const vx0 = verts.length > 0 ? verts[0][0] : x;
const vy0 = verts.length > 0 ? verts[0][1] : y;
const sx = event.values.cursorX ?? x;
const sy = event.values.cursorY ?? y;
const ox = action === "origin" ? sx : event.storage.ox ? +event.storage.ox : vx0;
const oy = action === "origin" ? sy : event.storage.oy ? +event.storage.oy : vy0;
const cw = w - x < 160 ? (w - x > 1 ? w - x : 1) : 160;
const callY = y + rh + 34 > h ? (y > 34 ? y - 34 : 0) : y + rh + 4;
const dim = {kind: "dimension", rect: [px > ox ? ox : px, py > oy ? oy : py, px > ox ? px - ox : ox - px, py > oy ? py - oy : oy - py], text: "Snap", color: 0x2b6cb0};
const squiggle = {kind: "squiggle", rect: [x, y, rw, rh], color: flagged ? 0xe63946 : 0xb8bcc4};
const card = {kind: "card", rect: [x, y + 28 > h ? (y > 28 ? y - 28 : 0) : y, cw, 28], text: msg, color: flagged ? 0xe63946 : 0x8a8f98};
const cross = {kind: "crosshair", rect: [px - 8, py - 8, 16, 16], text: "Snap", color: 0x1b1b1f};
const overlays = dimsOn ? [dim, squiggle, card, cross] : [squiggle, card, cross];
const mark = {kind: "add_highlight", rect: [x, y, rw, rh], color: 0xffe066};
const callout = {kind: "add_callout", rect: [x, callY, cw, 30], text: "Lint: " + msg, color: 0xe63946};
const fixes = issue ? [mark, callout] : [];
const effects = {overlays: overlays, edits: fixes};
return {
  controls: [
    {kind: "label", text: "Page " + (ctx.page ?? 1) + " of " + (event.document ? event.document.pages : 1) + " · " + (issues.length === 1 ? "1 issue" : issues.length + " issues") + (flagged ? " · flagged" : "")},
    {kind: "label", text: msg},
    {kind: "slider", id: "sensitivity", label: "Sensitivity", min: 0, max: 1, value: sens},
    {kind: "slider", id: "issue", label: "Issue", min: 0, max: last > 0 ? last : 1, value: idx},
    {kind: "toggle", id: "dimensions", label: "Dimensions", value: dimsOn},
    {kind: "button", id: "fix", label: "Fix issue"},
    {kind: "button", id: "origin", label: "Set origin"},
    {kind: "button", id: "reset", label: "Reset origin"}
  ],
  storage: action === "origin" ? {ox: "" + sx, oy: "" + sy} : action === "reset" ? {ox: "", oy: ""} : null,
  effects: effects
};
