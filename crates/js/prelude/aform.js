// The AF* form library. These functions are the de-facto standard every form generator attaches
// to /AA /F, /K, /V and /C; the semantics here follow the reference library and the PDF.js/PDFium
// behaviour where they agree. Each one reads and writes `event` (the current event object) and,
// through `doc`, the fields around it. Nothing here reaches outside the document.

const DATE_FORMATS = [
  "m/d",
  "m/d/yy",
  "mm/dd/yy",
  "mm/yy",
  "d-mmm",
  "d-mmm-yy",
  "dd-mmm-yy",
  "yy-mm-dd",
  "mmm-yy",
  "mmmm-yy",
  "mmm d, yyyy",
  "mmmm d, yyyy",
  "m/d/yy h:MM tt",
  "m/d/yy HH:MM",
];

const TIME_FORMATS = ["HH:MM", "h:MM tt", "HH:MM:ss", "h:MM:ss tt"];

function afEvent(argument) {
  return argument === undefined || argument === null ? currentEvent : argument;
}

function afAlert(message) {
  app.alert(message, 3, 0, "JavaScript");
}

function AFMergeChange(ev) {
  const event = afEvent(ev);
  if (!event) return "";
  const value = event.value === undefined || event.value === null ? "" : String(event.value);
  if (event.willCommit) return value;
  const change = event.change === undefined || event.change === null ? "" : String(event.change);
  const start = event.selStart >= 0 ? event.selStart : 0;
  const end = event.selEnd >= 0 && event.selEnd <= value.length ? event.selEnd : value.length;
  return value.substring(0, start) + change + value.substring(end);
}

function AFMakeNumber(value) {
  if (typeof value === "number") return value;
  if (typeof value !== "string") return null;
  const n = parseFloat(value.trim().replace(",", "."));
  return isNaN(n) || !isFinite(n) ? null : n;
}

function AFExtractNums(value) {
  if (typeof value === "number") return [value];
  if (typeof value !== "string" || value === "") return null;
  let s = value;
  if (s.charAt(0) === "." || s.charAt(0) === ",") s = "0" + s;
  const found = s.match(/(\d+)/g);
  return found === null ? [] : found;
}

function AFMakeArrayFromList(value) {
  if (typeof value !== "string") return value;
  return value.split(/, ?/);
}

function AFSimple(cFunction, nValue1, nValue2) {
  const a = AFMakeNumber(nValue1);
  const b = AFMakeNumber(nValue2);
  if (a === null) throw new Error("Invalid nValue1 in AFSimple");
  if (b === null) throw new Error("Invalid nValue2 in AFSimple");
  switch (String(cFunction).toUpperCase()) {
    case "AVG":
      return (a + b) / 2;
    case "SUM":
      return a + b;
    case "PRD":
      return a * b;
    case "MIN":
      return Math.min(a, b);
    case "MAX":
      return Math.max(a, b);
    default:
      throw new Error("Invalid cFunction in AFSimple");
  }
}

function AFSimple_Calculate(cFunction, cFields) {
  const event = currentEvent;
  const names = AFMakeArrayFromList(cFields);
  const list = typeof names === "string" ? [names] : names;
  const values = [];
  for (let i = 0; i < list.length; i++) {
    const name = String(list[i]);
    const field = doc.getField(name);
    if (!field) continue;
    let group = field.getArray();
    if (!group || group.length === 0) group = [field];
    for (let k = 0; k < group.length; k++) {
      const kid = group[k];
      if (!kid || kid.type === "pushbutton") continue;
      const n = AFMakeNumber(kid.value);
      values.push(n === null ? 0 : n);
    }
  }
  const fn = String(cFunction).toUpperCase();
  let result;
  if (fn === "SUM" || fn === "AVG") {
    // Neumaier-compensated summation: an invoice's many cents do not drift.
    let sum = 0;
    let compensation = 0;
    for (let i = 0; i < values.length; i++) {
      const x = values[i];
      const t = sum + x;
      compensation += Math.abs(sum) >= Math.abs(x) ? sum - t + x : x - t + sum;
      sum = t;
    }
    result = fn === "AVG" ? (values.length === 0 ? 0 : (sum + compensation) / values.length) : sum + compensation;
  } else if (fn === "PRD") {
    result = values.length === 0 ? 1 : values[0];
    for (let i = 1; i < values.length; i++) result *= values[i];
  } else if (fn === "MIN") {
    result = values.length === 0 ? 0 : values[0];
    for (let i = 1; i < values.length; i++) if (values[i] < result) result = values[i];
  } else if (fn === "MAX") {
    result = values.length === 0 ? 0 : values[0];
    for (let i = 1; i < values.length; i++) if (values[i] > result) result = values[i];
  } else {
    throw new TypeError("Invalid function in AFSimple_Calculate");
  }
  if (event) event.value = Math.round(result * 1e6) / 1e6;
}

function AFNumber_Format(nDec, sepStyle, negStyle, currStyle, strCurrency, bCurrencyPrepend, ev) {
  const event = afEvent(ev);
  const value = AFMakeNumber(event.value);
  if (value === null) {
    event.value = "";
    return;
  }
  const decimals = Math.max(0, Math.floor(Number(nDec)));
  const separator = Math.min(4, Math.max(0, Math.floor(Number(sepStyle))));
  const negative = Math.floor(Number(negStyle)) || 0;
  const currency = strCurrency === undefined || strCurrency === null ? "" : String(strCurrency);
  const prepend = bCurrencyPrepend !== false && bCurrencyPrepend !== 0 && bCurrencyPrepend !== "0";
  const isNegative = value < 0;
  const magnitude = Math.abs(value);
  const body = util.printf("%," + separator + "." + decimals + "f", magnitude);
  let text;
  if (isNegative && (negative === 2 || negative === 3)) {
    text = "(" + (prepend ? currency : "") + body + (prepend ? "" : currency) + ")";
  } else if (isNegative) {
    text = "-" + (prepend ? currency : "") + body + (prepend ? "" : currency);
  } else {
    text = (prepend ? currency : "") + body + (prepend ? "" : currency);
  }
  event.value = text;
  if ((negative === 1 || negative === 3) && event.target) {
    event.target.textColor = isNegative ? color.red : color.black;
  }
}

function AFNumber_Keystroke(nDec, sepStyle, negStyle, currStyle, strCurrency, bCurrencyPrepend, ev) {
  const event = afEvent(ev);
  const style = Math.floor(Number(sepStyle)) || 0;
  let value;
  if (event.willCommit) {
    value = event.value === undefined || event.value === null ? "" : String(event.value).trim();
  } else {
    value = AFMergeChange(event).trim();
  }
  if (value === "") return;
  const comma = style > 1;
  const decimal = comma ? "," : "\\.";
  const willCommit = !!event.willCommit;
  const pattern = willCommit
    ? new RegExp("^[+-]?(\\d+(" + decimal + "\\d*)?|" + decimal.replace("\\", "") + "\\d+)$")
    : new RegExp("^[+-]?\\d*(" + decimal + "\\d*)?$");
  if (!pattern.test(value)) {
    event.rc = false;
    if (willCommit) {
      const name = event.target ? event.target.name : "";
      afAlert("The value entered does not match the format of the field [ " + name + " ]");
    }
  } else if (willCommit && comma) {
    event.value = parseFloat(value.replace(",", "."));
  }
}

function AFPercent_Format(nDec, sepStyle, percentPrepend, ev) {
  const event = afEvent(ev);
  const decimals = Math.floor(Number(nDec));
  if (!isFinite(decimals) || decimals < 0) throw new Error("Invalid nDec value in AFPercent_Format");
  if (decimals > 512) {
    event.value = "%";
    return;
  }
  const separator = Math.min(4, Math.max(0, Math.floor(Number(sepStyle)) || 0));
  const value = AFMakeNumber(event.value);
  if (value === null) {
    event.value = "%";
    return;
  }
  const body = util.printf("%," + separator + "." + decimals + "f", value * 100);
  const prepend = percentPrepend === undefined ? false : !!percentPrepend;
  event.value = prepend ? "%" + body : body + "%";
}

function AFPercent_Keystroke(nDec, sepStyle, ev) {
  AFNumber_Keystroke(nDec, sepStyle, 0, 0, "", true, ev);
}

function AFDate_FormatEx(cFormat, ev) {
  const event = afEvent(ev);
  const format = String(cFormat);
  if (event.value === undefined || event.value === null || event.value === "") return;
  let date = util.scand(format, String(event.value));
  if (!date) {
    const parsed = Date.parse(String(event.value));
    date = isNaN(parsed) ? null : new Date(parsed);
  }
  if (date) event.value = util.printd(format, date);
}

function AFDate_Format(pdf, ev) {
  const index = Math.floor(Number(pdf));
  const format = DATE_FORMATS[index] !== undefined ? DATE_FORMATS[index] : String(pdf);
  AFDate_FormatEx(format, ev);
}

function AFDate_KeystrokeEx(cFormat, ev) {
  const event = afEvent(ev);
  if (!event.willCommit) return;
  const format = String(cFormat);
  const value = AFMergeChange(event).trim();
  if (value === "") return;
  let date = util.scand(format, value);
  if (!date) {
    const parsed = Date.parse(value);
    date = isNaN(parsed) ? null : new Date(parsed);
  }
  if (!date) {
    event.rc = false;
    const name = event.target ? event.target.name : "";
    afAlert("Invalid date / time: please ensure that the date / time exists. Field [ " + name + " ] should match format " + format);
  }
}

function AFDate_Keystroke(pdf, ev) {
  const index = Math.floor(Number(pdf));
  if (index >= 0 && index < DATE_FORMATS.length) AFDate_KeystrokeEx(DATE_FORMATS[index], ev);
}

function AFTime_Format(ptf, ev) {
  const index = Math.floor(Number(ptf));
  const format = TIME_FORMATS[index] !== undefined ? TIME_FORMATS[index] : String(ptf);
  AFDate_FormatEx(format, ev);
}

function AFTime_FormatEx(cFormat, ev) {
  AFDate_FormatEx(cFormat, ev);
}

function AFTime_Keystroke(ptf, ev) {
  const index = Math.floor(Number(ptf));
  if (index >= 0 && index < TIME_FORMATS.length) AFDate_KeystrokeEx(TIME_FORMATS[index], ev);
}

function AFTime_KeystrokeEx(cFormat, ev) {
  AFDate_KeystrokeEx(cFormat, ev);
}

function AFSpecial_Format(psf, ev) {
  const event = afEvent(ev);
  const kind = Math.floor(Number(psf));
  if (event.value === undefined || event.value === null || event.value === "") return;
  let mask;
  if (kind === 0) mask = "99999";
  else if (kind === 1) mask = "99999-9999";
  else if (kind === 2) {
    mask = util.printx("9999999999", String(event.value)).length >= 10 ? "(999) 999-9999" : "999-9999";
  } else if (kind === 3) mask = "999-99-9999";
  else return;
  event.value = util.printx(mask, String(event.value));
}

function afMaskMatches(mask, value) {
  if (value.length > mask.length) return false;
  for (let i = 0; i < value.length; i++) {
    const c = mask.charAt(i);
    const ch = value.charAt(i);
    if (c === "9") {
      if (ch < "0" || ch > "9") return false;
    } else if (c === "A") {
      if (!/[A-Za-z]/.test(ch)) return false;
    } else if (c === "X" || c === "O") {
      if (!/[A-Za-z0-9]/.test(ch)) return false;
    } else if (c !== "?" && c !== ch) {
      return false;
    }
  }
  return true;
}

function AFSpecial_KeystrokeEx(cMask, ev) {
  const event = afEvent(ev);
  const mask = String(cMask);
  const willCommit = !!event.willCommit;
  let value = willCommit ? (event.value === undefined ? "" : String(event.value)) : AFMergeChange(event);
  if (willCommit) {
    if (value.length > mask.length || !afMaskMatches(mask, value) || value.length < mask.length) {
      event.rc = false;
      afAlert('The value entered does not match the format of the field = "' + mask + '"');
      return;
    }
    event.value = value + mask.substring(value.length);
    return;
  }
  if (value.length > mask.length || !afMaskMatches(mask.substring(0, value.length), value)) {
    event.rc = false;
  }
}

function AFSpecial_Keystroke(psf, ev) {
  const event = afEvent(ev);
  const kind = Math.floor(Number(psf));
  let mask;
  if (kind === 0) mask = "99999";
  else if (kind === 1) mask = "99999-9999";
  else if (kind === 2) {
    const digits = (String(event.value === undefined ? "" : event.value).match(/\d/g) || []).length;
    const adding = event.change === undefined ? 0 : String(event.change).length;
    mask = digits + adding > 7 ? "(999) 999-9999" : "999-9999";
  } else if (kind === 3) mask = "999-99-9999";
  else return;
  AFSpecial_KeystrokeEx(mask, event);
}

function AFRange_Validate(bGreaterThan, nGreaterThan, bLessThan, nLessThan, ev) {
  const event = afEvent(ev);
  if (event.value === undefined || event.value === null || event.value === "") return;
  const value = AFMakeNumber(event.value);
  if (value === null) return;
  const above = !!bGreaterThan;
  const below = !!bLessThan;
  const low = AFMakeNumber(nGreaterThan);
  const high = AFMakeNumber(nLessThan);
  if (above && low === null) return;
  if (below && high === null) return;
  if (above && below) {
    if (value < low || value > high) {
      event.rc = false;
      afAlert("Invalid value: must be greater than or equal to " + low + " and less than or equal to " + high + ".");
    }
  } else if (above) {
    if (value < low) {
      event.rc = false;
      afAlert("Invalid value: must be greater than or equal to " + low + ".");
    }
  } else if (below) {
    if (value > high) {
      event.rc = false;
      afAlert("Invalid value: must be less than or equal to " + high + ".");
    }
  }
}

function AFParseDateEx(cString, cOrder, ev) {
  const event = afEvent(ev);
  const value = String(cString);
  const format = String(cOrder);
  let date = util.scand(format, value);
  if (!date) {
    const parsed = Date.parse(value);
    date = isNaN(parsed) ? null : new Date(parsed);
  }
  if (!date && event) event.rc = false;
  return date;
}

function AFExactMatch(rePatterns, sString) {
  const text = String(sString);
  if (rePatterns instanceof RegExp) {
    const m = text.match(rePatterns);
    return m !== null && m[0] === text;
  }
  if (rePatterns && rePatterns.length !== undefined) {
    for (let i = 0; i < rePatterns.length; i++) {
      const m = text.match(rePatterns[i]);
      if (m !== null && m[0] === text) return i + 1;
    }
    return 0;
  }
  return 0;
}

function AFDateHorizon(nYear) {
  const y = Math.floor(Number(nYear));
  if (y >= 50 && y < 100) return y + 1900;
  if (y >= 0 && y < 50) return y + 2000;
  return y;
}

function AFParseDateOrder(cFormat) {
  const format = String(cFormat);
  let order = "";
  for (let i = 0; i < format.length; i++) {
    if (format.charAt(i) === "\\") {
      i++;
      continue;
    }
    const c = format.charAt(i).toLowerCase();
    if ((c === "m" || c === "d" || c === "y") && order.indexOf(c) < 0) order += c;
  }
  const letters = ["m", "d", "y"];
  for (let i = 0; i < letters.length; i++) if (order.indexOf(letters[i]) < 0) order += letters[i];
  return order;
}

function AFParseTime(value, date) {
  if (value === undefined || value === null || value === "") return date === undefined ? new Date() : date;
  const nums = AFExtractNums(String(value));
  if (!nums || (nums.length !== 2 && nums.length !== 3)) return null;
  const base = date === undefined || date === null ? new Date() : new Date(date.getTime());
  let hour = parseInt(nums[0], 10);
  const minute = parseInt(nums[1], 10);
  const second = nums.length === 3 ? parseInt(nums[2], 10) : 0;
  const lower = String(value).toLowerCase();
  if (lower.indexOf("pm") >= 0 && hour < 12) hour += 12;
  if (lower.indexOf("am") >= 0 && hour >= 12) hour -= 12;
  base.setHours(hour, minute, second, 0);
  if (base.getHours() !== hour || base.getMinutes() !== minute || base.getSeconds() !== second) return null;
  return base;
}

function eMailValidate(value) {
  return /^[A-Za-z0-9.!#$%&'*+/=?^_\x60{|}~-]+@[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?(?:\.[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?)*$/.test(String(value));
}