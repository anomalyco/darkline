//! Tolerant, linear-time text decoding and XHTML/XML sanitization before parsing with `roxmltree`.
//!
//! The sanitizer never resolves external entities, strips DOCTYPE declarations and processing
//! instructions, removes scripts, and emits well-formed, namespace-balanced markup with bounded
//! element depth, attribute counts, and output size.

use crate::budget::{Budget, CancelFn, Limits};
use crate::error::{Error, Result};

/// Attributes that must always be available on the root element.
const ROOT_NS: [(&str, &str); 4] = [
    ("xmlns:epub", "http://www.idpf.org/2007/ops"),
    ("xmlns:ops", "http://www.idpf.org/2007/ops"),
    ("xmlns:xlink", "http://www.w3.org/1999/xlink"),
    ("xmlns:svg", "http://www.w3.org/2000/svg"),
];

const WRAP_OPEN: &str = concat!(
    "<html xmlns=\"http://www.w3.org/1999/xhtml\"",
    " xmlns:epub=\"http://www.idpf.org/2007/ops\"",
    " xmlns:ops=\"http://www.idpf.org/2007/ops\"",
    " xmlns:xlink=\"http://www.w3.org/1999/xlink\"",
    " xmlns:svg=\"http://www.w3.org/2000/svg\">"
);
const WRAP_CLOSE: &str = "</html>";

// ---------------------------------------------------------------------------
// Text decoding
// ---------------------------------------------------------------------------

/// Decode raw resource bytes into valid UTF-8 XML text.
///
/// Handles UTF-8/UTF-16 byte order marks, BOM-less UTF-16, strict UTF-8, and a
/// Windows-1252 fallback. Leading BOMs are removed and illegal XML 1.0 characters
/// are replaced with U+FFFD.
pub fn decode_text(bytes: &[u8]) -> String {
    let decoded = if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        decode_utf8_or_1252(&bytes[3..])
    } else if bytes.starts_with(&[0xFE, 0xFF]) {
        decode_utf16(&bytes[2..], true)
    } else if bytes.starts_with(&[0xFF, 0xFE]) {
        decode_utf16(&bytes[2..], false)
    } else if let Some(big_endian) = detect_utf16(bytes) {
        decode_utf16(bytes, big_endian)
    } else {
        decode_utf8_or_1252(bytes)
    };
    clean_xml_chars(&decoded)
}

fn decode_utf8_or_1252(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_owned(),
        Err(_) => decode_windows_1252(bytes),
    }
}

fn detect_utf16(bytes: &[u8]) -> Option<bool> {
    if bytes.len() < 4 {
        return None;
    }
    let n = bytes.len().min(8) & !1;
    let mut be = true;
    let mut le = true;
    for (idx, &b) in bytes[..n].iter().enumerate() {
        if idx % 2 == 0 {
            if b != 0 {
                be = false;
            } else {
                le = false;
            }
        } else if b == 0 {
            be = false;
        } else {
            le = false;
        }
    }
    if be && bytes[0] == 0 {
        Some(true)
    } else if le && bytes[0] != 0 {
        Some(false)
    } else {
        None
    }
}

fn decode_utf16(bytes: &[u8], big_endian: bool) -> String {
    let mut units = Vec::with_capacity(bytes.len() / 2);
    let mut i = 0usize;
    while i + 1 < bytes.len() {
        let unit = if big_endian {
            u16::from(bytes[i]) << 8 | u16::from(bytes[i + 1])
        } else {
            u16::from(bytes[i + 1]) << 8 | u16::from(bytes[i])
        };
        units.push(unit);
        i += 2;
    }
    let mut s = String::from_utf16_lossy(&units);
    if i < bytes.len() {
        s.push('\u{FFFD}');
    }
    s
}

fn decode_windows_1252(bytes: &[u8]) -> String {
    const TABLE: [u32; 32] = [
        0x20AC, 0x0081, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160,
        0x2039, 0x0152, 0x008D, 0x017D, 0x008F, 0x0090, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022,
        0x2013, 0x2014, 0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0x009D, 0x017E, 0x0178,
    ];
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        let cp = if b < 0x80 {
            u32::from(b)
        } else if b < 0xA0 {
            TABLE[usize::from(b - 0x80)]
        } else {
            u32::from(b)
        };
        if let Some(c) = char::from_u32(cp) {
            out.push(c);
        }
    }
    out
}

fn clean_xml_chars(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for c in input.trim_start_matches('\u{FEFF}').chars() {
        if is_illegal_xml_char(c) {
            out.push('\u{FFFD}');
        } else {
            out.push(c);
        }
    }
    out
}

fn is_illegal_xml_char(c: char) -> bool {
    matches!(
        c,
        '\u{0000}'..='\u{0008}' | '\u{000B}' | '\u{000C}' | '\u{000E}'..='\u{001F}' | '\u{FFFE}' | '\u{FFFF}'
    )
}

// ---------------------------------------------------------------------------
// Output accounting
// ---------------------------------------------------------------------------

struct Out<'a> {
    buf: String,
    budget: Budget<'a>,
}

impl<'a> Out<'a> {
    fn new(limits: &Limits, cap: u64, cancel: Option<CancelFn<'a>>) -> Self {
        Self {
            buf: String::new(),
            budget: Budget::with_cap(limits, cap, cancel),
        }
    }
}

trait Sink {
    fn put(&mut self, s: &str) -> Result<()>;
    fn checkpoint(&mut self) -> Result<()> {
        Ok(())
    }
}

impl Sink for Out<'_> {
    fn put(&mut self, s: &str) -> Result<()> {
        self.budget.charge_bytes(s.len() as u64)?;
        self.buf.push_str(s);
        Ok(())
    }

    fn checkpoint(&mut self) -> Result<()> {
        self.budget.tick_op()?;
        self.budget.check_cancel()
    }
}

struct BoundedBuf<'a> {
    buf: String,
    limit: usize,
    cancel: Option<CancelFn<'a>>,
}

impl<'a> BoundedBuf<'a> {
    fn new(limit: usize, cancel: Option<CancelFn<'a>>) -> Self {
        Self {
            buf: String::new(),
            limit,
            cancel,
        }
    }
}

impl Sink for BoundedBuf<'_> {
    fn put(&mut self, s: &str) -> Result<()> {
        if self.buf.len().saturating_add(s.len()) > self.limit {
            return Err(Error::limit("attribute value exceeds output limit"));
        }
        self.buf.push_str(s);
        Ok(())
    }

    fn checkpoint(&mut self) -> Result<()> {
        if let Some(f) = self.cancel
            && f()
        {
            return Err(Error::Cancelled);
        }
        Ok(())
    }
}

fn output_cap(limits: &Limits) -> u64 {
    limits.max_xhtml_bytes.saturating_mul(2).max(65_536)
}

// ---------------------------------------------------------------------------
// Entity decoding and escaping
// ---------------------------------------------------------------------------

enum Entity {
    Named(&'static str),
    Num(char),
}

fn numeric_char(value: u32) -> char {
    match char::from_u32(value) {
        Some(c) if !is_illegal_xml_char(c) => c,
        _ => '\u{FFFD}',
    }
}

fn try_decode_entity(input: &str, amp: usize) -> Option<(usize, Entity)> {
    let b = input.as_bytes();
    let mut i = amp + 1;
    if i >= b.len() {
        return None;
    }
    if b[i] == b'#' {
        i += 1;
        if i >= b.len() {
            return None;
        }
        let (hex, digits_start) = if b[i] == b'x' || b[i] == b'X' {
            (true, i + 1)
        } else {
            (false, i)
        };
        i = digits_start;
        let radix = if hex { 16u32 } else { 10u32 };
        let mut value: u32 = 0;
        let mut overflow = false;
        let mut digits = 0usize;
        while i < b.len() {
            let d = b[i];
            let digit = match d {
                b'0'..=b'9' => Some(u32::from(d - b'0')),
                b'a'..=b'f' if hex => Some(u32::from(d - b'a') + 10),
                b'A'..=b'F' if hex => Some(u32::from(d - b'A') + 10),
                _ => None,
            };
            let Some(v) = digit else { break };
            digits += 1;
            if digits > 8 {
                overflow = true;
            } else {
                match value.checked_mul(radix).and_then(|x| x.checked_add(v)) {
                    Some(next) => value = next,
                    None => overflow = true,
                }
            }
            i += 1;
        }
        if digits == 0 || i >= b.len() || b[i] != b';' {
            return None;
        }
        let c = if overflow {
            '\u{FFFD}'
        } else {
            numeric_char(value)
        };
        Some((i + 1, Entity::Num(c)))
    } else {
        let name_start = i;
        while i < b.len() && i - name_start < 32 && b[i].is_ascii_alphanumeric() {
            i += 1;
        }
        if i >= b.len() || b[i] != b';' || i == name_start {
            return None;
        }
        let name = &input[name_start..i];
        lookup_entity(name).map(|s| (i + 1, Entity::Named(s)))
    }
}

fn push_escaped_char<S: Sink>(sink: &mut S, c: char, attr: bool) -> Result<()> {
    match c {
        '&' => sink.put("&amp;"),
        '<' => sink.put("&lt;"),
        '>' => sink.put("&gt;"),
        '"' if attr => sink.put("&quot;"),
        _ => {
            let mut buf = [0u8; 4];
            sink.put(c.encode_utf8(&mut buf))
        }
    }
}

fn write_escaped<S: Sink>(sink: &mut S, input: &str, attr: bool) -> Result<()> {
    let bytes = input.as_bytes();
    let mut i = 0usize;
    let mut run = 0usize;
    while i < bytes.len() {
        if i != 0 && (i & 0x1FFF) == 0 {
            sink.checkpoint()?;
        }
        let b = bytes[i];
        if b == b'&' {
            if run < i {
                sink.put(&input[run..i])?;
            }
            if let Some((end, ent)) = try_decode_entity(input, i) {
                match ent {
                    Entity::Named(s) => {
                        for c in s.chars() {
                            push_escaped_char(sink, c, attr)?;
                        }
                    }
                    Entity::Num(c) => push_escaped_char(sink, c, attr)?,
                }
                i = end;
            } else {
                sink.put("&amp;")?;
                i += 1;
            }
            run = i;
            continue;
        }
        if b == b'<' || b == b'>' || (attr && b == b'"') {
            if run < i {
                sink.put(&input[run..i])?;
            }
            let escaped = match b {
                b'<' => "&lt;",
                b'>' => "&gt;",
                _ => "&quot;",
            };
            sink.put(escaped)?;
            i += 1;
            run = i;
            continue;
        }
        i += 1;
    }
    if run < bytes.len() {
        sink.put(&input[run..])?;
    }
    Ok(())
}

/// Named HTML/XHTML character references (XHTML 1.0/1.1 base set plus common HTML5 extras).
///
/// Implemented as a `match` so the compiler builds a lookup structure; there is no
/// hand-sorted table that could silently break binary search.
fn lookup_entity(name: &str) -> Option<&'static str> {
    match name {
        // Special markup characters.
        "quot" => Some("\""),
        "amp" => Some("&"),
        "lt" => Some("<"),
        "gt" => Some(">"),
        "apos" => Some("'"),

        // ISO 8859-1 Latin-1.
        "nbsp" => Some("\u{00A0}"),
        "iexcl" => Some("\u{00A1}"),
        "cent" => Some("\u{00A2}"),
        "pound" => Some("\u{00A3}"),
        "curren" => Some("\u{00A4}"),
        "yen" => Some("\u{00A5}"),
        "brvbar" => Some("\u{00A6}"),
        "sect" => Some("\u{00A7}"),
        "uml" => Some("\u{00A8}"),
        "copy" => Some("\u{00A9}"),
        "ordf" => Some("\u{00AA}"),
        "laquo" => Some("\u{00AB}"),
        "not" => Some("\u{00AC}"),
        "shy" => Some("\u{00AD}"),
        "reg" => Some("\u{00AE}"),
        "macr" => Some("\u{00AF}"),
        "deg" => Some("\u{00B0}"),
        "plusmn" => Some("\u{00B1}"),
        "sup2" => Some("\u{00B2}"),
        "sup3" => Some("\u{00B3}"),
        "acute" => Some("\u{00B4}"),
        "micro" => Some("\u{00B5}"),
        "para" => Some("\u{00B6}"),
        "middot" => Some("\u{00B7}"),
        "cedil" => Some("\u{00B8}"),
        "sup1" => Some("\u{00B9}"),
        "ordm" => Some("\u{00BA}"),
        "raquo" => Some("\u{00BB}"),
        "frac14" => Some("\u{00BC}"),
        "frac12" => Some("\u{00BD}"),
        "frac34" => Some("\u{00BE}"),
        "iquest" => Some("\u{00BF}"),
        "Agrave" => Some("\u{00C0}"),
        "Aacute" => Some("\u{00C1}"),
        "Acirc" => Some("\u{00C2}"),
        "Atilde" => Some("\u{00C3}"),
        "Auml" => Some("\u{00C4}"),
        "Aring" => Some("\u{00C5}"),
        "AElig" => Some("\u{00C6}"),
        "Ccedil" => Some("\u{00C7}"),
        "Egrave" => Some("\u{00C8}"),
        "Eacute" => Some("\u{00C9}"),
        "Ecirc" => Some("\u{00CA}"),
        "Euml" => Some("\u{00CB}"),
        "Igrave" => Some("\u{00CC}"),
        "Iacute" => Some("\u{00CD}"),
        "Icirc" => Some("\u{00CE}"),
        "Iuml" => Some("\u{00CF}"),
        "ETH" => Some("\u{00D0}"),
        "Ntilde" => Some("\u{00D1}"),
        "Ograve" => Some("\u{00D2}"),
        "Oacute" => Some("\u{00D3}"),
        "Ocirc" => Some("\u{00D4}"),
        "Otilde" => Some("\u{00D5}"),
        "Ouml" => Some("\u{00D6}"),
        "times" => Some("\u{00D7}"),
        "Oslash" => Some("\u{00D8}"),
        "Ugrave" => Some("\u{00D9}"),
        "Uacute" => Some("\u{00DA}"),
        "Ucirc" => Some("\u{00DB}"),
        "Uuml" => Some("\u{00DC}"),
        "Yacute" => Some("\u{00DD}"),
        "THORN" => Some("\u{00DE}"),
        "szlig" => Some("\u{00DF}"),
        "agrave" => Some("\u{00E0}"),
        "aacute" => Some("\u{00E1}"),
        "acirc" => Some("\u{00E2}"),
        "atilde" => Some("\u{00E3}"),
        "auml" => Some("\u{00E4}"),
        "aring" => Some("\u{00E5}"),
        "aelig" => Some("\u{00E6}"),
        "ccedil" => Some("\u{00E7}"),
        "egrave" => Some("\u{00E8}"),
        "eacute" => Some("\u{00E9}"),
        "ecirc" => Some("\u{00EA}"),
        "euml" => Some("\u{00EB}"),
        "igrave" => Some("\u{00EC}"),
        "iacute" => Some("\u{00ED}"),
        "icirc" => Some("\u{00EE}"),
        "iuml" => Some("\u{00EF}"),
        "eth" => Some("\u{00F0}"),
        "ntilde" => Some("\u{00F1}"),
        "ograve" => Some("\u{00F2}"),
        "oacute" => Some("\u{00F3}"),
        "ocirc" => Some("\u{00F4}"),
        "otilde" => Some("\u{00F5}"),
        "ouml" => Some("\u{00F6}"),
        "divide" => Some("\u{00F7}"),
        "oslash" => Some("\u{00F8}"),
        "ugrave" => Some("\u{00F9}"),
        "uacute" => Some("\u{00FA}"),
        "ucirc" => Some("\u{00FB}"),
        "uuml" => Some("\u{00FC}"),
        "yacute" => Some("\u{00FD}"),
        "thorn" => Some("\u{00FE}"),
        "yuml" => Some("\u{00FF}"),

        // Latin extended, ligatures, and accents.
        "OElig" => Some("\u{0152}"),
        "oelig" => Some("\u{0153}"),
        "Scaron" => Some("\u{0160}"),
        "scaron" => Some("\u{0161}"),
        "Yuml" => Some("\u{0178}"),
        "fnof" => Some("\u{0192}"),
        "circ" => Some("\u{02C6}"),
        "tilde" => Some("\u{02DC}"),

        // Greek.
        "Alpha" => Some("\u{0391}"),
        "Beta" => Some("\u{0392}"),
        "Gamma" => Some("\u{0393}"),
        "Delta" => Some("\u{0394}"),
        "Epsilon" => Some("\u{0395}"),
        "Zeta" => Some("\u{0396}"),
        "Eta" => Some("\u{0397}"),
        "Theta" => Some("\u{0398}"),
        "Iota" => Some("\u{0399}"),
        "Kappa" => Some("\u{039A}"),
        "Lambda" => Some("\u{039B}"),
        "Mu" => Some("\u{039C}"),
        "Nu" => Some("\u{039D}"),
        "Xi" => Some("\u{039E}"),
        "Omicron" => Some("\u{039F}"),
        "Pi" => Some("\u{03A0}"),
        "Rho" => Some("\u{03A1}"),
        "Sigma" => Some("\u{03A3}"),
        "Tau" => Some("\u{03A4}"),
        "Upsilon" => Some("\u{03A5}"),
        "Phi" => Some("\u{03A6}"),
        "Chi" => Some("\u{03A7}"),
        "Psi" => Some("\u{03A8}"),
        "Omega" => Some("\u{03A9}"),
        "alpha" => Some("\u{03B1}"),
        "beta" => Some("\u{03B2}"),
        "gamma" => Some("\u{03B3}"),
        "delta" => Some("\u{03B4}"),
        "epsilon" => Some("\u{03B5}"),
        "zeta" => Some("\u{03B6}"),
        "eta" => Some("\u{03B7}"),
        "theta" => Some("\u{03B8}"),
        "iota" => Some("\u{03B9}"),
        "kappa" => Some("\u{03BA}"),
        "lambda" => Some("\u{03BB}"),
        "mu" => Some("\u{03BC}"),
        "nu" => Some("\u{03BD}"),
        "xi" => Some("\u{03BE}"),
        "omicron" => Some("\u{03BF}"),
        "pi" => Some("\u{03C0}"),
        "rho" => Some("\u{03C1}"),
        "sigmaf" => Some("\u{03C2}"),
        "sigma" => Some("\u{03C3}"),
        "tau" => Some("\u{03C4}"),
        "upsilon" => Some("\u{03C5}"),
        "phi" => Some("\u{03C6}"),
        "chi" => Some("\u{03C7}"),
        "psi" => Some("\u{03C8}"),
        "omega" => Some("\u{03C9}"),
        "thetasym" => Some("\u{03D1}"),
        "upsih" => Some("\u{03D2}"),
        "piv" => Some("\u{03D6}"),

        // Spaces, controls, and typography.
        "ensp" => Some("\u{2002}"),
        "emsp" => Some("\u{2003}"),
        "thinsp" => Some("\u{2009}"),
        "zwnj" => Some("\u{200C}"),
        "zwj" => Some("\u{200D}"),
        "lrm" => Some("\u{200E}"),
        "rlm" => Some("\u{200F}"),
        "ndash" => Some("\u{2013}"),
        "mdash" => Some("\u{2014}"),
        "horbar" => Some("\u{2015}"),
        "lsquo" => Some("\u{2018}"),
        "rsquo" => Some("\u{2019}"),
        "sbquo" => Some("\u{201A}"),
        "ldquo" => Some("\u{201C}"),
        "rdquo" => Some("\u{201D}"),
        "bdquo" => Some("\u{201E}"),
        "dagger" => Some("\u{2020}"),
        "Dagger" => Some("\u{2021}"),
        "bull" => Some("\u{2022}"),
        "nldr" => Some("\u{2025}"),
        "hellip" | "mldr" => Some("\u{2026}"),
        "permil" => Some("\u{2030}"),
        "prime" => Some("\u{2032}"),
        "Prime" => Some("\u{2033}"),
        "lsaquo" => Some("\u{2039}"),
        "rsaquo" => Some("\u{203A}"),
        "oline" => Some("\u{203E}"),
        "frasl" => Some("\u{2044}"),
        "euro" => Some("\u{20AC}"),
        "numsp" => Some("\u{2007}"),
        "puncsp" => Some("\u{2008}"),
        "hairsp" => Some("\u{200A}"),
        "ZeroWidthSpace" => Some("\u{200B}"),
        "NoBreak" => Some("\u{2060}"),
        "hyphen" | "dash" => Some("\u{2010}"),

        // Letterlike symbols and shapes.
        "image" => Some("\u{2111}"),
        "weierp" => Some("\u{2118}"),
        "real" => Some("\u{211C}"),
        "trade" => Some("\u{2122}"),
        "alefsym" => Some("\u{2135}"),
        "check" | "checkmark" => Some("\u{2713}"),
        "cross" => Some("\u{2717}"),
        "star" => Some("\u{2606}"),
        "starf" | "bigstar" => Some("\u{2605}"),

        // Arrows.
        "larr" | "LeftArrow" => Some("\u{2190}"),
        "uarr" | "UpArrow" => Some("\u{2191}"),
        "rarr" | "RightArrow" => Some("\u{2192}"),
        "darr" | "DownArrow" => Some("\u{2193}"),
        "harr" | "LeftRightArrow" => Some("\u{2194}"),
        "crarr" => Some("\u{21B5}"),
        "lArr" => Some("\u{21D0}"),
        "uArr" => Some("\u{21D1}"),
        "rArr" => Some("\u{21D2}"),
        "dArr" => Some("\u{21D3}"),
        "hArr" => Some("\u{21D4}"),
        "iff" => Some("\u{21D4}"),

        // Mathematical operators.
        "forall" => Some("\u{2200}"),
        "part" => Some("\u{2202}"),
        "exist" => Some("\u{2203}"),
        "empty" => Some("\u{2205}"),
        "nabla" => Some("\u{2207}"),
        "isin" => Some("\u{2208}"),
        "notin" => Some("\u{2209}"),
        "ni" => Some("\u{220B}"),
        "prod" => Some("\u{220F}"),
        "sum" => Some("\u{2211}"),
        "minus" => Some("\u{2212}"),
        "lowast" => Some("\u{2217}"),
        "radic" => Some("\u{221A}"),
        "prop" => Some("\u{221D}"),
        "infin" => Some("\u{221E}"),
        "ang" => Some("\u{2220}"),
        "and" => Some("\u{2227}"),
        "or" => Some("\u{2228}"),
        "cap" => Some("\u{2229}"),
        "cup" => Some("\u{222A}"),
        "int" => Some("\u{222B}"),
        "there4" => Some("\u{2234}"),
        "sim" => Some("\u{223C}"),
        "cong" => Some("\u{2245}"),
        "asymp" => Some("\u{2248}"),
        "ne" => Some("\u{2260}"),
        "equiv" => Some("\u{2261}"),
        "le" => Some("\u{2264}"),
        "ge" => Some("\u{2265}"),
        "sub" => Some("\u{2282}"),
        "sup" => Some("\u{2283}"),
        "nsub" => Some("\u{2284}"),
        "sube" => Some("\u{2286}"),
        "supe" => Some("\u{2287}"),
        "oplus" => Some("\u{2295}"),
        "otimes" => Some("\u{2297}"),
        "perp" => Some("\u{22A5}"),
        "sdot" => Some("\u{22C5}"),

        // Technical, geometric, and card symbols.
        "lceil" => Some("\u{2308}"),
        "rceil" => Some("\u{2309}"),
        "lfloor" => Some("\u{230A}"),
        "rfloor" => Some("\u{230B}"),
        "lang" => Some("\u{2329}"),
        "rang" => Some("\u{232A}"),
        "loz" => Some("\u{25CA}"),
        "spades" => Some("\u{2660}"),
        "clubs" => Some("\u{2663}"),
        "hearts" => Some("\u{2665}"),
        "diams" => Some("\u{2666}"),

        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Low-level lexical helpers
// ---------------------------------------------------------------------------

fn is_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n' | b'\x0C')
}

fn is_name_start_byte(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b':' || b >= 0x80
}

fn is_name_byte(b: u8) -> bool {
    is_name_start_byte(b) || b.is_ascii_digit() || b == b'-' || b == b'.'
}

/// Split an XML qualified name into optional prefix and local name. Returns `None`
/// for malformed names (empty part or multiple colons).
fn split_prefix(name: &str) -> Option<(&str, &str)> {
    match name.find(':') {
        Some(idx) => {
            let prefix = &name[..idx];
            let local = &name[idx + 1..];
            if prefix.is_empty() || local.is_empty() || local.contains(':') {
                None
            } else {
                Some((prefix, local))
            }
        }
        None => Some(("", name)),
    }
}

fn local_lower(lower_name: &str) -> &str {
    match split_prefix(lower_name) {
        Some((_, local)) => local,
        None => lower_name,
    }
}

fn is_void(local: &str) -> bool {
    matches!(
        local,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "source"
            | "track"
            | "wbr"
            | "param"
            | "basefont"
            | "frame"
            | "keygen"
            | "menuitem"
    )
}

fn skip_until(input: &str, from: usize, end: &str) -> usize {
    match input[from..].find(end) {
        Some(pos) => from + pos + end.len(),
        None => input.len(),
    }
}

/// Skip a `<!...>` declaration such as DOCTYPE, honoring quotes and internal subsets.
fn skip_declaration(input: &str, start: usize) -> usize {
    let b = input.as_bytes();
    let mut i = start;
    let mut quote: Option<u8> = None;
    let mut bracket_depth = 0usize;
    while i < b.len() {
        let c = b[i];
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match c {
            b'"' | b'\'' => {
                quote = Some(c);
                i += 1;
            }
            b'[' => {
                bracket_depth = bracket_depth.saturating_add(1);
                i += 1;
            }
            b']' => {
                bracket_depth = bracket_depth.saturating_sub(1);
                i += 1;
            }
            b'>' if bracket_depth == 0 => return i + 1,
            _ => {
                if c == b'<' && i + 4 <= b.len() && &b[i..i + 4] == b"<!--" {
                    i = skip_until(input, i + 4, "-->");
                } else {
                    i += 1;
                }
            }
        }
    }
    b.len()
}

/// Find a case-insensitive raw-text closing tag such as `</style>`.
/// Returns `(content_end, next_index_after_close)`; `next_index_after_close` is `None`
/// when no closing tag was found before end of input.
fn find_raw_end(input: &str, from: usize, tag_lower: &str) -> (usize, Option<usize>) {
    let b = input.as_bytes();
    let tag = tag_lower.as_bytes();
    let mut i = from;
    while i + 2 + tag.len() <= b.len() {
        if b[i] == b'<' && b[i + 1] == b'/' {
            let ts = i + 2;
            let te = ts + tag.len();
            if b[ts..te].eq_ignore_ascii_case(tag) {
                let after = if te < b.len() { b[te] } else { b'>' };
                if after == b'>' || is_ws(after) || after == b'/' {
                    let mut j = te;
                    while j < b.len() && b[j] != b'>' {
                        j += 1;
                    }
                    let next = if j < b.len() { j + 1 } else { b.len() };
                    return (i, Some(next));
                }
            }
        }
        i += 1;
    }
    (b.len(), None)
}

fn scan_end_tag(input: &str, start: usize) -> (String, usize) {
    let b = input.as_bytes();
    let mut i = start;
    while i < b.len() && is_ws(b[i]) {
        i += 1;
    }
    let ns = i;
    if i < b.len() && is_name_start_byte(b[i]) {
        i += 1;
        while i < b.len() && is_name_byte(b[i]) {
            i += 1;
        }
    }
    let name = if i > ns {
        input[ns..i].to_string()
    } else {
        String::new()
    };
    while i < b.len() && b[i] != b'>' {
        i += 1;
    }
    if i < b.len() {
        i += 1;
    }
    (name, i)
}

struct RawAttr {
    name: String,
    value: String,
}

struct ParsedTag {
    name: String,
    attrs: Vec<RawAttr>,
    self_closing: bool,
    next: usize,
}

fn parse_tag<'a>(
    input: &str,
    lt: usize,
    limits: &Limits,
    out_cap: u64,
    cancel: Option<CancelFn<'a>>,
) -> Result<Option<ParsedTag>> {
    let b = input.as_bytes();
    if lt + 1 >= b.len() || !is_name_start_byte(b[lt + 1]) {
        return Ok(None);
    }
    let name_start = lt + 1;
    let mut i = name_start + 1;
    while i < b.len() && is_name_byte(b[i]) {
        i += 1;
    }
    let name = input[name_start..i].to_string();
    let max_raw_attrs = limits
        .max_attrs_per_element
        .saturating_mul(2)
        .saturating_add(16);
    let val_limit = out_cap.min(usize::MAX as u64) as usize;
    let mut attrs: Vec<RawAttr> = Vec::new();
    let mut self_closing = false;
    loop {
        while i < b.len() && is_ws(b[i]) {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        if b[i] == b'>' {
            i += 1;
            break;
        }
        if b[i] == b'/' {
            if i + 1 < b.len() && b[i + 1] == b'>' {
                self_closing = true;
                i += 2;
                break;
            }
            i += 1;
            continue;
        }
        if !is_name_start_byte(b[i]) {
            while i < b.len() && !is_ws(b[i]) && b[i] != b'>' && b[i] != b'/' {
                i += 1;
            }
            continue;
        }
        let aname_start = i;
        i += 1;
        while i < b.len() && is_name_byte(b[i]) {
            i += 1;
        }
        let aname = &input[aname_start..i];
        let mut had_ws = false;
        while i < b.len() && is_ws(b[i]) {
            had_ws = true;
            i += 1;
        }
        let raw_value = if i < b.len() && b[i] == b'=' {
            i += 1;
            while i < b.len() && is_ws(b[i]) {
                i += 1;
            }
            if i < b.len() && (b[i] == b'"' || b[i] == b'\'') {
                let quote = b[i];
                i += 1;
                let vs = i;
                while i < b.len() && b[i] != quote {
                    i += 1;
                }
                let val = &input[vs..i];
                if i < b.len() {
                    i += 1;
                }
                val
            } else {
                let vs = i;
                while i < b.len() && !is_ws(b[i]) && b[i] != b'>' {
                    i += 1;
                }
                &input[vs..i]
            }
        } else if !had_ws && i < b.len() && b[i] != b'>' && b[i] != b'/' {
            while i < b.len() && !is_ws(b[i]) && b[i] != b'>' && b[i] != b'/' {
                i += 1;
            }
            continue;
        } else {
            aname
        };
        if attrs.len() < max_raw_attrs {
            let mut buf = BoundedBuf::new(val_limit, cancel);
            write_escaped(&mut buf, raw_value, true)?;
            attrs.push(RawAttr {
                name: aname.to_string(),
                value: buf.buf,
            });
        }
    }
    Ok(Some(ParsedTag {
        name,
        attrs,
        self_closing,
        next: i,
    }))
}

fn emit_open(
    out: &mut Out,
    name: &str,
    attrs: &[(String, String)],
    self_closing: bool,
) -> Result<()> {
    out.put("<")?;
    out.put(name)?;
    for (an, av) in attrs {
        out.put(" ")?;
        out.put(an)?;
        out.put("=\"")?;
        out.put(av)?;
        out.put("\"")?;
    }
    out.put(if self_closing { "/>" } else { ">" })?;
    Ok(())
}

fn emit_close(out: &mut Out, name: &str) -> Result<()> {
    out.put("</")?;
    out.put(name)?;
    out.put(">")
}

fn emit_cdata(out: &mut Out, content: &str) -> Result<()> {
    out.put("<![CDATA[")?;
    let mut rest = content;
    while let Some(pos) = rest.find("]]>") {
        out.put(&rest[..pos])?;
        out.put("]]]]><![CDATA[>")?;
        rest = &rest[pos + 3..];
    }
    out.put(rest)?;
    out.put("]]>")
}

// ---------------------------------------------------------------------------
// XHTML sanitizer
// ---------------------------------------------------------------------------

struct OpenElem {
    name: String,
    local: String,
    foreign: bool,
    decls: Vec<String>,
}

struct ElemParts {
    name: String,
    attrs: Vec<(String, String)>,
    decls: Vec<String>,
    undeclared_prefix: bool,
    entering_foreign: bool,
}

fn prefix_declared(prefix: &str, own: &[String], stack: &[OpenElem]) -> bool {
    if matches!(prefix, "xml" | "epub" | "ops" | "xlink" | "svg") {
        return true;
    }
    if own.iter().any(|p| p.as_str() == prefix) {
        return true;
    }
    stack
        .iter()
        .rev()
        .any(|e| e.decls.iter().any(|p| p.as_str() == prefix))
}

fn prepare_element(
    parsed: ParsedTag,
    lower_full: &str,
    parent_foreign: bool,
    stack: &[OpenElem],
    limits: &Limits,
    is_root: bool,
) -> ElemParts {
    let entering_foreign = {
        let local = local_lower(lower_full);
        local == "svg" || local == "math"
    };
    let preserve_case = parent_foreign || entering_foreign;
    let tag_name = if parent_foreign {
        parsed.name.clone()
    } else {
        lower_full.to_string()
    };

    let mut norm_attrs: Vec<(String, String)> = Vec::new();
    for ra in parsed.attrs {
        let ename = if preserve_case {
            ra.name
        } else {
            ra.name.to_ascii_lowercase()
        };
        if split_prefix(&ename).is_none() {
            continue;
        }
        if norm_attrs.iter().any(|(n, _)| n == &ename) {
            continue;
        }
        norm_attrs.push((ename, ra.value));
    }

    let mut decls: Vec<String> = Vec::new();
    for (name, _) in &norm_attrs {
        if let Some(prefix) = name.strip_prefix("xmlns:")
            && !prefix.is_empty()
            && !prefix.contains(':')
        {
            decls.push(prefix.to_string());
        }
    }

    let undeclared_prefix = match split_prefix(&tag_name) {
        None => true,
        Some((prefix, _)) => !prefix.is_empty() && !prefix_declared(prefix, &decls, stack),
    };

    let is_html_root =
        split_prefix(&tag_name).is_some_and(|(prefix, local)| prefix.is_empty() && local == "html");
    let user_cap = if is_root {
        let reserved = if is_html_root { 5 } else { 4 };
        limits.max_attrs_per_element.saturating_sub(reserved)
    } else {
        limits.max_attrs_per_element
    };
    let mut attrs: Vec<(String, String)> = Vec::new();
    for (name, value) in norm_attrs {
        let is_xmlns = name == "xmlns" || name.starts_with("xmlns:");
        if !is_xmlns {
            match split_prefix(&name) {
                Some((prefix, _))
                    if prefix.is_empty() || prefix_declared(prefix, &decls, stack) => {}
                _ => continue,
            }
        }
        if attrs.len() >= user_cap {
            break;
        }
        attrs.push((name, value));
    }
    if is_root && is_html_root && !attrs.iter().any(|(n, _)| n.as_str() == "xmlns") {
        attrs.push((
            "xmlns".to_string(),
            "http://www.w3.org/1999/xhtml".to_string(),
        ));
    }
    if is_root {
        for (ns_name, ns_value) in ROOT_NS {
            if !attrs.iter().any(|(n, _)| n.as_str() == ns_name) {
                attrs.push((ns_name.to_string(), ns_value.to_string()));
            }
        }
    }

    ElemParts {
        name: tag_name,
        attrs,
        decls,
        undeclared_prefix,
        entering_foreign,
    }
}

fn is_p_closer(tag: &str) -> bool {
    matches!(
        tag,
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "details"
            | "dialog"
            | "dd"
            | "div"
            | "dl"
            | "dt"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "hgroup"
            | "hr"
            | "li"
            | "main"
            | "nav"
            | "ol"
            | "p"
            | "pre"
            | "section"
            | "table"
            | "ul"
    )
}

fn should_auto_close(open: &str, incoming: &str) -> bool {
    if is_p_closer(incoming) && open == "p" {
        return true;
    }
    match incoming {
        "li" => open == "li",
        "dt" | "dd" => matches!(open, "dt" | "dd"),
        "td" | "th" => matches!(open, "td" | "th"),
        "tr" | "thead" | "tbody" | "tfoot" => {
            matches!(open, "td" | "th" | "tr" | "thead" | "tbody" | "tfoot")
        }
        "option" => open == "option",
        "optgroup" => matches!(open, "option" | "optgroup"),
        _ => false,
    }
}

fn close_top(stack: &mut Vec<OpenElem>, out: &mut Out) -> Result<()> {
    if let Some(elem) = stack.pop() {
        emit_close(out, &elem.name)?;
    }
    Ok(())
}

fn auto_close_barrier(open: &str, incoming: &str) -> bool {
    match incoming {
        "li" => matches!(open, "ol" | "ul" | "menu" | "dir"),
        "dt" | "dd" => open == "dl",
        "td" | "th" => matches!(open, "tr" | "table" | "thead" | "tbody" | "tfoot"),
        "tr" | "thead" | "tbody" | "tfoot" => open == "table",
        "option" | "optgroup" => open == "select",
        _ => false,
    }
}

fn auto_close(stack: &mut Vec<OpenElem>, incoming: &str, out: &mut Out) -> Result<()> {
    loop {
        let mut found: Option<usize> = None;
        for idx in (0..stack.len()).rev() {
            let elem = &stack[idx];
            if elem.foreign {
                break;
            }
            if should_auto_close(&elem.local, incoming) {
                found = Some(idx);
                break;
            }
            if auto_close_barrier(&elem.local, incoming) {
                break;
            }
        }
        let Some(idx) = found else { break };
        while stack.len() > idx {
            close_top(stack, out)?;
        }
    }
    Ok(())
}

/// Sanitize a chapter's XHTML bytes into well-formed, namespace-balanced XML.
pub fn sanitize_xhtml(
    bytes: &[u8],
    limits: &Limits,
    cancel: Option<CancelFn<'_>>,
) -> Result<String> {
    if bytes.len() as u64 > limits.max_xhtml_bytes {
        return Err(Error::limit("XHTML input exceeds size limit"));
    }
    let decoded = decode_text(bytes);
    let input = decoded.as_str();
    let b = input.as_bytes();
    let cap = output_cap(limits);
    let mut out = Out::new(limits, cap, cancel);
    out.checkpoint()?;

    let mut stack: Vec<OpenElem> = Vec::new();
    let mut skipped_depth: usize = 0;
    let mut top_elems: usize = 0;
    let mut top_bare = false;
    let mut i = 0usize;

    while i < b.len() {
        out.checkpoint()?;
        if b[i] == b'<' {
            if i + 1 >= b.len() {
                if stack.is_empty() {
                    top_bare = true;
                }
                write_escaped(&mut out, "<", false)?;
                i += 1;
                continue;
            }
            if input[i..].starts_with("<!--") {
                i = skip_until(input, i + 4, "-->");
                continue;
            }
            if input[i..].starts_with("<![CDATA[") {
                let content_start = i + 9;
                let content_end = match input[content_start..].find("]]>") {
                    Some(pos) => content_start + pos,
                    None => b.len(),
                };
                if stack.is_empty() {
                    top_bare = true;
                }
                emit_cdata(&mut out, &input[content_start..content_end])?;
                i = if content_end < b.len() && input[content_end..].starts_with("]]>") {
                    content_end + 3
                } else {
                    b.len()
                };
                continue;
            }
            if input[i..].starts_with("<?") {
                i = skip_until(input, i + 2, "?>");
                continue;
            }
            if b[i + 1] == b'!' {
                i = skip_declaration(input, i + 2);
                continue;
            }
            if b[i + 1] == b'/' {
                let (raw_close, next) = scan_end_tag(input, i + 2);
                i = next;
                if raw_close.is_empty() {
                    continue;
                }
                let close_lower = raw_close.to_ascii_lowercase();
                let close_local = local_lower(&close_lower).to_string();
                let top_foreign = stack.last().is_some_and(|e| e.foreign);
                if skipped_depth > 0 {
                    if !top_foreign
                        && close_local != "svg"
                        && close_local != "math"
                        && is_void(&close_local)
                    {
                        continue;
                    }
                    skipped_depth -= 1;
                    continue;
                }
                let close_name = if top_foreign { raw_close } else { close_lower };
                let Some((prefix, _)) = split_prefix(&close_name) else {
                    continue;
                };
                if !prefix.is_empty() && !prefix_declared(prefix, &[], &stack) {
                    continue;
                }
                let found = (0..stack.len())
                    .rev()
                    .find(|&idx| stack[idx].name == close_name)
                    .or_else(|| {
                        (0..stack.len())
                            .rev()
                            .find(|&idx| stack[idx].name.eq_ignore_ascii_case(&close_name))
                    });
                if let Some(idx) = found {
                    while stack.len() > idx {
                        close_top(&mut stack, &mut out)?;
                    }
                }
                continue;
            }
            if is_name_start_byte(b[i + 1]) {
                let Some(parsed) = parse_tag(input, i, limits, cap, cancel)? else {
                    i += 1;
                    continue;
                };
                let after_open = parsed.next;
                let tag_self_closing = parsed.self_closing;
                let lower_full = parsed.name.to_ascii_lowercase();
                let raw_local = local_lower(&lower_full).to_string();
                let parent_foreign = stack.last().is_some_and(|e| e.foreign);

                if raw_local == "script" {
                    if tag_self_closing {
                        i = after_open;
                    } else {
                        let (_, next) = find_raw_end(input, after_open, "script");
                        i = next.unwrap_or(b.len());
                    }
                    continue;
                }

                if !parent_foreign {
                    auto_close(&mut stack, &raw_local, &mut out)?;
                }
                let parent_foreign = stack.last().is_some_and(|e| e.foreign);
                let at_top = stack.is_empty();
                let is_root = at_top && top_elems == 0;
                let parts =
                    prepare_element(parsed, &lower_full, parent_foreign, &stack, limits, is_root);

                if parts.undeclared_prefix {
                    if raw_local == "style" {
                        if tag_self_closing {
                            i = after_open;
                        } else {
                            let (_, next) = find_raw_end(input, after_open, "style");
                            i = next.unwrap_or(b.len());
                        }
                    } else {
                        i = after_open;
                    }
                    continue;
                }

                if raw_local == "style" {
                    if stack.len() >= limits.max_xml_depth {
                        if tag_self_closing {
                            i = after_open;
                        } else {
                            let (_, next) = find_raw_end(input, after_open, "style");
                            i = next.unwrap_or(b.len());
                        }
                        continue;
                    }
                    if at_top {
                        top_elems = top_elems.saturating_add(1);
                    }
                    if tag_self_closing {
                        emit_open(&mut out, &parts.name, &parts.attrs, false)?;
                        emit_close(&mut out, &parts.name)?;
                        i = after_open;
                    } else {
                        let (content_end, next) = find_raw_end(input, after_open, "style");
                        emit_open(&mut out, &parts.name, &parts.attrs, false)?;
                        emit_cdata(&mut out, &input[after_open..content_end])?;
                        emit_close(&mut out, &parts.name)?;
                        i = next.unwrap_or(b.len());
                    }
                    continue;
                }

                let foreign_elem = parent_foreign || parts.entering_foreign;
                let html_void = !foreign_elem && is_void(&raw_local);
                if stack.len() >= limits.max_xml_depth {
                    if !tag_self_closing && !html_void {
                        skipped_depth = skipped_depth.saturating_add(1);
                    }
                    i = after_open;
                    continue;
                }
                if at_top {
                    top_elems = top_elems.saturating_add(1);
                }
                if tag_self_closing && !foreign_elem && !html_void {
                    emit_open(&mut out, &parts.name, &parts.attrs, false)?;
                    emit_close(&mut out, &parts.name)?;
                } else if html_void || (tag_self_closing && foreign_elem) {
                    emit_open(&mut out, &parts.name, &parts.attrs, true)?;
                } else {
                    emit_open(&mut out, &parts.name, &parts.attrs, false)?;
                    stack.push(OpenElem {
                        name: parts.name,
                        local: raw_local,
                        foreign: foreign_elem,
                        decls: parts.decls,
                    });
                }
                i = after_open;
                continue;
            }
            if stack.is_empty() {
                top_bare = true;
            }
            write_escaped(&mut out, "<", false)?;
            i += 1;
            continue;
        }
        let start = i;
        while i < b.len() && b[i] != b'<' {
            i += 1;
        }
        let chunk = &input[start..i];
        if stack.is_empty() && chunk.chars().any(|c| !c.is_whitespace()) {
            top_bare = true;
        }
        write_escaped(&mut out, chunk, false)?;
    }

    while !stack.is_empty() {
        close_top(&mut stack, &mut out)?;
    }

    let needs_wrap = top_elems != 1 || top_bare;
    if needs_wrap {
        let body = out.buf;
        let total = WRAP_OPEN.len() as u64 + body.len() as u64 + WRAP_CLOSE.len() as u64;
        if total > cap {
            return Err(Error::limit("sanitized XHTML exceeds output limit"));
        }
        let mut result = String::new();
        result.push_str(WRAP_OPEN);
        result.push_str(&body);
        result.push_str(WRAP_CLOSE);
        Ok(result)
    } else {
        Ok(out.buf)
    }
}

/// Lighter sanitizer for OPF, NCX, and container XML documents.
///
/// Preserves tag/attribute case and XML namespaces, strips comments, processing
/// instructions, and DOCTYPE declarations, and canonicalizes entities and escaping.
pub fn sanitize_xml(bytes: &[u8], limits: &Limits, cancel: Option<CancelFn<'_>>) -> Result<String> {
    if bytes.len() as u64 > limits.max_xhtml_bytes {
        return Err(Error::limit("XML input exceeds size limit"));
    }
    let decoded = decode_text(bytes);
    let input = decoded.as_str();
    let b = input.as_bytes();
    let cap = output_cap(limits);
    let mut out = Out::new(limits, cap, cancel);
    out.checkpoint()?;
    let mut i = 0usize;

    while i < b.len() {
        out.checkpoint()?;
        if b[i] == b'<' {
            if i + 1 >= b.len() {
                out.put("&lt;")?;
                i += 1;
                continue;
            }
            if input[i..].starts_with("<!--") {
                i = skip_until(input, i + 4, "-->");
                continue;
            }
            if input[i..].starts_with("<![CDATA[") {
                let content_start = i + 9;
                let content_end = match input[content_start..].find("]]>") {
                    Some(pos) => content_start + pos,
                    None => b.len(),
                };
                emit_cdata(&mut out, &input[content_start..content_end])?;
                i = if content_end < b.len() && input[content_end..].starts_with("]]>") {
                    content_end + 3
                } else {
                    b.len()
                };
                continue;
            }
            if input[i..].starts_with("<?") {
                i = skip_until(input, i + 2, "?>");
                continue;
            }
            if b[i + 1] == b'!' {
                i = skip_declaration(input, i + 2);
                continue;
            }
            if b[i + 1] == b'/' {
                let (name, next) = scan_end_tag(input, i + 2);
                if !name.is_empty() && split_prefix(&name).is_some() {
                    emit_close(&mut out, &name)?;
                }
                i = next;
                continue;
            }
            if is_name_start_byte(b[i + 1]) {
                let Some(parsed) = parse_tag(input, i, limits, cap, cancel)? else {
                    i += 1;
                    continue;
                };
                let next = parsed.next;
                let self_closing = parsed.self_closing;
                let mut attrs: Vec<(String, String)> = Vec::new();
                for ra in parsed.attrs {
                    if split_prefix(&ra.name).is_none() {
                        continue;
                    }
                    if attrs.iter().any(|(n, _)| n == &ra.name) {
                        continue;
                    }
                    if attrs.len() >= limits.max_attrs_per_element {
                        break;
                    }
                    attrs.push((ra.name, ra.value));
                }
                emit_open(&mut out, &parsed.name, &attrs, self_closing)?;
                i = next;
                continue;
            }
            out.put("&lt;")?;
            i += 1;
            continue;
        }
        let start = i;
        while i < b.len() && b[i] != b'<' {
            i += 1;
        }
        write_escaped(&mut out, &input[start..i], false)?;
    }
    Ok(out.buf)
}

/// Parse sanitized XML with DTDs disabled and a bounded node count.
pub fn parse_xml<'a>(xml: &'a str, limits: &Limits) -> Result<roxmltree::Document<'a>> {
    roxmltree::Document::parse_with_options(
        xml,
        roxmltree::ParsingOptions {
            allow_dtd: false,
            nodes_limit: limits.max_xml_nodes,
            entity_resolver: None,
        },
    )
    .map_err(|e| Error::invalid(format!("XML parse error: {e}")))
}

/// Last-resort plain-text extraction for a chapter that still cannot be parsed.
pub fn strip_tags_plain_text(bytes: &[u8]) -> String {
    let decoded = decode_text(bytes);
    let input = decoded.as_str();
    let b = input.as_bytes();
    let mut out = String::new();
    let mut pending_space = false;
    let mut i = 0usize;

    while i < b.len() {
        if b[i] == b'<' {
            if i + 1 >= b.len() {
                append_plain_char(&mut out, &mut pending_space, '<');
                i += 1;
                continue;
            }
            if input[i..].starts_with("<!--") {
                i = skip_until(input, i + 4, "-->");
                mark_break(&out, &mut pending_space);
                continue;
            }
            if input[i..].starts_with("<![CDATA[") {
                let start = i + 9;
                let end = match input[start..].find("]]>") {
                    Some(pos) => start + pos,
                    None => b.len(),
                };
                for c in input[start..end].chars() {
                    append_plain_char(&mut out, &mut pending_space, c);
                }
                i = if end < b.len() && input[end..].starts_with("]]>") {
                    end + 3
                } else {
                    b.len()
                };
                continue;
            }
            if input[i..].starts_with("<?") {
                i = skip_until(input, i + 2, "?>");
                continue;
            }
            if b[i + 1] == b'!' {
                i = skip_declaration(input, i + 2);
                mark_break(&out, &mut pending_space);
                continue;
            }
            if b[i + 1] == b'/' {
                let (_, next) = scan_end_tag(input, i + 2);
                i = next;
                mark_break(&out, &mut pending_space);
                continue;
            }
            if is_name_start_byte(b[i + 1]) {
                let name_start = i + 1;
                let mut j = name_start + 1;
                while j < b.len() && is_name_byte(b[j]) {
                    j += 1;
                }
                let lower = input[name_start..j].to_ascii_lowercase();
                let local = local_lower(&lower).to_string();
                let mut k = j;
                let mut quote: Option<u8> = None;
                while k < b.len() {
                    let c = b[k];
                    if let Some(q) = quote {
                        if c == q {
                            quote = None;
                        }
                        k += 1;
                        continue;
                    }
                    match c {
                        b'"' | b'\'' => {
                            quote = Some(c);
                            k += 1;
                        }
                        b'>' => {
                            k += 1;
                            break;
                        }
                        _ => k += 1,
                    }
                }
                let self_closing = k >= 2 && b[k - 1] == b'>' && b[k - 2] == b'/';
                if (local == "script" || local == "style") && !self_closing {
                    let (_, next) = find_raw_end(input, k, &local);
                    i = next.unwrap_or(b.len());
                } else {
                    i = k;
                }
                mark_break(&out, &mut pending_space);
                continue;
            }
            append_plain_char(&mut out, &mut pending_space, '<');
            i += 1;
            continue;
        }
        let start = i;
        while i < b.len() && b[i] != b'<' && b[i] != b'&' {
            i += 1;
        }
        if start < i {
            for c in input[start..i].chars() {
                append_plain_char(&mut out, &mut pending_space, c);
            }
        }
        if i < b.len() && b[i] == b'&' {
            if let Some((end, ent)) = try_decode_entity(input, i) {
                match ent {
                    Entity::Named(s) => {
                        for c in s.chars() {
                            append_plain_char(&mut out, &mut pending_space, c);
                        }
                    }
                    Entity::Num(c) => append_plain_char(&mut out, &mut pending_space, c),
                }
                i = end;
            } else {
                append_plain_char(&mut out, &mut pending_space, '&');
                i += 1;
            }
        }
    }
    out
}

fn mark_break(out: &str, pending_space: &mut bool) {
    if !out.is_empty() {
        *pending_space = true;
    }
}

fn append_plain_char(out: &mut String, pending_space: &mut bool, c: char) {
    if c.is_whitespace() {
        if !out.is_empty() {
            *pending_space = true;
        }
    } else {
        if *pending_space {
            out.push(' ');
            *pending_space = false;
        }
        out.push(c);
    }
}
