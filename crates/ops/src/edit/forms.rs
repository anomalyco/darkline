//! Filling AcroForm fields: text (one line or several, comb, password), check boxes, radio groups,
//! combo and list boxes. Values are written where readers look for them (`/V`, `/AS`, `/I`) with
//! an appearance stream for each widget, generated from the field's `/DA` and the form's own fonts, so
//! every reader (and printing) shows the values without regenerating anything. `ensure_appearances`
//! draws the fields that have a value but no appearance (they print blank otherwise).

use super::scripts::{Line, Setter};
use super::{EditDoc, PageGeom, rect_of, real};
use crate::pdf::{Data, Dict, Obj, Ref, StreamObj};
use crate::util::{decode_text, encode_text, invalid};
use reader_core::Result;
use std::collections::{HashMap, HashSet};
use std::fmt::Write;

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Text { multiline: bool, password: bool, comb: bool, max_len: Option<usize> },
    Check,
    Radio,
    Combo { editable: bool },
    List { multi: bool },
    /// Push buttons and signatures: not filled here.
    Other,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Value {
    Text(String),
    /// Check boxes and radio groups: the on-state set, or none (`/Off`).
    On(Option<String>),
    /// Combo and list boxes: the export values chosen.
    Choice(Vec<String>),
}

#[derive(Clone, Debug)]
pub struct Widget {
    pub annot: Ref,
    /// 0-based page, when the widget is on one.
    pub page: Option<usize>,
    /// Page space.
    pub rect: [f64; 4],
    /// The on-state this widget sets (check boxes, radio buttons).
    pub on: Option<String>,
    /// Not editable: the field's `/Ff` bit 1, or the widget's own (a widget can be locked while the
    /// rest of its field isn't). Tab skips it, and the apps don't type in or toggle it.
    pub read_only: bool,
}

#[derive(Clone, Debug)]
pub struct FormField {
    pub field: Ref,
    /// Fully qualified name.
    pub name: String,
    /// `/TU`, the name shown to people.
    pub label: Option<String>,
    pub kind: Kind,
    pub value: Value,
    /// Combo and list boxes: (export value, text shown).
    pub options: Vec<(String, String)>,
    pub read_only: bool,
    pub widgets: Vec<Widget>,
}

#[derive(Clone, Default)]
struct Inherit {
    name: String,
    ft: Option<Vec<u8>>,
    ff: i64,
}

pub(crate) fn text_of(d: &EditDoc, o: &Obj) -> Option<String> {
    match d.resolve(o) {
        Obj::Str(s) => Some(decode_text(&s)),
        Obj::Name(n) => Some(String::from_utf8_lossy(&n).into_owned()),
        Obj::Stream(s) => d.stream_decoded(&s).map(|b| decode_text(&b)),
        _ => None,
    }
}

/// An inheritable entry: the dictionary's own, else its parents'.
pub(crate) fn inherited(d: &EditDoc, r: Ref, key: &[u8]) -> Option<Obj> {
    let mut cur = Some(r);
    for _ in 0..32 {
        let dict = d.get_dict(cur?)?;
        if let Some(v) = dict.get(key) {
            return Some(d.resolve(v));
        }
        cur = dict.get(b"Parent").and_then(|p| p.as_ref());
    }
    None
}

fn on_state(d: &EditDoc, w: &Dict) -> Option<String> {
    let ap = d.dget(w, b"AP")?;
    let n = d.dget(ap.as_dict()?, b"N")?;
    n.as_dict()?.iter().map(|(k, _)| String::from_utf8_lossy(k).into_owned()).find(|k| k != "Off")
}

/// The form's fields (terminal ones, in the order of `/Fields`), with their widgets in page space.
pub fn fields(d: &EditDoc) -> Vec<FormField> {
    let Some(cat) = d.catalog() else { return vec![] };
    let Some(Obj::Dict(af)) = d.dget(&cat, b"AcroForm") else { return vec![] };
    let top: Vec<Ref> = d.dget(&af, b"Fields").and_then(|f| f.as_array().cloned()).unwrap_or_default().iter().filter_map(|x| x.as_ref()).collect();
    // Widget -> page, from the pages' annotation lists.
    let mut pages: HashMap<Ref, usize> = HashMap::new();
    for i in 0..d.page_count() {
        d.relax(i);
        let Ok(p) = d.page(i) else { continue };
        if let Some(a) = d.key(p, b"Annots").map(|a| d.resolve(&a)).and_then(|a| a.as_array().cloned()) {
            for r in a.iter().filter_map(|x| x.as_ref()) {
                pages.entry(r).or_insert(i);
            }
        }
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for f in top {
        walk(d, f, &Inherit::default(), &pages, &mut seen, &mut out, 0);
    }
    out
}

fn walk(d: &EditDoc, r: Ref, parent: &Inherit, pages: &HashMap<Ref, usize>, seen: &mut HashSet<Ref>, out: &mut Vec<FormField>, depth: usize) {
    if depth > 32 || !seen.insert(r) {
        return;
    }
    let Some(dict) = d.get_dict(r) else { return };
    let mut inh = parent.clone();
    if let Some(t) = dict.get(b"T").and_then(|t| text_of(d, t)) {
        inh.name = if inh.name.is_empty() { t } else { format!("{}.{t}", inh.name) };
    }
    if let Some(ft) = d.dget(&dict, b"FT").and_then(|f| f.as_name().map(|n| n.to_vec())) {
        inh.ft = Some(ft);
    }
    if let Some(ff) = d.dget(&dict, b"Ff").and_then(|f| f.as_f64()) {
        inh.ff = ff as i64;
    }
    let kids: Vec<Ref> = d.dget(&dict, b"Kids").and_then(|k| k.as_array().cloned()).unwrap_or_default().iter().filter_map(|x| x.as_ref()).collect();
    let (children, mut widgets): (Vec<Ref>, Vec<Ref>) = kids.into_iter().partition(|k| d.get_dict(*k).is_some_and(|kd| kd.has(b"T")));
    for c in &children {
        walk(d, *c, &inh, pages, seen, out, depth + 1);
    }
    if dict.name(b"Subtype") == Some(b"Widget") {
        widgets.insert(0, r);
    }
    if widgets.is_empty() {
        return;
    }
    let ff = inh.ff;
    let kind = match inh.ft.as_deref() {
        Some(b"Tx") => Kind::Text {
            multiline: ff & (1 << 12) != 0,
            password: ff & (1 << 13) != 0,
            comb: ff & (1 << 24) != 0,
            max_len: inherited(d, r, b"MaxLen").and_then(|m| m.as_f64()).map(|m| m as usize),
        },
        Some(b"Btn") if ff & (1 << 16) != 0 => Kind::Other,
        Some(b"Btn") if ff & (1 << 15) != 0 => Kind::Radio,
        Some(b"Btn") => Kind::Check,
        Some(b"Ch") if ff & (1 << 17) != 0 => Kind::Combo { editable: ff & (1 << 18) != 0 },
        Some(b"Ch") => Kind::List { multi: ff & (1 << 21) != 0 },
        _ => Kind::Other,
    };
    // A field with no /V is at its /DV (ISO 32000-1 §12.7.3.1: the value before the user changes
    // it); an /V there, even an empty string, is the value someone gave it.
    let v = inherited(d, r, b"V").or_else(|| inherited(d, r, b"DV"));
    let value = match &kind {
        Kind::Check | Kind::Radio => Value::On(v.and_then(|v| v.as_name().map(|n| String::from_utf8_lossy(n).into_owned())).filter(|n| n != "Off")),
        Kind::Combo { .. } | Kind::List { .. } => Value::Choice(match v {
            Some(Obj::Array(a)) => a.iter().filter_map(|x| text_of(d, x)).collect(),
            Some(o) => text_of(d, &o).into_iter().collect(),
            None => vec![],
        }),
        _ => Value::Text(v.and_then(|v| text_of(d, &v)).unwrap_or_default()),
    };
    let options = inherited(d, r, b"Opt")
        .and_then(|o| o.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|o| match d.resolve(o) {
            Obj::Array(pair) if pair.len() >= 2 => Some((text_of(d, &pair[0])?, text_of(d, &pair[1])?)),
            other => text_of(d, &other).map(|t| (t.clone(), t)),
        })
        .collect();
    let widgets = widgets
        .into_iter()
        .filter_map(|w| {
            let wd = d.get_dict(w)?;
            let page = pages.get(&w).copied();
            let user = rect_of(d, wd.get(b"Rect")?)?;
            let rect = match page.and_then(|p| d.page(p).ok()) {
                Some(pr) => super::annots::page_rect(&PageGeom::of(d, pr), user),
                None => user,
            };
            let on = matches!(kind, Kind::Check | Kind::Radio).then(|| on_state(d, &wd).unwrap_or_else(|| "Yes".into()));
            // The annotation's own /F ReadOnly (bit 7) is ignored for widgets (Table 165): a
            // widget's /Ff bit 1 is the flag that counts, beside the field's.
            let own_ff = d.dget(&wd, b"Ff").and_then(|f| f.as_f64()).unwrap_or(0.0) as i64;
            let read_only = ff & 1 != 0 || own_ff & 1 != 0;
            Some(Widget { annot: w, page, rect, on, read_only })
        })
        .collect();
    out.push(FormField { field: r, name: inh.name, label: dict.get(b"TU").and_then(|t| text_of(d, t)), kind, value, options, read_only: ff & 1 != 0, widgets });
}

/// The order Tab goes through the fields' widgets: page by page, each page's annotation order
/// (radio groups once, at their first button). Read-only fields, read-only widgets and push
/// buttons are skipped.
pub fn tab_order(fields: &[FormField]) -> Vec<(usize, usize)> {
    let mut order: Vec<(usize, usize, usize, usize)> = Vec::new();
    for (fi, f) in fields.iter().enumerate() {
        if f.read_only || f.kind == Kind::Other {
            continue;
        }
        for (wi, w) in f.widgets.iter().enumerate() {
            if w.read_only {
                continue;
            }
            order.push((w.page.unwrap_or(usize::MAX), order.len(), fi, wi));
            if f.kind == Kind::Radio {
                break;
            }
        }
    }
    order.sort_by_key(|o| (o.0, o.1));
    order.into_iter().map(|o| (o.2, o.3)).collect()
}

// ---- Appearances ----

/// A field's default appearance: its font resource name, size (0: fit) and colour operators.
pub(crate) struct Da {
    font: Vec<u8>,
    size: f64,
    color: String,
}

pub(crate) fn parse_da(s: &str) -> Da {
    let mut da = Da { font: b"Helv".to_vec(), size: 0.0, color: "0 g".into() };
    let mut stack: Vec<&str> = Vec::new();
    let mut color = Vec::new();
    for tok in s.split_whitespace() {
        match tok {
            "Tf" if stack.len() >= 2 => {
                da.font = stack[stack.len() - 2].trim_start_matches('/').as_bytes().to_vec();
                da.size = stack[stack.len() - 1].parse().unwrap_or(0.0);
                stack.clear();
            }
            "g" | "rg" | "k" => {
                color = stack.drain(..).map(String::from).collect::<Vec<_>>();
                color.push(tok.to_string());
            }
            _ => stack.push(tok),
        }
    }
    if !color.is_empty() {
        da.color = color.join(" ");
    }
    da
}

/// How a widget is drawn: `/MK`'s background and border colours, `/BS`'s border width, the `/DA`'s
/// text colour and size, `/Q`'s alignment, and `/MK /R`'s turn. What an editable form and a
/// freshly authored one share, so a field looks the same whichever made it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Look {
    pub bg: Option<[f64; 3]>,
    pub bc: Option<[f64; 3]>,
    pub bw: f64,
    pub color: [f64; 3],
    pub align: i64,
    pub rotate: i64,
}

/// A widget's look, from its own dictionary and the field's (and the form's `/DA` and `/Q`). A
/// widget's own `/DA` and `/Q` win over its field's: one field's widgets may be set at different
/// sizes (a form made by another tool puts them there), and each shows its text at its own.
pub(crate) fn look_of(d: &EditDoc, af: &Dict, field: Ref, w: Ref) -> Look {
    let wd = d.get_dict(w).unwrap_or_default();
    let mk = |key: &[u8]| -> Option<Obj> {
        let in_dict = |dict: &Dict| d.dget(dict, b"MK").and_then(|m| m.as_dict().and_then(|md| d.dget(md, key)));
        in_dict(&wd).or_else(|| d.get_dict(field).and_then(|fd| in_dict(&fd)))
    };
    let bg = mk(b"BG").and_then(|o| color_arr(d, &o));
    let bc = mk(b"BC").and_then(|o| color_arr(d, &o));
    let bs_w = |dict: &Dict| d.dget(dict, b"BS").and_then(|b| b.as_dict().and_then(|bd| d.dget(bd, b"W"))).and_then(|w| w.as_f64());
    let bw = bs_w(&wd).or_else(|| d.get_dict(field).and_then(|fd| bs_w(&fd))).unwrap_or(1.0).clamp(0.0, 24.0);
    let da = parse_da(&inherited(d, w, b"DA").or_else(|| d.dget(af, b"DA")).and_then(|x| text_of(d, &x)).unwrap_or_default());
    let align = inherited(d, w, b"Q").and_then(|x| x.as_f64()).or_else(|| d.dget(af, b"Q").and_then(|x| x.as_f64())).unwrap_or(0.0) as i64;
    let rotate = mk(b"R").and_then(|r| r.as_f64()).unwrap_or(0.0) as i64;
    Look { bg, bc, bw, color: rgb(&da.color), align: align.clamp(0, 2), rotate: rotate.rem_euclid(360) / 90 * 90 }
}

/// `/MK /BG` or `/BC`: grey, RGB (CMYK converted), 0..1.
fn color_arr(d: &EditDoc, o: &Obj) -> Option<[f64; 3]> {
    let v: Vec<f64> = d.resolve(o).as_array()?.iter().filter_map(|x| d.resolve(x).as_f64()).map(|v| v.clamp(0.0, 1.0)).collect();
    match v.as_slice() {
        [g] => Some([*g; 3]),
        [r, g, b, ..] => Some([*r, *g, *b]),
        _ => None,
    }
}

/// The font a field's appearance uses, and its widths (1/1000 em) by WinAnsi code; `simple`
/// unless it's a Type0 font (which WinAnsi codes don't address).
pub(crate) struct Font {
    name: Vec<u8>,
    obj: Obj,
    widths: Vec<f64>,
    simple: bool,
}

fn font_for(d: &EditDoc, af: &Dict, field: Ref, da: &Da) -> Font {
    let dr = inherited(d, field, b"DR").or_else(|| d.dget(af, b"DR"));
    let entry = dr.and_then(|dr| dr.as_dict().and_then(|x| d.dget(x, b"Font"))).and_then(|f| f.as_dict().and_then(|x| x.get(&da.font).cloned()));
    let (name, obj) = match entry {
        Some(o) => (da.font.clone(), o),
        None => {
            // No such font in the form's resources: Helvetica.
            let mut f = Dict::new();
            f.set("Type", Obj::name(b"Font"));
            f.set("Subtype", Obj::name(b"Type1"));
            f.set("BaseFont", Obj::name(b"Helvetica"));
            f.set("Encoding", Obj::name(b"WinAnsiEncoding"));
            (b"Helv".to_vec(), Obj::Dict(f))
        }
    };
    let fd = d.resolve(&obj).as_dict().cloned().unwrap_or_default();
    let base = fd.name(b"BaseFont").unwrap_or(b"Helvetica").to_vec();
    let simple = fd.name(b"Subtype") != Some(b"Type0");
    let first = d.dget(&fd, b"FirstChar").and_then(|x| x.as_f64()).unwrap_or(0.0) as usize;
    let given: Vec<f64> = d.dget(&fd, b"Widths").and_then(|w| w.as_array().cloned()).unwrap_or_default().iter().filter_map(|x| d.resolve(x).as_f64()).collect();
    let widths = (0..256usize)
        .map(|c| {
            given.get(c.wrapping_sub(first)).copied().filter(|_| c >= first).or_else(|| super::stamp::standard_width(&base, c as u8)).unwrap_or(556.0)
        })
        .collect();
    Font { name, obj, widths, simple }
}

/// A character's WinAnsi code in a field's font (none for a Type0 font, or one WinAnsi lacks:
/// those are set in a fallback font, `scripts`).
fn code(f: &Font, c: char) -> Option<u8> {
    if !f.simple {
        return None;
    }
    super::stamp::win_ansi(&c.to_string()).ok().and_then(|b| b.first().copied())
}

fn width(l: &Line, size: f64) -> f64 {
    l.width / 1000.0 * size
}

/// Lines of at most `max` points: by words, a word alone on its line when it doesn't fit.
fn wrap(f: &Font, set: &mut Setter, text: &str, size: f64, max: f64) -> Vec<String> {
    let mut lines = Vec::new();
    for para in text.split('\n') {
        let mut line = String::new();
        let mut lw = 0.0;
        for word in para.split(' ') {
            let mut cw = if line.is_empty() { 0.0 } else { lw + f.widths[b' ' as usize] };
            if word.chars().all(|c| code(f, c).is_some()) {
                for c in word.chars() {
                    cw += f.widths[code(f, c).unwrap_or(b'?') as usize];
                }
            } else {
                cw += set.measure(word).unwrap_or(0.0);
            }
            if cw / 1000.0 * size <= max || line.is_empty() {
                if !line.is_empty() {
                    line.push(' ');
                }
                line.push_str(word);
                lw = cw;
            } else {
                lines.push(std::mem::take(&mut line));
                line = word.to_string();
                lw = if word.chars().all(|c| code(f, c).is_some()) {
                    word.chars().map(|c| f.widths[code(f, c).unwrap_or(b'?') as usize]).sum()
                } else {
                    set.measure(word).unwrap_or(0.0)
                };
            }
        }
        lines.push(line);
    }
    lines
}

/// `text` as a line of a field's appearance ('?' for what no font has).
fn line(set: &mut Setter, text: &str) -> Line {
    set.line(text).unwrap_or_else(|_| unreachable!("a missing character is drawn as ?"))
}

/// Points kept inside the border before text starts.
fn pad(look: &Look) -> f64 {
    2.0f64.max(look.bw + 1.0)
}

/// The start of a text field's appearance: marked content, clipped to inside the border.
fn clip(w: f64, h: f64, look: &Look) -> String {
    let p = pad(look);
    format!("/Tx BMC q {p:.2} {p:.2} {:.2} {:.2} re W n\n", (w - 2.0 * p).max(0.0), (h - 2.0 * p).max(0.0))
}

/// `/MK /BG` and `/MK /BC` (at `/BS /W`) inside the appearance, so every viewer shows the field
/// on a blank page, not only the one that generated it.
fn frame(w: f64, h: f64, look: &Look) -> String {
    let mut s = String::new();
    if let Some(bg) = look.bg {
        let _ = writeln!(s, "{:.3} {:.3} {:.3} rg 0 0 {w:.2} {h:.2} re f", bg[0], bg[1], bg[2]);
    }
    if look.bw > 0.0
        && let Some(bc) = look.bc
    {
        let b = look.bw;
        let _ = writeln!(s, "{:.3} {:.3} {:.3} RG {b:.2} w {:.2} {:.2} {:.2} {:.2} re S", bc[0], bc[1], bc[2], b / 2.0, b / 2.0, (w - b).max(0.0), (h - b).max(0.0));
    }
    s
}

/// A circle's path (`m` and four `c` segments), for radio buttons and round marks.
fn circle_path(cx: f64, cy: f64, r: f64) -> String {
    let k = r * 0.5523;
    let pts = [
        (cx + r, cy),
        (cx + r, cy + k),
        (cx + k, cy + r),
        (cx, cy + r),
        (cx - k, cy + r),
        (cx - r, cy + k),
        (cx - r, cy),
        (cx - r, cy - k),
        (cx - k, cy - r),
        (cx, cy - r),
        (cx + k, cy - r),
        (cx + r, cy - k),
        (cx + r, cy),
    ];
    let mut s = format!("{:.3} {:.3} m", pts[0].0, pts[0].1);
    for c in pts[1..].chunks(3) {
        let _ = write!(s, " {:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c", c[0].0, c[0].1, c[1].0, c[1].1, c[2].0, c[2].1);
    }
    s
}

/// A radio button's round background and border.
fn circle_frame(w: f64, h: f64, look: &Look) -> String {
    let (cx, cy) = (w / 2.0, h / 2.0);
    let r = (w.min(h) / 2.0 - look.bw / 2.0).max(0.5);
    let mut s = String::new();
    if let Some(bg) = look.bg {
        let _ = writeln!(s, "{:.3} {:.3} {:.3} rg {} f", bg[0], bg[1], bg[2], circle_path(cx, cy, r));
    }
    if look.bw > 0.0
        && let Some(bc) = look.bc
    {
        let _ = writeln!(s, "{:.3} {:.3} {:.3} RG {:.2} w {} S", bc[0], bc[1], bc[2], look.bw, circle_path(cx, cy, r));
    }
    s
}

/// The mark inside a checked box or a selected radio button: vector paths, so no font has to match
/// (a check set in a symbol font showed as the wrong glyph in viewers without it).
fn mark_content(style: super::form_author::CheckStyle, radio: bool, look: &Look, w: f64, h: f64) -> String {
    use super::form_author::CheckStyle;
    let s = w.min(h);
    let c = look.color;
    let lw = (s * 0.11).max(0.8);
    if radio {
        let r = s * 0.24;
        return format!("{:.3} {:.3} {:.3} rg {} f\n", c[0], c[1], c[2], circle_path(w / 2.0, h / 2.0, r));
    }
    let mut out = format!("{:.3} {:.3} {:.3} rg {:.3} {:.3} {:.3} RG {lw:.2} w 1 J 1 j\n", c[0], c[1], c[2], c[0], c[1], c[2]);
    match style {
        CheckStyle::Check => {
            let _ = writeln!(out, "{:.2} {:.2} m {:.2} {:.2} l {:.2} {:.2} l S", w * 0.2, h * 0.5, w * 0.42, h * 0.25, w * 0.8, h * 0.78);
        }
        CheckStyle::Cross => {
            let _ = writeln!(out, "{:.2} {:.2} m {:.2} {:.2} l S", w * 0.22, h * 0.22, w * 0.78, h * 0.78);
            let _ = writeln!(out, "{:.2} {:.2} m {:.2} {:.2} l S", w * 0.78, h * 0.22, w * 0.22, h * 0.78);
        }
        CheckStyle::Circle => {
            let _ = writeln!(out, "{} f", circle_path(w / 2.0, h / 2.0, s * 0.22));
        }
        CheckStyle::Square => {
            let _ = writeln!(out, "{:.2} {:.2} {:.2} {:.2} re f", w * 0.28, h * 0.28, w * 0.44, h * 0.44);
        }
        CheckStyle::Diamond => {
            let _ = writeln!(out, "{:.2} {:.2} m {:.2} {:.2} l {:.2} {:.2} l {:.2} {:.2} l h f", w * 0.5, h * 0.22, w * 0.78, h * 0.5, w * 0.5, h * 0.78, w * 0.22, h * 0.5);
        }
        CheckStyle::Star => {
            let (cx, cy, ro, ri) = (w / 2.0, h / 2.0, s * 0.3, s * 0.13);
            out.push_str(&format!("{cx:.2} {:.2} m", cy + ro));
            for i in 1..10 {
                let r = if i % 2 == 0 { ro } else { ri };
                let a = std::f64::consts::FRAC_PI_2 + i as f64 * std::f64::consts::PI / 5.0;
                let _ = write!(out, " {:.2} {:.2} l", cx + r * a.cos(), cy + r * a.sin());
            }
            out.push_str(" h f\n");
        }
    }
    out
}

/// The style a check box was authored with (`/CStyle`; a check when absent, as other tools draw).
pub(crate) fn style_of(d: &EditDoc, field: Ref, wd: &Dict) -> super::form_author::CheckStyle {
    use super::form_author::CheckStyle;
    let n = d.dget(wd, b"CStyle").or_else(|| d.get_dict(field).and_then(|fd| d.dget(&fd, b"CStyle"))).and_then(|o| o.as_name().map(|n| n.to_vec()));
    match n.as_deref() {
        Some(b"Cross") => CheckStyle::Cross,
        Some(b"Circle") => CheckStyle::Circle,
        Some(b"Square") => CheckStyle::Square,
        Some(b"Diamond") => CheckStyle::Diamond,
        Some(b"Star") => CheckStyle::Star,
        _ => CheckStyle::Check,
    }
}

/// What a list box shows: its options, the chosen ones and the first one shown.
struct ListView<'a> {
    opts: &'a [(String, String)],
    chosen: &'a [String],
    top: usize,
}

/// A list box's normal appearance: its options from the top index, the chosen ones marked.
fn list_content(f: &Font, set: &mut Setter, da: &Da, view: ListView<'_>, look: &Look, (w, h): (f64, f64)) -> String {
    let ListView { opts, chosen, top } = view;
    let mut s = frame(w, h, look);
    s.push_str(&clip(w, h, look));
    let p = pad(look);
    let fname = String::from_utf8_lossy(&f.name).into_owned();
    let size = if da.size > 0.0 { da.size } else { 12f64.min((h - 2.0 * p).max(4.0)) };
    let lead = size * 1.25;
    let mut y = h - p;
    for (export, label) in opts.iter().skip(top.min(opts.len())) {
        if y - lead < 0.0 {
            break;
        }
        if chosen.contains(export) {
            let _ = writeln!(s, "0.72 0.82 0.95 rg {p:.2} {:.2} {:.2} {:.2} re f", y - lead, (w - 2.0 * p).max(0.0), lead);
        }
        let l = line(set, label);
        let x = match look.align {
            1 => (w - width(&l, size)) / 2.0,
            2 => w - p - width(&l, size),
            _ => p,
        };
        let _ = writeln!(s, "BT /{fname} {size:.2} Tf {:.3} {:.3} {:.3} rg {x:.2} {:.2} Td {} ET", look.color[0], look.color[1], look.color[2], y - size * 0.95, set.show(&l, &fname, size));
        y -= lead;
    }
    s.push_str("Q EMC\n");
    s
}

/// The size a text field's `text` is set at in a `w` x `h` box: the `/DA` size, else fitted (several
/// lines: the largest up to 12 pt whose wrapped lines fit the height; one line: 85% of the box
/// inside, 4 to 12 pt, smaller to fit the width but for a comb's cells).
fn fit(f: &Font, set: &mut Setter, da: &Da, kind: &Kind, text: &str, (w, h): (f64, f64), look: &Look) -> f64 {
    if da.size > 0.0 {
        return da.size;
    }
    let p = pad(look);
    let avail = (w - 2.0 * p).max(1.0);
    let (multiline, comb) = match kind {
        Kind::Text { multiline, comb, .. } => (*multiline, *comb),
        _ => (false, false),
    };
    if multiline {
        let mut size = 12.0;
        while size > 4.0 && wrap(f, set, text, size, avail).len() as f64 * size * 1.15 > h - 2.0 * p {
            size -= 0.5;
        }
        return size;
    }
    let size = ((h - 2.0 * p) * 0.85).clamp(4.0, 12.0);
    let tw = width(&line(set, text), size);
    if !comb && tw > avail { (size * avail / tw).max(4.0) } else { size }
}

/// The normal appearance of a text field or combo box showing `shown`, in a `w` x `h` box.
fn text_content(f: &Font, set: &mut Setter, da: &Da, kind: &Kind, shown: &str, (w, h): (f64, f64), look: &Look) -> String {
    let mut s = frame(w, h, look);
    s.push_str(&clip(w, h, look));
    let p = pad(look);
    let fname = String::from_utf8_lossy(&f.name).into_owned();
    let (multiline, comb, max_len, password) = match kind {
        Kind::Text { multiline, comb, max_len, password } => (*multiline, *comb, *max_len, *password),
        _ => (false, false, None, false),
    };
    let text: String = if password {
        let mask = if set.can('\u{2022}') { '\u{2022}' } else { '*' };
        std::iter::repeat_n(mask, shown.chars().count()).collect()
    } else {
        shown.to_string()
    };
    let color = format!("{:.3} {:.3} {:.3} rg", look.color[0], look.color[1], look.color[2]);
    let avail = (w - 2.0 * p).max(1.0);
    if multiline {
        let size = fit(f, set, da, kind, &text, (w, h), look);
        let lines = wrap(f, set, &text, size, avail);
        let _ = writeln!(s, "BT /{fname} {size:.2} Tf {color}");
        let (mut lx, mut ly) = (0.0, 0.0);
        for (i, text) in lines.iter().enumerate() {
            let l = line(set, text);
            let x = match look.align {
                1 => (w - width(&l, size)) / 2.0,
                2 => w - p - width(&l, size),
                _ => p,
            };
            let y = if i == 0 { h - p - size * 0.95 } else { ly - size * 1.15 };
            let _ = writeln!(s, "{:.2} {:.2} Td {}", x - lx, y - ly, set.show(&l, &fname, size));
            (lx, ly) = (x, y);
        }
        s.push_str("ET Q EMC\n");
        return s;
    }
    let b = line(set, &text);
    let size = fit(f, set, da, kind, &text, (w, h), look);
    let y = (h - size * 0.7) / 2.0;
    match (comb, max_len) {
        (true, Some(n)) if n > 0 => {
            // One character per cell, centred, with the cells' rules.
            let cell = w / n as f64;
            let widest = text.chars().map(|c| f.widths[code(f, c).unwrap_or(b'0') as usize]).fold(1.0, f64::max);
            let size = size.min((cell * 0.78) / (widest / 1000.0).max(0.01)).max(2.0);
            if let Some(line_color) = look.bc {
                let _ = writeln!(s, "{:.3} {:.3} {:.3} RG 0.5 w", line_color[0], line_color[1], line_color[2]);
                for i in 1..n {
                    let x = cell * i as f64;
                    let _ = writeln!(s, "{x:.2} {:.2} m {x:.2} {:.2} l S", p, h - p);
                }
            }
            let _ = writeln!(s, "BT /{fname} {size:.2} Tf {color}");
            let mut last = 0.0;
            for (i, c) in text.chars().take(n).enumerate() {
                let c = line(set, &c.to_string());
                let x = cell * i as f64 + (cell - width(&c, size)) / 2.0;
                let _ = writeln!(s, "{:.2} {:.2} Td {}", x - last, if i == 0 { y } else { 0.0 }, set.show(&c, &fname, size));
                last = x;
            }
            s.push_str("ET Q EMC\n");
        }
        _ => {
            let tw = width(&b, size);
            let x = match look.align {
                1 => (w - tw) / 2.0,
                2 => w - p - tw,
                _ => p,
            };
            let _ = writeln!(s, "BT /{fname} {size:.2} Tf {color} {x:.2} {y:.2} Td {} ET Q EMC", set.show(&b, &fname, size));
        }
    }
    s
}

/// A push button's appearance: its frame and its `/MK /CA` caption, centred and wrapped.
fn push_content(f: &Font, set: &mut Setter, da: &Da, caption: &str, (w, h): (f64, f64), look: &Look) -> String {
    let mut s = frame(w, h, look);
    if caption.is_empty() {
        return s;
    }
    let p = pad(look);
    let fname = String::from_utf8_lossy(&f.name).into_owned();
    let size = if da.size > 0.0 { da.size } else { ((h - 2.0 * p) * 0.5).clamp(4.0, 12.0) };
    let lines = wrap(f, set, caption, size, (w - 2.0 * p).max(1.0));
    let lead = size * 1.2;
    let top = h / 2.0 + (lines.len() as f64 - 1.0) * lead / 2.0 - size * 0.7;
    let _ = writeln!(s, "/Tx BMC q {p:.2} {p:.2} {:.2} {:.2} re W n BT /{fname} {size:.2} Tf {:.3} {:.3} {:.3} rg", (w - 2.0 * p).max(0.0), (h - 2.0 * p).max(0.0), look.color[0], look.color[1], look.color[2]);
    // Each Td moves from the previous line's start, not from the text origin.
    let (mut lx, mut ly) = (0.0, 0.0);
    for (i, text) in lines.iter().enumerate() {
        let l = line(set, text);
        let x = (w - width(&l, size)) / 2.0;
        let y = top - i as f64 * lead;
        let _ = writeln!(s, "{:.2} {:.2} Td {}", x - lx, y - ly, set.show(&l, &fname, size));
        (lx, ly) = (x, y);
    }
    s.push_str("ET Q EMC\n");
    s
}

/// A signature field's appearance: its frame and a faint line to sign on.
fn sig_content(f: &Font, set: &mut Setter, da: &Da, (w, h): (f64, f64), look: &Look) -> String {
    let mut s = frame(w, h, look);
    let p = pad(look);
    let fname = String::from_utf8_lossy(&f.name).into_owned();
    let size = if da.size > 0.0 { da.size } else { (h * 0.2).clamp(5.0, 9.0) };
    let color = "0.55 0.55 0.55";
    let _ = writeln!(s, "{color} RG 0.7 w {p:.2} {:.2} m {:.2} {:.2} l S", (h * 0.3).max(p), (w - p).max(p), (h * 0.3).max(p));
    let label = line(set, "Signature");
    let _ = writeln!(s, "BT /{fname} {size:.2} Tf {color} rg {p:.2} {:.2} Td {} ET", h - p - size, set.show(&label, &fname, size));
    s
}

pub(crate) fn form_xobject(w: f64, h: f64, content: String, font: Option<&Font>, fallbacks: &[(Vec<u8>, Ref)]) -> Obj {
    let mut f = Dict::new();
    f.set("Type", Obj::name(b"XObject"));
    f.set("Subtype", Obj::name(b"Form"));
    f.set("BBox", Obj::Array(vec![Obj::Int(0), Obj::Int(0), real(w), real(h)]));
    let mut res = Dict::new();
    if let Some(font) = font {
        let mut fonts = Dict::new();
        fonts.set(font.name.clone(), font.obj.clone());
        for (name, r) in fallbacks {
            fonts.set(name.clone(), Obj::Ref(*r));
        }
        res.set("Font", Obj::Dict(fonts));
    }
    f.set("Resources", Obj::Dict(res));
    Obj::Stream(Box::new(StreamObj { dict: f, data: Data::Bytes(content.into_bytes().into()) }))
}

/// A check box or radio button's appearances: both states, each with the box (or circle) and its
/// background, and the mark in the on state. Viewers that ignore `/NeedAppearances` still show an
/// unchecked box, and no symbol font is needed for the mark.
pub(crate) fn check_states(d: &mut EditDoc, on: &str, radio: bool, style: super::form_author::CheckStyle, look: &Look, w: f64, h: f64) -> Obj {
    let mut base = *look;
    if base.bg.is_none() && base.bc.is_none() {
        base.bg = Some([1.0; 3]);
        base.bc = Some([0.4; 3]);
    }
    let boxed = if radio { circle_frame(w, h, &base) } else { frame(w, h, &base) };
    let on_ref = d.add(form_xobject(w, h, format!("{boxed}{}", mark_content(style, radio, &base, w, h)), None, &[]));
    let off_ref = d.add(form_xobject(w, h, boxed, None, &[]));
    let mut n = Dict::new();
    n.set(on.as_bytes(), on_ref);
    n.set("Off", off_ref);
    let mut ap = Dict::new();
    ap.set("N", Obj::Dict(n));
    Obj::Dict(ap)
}

pub fn certification(d: &EditDoc) -> Option<u8> {
    let perms = d.catalog()?.get(b"Perms").map(|p| d.resolve(p))?.as_dict().cloned()?;
    let sig = d.resolve(perms.get(b"DocMDP")?).as_dict().cloned()?;
    let refs = sig.get(b"Reference").map(|r| d.resolve(r)).and_then(|r| r.as_array().cloned()).unwrap_or_default();
    let p = refs
        .iter()
        .filter_map(|r| d.resolve(r).as_dict().cloned())
        .find(|r| r.name(b"TransformMethod") == Some(b"DocMDP"))
        .and_then(|r| r.get(b"TransformParams").map(|t| d.resolve(t)).and_then(|t| t.as_dict().cloned()))
        .and_then(|t| t.get(b"P").and_then(|p| p.as_f64()))
        .unwrap_or(2.0);
    Some(p.clamp(1.0, 3.0) as u8)
}

/// Write `values` to their fields, with fresh appearances for their widgets. The form's XFA (which
/// would show other values in readers that prefer it) and usage-rights signatures (which filling
/// breaks) go: the AcroForm is what's filled. A certification (/Perms /DocMDP) stays: whether filling
/// keeps it valid is the signer's choice (`certification`), never this one's.
pub fn set(d: &mut EditDoc, values: &[(Ref, Value)]) -> Result<()> {
    let all = fields(d);
    let cat_ref = d.root().ok_or_else(|| invalid("no catalog"))?;
    let mut cat = d.get_dict(cat_ref).ok_or_else(|| invalid("no catalog"))?;
    let af_obj = cat.get(b"AcroForm").cloned().ok_or_else(|| invalid("the document has no form"))?;
    let mut af = d.resolve(&af_obj).as_dict().cloned().unwrap_or_default();
    for (r, v) in values {
        let f = all.iter().find(|f| f.field == *r).ok_or_else(|| invalid("no such form field"))?;
        if f.read_only {
            return Err(invalid(format!("{} is read-only", f.name)));
        }
        fill(d, &af, f, v)?;
    }
    if af.remove(b"XFA").is_some() {
        match af_obj {
            Obj::Ref(ar) => d.set(ar, Obj::Dict(af)),
            _ => cat.set("AcroForm", Obj::Dict(af)),
        }
    }
    if let Some(p) = cat.get(b"Perms").cloned() {
        let mut perms = d.resolve(&p).as_dict().cloned().unwrap_or_default();
        let had = perms.remove(b"UR3").is_some() | perms.remove(b"UR").is_some();
        match (had, perms.0.is_empty(), p) {
            (false, _, _) => {}
            (true, true, _) => {
                cat.remove(b"Perms");
            }
            (true, false, Obj::Ref(r)) => d.set(r, Obj::Dict(perms)),
            (true, false, _) => cat.set("Perms", Obj::Dict(perms)),
        }
    }
    if d.get_dict(cat_ref).as_ref() != Some(&cat) {
        d.set(cat_ref, Obj::Dict(cat));
    }
    Ok(())
}

fn fill(d: &mut EditDoc, af: &Dict, f: &FormField, v: &Value) -> Result<()> {
    let mut field = d.get_dict(f.field).ok_or_else(|| invalid("field object missing"))?;
    match (&f.kind, v) {
        (Kind::Check | Kind::Radio, Value::On(on)) => {
            if let Some(on) = on
                && !f.widgets.iter().any(|w| w.on.as_ref() == Some(on))
            {
                return Err(invalid(format!("{} has no state {on}", f.name)));
            }
            field.set("V", Obj::name(on.as_deref().unwrap_or("Off").as_bytes()));
        }
        (Kind::Text { .. }, Value::Text(t)) => {
            // Cleared, a field with a /DV gets an empty /V: dropping /V would leave the field
            // showing its default as its value, which isn't what clearing it means.
            if t.is_empty() && inherited(d, f.field, b"DV").is_none() {
                field.remove(b"V");
            } else {
                field.set("V", Obj::Str(encode_text(t)));
            }
        }
        (Kind::Combo { .. } | Kind::List { .. }, Value::Choice(c)) => {
            match c.as_slice() {
                [] if inherited(d, f.field, b"DV").is_none() => {
                    field.remove(b"V");
                }
                [] => {
                    field.set("V", Obj::Str(encode_text("")));
                }
                [one] => field.set("V", Obj::Str(encode_text(one))),
                many => field.set("V", Obj::Array(many.iter().map(|x| Obj::Str(encode_text(x))).collect())),
            }
            if matches!(f.kind, Kind::List { .. }) {
                let idx: Vec<Obj> = f.options.iter().enumerate().filter(|(_, (e, _))| c.contains(e)).map(|(i, _)| Obj::Int(i as i64)).collect();
                field.set("I", Obj::Array(idx));
            }
        }
        _ => return Err(invalid(format!("{} can't take that value", f.name))),
    }
    d.set(f.field, Obj::Dict(field));
    for w in &f.widgets {
        appear(d, af, f, w, v, true)?;
    }
    Ok(())
}

/// How a text widget shows its text, for typing over it in place: the size its appearance uses in
/// points (0: fitted to the box), its alignment (`/Q`: 0 left, 1 centred, 2 right), its colour
/// (RGB, 0..1), and the text's turn on the page as shown, clockwise in degrees (0, 90, 180 or 270:
/// the page's `/Rotate` less the widget's `/MK /R`). `PAD` points inside the box, as drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextLook {
    pub size: f64,
    pub align: i64,
    pub color: [f64; 3],
    pub turn: i32,
}

/// A text widget's look (`TextLook`).
pub fn text_look(d: &EditDoc, w: &Widget) -> TextLook {
    let af = d.catalog().and_then(|c| d.dget(&c, b"AcroForm")).and_then(|a| a.as_dict().cloned()).unwrap_or_default();
    let da = parse_da(&inherited(d, w.annot, b"DA").or_else(|| d.dget(&af, b"DA")).and_then(|x| text_of(d, &x)).unwrap_or_default());
    let align = inherited(d, w.annot, b"Q").and_then(|x| x.as_f64()).or_else(|| d.dget(&af, b"Q").and_then(|x| x.as_f64())).unwrap_or(0.0) as i64;
    let mk = d.get_dict(w.annot).and_then(|wd| d.dget(&wd, b"MK")).and_then(|mk| mk.as_dict().and_then(|m| d.dget(m, b"R")).and_then(|r| r.as_f64())).unwrap_or(0.0) as i32;
    let rotate = w.page.and_then(|p| d.page(p).ok()).map_or(0, |pr| super::PageGeom::of(d, pr).rotate);
    TextLook { size: da.size.max(0.0), align: align.clamp(0, 2), color: rgb(&da.color), turn: (rotate - mk).rem_euclid(360) / 90 * 90 }
}

/// The size in points text widget `w` of field `f` shows `text` at, as its appearance sets it: the
/// widget's `/DA` size, else its field's, else fitted to the box (`fit`, with the field's font).
/// What every app types over a widget at, so the text keeps its size as it's committed.
pub fn text_size(d: &EditDoc, f: &FormField, w: &Widget, text: &str) -> f64 {
    let af = d.catalog().and_then(|c| d.dget(&c, b"AcroForm")).and_then(|a| a.as_dict().cloned()).unwrap_or_default();
    let da = parse_da(&inherited(d, w.annot, b"DA").or_else(|| d.dget(&af, b"DA")).and_then(|x| text_of(d, &x)).unwrap_or_default());
    if da.size > 0.0 {
        return da.size;
    }
    // The appearance's box, as `appear` takes it: the widget's, turned with it (/MK /R).
    let wd = d.get_dict(w.annot).unwrap_or_default();
    let look = look_of(d, &af, f.field, w.annot);
    let user = wd.get(b"Rect").and_then(|r| rect_of(d, r)).unwrap_or(w.rect);
    let turn = look.rotate;
    let (mut bw, mut bh) = (user[2] - user[0], user[3] - user[1]);
    if turn.rem_euclid(180) == 90 {
        std::mem::swap(&mut bw, &mut bh);
    }
    let font = font_for(d, &af, f.field, &da);
    let shown = if matches!(f.kind, Kind::Text { password: true, .. }) { "*".repeat(text.chars().count()) } else { text.to_string() };
    let own = field_has_own_font(d, f.field);
    let (encode, widths) = (|c: char| if own { None } else { code(&font, c) }, |c: u8| font.widths[c as usize]);
    let mut set = Setter::new(&shown, &encode, &widths, Some(b'?'));
    seed_field_font(d, f.field, &mut set);
    fit(&font, &mut set, &da, &f.kind, &shown, (bw, bh), &look)
}

/// A `/DA` colour's operators (`g`, `rg` or `k`) as RGB, 0..1; black when unreadable.
pub(crate) fn rgb(ops: &str) -> [f64; 3] {
    let n: Vec<f64> = ops.split_whitespace().filter_map(|t| t.parse().ok()).map(|v: f64| v.clamp(0.0, 1.0)).collect();
    match (ops.split_whitespace().last(), n.as_slice()) {
        (Some("g"), [g]) => [*g; 3],
        (Some("rg"), [r, g, b]) => [*r, *g, *b],
        (Some("k"), [c, m, y, k]) => [(1.0 - c) * (1.0 - k), (1.0 - m) * (1.0 - k), (1.0 - y) * (1.0 - k)],
        _ => [0.0; 3],
    }
}

/// Whether a field sets its text entirely in its own face (so the base font's codes aren't used,
/// and every character is shaped by the embedded one).
fn field_has_own_font(d: &EditDoc, field: Ref) -> bool {
    d.get_dict(field).is_some_and(|fd| fd.has(b"ReaderFontFile") || fd.has(b"ReaderFontFamily"))
}

/// Offer a field's own face (an embedded font file or a system family, kept beside its
/// dictionary by `form_author`) to a text setter, so a fill draws the text in it again.
fn seed_field_font(d: &EditDoc, field: Ref, set: &mut Setter) {
    let Some(fd) = d.get_dict(field) else { return };
    if let Some(name) = fd.get(b"ReaderFontFamily").and_then(|o| text_of(d, o)) {
        if let Some((data, index)) = reader_core::fonts::family(&name, false, false) {
            let _ = set.seed(data, index);
        }
        return;
    }
    let Some(file) = fd.get(b"ReaderFontFile") else { return };
    let Obj::Stream(sd) = d.resolve(file) else { return };
    let Some(bytes) = d.stream_decoded(&sd) else { return };
    if bytes.is_empty() {
        return;
    }
    let index = fd.get(b"ReaderFontIndex").and_then(|o| d.resolve(o).as_f64()).unwrap_or(0.0).max(0.0) as u32;
    let _ = set.seed(std::sync::Arc::new(bytes), index);
}

/// Give widget `w` of field `f` the appearance of value `v`. `force` writes it even when the
/// widget already has one for its state (authoring and edits do; filling only when needed).
fn appear(d: &mut EditDoc, af: &Dict, f: &FormField, w: &Widget, v: &Value, force: bool) -> Result<()> {
    let mut wd = d.get_dict(w.annot).ok_or_else(|| invalid("widget object missing"))?;
    let user = wd.get(b"Rect").and_then(|r| rect_of(d, r)).unwrap_or([0.0; 4]);
    let look = look_of(d, af, f.field, w.annot);
    // The appearance's box: the widget's, turned with it (/MK /R).
    let (mut bw, mut bh) = (user[2] - user[0], user[3] - user[1]);
    if look.rotate.rem_euclid(180) == 90 {
        std::mem::swap(&mut bw, &mut bh);
    }
    match (&f.kind, v) {
        (Kind::Check | Kind::Radio, Value::On(on)) => {
            let mine = w.on.clone().unwrap_or_else(|| "Yes".into());
            let has = d.dget(&wd, b"AP").and_then(|ap| ap.as_dict().and_then(|a| d.dget(a, b"N"))).and_then(|n| n.as_dict().map(|n| n.has(mine.as_bytes()))).unwrap_or(false);
            if force || !has {
                let style = style_of(d, f.field, &wd);
                let ap = check_states(d, &mine, f.kind == Kind::Radio, style, &look, bw, bh);
                wd.set("AP", ap);
            }
            wd.set("AS", Obj::name(if on.as_deref() == Some(mine.as_str()) { mine.as_bytes() } else { b"Off" }));
        }
        (Kind::Text { .. } | Kind::Combo { .. } | Kind::List { .. }, _) => {
            let da = parse_da(&inherited(d, w.annot, b"DA").or_else(|| d.dget(af, b"DA")).and_then(|x| text_of(d, &x)).unwrap_or_default());
            let font = font_for(d, af, f.field, &da);
            let shown = match v {
                Value::Text(t) => t.clone(),
                Value::Choice(_) if matches!(f.kind, Kind::List { .. }) => f.options.iter().map(|(_, l)| l.as_str()).collect::<Vec<_>>().join("\n"),
                Value::Choice(c) => c.first().map(|e| f.options.iter().find(|(x, _)| x == e).map_or(e.clone(), |(_, s)| s.clone())).unwrap_or_default(),
                Value::On(_) => String::new(),
            };
            // What the field's font lacks is set in a font of the system's that has it, embedded.
            let own = field_has_own_font(d, f.field);
            let (encode, widths) = (|c: char| if own { None } else { code(&font, c) }, |c: u8| font.widths[c as usize]);
            let mut set = Setter::new(&shown, &encode, &widths, Some(b'?'));
            seed_field_font(d, f.field, &mut set);
            let content = match v {
                Value::Choice(c) if matches!(f.kind, Kind::List { .. }) => {
                    let top = inherited(d, f.field, b"TI").and_then(|x| x.as_f64()).unwrap_or(0.0).max(0.0) as usize;
                    list_content(&font, &mut set, &da, ListView { opts: &f.options, chosen: c, top }, &look, (bw, bh))
                }
                _ => text_content(&font, &mut set, &da, &f.kind, &shown, (bw, bh), &look),
            };
            let fallbacks = set.fonts(d);
            let mut xo = form_xobject(bw, bh, content, Some(&font), &fallbacks);
            if look.rotate != 0
                && let Obj::Stream(s) = &mut xo
            {
                let m = match look.rotate.rem_euclid(360) {
                    90 => [0.0, 1.0, -1.0, 0.0, bh, 0.0],
                    180 => [-1.0, 0.0, 0.0, -1.0, bw, bh],
                    _ => [0.0, -1.0, 1.0, 0.0, 0.0, bw],
                };
                s.dict.set("Matrix", Obj::Array(m.iter().map(|x| real(*x)).collect()));
            }
            let r = d.add(xo);
            let mut ap = Dict::new();
            ap.set("N", r);
            wd.set("AP", Obj::Dict(ap));
        }
        (Kind::Other, _) => {
            // Push buttons draw their caption; signature fields a faint line to sign on.
            let da = parse_da(&inherited(d, w.annot, b"DA").or_else(|| d.dget(af, b"DA")).and_then(|x| text_of(d, &x)).unwrap_or_default());
            let font = font_for(d, af, f.field, &da);
            let caption = d.dget(&wd, b"MK").and_then(|m| m.as_dict().and_then(|md| d.dget(md, b"CA"))).and_then(|c| text_of(d, &c)).unwrap_or_default();
            let own = field_has_own_font(d, f.field);
            let (encode, widths) = (|c: char| if own { None } else { code(&font, c) }, |c: u8| font.widths[c as usize]);
            let mut set = Setter::new(&caption, &encode, &widths, Some(b'?'));
            seed_field_font(d, f.field, &mut set);
            let sig = inherited(d, f.field, b"FT").and_then(|o| o.as_name().map(|n| n.to_vec())) == Some(b"Sig".to_vec());
            let content = if sig { sig_content(&font, &mut set, &da, (bw, bh), &look) } else { push_content(&font, &mut set, &da, &caption, (bw, bh), &look) };
            let fallbacks = set.fonts(d);
            let mut xo = form_xobject(bw, bh, content, Some(&font), &fallbacks);
            if look.rotate != 0
                && let Obj::Stream(s) = &mut xo
            {
                let m = match look.rotate.rem_euclid(360) {
                    90 => [0.0, 1.0, -1.0, 0.0, bh, 0.0],
                    180 => [-1.0, 0.0, 0.0, -1.0, bw, bh],
                    _ => [0.0, -1.0, 1.0, 0.0, 0.0, bw],
                };
                s.dict.set("Matrix", Obj::Array(m.iter().map(|x| real(*x)).collect()));
            }
            let r = d.add(xo);
            let mut ap = Dict::new();
            ap.set("N", r);
            wd.set("AP", Obj::Dict(ap));
        }
        _ => {}
    }
    d.set(w.annot, Obj::Dict(wd));
    Ok(())
}

/// Draw every field that has a value but no appearance for it (text and choice fields without
/// `/AP /N`; check boxes without an appearance for their state), as printing needs. A field with
/// no `/V` is at its `/DV`, drawn like a value: the default value shows if nothing is set. A form
/// that says `/NeedAppearances true` declares its text and choice appearances stale: those are all
/// drawn again. Returns how many widgets were drawn.
pub fn ensure_appearances(d: &mut EditDoc) -> Result<usize> {
    let Some(af) = d.catalog().and_then(|c| d.dget(&c, b"AcroForm")).and_then(|a| a.as_dict().cloned()) else { return Ok(0) };
    let stale = matches!(d.dget(&af, b"NeedAppearances"), Some(Obj::Bool(true)));
    let mut n = 0;
    for f in fields(d) {
        if f.kind == Kind::Other {
            continue;
        }
        for w in &f.widgets {
            let wd = d.get_dict(w.annot).unwrap_or_default();
            let normal = d.dget(&wd, b"AP").and_then(|ap| ap.as_dict().and_then(|a| d.dget(a, b"N")));
            let missing = match (&f.kind, &normal) {
                (_, None) => true,
                (Kind::Check | Kind::Radio, Some(Obj::Dict(states))) => w.on.as_ref().is_some_and(|on| !states.has(on.as_bytes())),
                (Kind::Check | Kind::Radio, _) => false,
                _ => stale,
            };
            if missing {
                appear(d, &af, &f, w, &f.value, false)?;
                n += 1;
            }
        }
    }
    Ok(n)
}

/// Redraw the appearances of the named fields (all when `only` is None) from their values and
/// look, as authoring and edits do: both states of a check box, the caption of a push button, the
/// frame of a signature field. Returns how many widgets were drawn.
pub(crate) fn redraw(d: &mut EditDoc, only: Option<&[String]>) -> Result<usize> {
    let Some(af) = d.catalog().and_then(|c| d.dget(&c, b"AcroForm")).and_then(|a| a.as_dict().cloned()) else { return Ok(0) };
    let mut n = 0;
    for f in fields(d) {
        if only.is_some_and(|names| !names.contains(&f.name)) {
            continue;
        }
        for w in &f.widgets {
            appear(d, &af, &f, w, &f.value, true)?;
            n += 1;
        }
    }
    Ok(n)
}

/// Remove `/NeedAppearances`: every appearance this document needs was just written, so viewers
/// show ours rather than regenerating them from `/DA` (which needs a font they may not have).
pub(crate) fn clear_need_appearances(d: &mut EditDoc) -> Result<()> {
    let Some(cat_ref) = d.root() else { return Ok(()) };
    let mut cat = d.get_dict(cat_ref).ok_or_else(|| invalid("no catalog"))?;
    let Some(af_obj) = cat.get(b"AcroForm").cloned() else { return Ok(()) };
    let mut af = d.resolve(&af_obj).as_dict().cloned().unwrap_or_default();
    if af.remove(b"NeedAppearances").is_none() {
        return Ok(());
    }
    match af_obj {
        Obj::Ref(ar) => d.set(ar, Obj::Dict(af)),
        _ => {
            cat.set("AcroForm", Obj::Dict(af));
            d.set(cat_ref, Obj::Dict(cat));
        }
    }
    Ok(())
}
