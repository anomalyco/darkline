const ctx = event.context ?? {};
const doc = event.document ?? {};
const q = ctx.query ?? {};
const issues = q.issues ?? [];
const action = event.action;
const rawSens = event.values.sensitivity ?? 0.75;
const sens = rawSens < 0 ? 0 : (rawSens > 1 ? 1 : rawSens);
const rawPick = event.values.issue ?? 0;
const last = issues.length > 0 ? issues.length - 1 : 0;
const p0 = rawPick < 0 ? 0 : rawPick;
const p1 = p0 - p0 % 1;
const idx = p1 > last ? last : p1;
const issue = issues.length > 0 ? issues[idx] : null;
const rect = issue ? issue.rect : [0, 0, 1, 1];
const x = rect[0];
const y = rect[1];
const rw = rect[2];
const rh = rect[3];
const w0 = ctx.width ?? doc.width ?? 0;
const h0 = ctx.height ?? doc.height ?? 0;
const w = w0 > 0 ? w0 : 612;
const h = h0 > 0 ? h0 : 792;
const flagged = issues.length > 0 && rw * rh >= (1 - sens) * 4000;
const msg = issue && issue.message ? issue.message : "No issues on this page";
const cx = x + rw * 0.5;
const cy = y + rh * 0.5;
const px = action === "snap" ? cx : (event.values.cursorX ?? cx);
const py = action === "snap" ? cy : (event.values.cursorY ?? cy);
const dimsOn = (event.values.dimensions ?? 1) !== 0;
const anchor = ctx.anchor && ctx.anchor.page ? ctx.anchor.page : null;
const verts = q.vertices ?? [];
const vx0 = verts.length > 0 ? verts[0][0] : x;
const vy0 = verts.length > 0 ? verts[0][1] : y;
const remaining = w - x;
const cw = remaining < 160 ? (remaining > 1 ? remaining : 1) : 160;
const callY = y + rh + 34 > h ? (y > 34 ? y - 34 : 0) : y + rh + 4;
const dim = {kind: "dimension", rect: [px > vx0 ? vx0 : px, py > vy0 ? vy0 : py, px > vx0 ? px - vx0 : vx0 - px, py > vy0 ? py - vy0 : vy0 - py], text: "Snap", color: 0x2b6cb0};
const squiggle = {kind: "squiggle", rect: [x, y, rw, rh], color: flagged ? 0xe63946 : 0xb8bcc4};
const card = {kind: "card", rect: [x, y + 28 > h ? (y > 28 ? y - 28 : 0) : y, cw, 28], text: msg, color: flagged ? 0xe63946 : 0x8a8f98};
const cross = {kind: "crosshair", rect: [px - 8, py - 8, 16, 16], text: "Snap", color: 0x1b1b1f};
const overlays = dimsOn ? [dim, squiggle, card, cross] : [squiggle, card, cross];
const mark = {kind: "add_highlight", rect: [x, y, rw, rh], color: 0xffe066};
const callout = {kind: "add_callout", rect: [x, callY, cw, 30], text: "Lint: " + msg, color: 0xe63946};
const fixes = issue ? [mark, callout] : [];
const effects = action === "highlight" && issue
  ? {overlays: overlays, edits: [mark]}
  : action === "snap"
  ? {overlays: overlays, edits: fixes, navigate: anchor}
  : {overlays: overlays, edits: fixes};
return {
  controls: [
    {kind: "label", text: "Page " + (ctx.page ?? doc.page ?? 1) + " of " + (doc.pages ?? 1) + " · " + (issues.length === 1 ? "1 issue" : issues.length + " issues") + (flagged ? " · flagged" : "")},
    {kind: "label", text: msg},
    {kind: "slider", id: "sensitivity", label: "Sensitivity", min: 0, max: 1, value: sens},
    {kind: "slider", id: "issue", label: "Issue", min: 0, max: last > 0 ? last : 1, value: idx},
    {kind: "toggle", id: "dimensions", label: "Dimensions", value: dimsOn},
    {kind: "button", id: "fix", label: "Fix issue"},
    {kind: "button", id: "highlight", label: "Highlight issue"},
    {kind: "button", id: "snap", label: "Snap to issue"}
  ],
  effects: effects
};
