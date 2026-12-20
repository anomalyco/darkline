//! Plugin vector recipes: a bounded page-space rectangle holding paths and single-line text, drawn
//! as a native PDF Form XObject through the existing placed-page operation. The recipe's
//! coordinates are page-space points from the displayed page's top-left (y down), local to its
//! rectangle; text x/y is the top-left of the line's box, set in Helvetica (WinAnsi). Bounds are
//! checked against the page and the rectangle, including stroke radius and text advance.

use super::fonts::{FontSpec, StandardFont, vertical_metrics};
use super::images::fmt;
use super::picture::PlaceOpts;
use super::stamp::{pdf_string, win_ansi_code};
use reader_core::Document;
use serde_json::{Map, Value};
use std::fmt::Write as _;
use std::sync::Arc;

const EPS: f64 = 1e-4;
const MAX_ITEMS: usize = 4096;
const MAX_PATH_COMMANDS: usize = 65_536;
const MAX_TEXT_BYTES: usize = 4096;

struct Spec {
    rect: [f64; 4],
    items: Vec<Item>,
}

enum Item {
    Path {
        cmds: Vec<Cmd>,
        fill: Option<[u8; 3]>,
        stroke: Option<[u8; 3]>,
        width: f64,
    },
    Text {
        codes: Vec<u8>,
        x: f64,
        y: f64,
        size: f64,
        fill: [u8; 3],
    },
}

enum Cmd {
    Move([f64; 2]),
    Line([f64; 2]),
    Quad([f64; 2], [f64; 2]),
    Cubic([f64; 2], [f64; 2], [f64; 2]),
    Close,
}

/// A plugin's vector recipe on `page` (0-based) as one edit operation. The operation draws the
/// recipe's paths and text as a true native PDF Form XObject filling `rect`, upright in page space
/// whatever the page's rotation or crop. Out-of-bounds recipes and malformed items are refused.
pub fn stamp(doc: &Document, page: usize, recipe: &Value) -> Result<crate::edit::Op, String> {
    super::plugin::reject_protected(doc)?;
    stamp_after_policy(doc, page, recipe)
}

/// The recipe operation after the caller already ran [`super::plugin::reject_protected`].
pub(crate) fn stamp_after_policy(doc: &Document, page: usize, recipe: &Value) -> Result<crate::edit::Op, String> {
    if page >= doc.page_count() {
        return Err(format!(
            "page {} is outside a {}-page document",
            page + 1,
            doc.page_count()
        ));
    }
    let size = doc
        .page_size(page)
        .map_err(|e| format!("page {} has no readable size: {e}", page + 1))?;
    let spec = parse(recipe)?;
    let [x, y, w, h] = spec.rect;
    if x < -EPS || y < -EPS || x + w > size.w as f64 + EPS || y + h > size.h as f64 + EPS {
        return Err("the recipe rect leaves the page".into());
    }
    let (content, has_text) = operators(&spec);
    let bytes = pdf_file(w, h, &content, has_text);
    Ok(crate::edit::Op::PlacePdfPage {
        page,
        bytes: Arc::new(bytes),
        src_page: 0,
        rect: [x, y, x + w, y + h],
        opts: PlaceOpts::default(),
    })
}

fn parse(value: &Value) -> Result<Spec, String> {
    let obj = as_object(value, "the vector recipe")?;
    no_extra(obj, &["rect", "items"], "the vector recipe")?;
    let rect_value = field(obj, "rect", "the vector recipe")?;
    let rect_array = as_array(rect_value, "the recipe rect")?;
    if rect_array.len() != 4 {
        return Err("the recipe rect needs four numbers [x, y, w, h]".into());
    }
    let mut rect = [0.0; 4];
    for (i, v) in rect_array.iter().enumerate() {
        rect[i] = number(v, "a recipe rect coordinate")?;
    }
    if rect[2] <= 0.0 || rect[3] <= 0.0 {
        return Err("the recipe rect needs a positive width and height".into());
    }
    let items_value = field(obj, "items", "the vector recipe")?;
    let items_array = as_array(items_value, "the recipe items")?;
    if items_array.is_empty() {
        return Err("the recipe has no items".into());
    }
    if items_array.len() > MAX_ITEMS {
        return Err(format!("the recipe has too many items (at most {MAX_ITEMS})"));
    }
    let mut items = Vec::with_capacity(items_array.len());
    for (i, item) in items_array.iter().enumerate() {
        items.push(parse_item(item, i + 1, rect[2], rect[3])?);
    }
    Ok(Spec { rect, items })
}

fn parse_item(value: &Value, n: usize, width: f64, height: f64) -> Result<Item, String> {
    let what = format!("item {n}");
    let obj = as_object(value, &what)?;
    let has_path = obj.contains_key("path");
    let has_text = obj.contains_key("text");
    if has_path && has_text {
        return Err(format!("{what} has both a path and text"));
    }
    if !has_path && !has_text {
        return Err(format!("{what} needs a path or text"));
    }
    if has_path {
        no_extra(obj, &["path", "fill", "stroke", "width"], &what)?;
        let fill = match obj.get("fill") {
            Some(v) => Some(color(v, &what)?),
            None => None,
        };
        let stroke = match obj.get("stroke") {
            Some(v) => Some(color(v, &what)?),
            None => None,
        };
        if fill.is_none() && stroke.is_none() {
            return Err(format!("{what} path needs a fill or a stroke"));
        }
        let width_value = match obj.get("width") {
            Some(v) => number(v, &format!("{what} width"))?,
            None => 1.0,
        };
        if width_value <= 0.0 || width_value > 100_000.0 {
            return Err(format!("{what} width must be a positive finite number"));
        }
        let path_value = obj.get("path").ok_or_else(|| format!("{what} path is missing"))?;
        let cmds = parse_path(path_value, &what)?;
        let pad = if stroke.is_some() { width_value / 2.0 } else { 0.0 };
        for cmd in &cmds {
            match cmd {
                Cmd::Move(p) | Cmd::Line(p) => check_local(*p, pad, width, height, &what)?,
                Cmd::Quad(a, b) => {
                    check_local(*a, pad, width, height, &what)?;
                    check_local(*b, pad, width, height, &what)?;
                }
                Cmd::Cubic(a, b, c) => {
                    check_local(*a, pad, width, height, &what)?;
                    check_local(*b, pad, width, height, &what)?;
                    check_local(*c, pad, width, height, &what)?;
                }
                Cmd::Close => {}
            }
        }
        Ok(Item::Path {
            cmds,
            fill,
            stroke,
            width: width_value,
        })
    } else {
        let what = format!("{what} text");
        no_extra(obj, &["text", "x", "y", "size", "fill"], &what)?;
        let text = match obj.get("text") {
            Some(Value::String(s)) => s,
            Some(_) => return Err(format!("{what} must be a string")),
            None => return Err(format!("{what} is missing")),
        };
        if text.is_empty() {
            return Err(format!("{what} is empty"));
        }
        if text.len() > MAX_TEXT_BYTES {
            return Err(format!("{what} is too long (at most {MAX_TEXT_BYTES} bytes)"));
        }
        let x = number(field(obj, "x", &what)?, &format!("{what} x"))?;
        let y = number(field(obj, "y", &what)?, &format!("{what} y"))?;
        let size = number(field(obj, "size", &what)?, &format!("{what} size"))?;
        if size <= 0.0 || size > 10_000.0 {
            return Err(format!("{what} size must be a positive finite number"));
        }
        let fill = color(field(obj, "fill", &what)?, &what)?;
        let mut codes = Vec::with_capacity(text.len());
        let mut advance = 0.0;
        for c in text.chars() {
            let code = win_ansi_code(c).ok_or_else(|| format!("{what}: `{c}` can't be set in Helvetica (WinAnsi)"))?;
            codes.push(code);
            advance += StandardFont::Helvetica.width(code);
        }
        let text_width = advance * size / 1000.0;
        let (ascent, descent) = vertical_metrics(&FontSpec::Standard(StandardFont::Helvetica), size);
        if x < -EPS || y < -EPS || x + text_width > width + EPS || y + ascent + descent > height + EPS {
            return Err(format!("{what} leaves the recipe rect"));
        }
        Ok(Item::Text {
            codes,
            x,
            y,
            size,
            fill,
        })
    }
}

fn parse_path(value: &Value, what: &str) -> Result<Vec<Cmd>, String> {
    let context = format!("{what} path");
    let array = as_array(value, &context)?;
    if array.is_empty() {
        return Err(format!("{context} is empty"));
    }
    if array.len() > MAX_PATH_COMMANDS {
        return Err(format!("{context} has too many commands (at most {MAX_PATH_COMMANDS})"));
    }
    let mut cmds = Vec::with_capacity(array.len());
    let (mut started, mut drew) = (false, false);
    let mut current: Option<[f64; 2]> = None;
    let mut start = [0.0; 2];
    for (i, command) in array.iter().enumerate() {
        let cmd = as_array(command, &format!("{context} command {}", i + 1))?;
        let op = match cmd.first().and_then(|v| v.as_str()) {
            Some(s) => s,
            None => return Err(format!("{context} command {} must start with a command name", i + 1)),
        };
        let number_at = |at: usize, name: &str| -> Result<f64, String> {
            let v = cmd
                .get(at)
                .ok_or_else(|| format!("{context} command {op} is missing coordinates"))?;
            number(v, &format!("{context} {name}"))
        };
        let point = |at: usize, name: &str| -> Result<[f64; 2], String> {
            Ok([number_at(at, name)?, number_at(at + 1, name)?])
        };
        match op {
            "M" => {
                if cmd.len() != 3 {
                    return Err(format!("{context} M needs x y"));
                }
                let p = point(1, "M coordinate")?;
                started = true;
                start = p;
                current = Some(p);
                cmds.push(Cmd::Move(p));
            }
            "L" => {
                if !started || current.is_none() {
                    return Err(format!("{context} must start with M"));
                }
                if cmd.len() != 3 {
                    return Err(format!("{context} L needs x y"));
                }
                let p = point(1, "L coordinate")?;
                current = Some(p);
                cmds.push(Cmd::Line(p));
                drew = true;
            }
            "Q" => {
                if !started || current.is_none() {
                    return Err(format!("{context} must start with M"));
                }
                if cmd.len() != 5 {
                    return Err(format!("{context} Q needs control x y and end x y"));
                }
                let c = point(1, "Q control")?;
                let p = point(3, "Q end")?;
                current = Some(p);
                cmds.push(Cmd::Quad(c, p));
                drew = true;
            }
            "C" => {
                if !started || current.is_none() {
                    return Err(format!("{context} must start with M"));
                }
                if cmd.len() != 7 {
                    return Err(format!("{context} C needs two controls x y and end x y"));
                }
                let a = point(1, "C control")?;
                let b = point(3, "C control")?;
                let p = point(5, "C end")?;
                current = Some(p);
                cmds.push(Cmd::Cubic(a, b, p));
                drew = true;
            }
            "Z" => {
                if !started || current.is_none() {
                    return Err(format!("{context} must start with M"));
                }
                if cmd.len() != 1 {
                    return Err(format!("{context} Z takes no coordinates"));
                }
                current = Some(start);
                cmds.push(Cmd::Close);
            }
            other => return Err(format!("{context} has an unknown command `{other}`")),
        }
    }
    if !started {
        return Err(format!("{context} must start with M"));
    }
    if !drew {
        return Err(format!("{context} needs a line or curve"));
    }
    Ok(cmds)
}

fn check_local(p: [f64; 2], pad: f64, width: f64, height: f64, what: &str) -> Result<(), String> {
    if p[0] - pad < -EPS || p[1] - pad < -EPS || p[0] + pad > width + EPS || p[1] + pad > height + EPS {
        return Err(format!("{what} lies outside the recipe rect"));
    }
    Ok(())
}

fn operators(spec: &Spec) -> (String, bool) {
    let height = spec.rect[3];
    let mut out = String::new();
    let _ = writeln!(out, "q 0 0 {} {} re W n", fmt(spec.rect[2]), fmt(height));
    let mut has_text = false;
    for item in &spec.items {
        match item {
            Item::Path {
                cmds,
                fill,
                stroke,
                width,
            } => {
                out.push_str("q\n");
                if let Some(c) = fill {
                    let _ = writeln!(
                        out,
                        "{} {} {} rg",
                        fmt(c[0] as f64 / 255.0),
                        fmt(c[1] as f64 / 255.0),
                        fmt(c[2] as f64 / 255.0)
                    );
                }
                if let Some(c) = stroke {
                    let _ = writeln!(
                        out,
                        "{} {} {} RG",
                        fmt(c[0] as f64 / 255.0),
                        fmt(c[1] as f64 / 255.0),
                        fmt(c[2] as f64 / 255.0)
                    );
                    let _ = writeln!(out, "{} w", fmt(*width));
                }
                let mut current = [0.0; 2];
                let mut start = [0.0; 2];
                for cmd in cmds {
                    match cmd {
                        Cmd::Move(p) => {
                            let (x, y) = to_form(*p, height);
                            let _ = writeln!(out, "{} {} m", fmt(x), fmt(y));
                            current = *p;
                            start = *p;
                        }
                        Cmd::Line(p) => {
                            let (x, y) = to_form(*p, height);
                            let _ = writeln!(out, "{} {} l", fmt(x), fmt(y));
                            current = *p;
                        }
                        Cmd::Quad(control, end) => {
                            let p0 = to_form(current, height);
                            let p1 = to_form(*control, height);
                            let p2 = to_form(*end, height);
                            let c1 = (p0.0 + 2.0 / 3.0 * (p1.0 - p0.0), p0.1 + 2.0 / 3.0 * (p1.1 - p0.1));
                            let c2 = (p2.0 + 2.0 / 3.0 * (p1.0 - p2.0), p2.1 + 2.0 / 3.0 * (p1.1 - p2.1));
                            let _ = writeln!(
                                out,
                                "{} {} {} {} {} {} c",
                                fmt(c1.0),
                                fmt(c1.1),
                                fmt(c2.0),
                                fmt(c2.1),
                                fmt(p2.0),
                                fmt(p2.1)
                            );
                            current = *end;
                        }
                        Cmd::Cubic(a, b, end) => {
                            let (ax, ay) = to_form(*a, height);
                            let (bx, by) = to_form(*b, height);
                            let (ex, ey) = to_form(*end, height);
                            let _ = writeln!(
                                out,
                                "{} {} {} {} {} {} c",
                                fmt(ax),
                                fmt(ay),
                                fmt(bx),
                                fmt(by),
                                fmt(ex),
                                fmt(ey)
                            );
                            current = *end;
                        }
                        Cmd::Close => {
                            out.push_str("h\n");
                            current = start;
                        }
                    }
                }
                out.push_str(match (fill.is_some(), stroke.is_some()) {
                    (true, true) => "B\n",
                    (true, false) => "f\n",
                    (false, true) => "S\n",
                    (false, false) => unreachable!("a path needs a fill or a stroke"),
                });
                out.push_str("Q\n");
            }
            Item::Text {
                codes,
                x,
                y,
                size,
                fill,
            } => {
                has_text = true;
                let (ascent, _) = vertical_metrics(&FontSpec::Standard(StandardFont::Helvetica), *size);
                let baseline = height - (*y + ascent);
                out.push_str("q\n");
                let _ = writeln!(
                    out,
                    "{} {} {} rg",
                    fmt(fill[0] as f64 / 255.0),
                    fmt(fill[1] as f64 / 255.0),
                    fmt(fill[2] as f64 / 255.0)
                );
                let _ = writeln!(
                    out,
                    "BT /F0 {} Tf 1 0 0 1 {} {} Tm {} Tj ET",
                    fmt(*size),
                    fmt(*x),
                    fmt(baseline),
                    pdf_string(codes)
                );
                out.push_str("Q\n");
            }
        }
    }
    out.push_str("Q\n");
    (out, has_text)
}

fn to_form(p: [f64; 2], height: f64) -> (f64, f64) {
    (p[0], height - p[1])
}

/// A one-page PDF holding the Form XObject's content, carried into the edit as a Form XObject by
/// `Op::PlacePdfPage`. Keeping the page self-contained (inline font dictionary, no references to
/// other objects besides its own content) means saving needs no source for the recipe.
fn pdf_file(width: f64, height: f64, content: &str, has_text: bool) -> Vec<u8> {
    let resources = if has_text {
        "/Resources<</Font<</F0<</Type/Font/Subtype/Type1/BaseFont/Helvetica/Encoding/WinAnsiEncoding>>>>>>"
    } else {
        "/Resources<<>>"
    };
    let page = format!(
        "<</Type/Page/Parent 2 0 R/MediaBox[0 0 {} {}]{} /Contents 4 0 R>>",
        fmt(width),
        fmt(height),
        resources
    );
    let bodies = [
        "<</Type/Catalog/Pages 2 0 R>>".to_string(),
        "<</Type/Pages/Kids[3 0 R]/Count 1>>".to_string(),
        page,
        format!("<</Length {}>>\nstream\n{}endstream", content.len(), content),
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::with_capacity(bodies.len());
    for (i, body) in bodies.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{}\nendobj\n", i + 1, body).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", bodies.len() + 1).as_bytes());
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n\r\n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<</Size {}/Root 1 0 R>>\nstartxref\n{xref}\n%%EOF\n",
            bodies.len() + 1
        )
        .as_bytes(),
    );
    out
}

fn as_object<'a>(v: &'a Value, what: &str) -> Result<&'a Map<String, Value>, String> {
    v.as_object().ok_or_else(|| format!("{what} must be an object"))
}

fn as_array<'a>(v: &'a Value, what: &str) -> Result<&'a Vec<Value>, String> {
    v.as_array().ok_or_else(|| format!("{what} must be an array"))
}

fn field<'a>(obj: &'a Map<String, Value>, key: &str, what: &str) -> Result<&'a Value, String> {
    obj.get(key).ok_or_else(|| format!("{what} is missing `{key}`"))
}

fn no_extra(obj: &Map<String, Value>, allowed: &[&str], what: &str) -> Result<(), String> {
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(format!("{what} has an unknown field `{key}`"));
        }
    }
    Ok(())
}

fn number(v: &Value, what: &str) -> Result<f64, String> {
    match v {
        Value::Number(n) => n
            .as_f64()
            .filter(|x| x.is_finite())
            .ok_or_else(|| format!("{what} must be a finite number")),
        _ => Err(format!("{what} must be a number")),
    }
}

fn color(v: &Value, what: &str) -> Result<[u8; 3], String> {
    let n = match v {
        Value::Number(n) => n
            .as_f64()
            .ok_or_else(|| format!("{what} colour must be an integer RGB value"))?,
        _ => return Err(format!("{what} colour must be an integer RGB value")),
    };
    if !n.is_finite() || n.fract() != 0.0 || !(0.0..=16_777_215.0).contains(&n) {
        return Err(format!("{what} colour must be an integer from 0 to 16777215 (RGB)"));
    }
    let n = n as u32;
    Ok([((n >> 16) & 0xff) as u8, ((n >> 8) & 0xff) as u8, (n & 0xff) as u8])
}
