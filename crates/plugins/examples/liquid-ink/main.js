const ink = event.values.ink ?? 1;
const color = event.values.color ?? 0xe63946;
const gloss = event.values.gloss ?? 0.72;
const drip = event.values.drip ?? 0.58;
const width = event.values.width ?? 7;
const liquid = ink !== 0;
return {
  controls: [
    { kind: "toggle", id: "ink", label: "Liquid ink", value: liquid },
    { kind: "swatches", id: "color", label: "Ink colour", colors: [0xe63946, 0x7ed957, 0x2f6fed, 0x8b3dff, 0xf2b705, 0x1b1b1f], value: color },
    { kind: "slider", id: "width", label: "Width", min: 2, max: 16, value: width },
    { kind: "slider", id: "gloss", label: "Gloss", min: 0, max: 1, value: gloss },
    { kind: "slider", id: "drip", label: "Drips", min: 0, max: 1, value: drip }
  ],
  canvas: {
    color: color,
    radius: width,
    gloss: liquid ? gloss : 0,
    drip: liquid ? drip : 0
  },
  edit: "signature"
};
