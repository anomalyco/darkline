// The constant objects a form script reads. All are frozen: a script may read display.hidden but
// a write is a TypeError, exactly as the objects a viewer installs behave.

const display = Object.freeze({ visible: 0, hidden: 1, noPrint: 2, noView: 3 });

const border = Object.freeze({ s: "solid", d: "dashed", b: "beveled", i: "inset", u: "underline" });
const Border = border;

const highlight = Object.freeze({ n: "none", i: "invert", p: "push", o: "outline" });

const position = Object.freeze({
  textOnly: 0,
  iconOnly: 1,
  iconTextV: 2,
  textIconV: 3,
  iconTextH: 4,
  textIconH: 5,
  overlay: 6,
});

const scaleHow = Object.freeze({ proportional: 0, anamorphic: 1 });
const scaleWhen = Object.freeze({ always: 0, never: 1, tooBig: 2, tooSmall: 3 });

const style = Object.freeze({ ch: "check", cr: "cross", di: "diamond", ci: "circle", st: "star", sq: "square" });

const zoomtype = Object.freeze({
  none: "NoVary",
  fitP: "FitPage",
  fitW: "FitWidth",
  fitH: "FitHeight",
  fitV: "FitVisibleWidth",
  pref: "Preferred",
  refW: "ReflowWidth",
});

const font = Object.freeze({
  Times: "Times-Roman",
  TimesB: "Times-Bold",
  TimesI: "Times-Italic",
  TimesBI: "Times-BoldItalic",
  Helv: "Helvetica",
  HelvB: "Helvetica-Bold",
  HelvI: "Helvetica-Oblique",
  HelvBI: "Helvetica-BoldOblique",
  Cour: "Courier",
  CourB: "Courier-Bold",
  CourI: "Courier-Oblique",
  CourBI: "Courier-BoldOblique",
  Symbol: "Symbol",
  ZapfD: "ZapfDingbats",
  KaGo: "HeiseiKakuGo-W5",
  KaMi: "HeiseiMin-W3",
});

const cursor = Object.freeze({
  visible: 0,
  hidden: 1,
  noPrint: 2,
  noView: 3,
  arrow: 0,
  cross: 1,
  hand: 2,
  ibeam: 3,
});

const trans = Object.freeze({
  split: 0,
  blinds: 1,
  box: 2,
  wipe: 3,
  dissolve: 4,
  glitter: 5,
  replace: 6,
  push: 7,
  cover: 8,
  uncover: 9,
  fade: 10,
});