// util: the printf/printd/printx/scand family forms use, in JavaScript. No C, no format-string
// hole: widths and precisions are capped, every conversion is checked, and `%n`-style writing
// back into memory does not exist. `%,0..4` is the PDF extension that picks the grouping and
// decimal characters (0: 1,234.56 · 1: 1234.56 · 2: 1.234,56 · 3: 1234,56 · 4: 1'234.56).

const util = {};

(function () {
  const MAX_FIELD = 512;

  function group(text, separator, decimal) {
    if (text === undefined) text = "";
    let sign = "";
    let body = String(text);
    if (body.charAt(0) === "-" || body.charAt(0) === "+") {
      sign = body.charAt(0);
      body = body.substring(1);
    }
    let tail = "";
    const e = body.search(/[eE]/);
    if (e >= 0) {
      tail = body.substring(e);
      body = body.substring(0, e);
    }
    let fraction = null;
    const dot = body.indexOf(".");
    if (dot >= 0) {
      fraction = body.substring(dot + 1);
      body = body.substring(0, dot);
    }
    let grouped = "";
    if (separator) {
      for (let i = 0; i < body.length; i++) {
        if (i > 0 && (body.length - i) % 3 === 0) grouped += separator;
        grouped += body.charAt(i);
      }
    } else {
      grouped = body;
    }
    let out = sign + grouped;
    if (fraction !== null) out += (decimal || ".") + fraction;
    return out + tail;
  }

  function styles(which) {
    switch (which) {
      case "1":
        return { separator: "", decimal: "." };
      case "2":
        return { separator: ".", decimal: "," };
      case "3":
        return { separator: "", decimal: "," };
      case "4":
        return { separator: "'", decimal: "." };
      default:
        return { separator: ",", decimal: "." };
    }
  }

  function pad(text, width, zero) {
    if (!width || text.length >= width) return text;
    let x = width - text.length;
    if (zero) {
      if (text.charAt(0) === "-" || text.charAt(0) === "+" || text.charAt(0) === " ") {
        let out = text.charAt(0);
        while (x-- > 0) out += "0";
        return out + text.substring(1);
      }
      let out = "";
      while (x-- > 0) out += "0";
      return out + text;
    }
    let out = "";
    while (x-- > 0) out += " ";
    return out + text;
  }

  function digits(value, precision) {
    let text = value < 0 ? "" : String(Math.trunc(value));
    if (precision > 0) {
      while (text.length < precision) text = "0" + text;
    }
    return text;
  }

  function printf(format) {
    const args = arguments;
    let next = 1;
    const source = String(format);
    let out = "";
    let i = 0;
    while (i < source.length) {
      const c = source.charAt(i);
      if (c !== "%") {
        out += c;
        i++;
        continue;
      }
      const start = i;
      i++;
      if (source.charAt(i) === "%") {
        out += "%";
        i++;
        continue;
      }
      let which = "";
      if (source.charAt(i) === ",") {
        const d = source.charAt(i + 1);
        if (d >= "0" && d <= "4") {
          which = d;
          i += 2;
        }
      }
      let flags = "";
      while (i < source.length && "+- 0#".indexOf(source.charAt(i)) >= 0) {
        flags += source.charAt(i);
        i++;
      }
      let widthText = "";
      while (i < source.length && source.charAt(i) >= "0" && source.charAt(i) <= "9") {
        widthText += source.charAt(i);
        i++;
      }
      let precision = null;
      if (source.charAt(i) === ".") {
        i++;
        let p = "";
        while (i < source.length && source.charAt(i) >= "0" && source.charAt(i) <= "9") {
          p += source.charAt(i);
          i++;
        }
        precision = p === "" ? 0 : Math.min(parseInt(p, 10), MAX_FIELD);
      }
      if (i >= source.length) {
        out += source.substring(start);
        break;
      }
      const conversion = source.charAt(i);
      i++;
      const width = widthText === "" ? 0 : Math.min(parseInt(widthText, 10), MAX_FIELD);
      const zero = flags.indexOf("0") >= 0;
      const plus = flags.indexOf("+") >= 0;
      const space = flags.indexOf(" ") >= 0;
      const value = args[next++];
      const style = styles(which);
      let text;
      switch (conversion) {
        case "d":
        case "i": {
          let n = Number(value);
          if (n !== n) n = 0;
          n = Math.trunc(n);
          let sign = "";
          if (n < 0) {
            sign = "-";
            n = -n;
          } else if (plus) {
            sign = "+";
          } else if (space) {
            sign = " ";
          }
          text = pad(sign + group(digits(n, precision), style.separator, style.decimal), width, zero);
          break;
        }
        case "u": {
          let n = Number(value);
          if (n !== n) n = 0;
          text = pad(group(String(Math.abs(Math.trunc(n))), style.separator, style.decimal), width, zero);
          break;
        }
        case "f": {
          let n = Number(value);
          if (n !== n || !isFinite(n)) n = 0;
          const p = precision === null ? 6 : Math.min(precision, 100);
          let sign = "";
          if (n < 0) {
            sign = "-";
            n = -n;
          } else if (plus) {
            sign = "+";
          } else if (space) {
            sign = " ";
          }
          text = pad(sign + group(n.toFixed(p), style.separator, style.decimal), width, zero);
          break;
        }
        case "e":
        case "E": {
          let n = Number(value);
          if (n !== n || !isFinite(n)) n = 0;
          const p = precision === null ? 6 : Math.min(precision, 100);
          let s = n.toExponential(p);
          if (conversion === "E") s = s.toUpperCase();
          text = pad(s, width, zero);
          break;
        }
        case "g":
        case "G": {
          let n = Number(value);
          if (n !== n || !isFinite(n)) n = 0;
          const p = precision === null || precision === 0 ? 6 : Math.min(precision, 100);
          let s = n === 0 ? "0" : n.toPrecision(p);
          if (s.indexOf("e") >= 0 || s.indexOf("E") >= 0) {
            s = Number(s).toExponential(Math.max(0, p - 1));
          } else if (s.indexOf(".") >= 0) {
            s = s.replace(/0+$/, "").replace(/\.$/, "");
          }
          if (conversion === "G") s = s.toUpperCase();
          text = pad(s, width, zero);
          break;
        }
        case "x":
        case "X":
        case "o": {
          let n = Number(value);
          if (n !== n) n = 0;
          n = Math.trunc(n);
          if (n < 0) n = 4294967296 + (n % 4294967296);
          let s = n.toString(conversion === "o" ? 8 : 16);
          if (conversion === "X") s = s.toUpperCase();
          if (precision !== null && precision > s.length) {
            while (s.length < precision) s = "0" + s;
          }
          text = pad(s, width, zero);
          break;
        }
        case "s":
        case "S": {
          let s = value === undefined || value === null ? "" : String(value);
          if (precision !== null) s = s.substring(0, precision);
          text = pad(s, width, false);
          break;
        }
        case "c": {
          text = pad(String.fromCharCode(Number(value) & 0xffff), width, false);
          break;
        }
        default:
          out += source.substring(start, i);
          continue;
      }
      out += text;
    }
    return out;
  }

  const MONTHS = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
  const DAYS = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

  function two(n) {
    return n < 10 ? "0" + n : String(n);
  }

  function hour12(h) {
    return ((h + 11) % 12) + 1;
  }

  function printd() {
    const o = __namedArgs(arguments, ["cFormat", "oDate", "bXFAPicture"]);
    let fmt = o.cFormat;
    if (typeof fmt === "number") {
      const numeric = ["D:yyyymmddHHMMss", "yyyy.mm.dd HH:MM:ss", "m/d/yy h:MM:ss tt"];
      fmt = numeric[fmt] !== undefined ? numeric[fmt] : String(fmt);
    } else {
      fmt = String(fmt);
    }
    let d = o.oDate;
    if (!(d instanceof Date)) d = d === undefined || d === null ? new Date() : new Date(d);
    if (isNaN(d.getTime())) return "";
    const tokens = ["yyyy", "mmmm", "dddd", "mmm", "ddd", "yy", "mm", "dd", "HH", "hh", "MM", "ss", "tt", "m", "d", "H", "h", "M", "s", "t"];
    let out = "";
    let i = 0;
    while (i < fmt.length) {
      if (fmt.charAt(i) === "\\") {
        out += fmt.charAt(i + 1);
        i += 2;
        continue;
      }
      let matched = "";
      for (let t = 0; t < tokens.length; t++) {
        const token = tokens[t];
        if (fmt.substr(i, token.length) === token) {
          matched = token;
          break;
        }
      }
      if (matched === "") {
        out += fmt.charAt(i);
        i++;
        continue;
      }
      i += matched.length;
      switch (matched) {
        case "yyyy":
          out += String(d.getFullYear());
          break;
        case "yy":
          out += two(d.getFullYear() % 100);
          break;
        case "mmmm":
          out += MONTHS[d.getMonth()];
          break;
        case "mmm":
          out += MONTHS[d.getMonth()].substring(0, 3);
          break;
        case "mm":
          out += two(d.getMonth() + 1);
          break;
        case "m":
          out += String(d.getMonth() + 1);
          break;
        case "dddd":
          out += DAYS[d.getDay()];
          break;
        case "ddd":
          out += DAYS[d.getDay()].substring(0, 3);
          break;
        case "dd":
          out += two(d.getDate());
          break;
        case "d":
          out += String(d.getDate());
          break;
        case "HH":
          out += two(d.getHours());
          break;
        case "H":
          out += String(d.getHours());
          break;
        case "hh":
          out += two(hour12(d.getHours()));
          break;
        case "h":
          out += String(hour12(d.getHours()));
          break;
        case "MM":
          out += two(d.getMinutes());
          break;
        case "M":
          out += String(d.getMinutes());
          break;
        case "ss":
          out += two(d.getSeconds());
          break;
        case "s":
          out += String(d.getSeconds());
          break;
        case "tt":
          out += d.getHours() < 12 ? "am" : "pm";
          break;
        case "t":
          out += d.getHours() < 12 ? "a" : "p";
          break;
        default:
          break;
      }
    }
    return out;
  }

  function printx() {
    const o = __namedArgs(arguments, ["cFormat", "cSource"]);
    let mask = o.cFormat;
    if (typeof mask === "number") mask = String(mask);
    else mask = String(mask);
    const source = o.cSource === undefined || o.cSource === null ? "" : String(o.cSource);
    let out = "";
    let s = 0;
    let mode = 0; // 0 as-is, 1 upper, -1 lower
    const put = function (ch) {
      if (mode > 0) out += ch.toUpperCase();
      else if (mode < 0) out += ch.toLowerCase();
      else out += ch;
    };
    for (let i = 0; i < mask.length && s < source.length; i++) {
      const c = mask.charAt(i);
      if (c === ">") {
        mode = 1;
        continue;
      }
      if (c === "<") {
        mode = -1;
        continue;
      }
      if (c === "=") {
        mode = 0;
        continue;
      }
      if (c === "\\") {
        i++;
        put(mask.charAt(i));
        continue;
      }
      if (c === "*") {
        while (s < source.length) put(source.charAt(s++));
        break;
      }
      if (c === "?") {
        put(source.charAt(s++));
        continue;
      }
      const klass = c === "9" ? /\d/ : c === "A" ? /[A-Za-z]/ : c === "X" ? /[A-Za-z0-9]/ : c === "O" ? /[A-Za-z0-9]/ : null;
      if (klass) {
        while (s < source.length && !klass.test(source.charAt(s))) s++;
        if (s < source.length) put(source.charAt(s++));
        continue;
      }
      put(c);
    }
    return out;
  }

  function monthIndex(name) {
    const n = name.toLowerCase();
    for (let i = 0; i < MONTHS.length; i++) {
      if (MONTHS[i].toLowerCase() === n || MONTHS[i].substring(0, 3).toLowerCase() === n) return i;
    }
    return -1;
  }

  function scand() {
    const o = __namedArgs(arguments, ["cFormat", "cDate"]);
    let fmt = o.cFormat;
    if (typeof fmt === "number") {
      const numeric = ["D:yyyymmddHHMMss", "yyyy.mm.dd HH:MM:ss", "m/d/yy h:MM:ss tt"];
      fmt = numeric[fmt] !== undefined ? numeric[fmt] : String(fmt);
    } else {
      fmt = String(fmt);
    }
    const text = String(o.cDate);
    const tokens = ["yyyy", "mmmm", "dddd", "mmm", "ddd", "yy", "mm", "dd", "HH", "hh", "MM", "ss", "tt", "m", "d", "H", "h", "M", "s", "t"];
    let pattern = "^\\s*";
    const order = [];
    let i = 0;
    while (i < fmt.length) {
      if (fmt.charAt(i) === "\\") {
        const literal = fmt.charAt(i + 1);
        pattern += literal.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
        i += 2;
        continue;
      }
      let matched = "";
      for (let t = 0; t < tokens.length; t++) {
        if (fmt.substr(i, tokens[t].length) === tokens[t]) {
          matched = tokens[t];
          break;
        }
      }
      if (matched === "") {
        pattern += fmt.charAt(i).replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
        i++;
        continue;
      }
      i += matched.length;
      order.push(matched);
      switch (matched) {
        case "yyyy":
          pattern += "(\\d{4})";
          break;
        case "yy":
        case "mm":
        case "dd":
        case "HH":
        case "hh":
        case "MM":
        case "ss":
          pattern += "(\\d{1,2})";
          break;
        case "mmmm":
        case "dddd":
          pattern += "([A-Za-z]+)";
          break;
        case "mmm":
        case "ddd":
          pattern += "([A-Za-z]{3})";
          break;
        case "tt":
          pattern += "([AaPp][Mm])";
          break;
        case "t":
          pattern += "([AaPp])";
          break;
        default:
          pattern += "(\\d{1,2})";
          break;
      }
    }
    pattern += "\\s*$";
    let fields = null;
    try {
      const m = new RegExp(pattern).exec(text);
      if (m) {
        fields = m;
      }
    } catch (e) {
      fields = null;
    }
    if (!fields) {
      const guess = Date.parse(text);
      return isNaN(guess) ? null : new Date(guess);
    }
    let year = 1970;
    let month = 0;
    let day = 1;
    let hour = 0;
    let minute = 0;
    let second = 0;
    let afternoon = null;
    for (let k = 0; k < order.length; k++) {
      const token = order[k];
      const raw = fields[k + 1];
      switch (token) {
        case "yyyy":
          year = parseInt(raw, 10);
          break;
        case "yy":
          year = parseInt(raw, 10);
          year = year < 50 ? 2000 + year : year < 100 ? 1900 + year : year;
          break;
        case "mmmm":
        case "mmm": {
          const index = monthIndex(raw);
          if (index >= 0) month = index;
          break;
        }
        case "mm":
        case "m":
          month = parseInt(raw, 10) - 1;
          break;
        case "dd":
        case "d":
          day = parseInt(raw, 10);
          break;
        case "HH":
        case "H":
        case "hh":
        case "h":
          hour = parseInt(raw, 10);
          break;
        case "MM":
        case "M":
          minute = parseInt(raw, 10);
          break;
        case "ss":
        case "s":
          second = parseInt(raw, 10);
          break;
        case "tt":
        case "t":
          afternoon = raw.toLowerCase().charAt(0) === "p";
          break;
        default:
          break;
      }
    }
    if (afternoon !== null) {
      if (afternoon && hour < 12) hour += 12;
      if (!afternoon && hour === 12) hour = 0;
    }
    const d = new Date(year, month, day, hour, minute, second, 0);
    if (isNaN(d.getTime())) return null;
    return d;
  }

  function byteToChar() {
    const o = __namedArgs(arguments, ["nByte"]);
    const n = Number(o.nByte);
    if (!isFinite(n) || n < 0 || n > 255) return "";
    return String.fromCharCode(Math.trunc(n));
  }

  function charToByte() {
    const o = __namedArgs(arguments, ["cChar"]);
    const s = String(o.cChar);
    if (s.length === 0) return 0;
    return s.charCodeAt(0) & 0xff;
  }

  function crackURL() {
    const o = __namedArgs(arguments, ["cURL"]);
    const url = o.cURL === undefined || o.cURL === null ? "" : String(o.cURL);
    const out = { cScheme: "", cHost: "", nPort: 0, cPath: "", cQuery: "", cFragment: "", cUser: "", cPassword: "", cURL: url, bSecure: false };
    let rest = url;
    const scheme = rest.match(/^([A-Za-z][A-Za-z0-9+.-]*):/);
    if (scheme) {
      out.cScheme = scheme[1];
      rest = rest.substring(scheme[0].length);
    }
    out.bSecure = out.cScheme === "https";
    if (rest.substring(0, 2) === "//") {
      rest = rest.substring(2);
      let authorityEnd = rest.length;
      const slash = rest.search(/[/?#]/);
      if (slash >= 0) authorityEnd = slash;
      let authority = rest.substring(0, authorityEnd);
      rest = rest.substring(authorityEnd);
      const at = authority.lastIndexOf("@");
      if (at >= 0) {
        const userinfo = authority.substring(0, at);
        authority = authority.substring(at + 1);
        const colon = userinfo.indexOf(":");
        if (colon >= 0) {
          out.cUser = userinfo.substring(0, colon);
          out.cPassword = userinfo.substring(colon + 1);
        } else {
          out.cUser = userinfo;
        }
      }
      const portAt = authority.lastIndexOf(":");
      if (portAt >= 0 && /^\d+$/.test(authority.substring(portAt + 1))) {
        out.cHost = authority.substring(0, portAt);
        out.nPort = parseInt(authority.substring(portAt + 1), 10);
      } else {
        out.cHost = authority;
      }
      if (out.nPort === 0) out.nPort = out.bSecure ? 443 : out.cScheme === "http" ? 80 : 0;
    }
    const hash = rest.indexOf("#");
    if (hash >= 0) {
      out.cFragment = rest.substring(hash + 1);
      rest = rest.substring(0, hash);
    }
    const query = rest.indexOf("?");
    if (query >= 0) {
      out.cQuery = rest.substring(query + 1);
      rest = rest.substring(0, query);
    }
    out.cPath = rest;
    return out;
  }

  util.printf = printf;
  util.printd = printd;
  util.printx = printx;
  util.scand = scand;
  util.crackURL = crackURL;
  util.byteToChar = byteToChar;
  util.charToByte = charToByte;
  util.iconStreamFromIcon = function () { return null; };
  util.spansToXML = function () { return ""; };
  util.stringFromStream = function () { return ""; };
  util.xmlToSpans = function () { return []; };
})();