// Legacy JavaScript the PDF form world assumes, rebuilt on a strict ES2023 engine.
//
// Every shim here is Annex B (escape/unescape, RegExp's static $1..$9, Date's getYear) or a
// portability fix for a method that rejects array-likes (Array.prototype.slice over `arguments`).
// None of them adds authority: they are string and date arithmetic.

(function () {
  const dateProto = Date.prototype;
  if (typeof dateProto.getYear !== "function") {
    // Annex B: years since 1900. Kept two-digit-correct, as old date-stamp forms expect.
    dateProto.getYear = function () {
      return this.getFullYear() - 1900;
    };
    dateProto.setYear = function (year) {
      let y = Number(year);
      if (!isFinite(y)) {
        this.setTime(NaN);
        return NaN;
      }
      y = Math.trunc(y);
      if (y >= 0 && y <= 99) y += 1900;
      this.setFullYear(y);
      return this.getTime();
    };
  }
})();

// Defined as module locals and published as globals by the embedder: a module cannot create a
// global binding itself.
const __escape = (function () {
  const hex = "0123456789ABCDEF";
  function escapeChar(ch) {
    return "%" + hex.charAt((ch >> 4) & 15) + hex.charAt(ch & 15);
  }
  const safe = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789@*_+-./";
  return function escape(value) {
    const s = String(value);
    let out = "";
    for (let i = 0; i < s.length; i++) {
      const ch = s.charCodeAt(i);
      if (safe.indexOf(s.charAt(i)) >= 0) {
        out += s.charAt(i);
      } else if (ch < 256) {
        out += escapeChar(ch);
      } else {
        out += "%u" + hex.charAt((ch >> 12) & 15) + hex.charAt((ch >> 8) & 15) + hex.charAt((ch >> 4) & 15) + hex.charAt(ch & 15);
      }
    }
    return out;
  };
})();

const __unescape = (function () {
  const hex = "0123456789abcdef";
  return function unescape(value) {
    const s = String(value);
    let out = "";
    for (let i = 0; i < s.length; i++) {
      const c = s.charAt(i);
      if (c !== "%") {
        out += c;
        continue;
      }
      if (s.charAt(i + 1) === "u" && /^[0-9a-fA-F]{4}$/.test(s.substr(i + 2, 4))) {
        out += String.fromCharCode(parseInt(s.substr(i + 2, 4), 16));
        i += 5;
      } else if (/^[0-9a-fA-F]{2}$/.test(s.substr(i + 1, 2))) {
        out += String.fromCharCode(parseInt(s.substr(i + 1, 2), 16));
        i += 2;
      } else {
        out += c;
      }
    }
    return out;
  };
})();
// RegExp's static properties (Annex B): $1..$9, $_/input, $&/lastMatch, $+/lastParen,
// $`/leftContext, $'/rightContext. The engine keeps none, and String's own methods bypass
// RegExp.prototype.exec, so both are wrapped: `exec`/`test` directly, and every String method
// that runs a regular expression against a string.
(function () {
  const state = { input: "", lastMatch: "", lastParen: "", leftContext: "", rightContext: "", groups: [] };

  function forget() {
    state.lastMatch = "";
    state.lastParen = "";
    state.leftContext = "";
    state.rightContext = "";
    state.groups = [];
  }

  function capture(match, input) {
    if (!match || match.length === undefined) {
      forget();
      return;
    }
    const whole = match[0] === undefined ? "" : String(match[0]);
    state.input = input;
    state.lastMatch = whole;
    state.groups = [];
    for (let i = 1; i < match.length; i++) {
      state.groups.push(match[i] === undefined ? "" : String(match[i]));
    }
    let last = -1;
    for (let i = match.length - 1; i >= 1; i--) {
      if (match[i] !== undefined) {
        last = i;
        break;
      }
    }
    state.lastParen = last < 0 ? "" : String(match[last]);
    let index = typeof match.index === "number" ? match.index : input.indexOf(whole);
    if (index < 0) index = 0;
    state.leftContext = input.substring(0, index);
    state.rightContext = input.substring(index + whole.length);
  }

  function define(name, read, write) {
    const descriptor = { configurable: true, enumerable: false, get: read };
    if (write) descriptor.set = write;
    Object.defineProperty(RegExp, name, descriptor);
  }

  function group(n) {
    return function () {
      return n < state.groups.length ? state.groups[n] : "";
    };
  }
  for (let i = 1; i <= 9; i++) define("$" + i, group(i - 1));
  define("input", function () { return state.input; }, function (v) { state.input = String(v); });
  define("$_", function () { return state.input; }, function (v) { state.input = String(v); });
  define("lastMatch", function () { return state.lastMatch; });
  define("$&", function () { return state.lastMatch; });
  define("lastParen", function () { return state.lastParen; });
  define("$+", function () { return state.lastParen; });
  define("leftContext", function () { return state.leftContext; });
  define("$`", function () { return state.leftContext; });
  define("rightContext", function () { return state.rightContext; });
  define("$'", function () { return state.rightContext; });

  const exec = RegExp.prototype.exec;
  RegExp.prototype.exec = function (value) {
    const result = exec.call(this, value);
    capture(result, String(value));
    return result;
  };

  const test = RegExp.prototype.test;
  RegExp.prototype.test = function (value) {
    const result = test.call(this, value);
    if (result) {
      // The instance's own lastIndex moved; run a clone once to learn the groups.
      try {
        const probe = new RegExp(this.source, this.flags);
        capture(exec.call(probe, String(value)), String(value));
      } catch (e) {
        forget();
      }
    } else {
      forget();
    }
    return result;
  };

  function probe(regex, text) {
    if (!regex || typeof regex.source !== "string") return;
    try {
      const clone = new RegExp(regex.source, regex.flags);
      capture(exec.call(clone, text), text);
    } catch (e) {
      forget();
    }
  }

  const match = String.prototype.match;
  String.prototype.match = function (regex) {
    const result = match.call(this, regex);
    probe(regex, String(this));
    return result;
  };

  const matchAll = String.prototype.matchAll;
  String.prototype.matchAll = function (regex) {
    probe(regex, String(this));
    return matchAll.call(this, regex);
  };

  const replace = String.prototype.replace;
  String.prototype.replace = function (pattern, replacement) {
    if (pattern instanceof RegExp) probe(pattern, String(this));
    return replace.call(this, pattern, replacement);
  };

  const replaceAll = String.prototype.replaceAll;
  String.prototype.replaceAll = function (pattern, replacement) {
    if (pattern instanceof RegExp) probe(pattern, String(this));
    return replaceAll.call(this, pattern, replacement);
  };

  const search = String.prototype.search;
  String.prototype.search = function (regex) {
    if (regex instanceof RegExp) probe(regex, String(this));
    return search.call(this, regex);
  };

  const split = String.prototype.split;
  String.prototype.split = function (separator, limit) {
    if (separator instanceof RegExp) probe(separator, String(this));
    return split.call(this, separator, limit);
  };
})();

// Array.prototype.slice over an array-like (`arguments`, a NodeList, a typed array): the engine
// requires a real Array. The fallback follows the specification's clamping exactly.
(function () {
  const slice = Array.prototype.slice;
  const toInteger = function (value, fallback) {
    const n = Number(value);
    if (n !== n) return fallback;
    if (n === 0 || !isFinite(n)) return n === 0 ? 0 : n > 0 ? Infinity : -Infinity;
    return Math.trunc(n);
  };
  Array.prototype.slice = function (start, end) {
    if (Array.isArray(this)) return slice.call(this, start, end);
    if (this === null || this === undefined) throw new TypeError("Array.prototype.slice called on null or undefined");
    const length = Math.max(0, Math.min(toInteger(this.length, 0), 9007199254740991));
    let from = toInteger(start, 0);
    from = from < 0 ? Math.max(length + from, 0) : Math.min(from, length);
    let to = end === undefined ? length : toInteger(end, 0);
    to = to < 0 ? Math.max(length + to, 0) : Math.min(to, length);
    const out = [];
    for (let i = from; i < to; i++) out.push(this[i]);
    return out;
  };
})();

if (typeof console !== "undefined" && typeof console.log === "function" && typeof console.println !== "function") {
  console.println = function () {
    console.log.apply(console, arguments);
  };
}

// Named-parameter dispatch for the PDF scripting API: most methods accept either positional
// arguments or a single plain object carrying named keys (e.g. `{ cQuestion, cTitle, bPassword }`,
// `{ cMsg, nIcon, nType, cTitle }`, `{ cURL, cSubmitAs }`). Arrays, Dates, RegExps, Errors and
// non-empty objects carrying none of the method's keys stay positional so calls like
// `app.alert(err)` and `this.resetForm(["a", "b"])` keep working.
function __isNamedArgs(args, keys) {
  if (args.length !== 1) return false;
  const first = args[0];
  if (first === null || typeof first !== "object" || Array.isArray(first)) return false;
  if (first instanceof Date || first instanceof RegExp || first instanceof Error) return false;
  let hasAny = false;
  for (const k in first) {
    hasAny = true;
    break;
  }
  if (!hasAny) return true;
  for (let i = 0; i < keys.length; i++) {
    if (keys[i] in first) return true;
  }
  return false;
}

function __namedArgs(args, keys) {
  if (__isNamedArgs(args, keys)) return args[0];
  const out = Object.create(null);
  for (let i = 0; i < keys.length; i++) {
    if (i < args.length) out[keys[i]] = args[i];
  }
  return out;
}