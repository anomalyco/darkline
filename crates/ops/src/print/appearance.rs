//! Synthesized print appearances for basic markup annotations that carry no `/AP` dictionary,
//! matching the renderer's fallback (`vendor/hayro-interpret/src/interpret/appearance.rs`).
//!
//! Only the basic markup subtypes (`Square`, `Circle`, `Line`, `PolyLine`, `Polygon`, `Ink`,
//! `Highlight`, `Underline`, `StrikeOut`, `Squiggly`, `Text`, `FreeText`) are synthesized here.
//! Media annotations (`Screen`, `RichMedia`, `Movie`) and button UI fallbacks (`/MK /I`) are
//! deliberately excluded: `Sound` keeps its ISO 32000-2 standard icon in `print::sound_icon`,
//! and form widgets are drawn by `forms::ensure_appearances`.

use crate::edit::images::fmt;
use crate::edit::{EditDoc, real, stamp};
use crate::pdf::{Data, Dict, Obj, Ref, StreamObj};
use crate::util::decode_text_raw;
use std::fmt::Write;

/// Markup subtypes that synthesize a static appearance when `/AP` is absent.
const SUPPORTED: &[&[u8]] = &[
    b"Square", b"Circle", b"Line", b"PolyLine", b"Polygon", b"Ink", b"Highlight", b"Underline", b"StrikeOut", b"Squiggly", b"Text", b"FreeText",
];

/// Upper bound on synthesized font sizes and stroke widths so extreme finite values never
/// overflow emitted coordinates to `inf` inside the Form XObject stream.
const MAX_DIMENSION: f64 = 10_000.0;

/// Upper bound on emitted user-space coordinates so `edit::real` (`(v * 1000.0).round() / 1000.0`)
/// and downstream `f32` renderers never overflow to `inf`.
const MAX_COORD: f64 = 1e12;

/// Whether `subtype` has a synthesized fallback appearance when `/AP` is absent.
pub(super) fn supports(subtype: &[u8]) -> bool {
    SUPPORTED.contains(&subtype)
}

/// A user-space bounding box that grows with emitted points.
struct Bounds {
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
}

impl Bounds {
    const EMPTY: Self = Self { min_x: f64::INFINITY, min_y: f64::INFINITY, max_x: f64::NEG_INFINITY, max_y: f64::NEG_INFINITY };

    fn include(&mut self, x: f64, y: f64) {
        self.min_x = self.min_x.min(x);
        self.min_y = self.min_y.min(y);
        self.max_x = self.max_x.max(x);
        self.max_y = self.max_y.max(y);
    }

    fn include_rect(&mut self, r: [f64; 4]) {
        self.include(r[0], r[1]);
        self.include(r[2], r[3]);
    }

    fn padded(&self, pad: f64) -> Option<[f64; 4]> {
        if !(self.min_x.is_finite() && self.min_y.is_finite() && self.max_x.is_finite() && self.max_y.is_finite() && pad.is_finite()) {
            return None;
        }
        let b = [self.min_x - pad, self.min_y - pad, self.max_x + pad, self.max_y + pad];
        let (w, h) = (b[2] - b[0], b[3] - b[1]);
        (b.iter().all(|v| v.is_finite() && v.abs() <= MAX_COORD) && w.is_finite() && h.is_finite() && w > 1e-9 && h > 1e-9).then_some(b)
    }
}

/// Synthesize a user-space Form XObject appearance for `/AP`-less markup annotation `ad` on
/// `page` with normalized `rect`, or `None` when the subtype is unsupported or paints nothing.
pub(super) fn synthesize(d: &mut EditDoc, page: Ref, ad: &Dict, sub: &[u8], rect: [f64; 4]) -> Option<Ref> {
    if !supports(sub) || !rect.iter().all(|v| v.is_finite()) {
        return None;
    }
    let opacity = d.dget(ad, b"CA").and_then(|v| v.as_f64()).filter(|v| v.is_finite()).unwrap_or(1.0).clamp(0.0, 1.0);
    let mut s = String::new();
    let mut bounds = Bounds::EMPTY;
    let pad;
    let mut multiply = false;
    let mut font_res: Option<(Vec<u8>, Obj)> = None;

    match sub {
        b"Square" | b"Circle" => {
            let (drawn, w) = shape(d, ad, rect, sub == b"Circle", &mut s)?;
            bounds.include_rect(drawn);
            pad = (w / 2.0 + 1.0).max(1.0);
        }
        b"Line" => {
            let l = numbers(d, ad, b"L")?;
            if l.len() < 4 {
                return None;
            }
            let w = stroke_setup(d, ad, &mut s, false)?;
            bounds.include(l[0], l[1]);
            bounds.include(l[2], l[3]);
            pad = (w / 2.0 + 2.0).max(2.0);
            let _ = writeln!(s, "{} {} m {} {} l S", fmt(l[0]), fmt(l[1]), fmt(l[2]), fmt(l[3]));
        }
        b"PolyLine" | b"Polygon" => {
            let v = numbers(d, ad, b"Vertices")?;
            if v.len() < 4 {
                return None;
            }
            let closed = sub == b"Polygon";
            let fill = closed && color(d, ad, b"IC", true, &mut s);
            let stroke_w = stroke_setup(d, ad, &mut s, false);
            if !fill && stroke_w.is_none() {
                return None;
            }
            polyline(&v, &mut bounds, &mut s);
            s.push_str(match (closed, fill, stroke_w.is_some()) {
                (true, true, true) => "b\n",
                (true, true, false) => "f\n",
                (true, false, _) => "s\n",
                _ => "S\n",
            });
            pad = (stroke_w.unwrap_or(0.0) * 5.0 + 2.0).max(2.0);
        }
        b"Ink" => {
            let list = d.dget(ad, b"InkList")?.as_array()?.clone();
            let w = stroke_setup(d, ad, &mut s, true)?;
            let mut drew = false;
            for item in &list {
                let Some(arr) = d.resolve(item).as_array().cloned() else { continue };
                let Some(v) = finite_nums(d, &arr) else { continue };
                if v.len() >= 2 {
                    if v.len() == 2 {
                        let dup = [v[0], v[1], v[0], v[1]];
                        polyline(&dup, &mut bounds, &mut s);
                    } else {
                        polyline(&v, &mut bounds, &mut s);
                    }
                    s.push_str("S\n");
                    drew = true;
                }
            }
            if !drew {
                return None;
            }
            pad = (w / 2.0 + 2.0).max(2.0);
        }
        b"Highlight" | b"Underline" | b"StrikeOut" | b"Squiggly" => {
            multiply = sub == b"Highlight";
            let max_w = text_marks(d, ad, sub, &mut bounds, &mut s)?;
            pad = (max_w + 2.0).max(2.0);
        }
        b"Text" => {
            note(d, ad, rect, &mut bounds, &mut s)?;
            pad = 2.0;
        }
        b"FreeText" => {
            font_res = free_text(d, page, ad, rect, &mut s);
            if s.is_empty() {
                return None;
            }
            bounds.include_rect(rect);
            pad = 1.0;
        }
        _ => return None,
    }

    if s.is_empty() {
        return None;
    }

    let mut body = String::new();
    let mut res = Dict::new();
    if opacity < 1.0 || multiply {
        let mut gs = Dict::new();
        gs.set("CA", real(opacity));
        gs.set("ca", real(opacity));
        if multiply {
            gs.set("BM", Obj::name(b"Multiply"));
        }
        let mut ext = Dict::new();
        ext.set("G0", Obj::Dict(gs));
        res.set("ExtGState", Obj::Dict(ext));
        body.push_str("/G0 gs\n");
    }
    if let Some((fname, fobj)) = font_res {
        let mut fonts = Dict::new();
        fonts.set(fname, fobj);
        res.set("Font", Obj::Dict(fonts));
    }
    body.push_str(&s);

    let bbox = bounds.padded(pad)?;
    let mut form = Dict::new();
    form.set("Type", Obj::name(b"XObject"));
    form.set("Subtype", Obj::name(b"Form"));
    form.set("BBox", Obj::Array(bbox.iter().map(|x| real(*x)).collect()));
    if !res.0.is_empty() {
        form.set("Resources", Obj::Dict(res));
    }
    let bytes = body.into_bytes();
    let data = if bytes.len() > 1024 {
        form.set("Filter", Obj::name(b"FlateDecode"));
        crate::pdf::write::deflate(&bytes, 6)
    } else {
        bytes
    };
    Some(d.add(Obj::Stream(Box::new(StreamObj { dict: form, data: Data::Bytes(data.into()) }))))
}

fn finite_nums(d: &EditDoc, arr: &[Obj]) -> Option<Vec<f64>> {
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let v = d.resolve(item).as_f64()?;
        if !v.is_finite() {
            return None;
        }
        out.push(v);
    }
    Some(out)
}

fn numbers(d: &EditDoc, dict: &Dict, key: &[u8]) -> Option<Vec<f64>> {
    let arr = d.dget(dict, key)?.as_array()?.clone();
    finite_nums(d, &arr)
}

fn color(d: &EditDoc, dict: &Dict, key: &[u8], fill: bool, s: &mut String) -> bool {
    let Some(c) = numbers(d, dict, key) else { return false };
    let op = match (c.len(), fill) {
        (1, true) => "g",
        (1, false) => "G",
        (3, true) => "rg",
        (3, false) => "RG",
        (4, true) => "k",
        (4, false) => "K",
        _ => return false,
    };
    for v in &c {
        let _ = write!(s, "{} ", fmt(v.clamp(0.0, 1.0)));
    }
    let _ = writeln!(s, "{op}");
    true
}

/// Border width: `/BS /W`, else `/Border`[2] (reading index 2 directly so a 4th dash-array
/// element in ISO 32000-2 Table 166 is tolerated), else `1.0`.
fn border_width(d: &EditDoc, dict: &Dict) -> f64 {
    d.dget(dict, b"BS")
        .and_then(|bs| bs.as_dict().and_then(|b| d.dget(b, b"W")).and_then(|w| w.as_f64()))
        .or_else(|| {
            d.dget(dict, b"Border")
                .and_then(|o| o.as_array().and_then(|a| a.get(2)).map(|x| d.resolve(x)))
                .and_then(|x| x.as_f64())
        })
        .filter(|v| v.is_finite())
        .unwrap_or(1.0)
        .clamp(0.0, MAX_DIMENSION)
}

/// Emit stroke colour and width; returns `Some(width)` when a visible stroke is painted.
fn stroke_setup(d: &EditDoc, dict: &Dict, s: &mut String, round: bool) -> Option<f64> {
    let w = border_width(d, dict);
    let ws = fmt(w);
    if w <= 0.0 || ws == "0" {
        return None;
    }
    let painted = if d.dget(dict, b"C").and_then(|o| o.as_array().cloned()).is_some() {
        color(d, dict, b"C", false, s)
    } else {
        s.push_str("0 G\n");
        true
    };
    if !painted {
        return None;
    }
    let _ = writeln!(s, "{ws} w");
    if round {
        s.push_str("1 J 1 j\n");
    }
    Some(w)
}

fn polyline(v: &[f64], bounds: &mut Bounds, s: &mut String) {
    for (i, p) in v.as_chunks::<2>().0.iter().enumerate() {
        bounds.include(p[0], p[1]);
        let _ = writeln!(s, "{} {} {}", fmt(p[0]), fmt(p[1]), if i == 0 { "m" } else { "l" });
    }
}

fn ellipse(r: [f64; 4], s: &mut String) {
    const K: f64 = 0.552_284_75;
    let (rx, ry) = ((r[2] - r[0]) / 2.0, (r[3] - r[1]) / 2.0);
    let (cx, cy) = (r[0] + rx, r[1] + ry);
    let _ = writeln!(s, "{} {} m", fmt(r[2]), fmt(cy));
    let _ = writeln!(s, "{} {} {} {} {} {} c", fmt(r[2]), fmt(cy + ry * K), fmt(cx + rx * K), fmt(r[3]), fmt(cx), fmt(r[3]));
    let _ = writeln!(s, "{} {} {} {} {} {} c", fmt(cx - rx * K), fmt(r[3]), fmt(r[0]), fmt(cy + ry * K), fmt(r[0]), fmt(cy));
    let _ = writeln!(s, "{} {} {} {} {} {} c", fmt(r[0]), fmt(cy - ry * K), fmt(cx - rx * K), fmt(r[1]), fmt(cx), fmt(r[1]));
    let _ = writeln!(s, "{} {} {} {} {} {} c h", fmt(cx + rx * K), fmt(r[1]), fmt(r[2]), fmt(cy - ry * K), fmt(r[2]), fmt(cy));
}

fn shape(d: &EditDoc, ad: &Dict, rect: [f64; 4], circle: bool, s: &mut String) -> Option<([f64; 4], f64)> {
    let w = border_width(d, ad);
    let mut r = rect;
    if let Some(rd) = numbers(d, ad, b"RD")
        && rd.len() == 4
    {
        // Match hayro-interpret's RD inset order so render and print stay pixel-identical.
        r = [r[0] + rd[0], r[1] + rd[3], r[2] - rd[2], r[3] - rd[1]];
    }
    let half = w / 2.0;
    let r = [r[0] + half, r[1] + half, r[2] - half, r[3] - half];
    let (rw, rh) = (r[2] - r[0], r[3] - r[1]);
    if !(r.iter().all(|v| v.is_finite()) && rw.is_finite() && rh.is_finite() && rw > 0.0 && rh > 0.0) {
        return None;
    }
    let fill = color(d, ad, b"IC", true, s);
    let stroke = stroke_setup(d, ad, s, false);
    if !fill && stroke.is_none() {
        s.clear();
        return None;
    }
    if circle {
        ellipse(r, s);
    } else {
        let _ = writeln!(s, "{} {} {} {} re", fmt(r[0]), fmt(r[1]), fmt(rw), fmt(rh));
    }
    s.push_str(match (fill, stroke.is_some()) {
        (true, true) => "B\n",
        (true, false) => "f\n",
        _ => "S\n",
    });
    Some((r, stroke.unwrap_or(0.0)))
}

fn text_marks(d: &EditDoc, ad: &Dict, kind: &[u8], bounds: &mut Bounds, s: &mut String) -> Option<f64> {
    let q = numbers(d, ad, b"QuadPoints")?;
    if q.len() < 8 {
        return None;
    }
    if !color(d, ad, b"C", kind == b"Highlight", s) {
        if kind == b"Highlight" {
            s.push_str("1 1 0 rg\n");
        } else {
            s.push_str("0 G\n");
        }
    }
    // Same 100,000-point shared zigzag budget as hayro-interpret (`appearance.rs`).
    let mut points = 100_000_usize;
    let mut max_w = 1.0f64;
    for p in q.as_chunks::<8>().0 {
        let (ul, ur, ll, lr) = ((p[0], p[1]), (p[2], p[3]), (p[4], p[5]), (p[6], p[7]));
        for &(x, y) in &[ul, ur, ll, lr] {
            bounds.include(x, y);
        }
        let h = (ul.0 - ll.0).hypot(ul.1 - ll.1);
        if !h.is_finite() {
            return None;
        }
        let lerp = |a: (f64, f64), b: (f64, f64), t: f64| (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
        match kind {
            b"Highlight" => {
                let _ = writeln!(s, "{} {} m {} {} l {} {} l {} {} l h f", fmt(ul.0), fmt(ul.1), fmt(ur.0), fmt(ur.1), fmt(lr.0), fmt(lr.1), fmt(ll.0), fmt(ll.1));
            }
            b"Squiggly" => {
                let sw = (h / 18.0).clamp(0.5, MAX_DIMENSION);
                max_w = max_w.max(sw);
                let _ = writeln!(s, "{} w", fmt(sw));
                let (a, b) = (lerp(ll, ul, 0.05), lerp(lr, ur, 0.05));
                let len = (b.0 - a.0).hypot(b.1 - a.1);
                if !len.is_finite() {
                    return None;
                }
                let n = ((len / (h / 4.0).max(1.0)) as usize).clamp(1, 2000).min(points.max(1));
                points = points.saturating_sub(n);
                let up = lerp((0.0, 0.0), (ul.0 - ll.0, ul.1 - ll.1), 0.12);
                for i in 0..=n {
                    let pt = lerp(a, b, i as f64 / n as f64);
                    let (x, y) = if i % 2 == 1 { (pt.0 + up.0, pt.1 + up.1) } else { pt };
                    if !(x.is_finite() && y.is_finite()) {
                        return None;
                    }
                    bounds.include(x, y);
                    let _ = writeln!(s, "{} {} {}", fmt(x), fmt(y), if i == 0 { "m" } else { "l" });
                }
                s.push_str("S\n");
            }
            _ => {
                let sw = (h / 14.0).clamp(0.75, MAX_DIMENSION);
                max_w = max_w.max(sw);
                let t = if kind == b"Underline" { 0.08 } else { 0.5 };
                let (a, b) = (lerp(ll, ul, t), lerp(lr, ur, t));
                if !(a.0.is_finite() && a.1.is_finite() && b.0.is_finite() && b.1.is_finite()) {
                    return None;
                }
                let _ = writeln!(s, "{} w {} {} m {} {} l S", fmt(sw), fmt(a.0), fmt(a.1), fmt(b.0), fmt(b.1));
            }
        }
    }
    Some(max_w)
}

fn note(d: &EditDoc, ad: &Dict, rect: [f64; 4], bounds: &mut Bounds, s: &mut String) -> Option<()> {
    let (x, y, n) = (rect[0], rect[3] - 20.0, 20.0);
    if !(x.is_finite() && y.is_finite() && (x + n).is_finite() && (y + n).is_finite()) {
        return None;
    }
    bounds.include(x, y);
    bounds.include(x + n, y + n);
    if !color(d, ad, b"C", true, s) {
        s.push_str("1 0.9 0.3 rg\n");
    }
    let _ = writeln!(
        s,
        "0.2 G 0.6 w 1 j {} {} m {} {} l {} {} l {} {} l {} {} l h B",
        fmt(x + 2.0),
        fmt(y + n - 1.0),
        fmt(x + n - 6.0),
        fmt(y + n - 1.0),
        fmt(x + n - 2.0),
        fmt(y + n - 5.0),
        fmt(x + n - 2.0),
        fmt(y + 1.0),
        fmt(x + 2.0),
        fmt(y + 1.0)
    );
    for k in 0..3 {
        let ly = y + n - 7.0 - 3.5 * k as f64;
        let _ = writeln!(s, "{} {} m {} {} l S", fmt(x + 5.0), fmt(ly), fmt(x + n - 5.0), fmt(ly));
    }
    Some(())
}

struct FreeTextDa {
    font: Vec<u8>,
    size: f64,
    color: String,
}

fn parse_da(raw: &[u8]) -> FreeTextDa {
    let text = String::from_utf8_lossy(raw);
    let tokens: Vec<&str> = text.split_whitespace().collect();
    let mut out = FreeTextDa { font: b"Helv".to_vec(), size: 0.0, color: String::from("0 g") };
    for (i, t) in tokens.iter().enumerate() {
        match *t {
            "Tf" if i >= 2 => {
                if let Some(size) = tokens[i - 1].parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0) {
                    let name = tokens[i - 2].trim_start_matches('/');
                    if !name.is_empty() {
                        out.font = name.as_bytes().to_vec();
                    }
                    out.size = size.min(MAX_DIMENSION);
                }
            }
            "g" | "rg" | "k" => {
                let n = match *t {
                    "g" => 1,
                    "rg" => 3,
                    _ => 4,
                };
                if i >= n {
                    let nums: Option<Vec<f64>> = tokens[i - n..i].iter().map(|x| x.parse::<f64>().ok().filter(|v| v.is_finite())).collect();
                    if let Some(nums) = nums {
                        let mut c = String::new();
                        for v in nums {
                            let _ = write!(c, "{} ", fmt(v.clamp(0.0, 1.0)));
                        }
                        c.push_str(t);
                        out.color = c;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn pdf_name(name: &[u8], s: &mut String) {
    s.push('/');
    for &b in name {
        let regular = (0x21..=0x7E).contains(&b) && !matches!(b, b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%' | b'#');
        if regular {
            s.push(b as char);
        } else {
            let _ = write!(s, "#{b:02X}");
        }
    }
}

fn pdf_string(codes: &[u8], s: &mut String) {
    s.push('(');
    for &c in codes {
        match c {
            b'(' | b')' | b'\\' => {
                s.push('\\');
                s.push(c as char);
            }
            0x20..=0x7E => s.push(c as char),
            _ => {
                let _ = write!(s, "\\{c:03o}");
            }
        }
    }
    s.push(')');
}

fn helvetica_dict() -> Obj {
    let mut f = Dict::new();
    f.set("Type", Obj::name(b"Font"));
    f.set("Subtype", Obj::name(b"Type1"));
    f.set("BaseFont", Obj::name(b"Helvetica"));
    f.set("Encoding", Obj::name(b"WinAnsiEncoding"));
    Obj::Dict(f)
}

fn page_catalog(d: &EditDoc, page: Ref) -> Option<Dict> {
    let orig = d.st.copy_of.get(&page).copied().unwrap_or(page);
    if orig.is_new() {
        d.catalog()
    } else {
        d.sources.get(orig.src as usize).and_then(|s| d.get_dict(s.root()))
    }
}

fn resolve_da_font(d: &EditDoc, page: Ref, font_name: &[u8]) -> (Vec<u8>, Obj, [f64; 256], bool) {
    let dr_entry = page_catalog(d, page)
        .and_then(|c| d.dget(&c, b"AcroForm"))
        .and_then(|af| af.as_dict().and_then(|a| d.dget(a, b"DR")))
        .and_then(|dr| dr.as_dict().and_then(|r| d.dget(r, b"Font")))
        .and_then(|fonts| fonts.as_dict().and_then(|f| f.get(font_name).cloned()));
    let simple = dr_entry.as_ref().and_then(|o| d.resolve(o).as_dict().cloned()).filter(|fd| {
        matches!(d.dget(fd, b"Subtype").as_ref().and_then(Obj::as_name), Some(b"Type1" | b"TrueType" | b"MMType1"))
    });
    let (name, obj, fd, winansi) = match (dr_entry, simple) {
        (Some(o), Some(fd)) => {
            let winansi = match d.dget(&fd, b"Encoding") {
                Some(Obj::Name(n)) => n == b"WinAnsiEncoding",
                Some(Obj::Dict(ed)) => {
                    d.dget(&ed, b"BaseEncoding").as_ref().and_then(Obj::as_name) == Some(b"WinAnsiEncoding")
                        && d.dget(&ed, b"Differences").is_none()
                }
                _ => false,
            };
            (font_name.to_vec(), o, fd, winansi)
        }
        _ => {
            let obj = helvetica_dict();
            let fd = obj.as_dict().cloned().unwrap_or_default();
            (b"Helv".to_vec(), obj, fd, true)
        }
    };
    let base = d.dget(&fd, b"BaseFont").as_ref().and_then(Obj::as_name).unwrap_or(b"Helvetica").to_vec();
    let first = d.dget(&fd, b"FirstChar").and_then(|x| x.as_f64()).filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(0.0) as usize;
    let given: Vec<f64> = d
        .dget(&fd, b"Widths")
        .and_then(|w| w.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|x| d.resolve(x).as_f64().filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 1e6)))
        .collect();
    let mut widths = [556.0; 256];
    for (c, slot) in widths.iter_mut().enumerate() {
        *slot = given
            .get(c.wrapping_sub(first))
            .copied()
            .filter(|_| c >= first)
            .or_else(|| stamp::standard_width(&base, c as u8))
            .unwrap_or(556.0);
    }
    (name, obj, widths, winansi)
}

fn encode_text(text: &str, winansi: bool) -> Vec<u8> {
    text.chars()
        .map(|c| match c {
            '\t' => b'\t',
            _ if winansi => stamp::win_ansi_code(c).unwrap_or(b'?'),
            ' '..='ÿ' => c as u8,
            _ => b'?',
        })
        .collect()
}

fn wrap_lines(text: &str, width: f64, size: f64, widths: &[f64; 256], winansi: bool) -> Vec<String> {
    let scaled = |adv: f64| adv * size / 1000.0;
    let add = |sum: f64, codes: &[u8]| codes.iter().fold(sum, |acc, &c| acc + widths[c as usize]);
    let mut lines = Vec::new();
    for para in text.replace("\r\n", "\n").split(['\r', '\n']) {
        let mut line = String::new();
        let mut adv = 0.0;
        for word in para.split(' ') {
            let wc = encode_text(word, winansi);
            if line.is_empty() {
                line.push_str(word);
                adv = add(0.0, &wc);
                continue;
            }
            let with = add(add(adv, b" "), &wc);
            if scaled(with) > width {
                lines.push(std::mem::replace(&mut line, String::from(word)));
                adv = add(0.0, &wc);
            } else {
                line.push(' ');
                line.push_str(word);
                adv = with;
            }
        }
        lines.push(line);
    }
    lines
}

fn free_text(d: &EditDoc, page: Ref, ad: &Dict, rect: [f64; 4], s: &mut String) -> Option<(Vec<u8>, Obj)> {
    let (rw, rh) = (rect[2] - rect[0], rect[3] - rect[1]);
    if !(rw.is_finite() && rh.is_finite() && rw > 1e-9 && rh > 1e-9) {
        return None;
    }
    let w = d
        .dget(ad, b"BS")
        .and_then(|bs| bs.as_dict().and_then(|b| d.dget(b, b"W")).and_then(|w| w.as_f64()))
        .filter(|v| v.is_finite())
        .unwrap_or(0.0)
        .clamp(0.0, MAX_DIMENSION);
    let ws = fmt(w);
    if w > 0.0 && ws != "0" && rw > w && rh > w {
        if !color(d, ad, b"C", false, s) {
            s.push_str("0 G\n");
        }
        let _ = writeln!(s, "{ws} w {} {} {} {} re S", fmt(rect[0] + w / 2.0), fmt(rect[1] + w / 2.0), fmt(rw - w), fmt(rh - w));
    }
    let text = match d.dget(ad, b"Contents") {
        Some(Obj::Str(bytes)) => decode_text_raw(&bytes),
        _ => String::new(),
    };
    if text.is_empty() {
        return None;
    }
    let da_raw = match d.dget(ad, b"DA") {
        Some(Obj::Str(bytes)) => bytes,
        _ => Vec::new(),
    };
    let da = parse_da(&da_raw);
    let (fname, fobj, widths, winansi) = resolve_da_font(d, page, &da.font);
    let size = if da.size > 0.0 { da.size } else { 12.0 };
    let pad = 2.0 + w;
    let inner = rw - 2.0 * pad;
    let q = d.dget(ad, b"Q").and_then(|v| v.as_f64()).unwrap_or(0.0) as i32;
    let _ = write!(s, "q {} {} {} {} re W n BT ", fmt(rect[0]), fmt(rect[1]), fmt(rw), fmt(rh));
    pdf_name(&fname, s);
    let _ = writeln!(s, " {} Tf {}", fmt(size), da.color);
    let mut y = rect[3] - pad - size * 0.8;
    for line in wrap_lines(&text, inner, size, &widths, winansi) {
        let codes = encode_text(&line, winansi);
        let lw = codes.iter().fold(0.0, |acc, &c| acc + widths[c as usize]) * size / 1000.0;
        let x = rect[0] + pad
            + match q {
                1 => (inner - lw) / 2.0,
                2 => inner - lw,
                _ => 0.0,
            };
        if !(x.is_finite() && y.is_finite()) {
            break;
        }
        let _ = write!(s, "1 0 0 1 {} {} Tm ", fmt(x), fmt(y));
        pdf_string(&codes, s);
        s.push_str(" Tj\n");
        y -= size * 1.15;
    }
    s.push_str("ET Q\n");
    Some((fname, fobj))
}
