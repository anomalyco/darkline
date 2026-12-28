//! `draw`, `add-text` and `add-image`: shapes and text drawn into a page's content, and an image
//! placed on it, turned, faded, beneath or over the page. Coordinates are points from the
//! displayed page's top-left, y down, as every command takes them.

use crate::Global;
use crate::cmd::edit::{EditFiles, edit_each};
use crate::cmd::render::parse_color;
use crate::out::Fail;
use clap::{Args, ValueEnum};
use reader_ops::edit::{self, DrawItem, PaintStyle, ShapeCmd, TextBox};
use std::path::Path;
use std::sync::Arc;

/// Numbers split by commas, exactly `n` of them.
fn coords(s: &str, n: usize, flag: &str) -> Result<Vec<f64>, Fail> {
    let v: Vec<f64> = s.split(',').map(|x| x.trim().parse::<f64>()).collect::<Result<_, _>>().map_err(|_| Fail::usage(format!("{flag} takes {n} numbers separated by commas")))?;
    if v.len() != n || v.iter().any(|x| !x.is_finite()) {
        return Err(Fail::usage(format!("{flag} takes {n} numbers separated by commas")));
    }
    Ok(v)
}

/// A colour's RGB, 0..1 (opaque).
fn rgb(s: &str) -> Result<[f64; 3], Fail> {
    let c = parse_color(s)?;
    if c[3] == 0 {
        return Err(Fail::usage("a shape's colour can't be transparent: leave the fill or the stroke out"));
    }
    Ok([c[0] as f64 / 255.0, c[1] as f64 / 255.0, c[2] as f64 / 255.0])
}

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq)]
pub enum CapArg {
    Butt,
    Round,
    Square,
}

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq)]
pub enum JoinArg {
    Miter,
    Round,
    Bevel,
}

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq)]
pub enum AlignArg {
    Left,
    Center,
    Right,
}

#[derive(Args, Debug)]
pub struct DrawArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// The page (1-based).
    #[arg(short, long)]
    pub page: usize,
    /// A rectangle, `x,y,w,h` (a negative width or height turns it the other way).
    #[arg(long, value_name = "X,Y,W,H")]
    pub rect: Option<String>,
    /// Corner radius of --rect, points.
    #[arg(long, default_value_t = 0.0, requires = "rect")]
    pub radius: f64,
    /// A line, `x1,y1,x2,y2`.
    #[arg(long, value_name = "X1,Y1,X2,Y2")]
    pub line: Option<String>,
    /// An ellipse filling `x,y,w,h`.
    #[arg(long, value_name = "X,Y,W,H")]
    pub ellipse: Option<String>,
    /// A closed polygon, `x,y;x2,y2;...`.
    #[arg(long, value_name = "X,Y;X,Y")]
    pub polygon: Option<String>,
    /// An open polyline, `x,y;x2,y2;...`.
    #[arg(long, value_name = "X,Y;X,Y")]
    pub polyline: Option<String>,
    /// A path: `M x y L x y C x1 y1 x2 y2 x y Z` (commas or spaces).
    #[arg(long, value_name = "SPEC")]
    pub path: Option<String>,
    /// Fill colour: a name (black, red, gray...) or #rrggbb.
    #[arg(long)]
    pub fill: Option<String>,
    /// Stroke colour: a name or #rrggbb.
    #[arg(long)]
    pub stroke: Option<String>,
    /// Stroke width, points.
    #[arg(long, default_value_t = 1.0)]
    pub width: f64,
    /// Dash pattern, points (`4,2`).
    #[arg(long, value_name = "A,B")]
    pub dash: Option<String>,
    /// How a stroke's ends look.
    #[arg(long, value_enum, default_value_t = CapArg::Butt)]
    pub line_cap: CapArg,
    /// How a stroke's corners look.
    #[arg(long, value_enum, default_value_t = JoinArg::Miter)]
    pub line_join: JoinArg,
    /// Both paints' opacity, 0 (invisible) to 1.
    #[arg(long)]
    pub opacity: Option<f64>,
    /// The fill's opacity alone.
    #[arg(long)]
    pub fill_opacity: Option<f64>,
    /// The stroke's opacity alone.
    #[arg(long)]
    pub stroke_opacity: Option<f64>,
    /// Degrees counter-clockwise, about the shape's centre.
    #[arg(long, allow_hyphen_values = true, default_value_t = 0.0)]
    pub rotate: f64,
    /// Draw beneath the page's content instead of over it.
    #[arg(long)]
    pub under: bool,
    /// The layer (optional content group) it goes in, by id (`12 0`) or exact name.
    #[arg(long, value_name = "ID|NAME")]
    pub layer: Option<String>,
}

fn points(s: &str, flag: &str) -> Result<Vec<[f64; 2]>, Fail> {
    let mut out = Vec::new();
    for part in s.split(';').map(str::trim).filter(|p| !p.is_empty()) {
        let v = coords(part, 2, flag)?;
        out.push([v[0], v[1]]);
    }
    if out.len() < 2 {
        return Err(Fail::usage(format!("{flag} needs at least two points, x,y;x2,y2")));
    }
    Ok(out)
}

/// The shape the flags name (exactly one of them).
fn shape(a: &DrawArgs) -> Result<(ShapeCmd, &'static str), Fail> {
    let mut given = Vec::new();
    for (name, on) in [("rect", a.rect.is_some()), ("line", a.line.is_some()), ("ellipse", a.ellipse.is_some()), ("polygon", a.polygon.is_some()), ("polyline", a.polyline.is_some()), ("path", a.path.is_some())] {
        if on {
            given.push(name);
        }
    }
    let [kind] = given[..] else {
        return Err(Fail::usage("give one shape: --rect, --line, --ellipse, --polygon, --polyline or --path"));
    };
    let shape = match kind {
        "rect" => {
            let v = coords(a.rect.as_deref().unwrap_or_default(), 4, "--rect")?;
            ShapeCmd::Rect { rect: [v[0], v[1], v[0] + v[2], v[1] + v[3]], radius: a.radius.max(0.0) }
        }
        "ellipse" => {
            let v = coords(a.ellipse.as_deref().unwrap_or_default(), 4, "--ellipse")?;
            ShapeCmd::Ellipse { rect: [v[0], v[1], v[0] + v[2], v[1] + v[3]] }
        }
        "line" => {
            let v = coords(a.line.as_deref().unwrap_or_default(), 4, "--line")?;
            ShapeCmd::Line { from: [v[0], v[1]], to: [v[2], v[3]] }
        }
        "polygon" => ShapeCmd::Polygon { points: points(a.polygon.as_deref().unwrap_or_default(), "--polygon")? },
        "polyline" => ShapeCmd::PolyLine { points: points(a.polyline.as_deref().unwrap_or_default(), "--polyline")? },
        _ => ShapeCmd::Path { ops: edit::parse_path(a.path.as_deref().unwrap_or_default()).map_err(|e| Fail::usage(e.to_string()))?, even_odd: false },
    };
    Ok((shape, match kind {
        "rect" => "rect",
        "ellipse" => "ellipse",
        "line" => "line",
        "polygon" => "polygon",
        "polyline" => "polyline",
        _ => "path",
    }))
}

pub fn draw(a: &DrawArgs, g: &Global) -> Result<(), Fail> {
    let (shape, kind) = shape(a)?;
    let opacity = a.opacity.unwrap_or(1.0).clamp(0.0, 1.0);
    let fill = a.fill.as_deref().map(rgb).transpose()?;
    let stroke = a.stroke.as_deref().map(rgb).transpose()?;
    if fill.is_none() && stroke.is_none() {
        return Err(Fail::usage("give --fill, --stroke or both: a shape with no paint draws nothing"));
    }
    let dash: Vec<f64> = match &a.dash {
        Some(d) => {
            let v: Vec<f64> = d.split(',').map(|x| x.trim().parse::<f64>()).collect::<Result<_, _>>().map_err(|_| Fail::usage("--dash takes numbers separated by commas"))?;
            let kept: Vec<f64> = v.into_iter().filter(|x| x.is_finite() && *x > 0.0).take(32).collect();
            if kept.is_empty() {
                return Err(Fail::usage("--dash needs lengths above 0"));
            }
            kept
        }
        None => Vec::new(),
    };
    let style = PaintStyle {
        fill,
        stroke,
        stroke_width: a.width.max(0.01),
        dash,
        dash_phase: 0.0,
        line_cap: match a.line_cap {
            CapArg::Butt => 0,
            CapArg::Round => 1,
            CapArg::Square => 2,
        },
        line_join: match a.line_join {
            JoinArg::Miter => 0,
            JoinArg::Round => 1,
            JoinArg::Bevel => 2,
        },
        fill_opacity: a.fill_opacity.unwrap_or(opacity).clamp(0.0, 1.0),
        stroke_opacity: a.stroke_opacity.unwrap_or(opacity).clamp(0.0, 1.0),
    };
    let item = DrawItem { shape, style, rotate_deg: a.rotate, clip_rect: None, under: a.under, ocg: None };
    edit_each("draw", &a.files, g, |_, doc| {
        let page = a.page.checked_sub(1).filter(|p| *p < doc.page_count()).ok_or_else(|| Fail::usage(format!("page {} is not in the document ({} pages)", a.page, doc.page_count())))?;
        let mut item = item.clone();
        item.ocg = a.layer.as_deref().map(|l| edit::layers::find_layer(doc, l).map_err(Fail::from)).transpose()?;
        doc.apply(edit::Op::Draw { page, items: vec![item] }).map_err(Fail::from)?;
        Ok((edit::SaveOptions::default(), serde_json::json!({"page": page + 1, "shape": kind}), vec![]))
    })
}

#[derive(Args, Debug)]
pub struct AddTextArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// The page (1-based).
    #[arg(short, long)]
    pub page: usize,
    /// The text; a newline starts a line.
    #[arg(long, allow_hyphen_values = true)]
    pub text: String,
    /// `x,y` (one line), or `x,y,w,h` to wrap into a box. Lines the box has no room for are left
    /// out, with a warning; `--json` gives their text (`rest`), where the others are (`text_rect`,
    /// before rotation) and how many (`lines`).
    #[arg(long, value_name = "X,Y[,W,H]")]
    pub at: String,
    /// A standard font's name (Helvetica, Helvetica-Bold, Times-Roman, Courier, Symbol...) or a
    /// system family (Liberation Sans).
    #[arg(long)]
    pub font: Option<String>,
    /// A TTF, OTF or collection to embed (subsetted to the text).
    #[arg(long, value_name = "PATH")]
    pub font_file: Option<String>,
    /// The face's index in a collection (0 is the first).
    #[arg(long, default_value_t = 0)]
    pub font_index: u32,
    /// Font size, points.
    #[arg(long, default_value_t = 12.0)]
    pub size: f64,
    /// A line's height, in multiples of the size.
    #[arg(long, default_value_t = 1.2)]
    pub line_height: f64,
    #[arg(long, value_enum, default_value_t = AlignArg::Left)]
    pub align: AlignArg,
    /// A name (black, red...) or #rrggbb.
    #[arg(long)]
    pub color: Option<String>,
    /// 0 (invisible) to 1.
    #[arg(long, default_value_t = 1.0)]
    pub opacity: f64,
    /// Degrees counter-clockwise, about the box's centre.
    #[arg(long, allow_hyphen_values = true, default_value_t = 0.0)]
    pub rotate: f64,
    /// Draw beneath the page's content.
    #[arg(long)]
    pub under: bool,
    /// Invisible text (`3 Tr`): searchable and selectable, drawing nothing (a text layer over a
    /// picture).
    #[arg(long)]
    pub invisible: bool,
    /// Extra space between characters, points.
    #[arg(long, allow_hyphen_values = true, default_value_t = 0.0)]
    pub letter_spacing: f64,
    /// The layer (optional content group) it goes in, by id (`12 0`) or exact name.
    #[arg(long, value_name = "ID|NAME")]
    pub layer: Option<String>,
}

/// The font the flags name: a file to embed, a standard font or a system family.
pub(crate) fn font_from(font: &Option<String>, font_file: &Option<String>, font_index: u32) -> Result<edit::FontSpec, Fail> {
    if let Some(path) = font_file {
        crate::confine::read(path)?;
        let bytes = std::fs::read(path).map_err(|e| Fail::usage(format!("couldn't read {path}: {e}")))?;
        if bytes.is_empty() {
            return Err(Fail::usage(format!("{path} is empty")));
        }
        let name = Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned());
        return Ok(edit::FontSpec::Embedded { bytes: Arc::new(bytes), index: font_index, name });
    }
    Ok(match font {
        Some(f) => match edit::StandardFont::from_name(f) {
            Some(s) => edit::FontSpec::Standard(s),
            None => edit::FontSpec::System(f.clone()),
        },
        None => edit::FontSpec::Standard(edit::StandardFont::Helvetica),
    })
}

fn font(a: &AddTextArgs) -> Result<edit::FontSpec, Fail> {
    font_from(&a.font, &a.font_file, a.font_index)
}

pub fn add_text(a: &AddTextArgs, g: &Global) -> Result<(), Fail> {
    let v: Vec<f64> = a.at.split(',').map(|x| x.trim().parse::<f64>()).collect::<Result<_, _>>().map_err(|_| Fail::usage("--at takes x,y or x,y,w,h"))?;
    let rect = match v[..] {
        [x, y] => [x, y, x, y],
        [x, y, w, h] => [x, y, x + w, y + h],
        _ => return Err(Fail::usage("--at takes x,y or x,y,w,h")),
    };
    if rect.iter().any(|x| !x.is_finite()) {
        return Err(Fail::usage("--at takes finite numbers"));
    }
    if !a.line_height.is_finite() {
        return Err(Fail::usage("--line-height takes a finite number"));
    }
    let spec = font(a)?;
    let color = match &a.color {
        Some(c) => rgb(c)?,
        None => [0.0, 0.0, 0.0],
    };
    let item = TextBox {
        text: a.text.clone(),
        rect,
        font: spec,
        size: a.size,
        line_height: a.line_height,
        color,
        opacity: a.opacity.clamp(0.0, 1.0),
        align: match a.align {
            AlignArg::Left => edit::Align::Left,
            AlignArg::Center => edit::Align::Center,
            AlignArg::Right => edit::Align::Right,
        },
        rotate_deg: a.rotate,
        under: a.under,
        ocg: None,
        invisible: a.invisible,
        letter_spacing: a.letter_spacing,
    };
    edit_each("add-text", &a.files, g, |_, doc| {
        let page = a.page.checked_sub(1).filter(|p| *p < doc.page_count()).ok_or_else(|| Fail::usage(format!("page {} is not in the document ({} pages)", a.page, doc.page_count())))?;
        let mut item = item.clone();
        item.ocg = a.layer.as_deref().map(|l| edit::layers::find_layer(doc, l).map_err(Fail::from)).transpose()?;
        let font = item.font.describe();
        let edit::OpResult::TextSet(set) = doc.apply(edit::Op::AddText { page, item }).map_err(Fail::from)? else {
            return Err(Fail::usage("not a text box"));
        };
        let mut details = serde_json::json!({"page": page + 1, "font": font, "rect": rect, "text_rect": set.rect.map(|v| (v * 100.0).round() / 100.0 + 0.0), "lines": set.lines});
        if set.lines_left > 0 {
            details["rest"] = set.rest.as_str().into();
        }
        Ok((edit::SaveOptions::default(), details, set.warning().into_iter().collect()))
    })
}

#[derive(Args, Debug)]
pub struct AddImageArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// The page (1-based).
    #[arg(short, long)]
    pub page: usize,
    /// The artwork: a JPEG or a PNG (its transparency kept), an SVG (drawn as vectors), or a PDF
    /// page (its vectors and text kept, as a Form XObject).
    #[arg(long, value_name = "FILE")]
    pub image: String,
    /// Where: `x,y,w,h`, page space.
    #[arg(long, value_name = "X,Y,W,H")]
    pub r#box: String,
    /// An SVG's or a PDF's page to place (1-based; the first when left out).
    #[arg(long, default_value_t = 1)]
    pub src_page: usize,
    /// Degrees counter-clockwise, about the box's centre.
    #[arg(long, allow_hyphen_values = true, default_value_t = 0.0)]
    pub rotate: f64,
    /// 0 (invisible) to 1.
    #[arg(long)]
    pub opacity: Option<f64>,
    /// Draw beneath the page's content.
    #[arg(long)]
    pub under: bool,
    /// Plain page content: not a pickable image (`--static` says the same).
    #[arg(long, alias = "static")]
    pub locked: bool,
    /// The layer (optional content group) it goes in, by id (`12 0`) or exact name.
    #[arg(long, value_name = "ID|NAME")]
    pub layer: Option<String>,
}

pub fn add_image(a: &AddImageArgs, g: &Global) -> Result<(), Fail> {
    let v = coords(&a.r#box, 4, "--box")?;
    let rect = [v[0], v[1], v[0] + v[2], v[1] + v[3]];
    if !(rect[2] > rect[0] && rect[3] > rect[1]) {
        return Err(Fail::usage("--box needs a width and height above 0"));
    }
    if a.src_page == 0 {
        return Err(Fail::usage("--src-page is 1 or more"));
    }
    crate::confine::read(&a.image)?;
    let bytes = std::fs::read(&a.image).map_err(|e| Fail::usage(format!("couldn't read {}: {e}", a.image)))?;
    let name = Path::new(&a.image).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let artwork = edit::artwork::kind(&name, &bytes);
    let src_page = a.src_page - 1;
    // Checked now, so a bad file is refused before anything is opened.
    match artwork {
        Some(_) => {
            edit::artwork::natural_size(&name, &bytes, src_page).map_err(Fail::from)?;
        }
        None => {
            edit::picture::natural_size(&name, &bytes).map_err(Fail::from)?;
        }
    }
    let image = edit::picture::ImageData { name: name.clone(), bytes: Arc::new(bytes.clone()) };
    let opts = edit::PlaceOpts { rotate_deg: a.rotate, opacity: a.opacity.map(|o| o.clamp(0.0, 1.0)), under: a.under, ocg: None, locked: a.locked };
    let kind = match artwork {
        Some(edit::artwork::Artwork::Svg) => "svg",
        Some(edit::artwork::Artwork::Pdf) => "pdf",
        None => "image",
    };
    edit_each("add-image", &a.files, g, |_, doc| {
        let page = a.page.checked_sub(1).filter(|p| *p < doc.page_count()).ok_or_else(|| Fail::usage(format!("page {} is not in the document ({} pages)", a.page, doc.page_count())))?;
        let mut opts = opts.clone();
        opts.ocg = a.layer.as_deref().map(|l| edit::layers::find_layer(doc, l).map_err(Fail::from)).transpose()?;
        match artwork {
            Some(edit::artwork::Artwork::Svg) => {
                doc.apply(edit::Op::PlaceSvg { page, bytes: Arc::new(bytes.clone()), rect, opts }).map_err(Fail::from)?;
            }
            Some(edit::artwork::Artwork::Pdf) => {
                doc.apply(edit::Op::PlacePdfPage { page, bytes: Arc::new(bytes.clone()), src_page, rect, opts }).map_err(Fail::from)?;
            }
            None => {
                let id = edit::annots::stamp().0;
                doc.apply(edit::Op::AddImage { page, rect, image: image.clone(), id, opts }).map_err(Fail::from)?;
            }
        }
        Ok((edit::SaveOptions::default(), serde_json::json!({"page": page + 1, "rect": rect, "image": name, "kind": kind}), vec![]))
    })
}
