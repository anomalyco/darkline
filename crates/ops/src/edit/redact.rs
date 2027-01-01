//! Redaction (experimental): remove what is under areas of a page, not just cover it.
//!
//! - Text: content streams are rewritten glyph by glyph. A glyph whose centre falls in an area
//!   is taken out of its string and replaced by the equivalent positioning, so the text around
//!   it stays where it was and the removed characters are gone from the file. Text inside form
//!   XObjects is handled on a private copy of the form.
//! - Images: pixels under an area are painted over in the image data itself (callers pass the
//!   decoded pixels; see [`RedactImage`]); inline images touching an area are removed.
//! - Vector graphics (drawings, signatures, text turned to outlines): what a path draws under an
//!   area is cut out of it (`redact_paths`), the rest of the path kept as it looked.
//! - Annotations touching an area are removed.
//! - A filled box is drawn over each area.
//!
//! Only the affected pages' content, fonts and images are read. Saving always rewrites the file
//! (an appended update would leave the old content in it). Callers should verify the result by
//! extracting text again (the CLI does).

use super::content::{Operation, encode, parse, parse_complete};
use super::images::fmt;
use super::stamp::{add_content, new_stream};
use super::{EditDoc, PageGeom, catalog_of, put_sub, rect_of, sub_dict};
use crate::pdf::{Data, Dict, Obj, Ref, StreamObj};
use kurbo::{Affine, Point};
use reader_core::{Error, ErrorKind, Result};
use std::collections::{HashMap, HashSet};

/// Decoded pixels of an image drawn on a redacted page, and where it is drawn (page space).
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RedactImage {
    /// 0-based page index where this image placement is drawn.
    #[serde(default)]
    pub page: usize,
    pub image: Ref,
    pub width: u32,
    pub height: u32,
    /// 1 gray, 2 gray+alpha, 3 RGB, 4 RGBA.
    pub channels: u8,
    #[serde(with = "crate::util::b64")]
    pub data: Vec<u8>,
    /// The image's top-left, top-right, bottom-right, bottom-left pixel corners on the page.
    pub quad: [[f64; 2]; 4],
    /// Additional overlapping placement quads on the same page when one XObject is drawn multiple
    /// times (used only by the fallback path when a content stream cannot be rewritten cleanly).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_quads: Vec<[[f64; 2]; 4]>,
}

#[derive(Debug, Default, Clone, serde::Serialize, schemars::JsonSchema)]
pub struct RedactReport {
    pub glyphs_removed: usize,
    pub images_redacted: usize,
    pub inline_images_removed: usize,
    pub annotations_removed: usize,
    pub forms_rewritten: usize,
    /// Paths (drawings, outlined text) cut to the outside of the areas.
    #[serde(default)]
    pub paths_redacted: usize,
    /// Regions drawn again as pictures (the areas blank in them): what can't be cut exactly (a
    /// mesh shading, a tiling pattern, forms nested too deep) goes from the content, and the page
    /// around the areas looks as it did.
    #[serde(default)]
    pub regions_rasterised: usize,
    /// Soft masks (an image's shape) painted over the same areas, or dropped when unreadable.
    #[serde(default)]
    pub masks_redacted: usize,
    /// Text in fonts whose glyph widths couldn't be read: whole strings touching an area were removed.
    pub strings_removed_whole: usize,
    /// Form fields whose value went: their widget was under an area, or the value held the text.
    #[serde(default)]
    pub fields_cleared: usize,
    /// The form's XFA (every value again, as XML) went.
    #[serde(default)]
    pub xfa_removed: bool,
    /// Alternate texts (/ActualText, /Alt, /E) that went, in the content and the structure tree.
    #[serde(default)]
    pub alt_texts_removed: usize,
    /// Outline titles, metadata and annotations' text that hold the redacted text: removed when
    /// asked, else listed so the caller can say so.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden: Vec<Hidden>,
    /// Redacted terms under three non-whitespace characters, left out of the sweep of text outside
    /// the pages (a one- or two-letter term matches too much unrelated text): named so the caller
    /// warns, rather than the term being dropped silently.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub short_terms: Vec<String>,
    /// Media annotations removed because they lay over an area (their clips go with them).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media_removed: Vec<RemovedMedia>,
    /// Actions removed because the annotation they play (`/AN`, `/TA`) was removed.
    #[serde(default)]
    pub actions_removed: usize,
}

/// A media annotation a redaction took out.
#[derive(Debug, Clone, PartialEq, serde::Serialize, schemars::JsonSchema)]
pub struct RemovedMedia {
    /// The annotation's kind: `Screen`, `RichMedia`, `Movie`, `Sound` or `3D`.
    pub kind: String,
    pub page: usize,
    /// The clip's file name, when its dictionary names one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// Its declared size, when the document declares one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
}

/// A place outside the pages that holds redacted text.
#[derive(Debug, Clone, PartialEq, serde::Serialize, schemars::JsonSchema)]
pub struct Hidden {
    /// `outline` (a bookmark's title), `info` (a document property), `xmp` (the document's XMP),
    /// `page-xmp` (a page's own `/Metadata`), `pieceinfo` (a `/PieceInfo`), `ocg` (a layer's
    /// name) or `annotation` (a note's or other annotation's text).
    pub place: String,
    /// The bookmark's title, the property's name, "XMP"/"XMP on page 2", "PieceInfo"/"PieceInfo on
    /// page 2", a layer's name, or the annotation's kind and page ("Text on page 2").
    pub name: String,
    /// Whether it was removed (or only found).
    pub removed: bool,
}

#[derive(Clone)]
pub(crate) struct FontInfo {
    pub(crate) two_byte: bool,
    pub(crate) widths: HashMap<u32, f64>,
    pub(crate) default: f64,
    pub(crate) scale: f64,
    pub(crate) ascent: f64,
    pub(crate) descent: f64,
    pub(crate) known: bool,
}

pub(crate) fn font_info(d: &EditDoc, font: &Dict) -> FontInfo {
    let subtype = font.name(b"Subtype").unwrap_or(b"").to_vec();
    let mut f = FontInfo { two_byte: false, widths: HashMap::new(), default: 500.0, scale: 0.001, ascent: 0.8, descent: -0.2, known: true };
    let desc = |x: &Dict| d.dget(x, b"FontDescriptor").and_then(|o| o.as_dict().cloned());
    let metrics = |f: &mut FontInfo, fd: Option<Dict>| {
        if let Some(fd) = fd {
            if let Some(a) = d.dget(&fd, b"Ascent").and_then(|o| o.as_f64()).filter(|a| *a > 0.0) {
                f.ascent = a / 1000.0;
            }
            if let Some(x) = d.dget(&fd, b"Descent").and_then(|o| o.as_f64()).filter(|x| *x < 0.0) {
                f.descent = x / 1000.0;
            }
            if let Some(m) = d.dget(&fd, b"MissingWidth").and_then(|o| o.as_f64()) {
                f.default = m;
            }
        }
    };
    if subtype == b"Type0" {
        f.two_byte = true;
        let Some(df) = d.dget(font, b"DescendantFonts").and_then(|a| a.as_array().and_then(|a| a.first().cloned())).map(|x| d.resolve(&x)).and_then(|x| x.as_dict().cloned()) else {
            f.known = false;
            return f;
        };
        // Codes are two bytes for Identity and the predefined two-byte CMaps; other encodings
        // aren't parsed, so their text is removed by whole strings.
        let enc = font.name(b"Encoding").unwrap_or(b"");
        if !(enc.starts_with(b"Identity") || enc.ends_with(b"-UCS2-H") || enc.ends_with(b"-UCS2-V") || enc.ends_with(b"UTF16-H") || enc.ends_with(b"UTF16-V")) {
            f.known = false;
        }
        f.default = d.dget(&df, b"DW").and_then(|o| o.as_f64()).unwrap_or(1000.0);
        metrics(&mut f, desc(&df));
        if let Some(Obj::Array(w)) = d.dget(&df, b"W") {
            let w: Vec<Obj> = w.iter().map(|x| d.resolve(x)).collect();
            let mut i = 0;
            while i < w.len() {
                let Some(c) = w[i].as_f64() else { break };
                match w.get(i + 1) {
                    Some(Obj::Array(ws)) => {
                        // Codes past u32::MAX have no width (they wrapped to 0 on: the text's codes
                        // took widths the viewer doesn't give them, and it moved out from under an
                        // area, staying in the file).
                        for (k, x) in ws.iter().enumerate() {
                            if let (Some(x), Some(code)) = (d.resolve(x).as_f64(), (c as u32).checked_add(k as u32)) {
                                f.widths.insert(code, x);
                            }
                        }
                        i += 2;
                    }
                    Some(e) => {
                        let (Some(e), Some(x)) = (e.as_f64(), w.get(i + 2).and_then(|x| x.as_f64())) else { break };
                        for code in c as u32..=(e as u32).min((c as u32).saturating_add(65535)) {
                            f.widths.insert(code, x);
                        }
                        i += 3;
                    }
                    None => break,
                }
            }
        }
        return f;
    }
    if subtype == b"Type3"
        && let Some(Obj::Array(m)) = d.dget(font, b"FontMatrix")
    {
        f.scale = m.first().and_then(|x| d.resolve(x).as_f64()).unwrap_or(0.001);
        f.ascent = 0.8 / (f.scale * 1000.0);
        f.descent = -0.2 / (f.scale * 1000.0);
    }
    metrics(&mut f, desc(font));
    let first = d.dget(font, b"FirstChar").and_then(|o| o.as_f64()).unwrap_or(0.0) as u32;
    match d.dget(font, b"Widths") {
        Some(Obj::Array(ws)) => {
            for (k, x) in ws.iter().enumerate() {
                if let (Some(x), Some(code)) = (d.resolve(x).as_f64(), first.checked_add(k as u32)) {
                    f.widths.insert(code, x);
                }
            }
        }
        // Standard fonts may omit Widths: use their metrics where known, else remove whole strings.
        _ => {
            let base = font.name(b"BaseFont").unwrap_or(b"").to_vec();
            if super::stamp::standard_width(&base, b'a').is_some() {
                for c in 0..=255u8 {
                    f.widths.insert(c as u32, super::stamp::standard_width(&base, c).unwrap_or(556.0));
                }
            } else {
                f.known = false;
            }
        }
    }
    f
}

/// A Type 3 font's glyphs: little content streams, drawn through the font matrix.
struct Type3 {
    matrix: Affine,
    /// Each code's glyph procedure.
    procs: HashMap<u32, Ref>,
    resources: Option<Dict>,
    bbox: [f64; 4],
}

fn type3_of(d: &EditDoc, font: &Dict) -> Option<Type3> {
    if font.name(b"Subtype") != Some(b"Type3") {
        return None;
    }
    let matrix = d.dget(font, b"FontMatrix").and_then(|m| m.as_array().cloned()).map(|a| a.iter().map(|x| d.resolve(x)).collect::<Vec<_>>()).and_then(|a| affine_of(&a)).unwrap_or(Affine::new([0.001, 0.0, 0.0, 0.001, 0.0, 0.0]));
    let names = d.dget(font, b"CharProcs").and_then(|c| c.as_dict().cloned()).unwrap_or_default();
    let mut procs = HashMap::new();
    if let Some(Obj::Array(diffs)) = d.dget(font, b"Encoding").and_then(|e| e.as_dict().cloned()).and_then(|e| d.dget(&e, b"Differences")) {
        let mut code = 0u32;
        for x in diffs.iter().map(|x| d.resolve(x)) {
            match x {
                Obj::Int(c) => code = c as u32,
                Obj::Real(c) => code = c as u32,
                Obj::Name(n) => {
                    if let Some(Obj::Ref(r)) = names.get(&n) {
                        procs.insert(code, *r);
                    }
                    code = code.saturating_add(1);
                }
                _ => {}
            }
        }
    }
    let bbox = d.dget(font, b"FontBBox").and_then(|b| rect_of(d, &b)).unwrap_or([0.0, 0.0, 1000.0, 1000.0]);
    let resources = d.dget(font, b"Resources").and_then(|r| r.as_dict().cloned());
    Some(Type3 { matrix, procs, resources, bbox })
}

#[derive(Clone)]
struct GState {
    ctm: Affine,
    /// The text rendering mode (3 and 7 draw nothing).
    tr: f64,
    /// The clipping paths' bounds so far (page user space), when any.
    clip: Option<kurbo::Rect>,
    /// The pattern fills and strokes paint with, when they paint with one.
    fill_pat: Option<Vec<u8>>,
    stroke_pat: Option<Vec<u8>>,
    font: Option<Vec<u8>>,
    size: f64,
    tc: f64,
    tw: f64,
    th: f64,
    tl: f64,
    rise: f64,
}

struct Ctx<'a> {
    page: usize,
    rects: &'a [[f64; 4]],
    report: &'a mut RedactReport,
    fonts: HashMap<(Vec<u8>, usize), FontInfo>,
    depth: usize,
    /// The redacted text, normalised (`norm`).
    terms: &'a [String],
    /// Marked-content ids of the page whose content lost something (for the structure tree).
    mcids: Vec<i64>,
    /// The page's user space to its page space (the displayed page), and its visible box (user).
    to_page: Affine,
    page_box: kurbo::Rect,
    /// Pictures to draw for regions that can't be cut exactly: the placeholder image, the region's
    /// pixels on the page at the scale, and the scale.
    raster: Vec<(Ref, reader_core::PixelRect, f32)>,
    /// Type 3 fonts' glyph procedures, by font as `fonts`.
    type3: HashMap<(Vec<u8>, usize), Option<std::rc::Rc<Type3>>>,
    /// Decoded pixels of source/prior images available for copy-on-write per-placement redaction.
    images: &'a HashMap<Ref, &'a RedactImage>,
    /// Image refs whose `Do` operator was rewritten on this page.
    rewritten_images: &'a mut HashSet<Ref>,
    /// True while every content stream / Form visited on this page parsed completely.
    complete: bool,
}

/// The resolution regions are drawn again at (points to pixels: 300 dpi), and the most pixels one
/// may have.
const RASTER_SCALE: f32 = 300.0 / 72.0;
const RASTER_PIXELS: f64 = 16e6;

/// `b` (a box) through `t`: the bounds of its corners.
fn xbox(t: Affine, b: [f64; 4]) -> kurbo::Rect {
    let pts = [(b[0], b[1]), (b[2], b[1]), (b[2], b[3]), (b[0], b[3])].map(|(x, y)| t * Point::new(x, y));
    pts.iter().fold(kurbo::Rect::new(pts[0].x, pts[0].y, pts[0].x, pts[0].y), |r, p| r.union_pt(*p))
}

fn touches(rects: &[[f64; 4]], b: kurbo::Rect) -> bool {
    rects.iter().any(|r| b.x0 <= r[2] && b.x1 >= r[0] && b.y0 <= r[3] && b.y1 >= r[1])
}

/// Draw `region` (page user space; content written under `ctm`) as a picture of the page as it was
/// there, with the areas blank: the operators drawing it, and the image to register. The picture is
/// made once the page's content is rewritten (`fill_rasters`). None when the region is off the page.
fn raster_patch(d: &mut EditDoc, cx: &mut Ctx, ctm: Affine, region: kurbo::Rect, xobjects: &Dict, forms: &[Added], taken: &mut HashMap<&'static [u8], HashSet<Vec<u8>>>) -> Option<(Vec<Operation>, Added)> {
    let r = region.intersect(cx.page_box);
    if r.width() <= 0.0 || r.height() <= 0.0 || ctm.determinant().abs() < 1e-12 {
        return None;
    }
    let disp = xbox(cx.to_page, [r.x0, r.y0, r.x1, r.y1]);
    let s = RASTER_SCALE.min(((RASTER_PIXELS / (disp.area() * (RASTER_SCALE as f64).powi(2))).sqrt() as f32) * RASTER_SCALE).max(0.25);
    let s64 = s as f64;
    let (x0, y0) = ((disp.x0 * s64).floor().max(0.0), (disp.y0 * s64).floor().max(0.0));
    let (x1, y1) = ((disp.x1 * s64).ceil(), (disp.y1 * s64).ceil());
    let px = reader_core::PixelRect::new(x0 as u32, y0 as u32, (x1 - x0).max(1.0) as u32, (y1 - y0).max(1.0) as u32);
    // The pixels' own box on the page, so the picture lands where it was drawn from.
    let (px0, py0, pw, ph) = (x0 / s64, y0 / s64, (x1 - x0).max(1.0) / s64, (y1 - y0).max(1.0) / s64);
    let place = cx.to_page.inverse() * Affine::new([pw, 0.0, 0.0, -ph, px0, py0 + ph]);
    let id = d.add(Obj::Null);
    cx.raster.push((id, px, s));
    cx.report.regions_rasterised += 1;
    let name = fresh_res_name(xobjects, forms, taken, b"XObject", "RdrR", id.num);
    let m = (ctm.inverse() * place).as_coeffs();
    let ops = vec![
        Operation::new("q", vec![]),
        Operation::new("cm", m.iter().map(|v| Obj::Real((v * 10000.0).round() / 10000.0)).collect()),
        Operation::new("Do", vec![Obj::Name(name.clone())]),
        Operation::new("Q", vec![]),
    ];
    Some((ops, (b"XObject", name, id)))
}

/// Make the pictures `raster_patch` asked for: page `page` as it is in `d` (its content not yet
/// replaced), drawn over each region, the areas (page space) blank in it.
fn fill_rasters(d: &mut EditDoc, page: usize, patches: &[(Ref, reader_core::PixelRect, f32)], areas: &[[f64; 4]]) -> Result<()> {
    if patches.is_empty() {
        return Ok(());
    }
    let src = d.sources.first().ok_or_else(|| Error::new(ErrorKind::Unsupported, "nothing to draw the page from"))?;
    let doc = reader_core::Document::from_bytes(src.data().to_vec(), src.password())?.with_overlay(d.overlay()?)?;
    for (id, px, s) in patches {
        let req = reader_core::RenderRequest { annotations: false, ..reader_core::RenderRequest::page(page, *s).region(*px) };
        let b = doc.render_complete(&req, &reader_core::CancelToken::new())?;
        let (w, h) = (b.width as usize, b.height as usize);
        let mut rgb = Vec::with_capacity(w * h * 3);
        for y in 0..h {
            for x in 0..w {
                // The pixel's centre on the page: blank inside an area.
                let (cx, cy) = ((px.x as f64 + x as f64 + 0.5) / *s as f64, (px.y as f64 + y as f64 + 0.5) / *s as f64);
                let i = (y * w + x) * 4;
                if areas.iter().any(|a| cx >= a[0] && cx <= a[2] && cy >= a[1] && cy <= a[3]) {
                    rgb.extend_from_slice(&[255, 255, 255]);
                } else {
                    rgb.extend_from_slice(&b.data[i..i + 3]);
                }
            }
        }
        let mut nd = Dict::new();
        nd.set("Type", Obj::name(b"XObject"));
        nd.set("Subtype", Obj::name(b"Image"));
        nd.set("Width", Obj::Int(w as i64));
        nd.set("Height", Obj::Int(h as i64));
        nd.set("ColorSpace", Obj::name(b"DeviceRGB"));
        nd.set("BitsPerComponent", Obj::Int(8));
        nd.set("Filter", Obj::name(b"FlateDecode"));
        d.set(*id, Obj::Stream(Box::new(StreamObj { dict: nd, data: Data::Bytes(crate::pdf::write::deflate(&rgb, 6).into()) })));
    }
    Ok(())
}

/// Whether pattern `name` paints what can't be cut as a path's colour can: a tiling pattern (its
/// cell is content), or a shading pattern of a function or a mesh (data, a picture of anything).
fn pattern_is_content(d: &EditDoc, res: &Dict, name: &[u8]) -> bool {
    let Some(p) = d.dget(res, b"Pattern").and_then(|p| p.as_dict().cloned()).and_then(|p| d.dget(&p, name)) else { return false };
    let pd = match &p {
        Obj::Stream(s) => s.dict.clone(),
        Obj::Dict(x) => x.clone(),
        _ => return false,
    };
    match pd.get(b"PatternType").and_then(|t| t.as_f64()) {
        Some(1.0) => true,
        Some(2.0) => !matches!(d.dget(&pd, b"Shading").map(|s| shading_type(&s)), Some(Some(2 | 3))),
        _ => false,
    }
}

fn shading_type(s: &Obj) -> Option<i64> {
    match s {
        Obj::Stream(s) => s.dict.get(b"ShadingType").and_then(|t| t.as_f64()).map(|t| t as i64),
        Obj::Dict(x) => x.get(b"ShadingType").and_then(|t| t.as_f64()).map(|t| t as i64),
        _ => None,
    }
}

/// Lower case, whitespace runs as one space: how redacted text is matched elsewhere.
fn norm(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

fn holds(text: &str, terms: &[String]) -> bool {
    let t = norm(text);
    terms.iter().any(|x| !x.is_empty() && t.contains(x.as_str()))
}

/// Keys of alternate text: what a reader or a search uses in place of the content.
const ALT: [&[u8]; 3] = [b"ActualText", b"Alt", b"E"];

/// Whether `d` has alternate text holding a term.
fn alt_holds(d: &Dict, terms: &[String]) -> bool {
    ALT.iter().any(|k| matches!(d.get(k), Some(Obj::Str(s)) if holds(&crate::util::decode_text(s), terms)))
}

/// Remove `d`'s alternate texts; how many there were.
fn strip_alt(d: &mut Dict) -> usize {
    ALT.iter().filter(|k| d.remove(k).is_some()).count()
}

/// What the gap left by removed glyphs is rounded up to, in thousandths of an em (a quarter em):
/// the exact width of what was removed would tell what it was (Bland et al., PoPETs 2023).
const GAP_QUANTUM: f64 = 250.0;

/// A box drawn over an area, its sides rounded up to a quarter of its shorter side (from its
/// lower-left corner), for the same reason: a box hugging a removed word has the word's width.
fn padded_box(u: &[f64; 4]) -> [f64; 4] {
    let (w, h) = (u[2] - u[0], u[3] - u[1]);
    let q = (w.min(h) / 4.0).max(1.0);
    [u[0], u[1], u[0] + (w / q - 1e-9).ceil() * q, u[1] + (h / q - 1e-9).ceil() * q]
}

fn hit(rects: &[[f64; 4]], p: Point) -> bool {
    rects.iter().any(|r| p.x >= r[0] && p.x <= r[2] && p.y >= r[1] && p.y <= r[3])
}

fn bbox_hits(rects: &[[f64; 4]], t: Affine, b: [f64; 4]) -> bool {
    let pts = [(b[0], b[1]), (b[2], b[1]), (b[2], b[3]), (b[0], b[3])].map(|(x, y)| t * Point::new(x, y));
    let (x0, x1) = (pts.iter().map(|p| p.x).fold(f64::INFINITY, f64::min), pts.iter().map(|p| p.x).fold(f64::NEG_INFINITY, f64::max));
    let (y0, y1) = (pts.iter().map(|p| p.y).fold(f64::INFINITY, f64::min), pts.iter().map(|p| p.y).fold(f64::NEG_INFINITY, f64::max));
    rects.iter().any(|r| x0 <= r[2] && x1 >= r[0] && y0 <= r[3] && y1 >= r[1])
}

fn affine_of(ops: &[Obj]) -> Option<Affine> {
    let v: Vec<f64> = ops.iter().filter_map(|o| o.as_f64()).collect();
    (v.len() == 6).then(|| Affine::new([v[0], v[1], v[2], v[3], v[4], v[5]]))
}

/// New operations and the form copies to register in the stream's resources (name, object).
type Rewritten = (Vec<Operation>, Vec<Added>);

/// A resource the rewritten content draws that its resources don't have yet: category, name, object.
type Added = (&'static [u8], Vec<u8>, Ref);

/// A resource entry the content no longer names: category, name, value.
type Dropped = (&'static [u8], Vec<u8>, Obj);

/// Resource categories whose entries hold what's drawn: kept only while the content still names
/// them, so an original a redaction replaced (a form, a pattern, a soft mask) doesn't stay behind.
const PRUNED: [&[u8]; 6] = [b"XObject", b"Font", b"ExtGState", b"Pattern", b"Shading", b"Properties"];

/// The resource names `ops` uses, by category.
fn names_used(ops: &[Operation]) -> HashMap<&'static [u8], std::collections::HashSet<Vec<u8>>> {
    let mut used: HashMap<&'static [u8], std::collections::HashSet<Vec<u8>>> = HashMap::new();
    let mut add = |cat: &'static [u8], o: Option<&Obj>| {
        if let Some(n) = o.and_then(|x| x.as_name()) {
            used.entry(cat).or_default().insert(n.to_vec());
        }
    };
    for op in ops {
        let o = &op.operands;
        match op.operator.as_str() {
            "Tf" => add(b"Font", o.first()),
            "Do" => add(b"XObject", o.first()),
            "gs" => add(b"ExtGState", o.first()),
            "sh" => add(b"Shading", o.first()),
            "scn" | "SCN" => add(b"Pattern", o.last()),
            "BDC" | "DP" => add(b"Properties", o.get(1)),
            _ => {}
        }
    }
    used
}

/// Pick a resource name `{prefix}{n}` not present in `existing` or already allocated in `taken`
/// for `cat`. Keeps per-rewrite taken names so adding many copies stays linear.
fn fresh_res_name(
    existing: &Dict,
    added: &[Added],
    taken: &mut HashMap<&'static [u8], HashSet<Vec<u8>>>,
    cat: &'static [u8],
    prefix: &str,
    start: u32,
) -> Vec<u8> {
    let names = taken.entry(cat).or_insert_with(|| {
        let mut names: HashSet<Vec<u8>> = existing.0.iter().map(|(k, _)| k.clone()).collect();
        for (c, n, _) in added {
            if *c == cat {
                names.insert(n.clone());
            }
        }
        names
    });
    for k in 0u64.. {
        let name = format!("{prefix}{}", u64::from(start) + k).into_bytes();
        if names.insert(name.clone()) {
            return name;
        }
    }
    unreachable!()
}

/// Resolve an optional `/Matrix` or `/FontMatrix` array (which may be indirect, with indirect
/// elements) to an `Affine`, defaulting to identity.
fn dict_matrix(d: &EditDoc, dict: &Dict, key: &[u8]) -> Affine {
    d.dget(dict, key)
        .and_then(|m| m.as_array().cloned())
        .map(|a| a.iter().map(|x| d.resolve(x)).collect::<Vec<_>>())
        .and_then(|a| affine_of(&a))
        .unwrap_or(Affine::IDENTITY)
}

/// `res` (resolved) for the rewritten content `ops`, with `added` in, in the pruned categories
/// only what `ops`, `appearance` (the surviving annotations' appearance streams, which may
/// inherit this dictionary), or inheriting sub-streams (Form XObjects, tiling patterns, Type 3
/// fonts, soft-mask groups without their own `/Resources`) name. Also what was dropped: category,
/// name, value.
fn prune_resources(d: &EditDoc, res: &Dict, ops: &[Operation], added: &[Added], appearance: &[Operation]) -> (Dict, Vec<Dropped>) {
    let mut used: std::collections::HashSet<Named> = std::collections::HashSet::new();
    for (cat, names) in names_used(ops) {
        for n in names {
            used.insert((cat, n));
        }
    }
    if !appearance.is_empty() {
        for (cat, names) in names_used(appearance) {
            for n in names {
                used.insert((cat, n));
            }
        }
    }
    let mut gone: Vec<Dropped> = Vec::new();
    let mut built: Vec<Option<Dict>> = (0..PRUNED.len()).map(|_| None).collect();
    let merged_owned = if added.is_empty() {
        None
    } else {
        let mut m = res.clone();
        for (i, &cat) in PRUNED.iter().enumerate() {
            if !added.iter().any(|(c, ..)| *c == cat) {
                continue;
            }
            let mut cd = d.dget(res, cat).and_then(|c| c.as_dict().cloned()).unwrap_or_default();
            for (c, n, r) in added.iter().filter(|(c, ..)| *c == cat) {
                let _ = c;
                if let Some(old) = cd.get(n)
                    && canonical_res_val(d, old) != Obj::Ref(*r)
                {
                    gone.push((cat, n.clone(), old.clone()));
                }
                cd.set(n.clone(), Obj::Ref(*r));
            }
            m.set(cat, Obj::Dict(cd.clone()));
            built[i] = Some(cd);
        }
        Some(m)
    };
    let merged = merged_owned.as_ref().unwrap_or(res);
    let mut sub_cache = HashMap::new();
    expand_inheriting(d, merged, &mut used, &mut sub_cache);
    // Keep only standard non-pruned /Resources entries (ISO 32000-1 Table 33) so a
    // self-referential /Resources dict (/XObject pointing to /Resources itself) cannot carry
    // retired top-level entries onto the rewritten page.
    let mut out = Dict::new();
    for keep_key in [b"ColorSpace".as_slice(), b"ProcSet"] {
        if let Some(v) = res.get(keep_key) {
            out.set(keep_key, v.clone());
        }
    }
    for (i, &cat) in PRUNED.iter().enumerate() {
        let cd = built[i].take().unwrap_or_else(|| d.dget(res, cat).and_then(|c| c.as_dict().cloned()).unwrap_or_default());
        let (kept, dropped): (Vec<_>, Vec<_>) = cd.0.into_iter().partition(|(k, _)| used.contains(&(cat, k.clone())));
        gone.extend(dropped.into_iter().map(|(k, v)| (cat, k, v)));
        if !kept.is_empty() {
            out.set(cat, Obj::Dict(Dict(kept)));
        }
    }
    (out, gone)
}

/// A resource's category and name.
type Named = (&'static [u8], Vec<u8>);

/// What the rewritten pages dropped: the values each name had.
type Retired = HashMap<Named, Vec<Obj>>;

/// The object as it is identified in `Retired`: the final `Ref` of an indirect chain, else the
/// value itself.
fn canonical_res_val(d: &EditDoc, val: &Obj) -> Obj {
    resolve_ref(d, val).map(Obj::Ref).unwrap_or_else(|| val.clone())
}

/// Identity of a `/Resources` dictionary in the page tree: either an indirect object, or a direct
/// dictionary stored on a specific page or `/Pages` node.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum ResKey {
    Indirect(Ref),
    DirectOn(Ref),
}

/// Cached view of one `/Resources` dictionary for `retire`: the entries that matched `gone` when
/// first read, and the resolved dictionary for lazy inspection of inheriting sub-streams.
struct ResInfo {
    held: Vec<(Named, Obj)>,
    dict: Option<Dict>,
}

impl ResInfo {
    fn from_obj(d: &EditDoc, res_obj: &Obj, gone: &Retired) -> Self {
        let res = d.resolve(res_obj);
        let Some(res) = res.as_dict() else { return ResInfo { held: Vec::new(), dict: None } };
        let mut held = Vec::new();
        for cat in PRUNED {
            let Some(Obj::Dict(cd)) = res.get(cat).map(|c| d.resolve(c)) else { continue };
            for (name, val) in cd.0 {
                let key = (cat, name);
                if let Some(vs) = gone.get(&key) {
                    let val = canonical_res_val(d, &val);
                    if vs.contains(&val) {
                        held.push((key, val));
                    }
                }
            }
        }
        let dict = (!held.is_empty()).then(|| res.clone());
        ResInfo { held, dict }
    }
}

/// Find `page`'s inherited `/Resources` dictionary without re-cloning a parent's direct dictionary
/// on every child page. `parent_res` caches the resolved key for each ancestor `/Pages` node.
fn find_resources(
    d: &EditDoc,
    page: Ref,
    parent_res: &mut HashMap<Ref, Option<ResKey>>,
    shared: &mut HashMap<ResKey, ResInfo>,
    gone: &Retired,
) -> Option<ResKey> {
    if let Some(v) = d.key(page, b"Resources")
        && !matches!(v, Obj::Null)
    {
        let key = match &v {
            Obj::Ref(r) => ResKey::Indirect(*r),
            _ => ResKey::DirectOn(page),
        };
        shared.entry(key).or_insert_with(|| ResInfo::from_obj(d, &v, gone));
        return Some(key);
    }
    let mut cur = d.key(page, b"Parent")?.as_ref()?;
    let mut trail = Vec::new();
    let mut found = None;
    for _ in 0..64 {
        if let Some(&cached) = parent_res.get(&cur) {
            found = cached;
            break;
        }
        trail.push(cur);
        if let Some(v) = d.key(cur, b"Resources")
            && !matches!(v, Obj::Null)
        {
            let key = match &v {
                Obj::Ref(r) => ResKey::Indirect(*r),
                _ => ResKey::DirectOn(cur),
            };
            shared.entry(key).or_insert_with(|| ResInfo::from_obj(d, &v, gone));
            found = Some(key);
            break;
        }
        let Some(next) = d.key(cur, b"Parent").and_then(|p| p.as_ref()) else { break };
        if trail.contains(&next) {
            break;
        }
        cur = next;
    }
    for anc in trail {
        parent_res.insert(anc, found);
    }
    found
}

/// Resource names the rewritten pages no longer use (`gone`): taken out of every resources
/// dictionary in the document that maps them to the same thing, unless a page's content (or an
/// inheriting appearance stream, Form XObject, Type 3 font, or soft-mask group) still uses one,
/// so what they held leaves the file. Once, after every page is rewritten (those have dictionaries
/// of their own by then), each shared dictionary read once: asked page by page and name by name,
/// 100 pages sharing one dictionary took 10 s, and twice the pages 13 times as long.
fn retire(d: &mut EditDoc, mut gone: Retired) {
    if gone.is_empty() {
        return;
    }
    let mut parent_res: HashMap<Ref, Option<ResKey>> = HashMap::new();
    let mut shared: HashMap<ResKey, ResInfo> = HashMap::new();
    let mut sub_cache: HashMap<(&'static [u8], Ref), Vec<Named>> = HashMap::new();
    let mut seen = std::collections::HashSet::new();
    for i in 0..d.page_count() {
        if gone.is_empty() {
            return;
        }
        let Ok(page) = d.page(i) else { continue };
        if !seen.insert(page) {
            continue;
        }
        d.relax(i);
        let Some(res_key) = find_resources(d, page, &mut parent_res, &mut shared, &gone) else { continue };
        let Some(info) = shared.get_mut(&res_key) else { continue };
        info.held.retain(|(k, v)| gone.get(k).is_some_and(|vs| vs.contains(v)));
        if info.held.is_empty() {
            info.dict = None;
            continue;
        }
        let mut used: std::collections::HashSet<Named> = std::collections::HashSet::new();
        scan_used_names(&page_content(d, page), &mut used);
        scan_inheriting_appearances(d, page, &mut used);
        let needs_expand = info.held.iter().any(|(k, _)| !used.contains(k));
        if needs_expand
            && let Some(res_dict) = &info.dict
        {
            expand_inheriting(d, res_dict, &mut used, &mut sub_cache);
        }
        // This page's value of each stays; another dictionary's under the same name may go.
        for (key, val) in &info.held {
            if !used.contains(key) {
                continue;
            }
            if let Some(vals) = gone.get_mut(key) {
                vals.retain(|v| v != val);
                if vals.is_empty() {
                    gone.remove(key);
                }
            }
        }
    }
    if gone.is_empty() {
        return;
    }
    // Every resources dictionary in the document: all sources' page trees, the active catalog,
    // and every active page (including unlinked copies made by `pages::copy`).
    let mut stack = Vec::new();
    if let Some(root) = d.catalog().and_then(|c| c.get(b"Pages").and_then(|p| p.as_ref())) {
        stack.push(root);
    }
    for s in 0..d.sources.len() {
        let root = d.sources[s].root();
        if let Some(pages) = d.get_dict(root).and_then(|c| c.get(b"Pages").and_then(|p| p.as_ref())) {
            stack.push(pages);
        }
    }
    for i in 0..d.page_count() {
        if let Ok(page) = d.page(i) {
            stack.push(page);
        }
    }
    let mut seen = std::collections::HashSet::new();
    let mut done_res = std::collections::HashSet::new();
    let mut done_cat: std::collections::HashSet<(&'static [u8], Ref)> = std::collections::HashSet::new();
    while let Some(n) = stack.pop() {
        if !seen.insert(n) || seen.len() > 1_000_000 {
            continue;
        }
        let Some(nd) = d.get_dict(n) else { continue };
        if let Some(Obj::Array(kids)) = nd.get(b"Kids").map(|k| d.resolve(k)) {
            stack.extend(kids.iter().filter_map(|k| k.as_ref()));
        }
        if let Some(parent) = nd.get(b"Parent").and_then(|p| p.as_ref()) {
            stack.push(parent);
        }
        let Some(res_obj) = nd.get(b"Resources").cloned() else { continue };
        if res_obj.as_ref().is_some_and(|r| !done_res.insert(r)) {
            continue;
        }
        let Some(res_snap) = d.resolve(&res_obj).as_dict().cloned() else { continue };
        let mut direct_updates: Vec<(&'static [u8], Dict)> = Vec::new();
        for cat in PRUNED {
            let Some(cat_obj) = res_snap.get(cat).cloned() else { continue };
            if cat_obj.as_ref().is_some_and(|r| !done_cat.insert((cat, r))) {
                continue;
            }
            let Some(mut cd) = d.resolve(&cat_obj).as_dict().cloned() else { continue };
            let had = cd.0.len();
            cd.0.retain(|(name, val)| match gone.get(&(cat, name.clone())) {
                Some(vs) => !vs.contains(&canonical_res_val(d, val)),
                None => true,
            });
            if cd.0.len() == had {
                continue;
            }
            match cat_obj {
                Obj::Ref(r) => d.set(r, Obj::Dict(cd)),
                _ => direct_updates.push((cat, cd)),
            }
        }
        if !direct_updates.is_empty() {
            // Re-read `res_obj` and `n` from `d` so an indirect `cat_obj` aliased with `res_obj`
            // or `n` doesn't get overwritten by a pre-loop snapshot.
            let mut res = d.resolve(&res_obj).as_dict().cloned().unwrap_or_default();
            for (cat, cd) in direct_updates {
                res.set(cat, Obj::Dict(cd));
            }
            match res_obj {
                Obj::Ref(r) => d.set(r, Obj::Dict(res)),
                _ => {
                    let mut nd = d.get_dict(n).unwrap_or_default();
                    nd.set("Resources", Obj::Dict(res));
                    d.set(n, Obj::Dict(nd));
                }
            }
        }
    }
}

/// Retire resource entry `name` in category `XObject` whose resource value is `val`: taken out of
/// every resources dictionary in the document that maps the name to the same object, unless a
/// page still uses it (as a redaction's pruned resources are, [`retire`]).
pub(crate) fn retire_xobject(d: &mut EditDoc, name: Vec<u8>, val: Obj) {
    let mut gone = Retired::new();
    let val = canonical_res_val(d, &val);
    gone.insert((b"XObject", name), vec![val]);
    retire(d, gone);
}

/// Scan surviving annotations' `/AP` streams on `page` that omit their own `/Resources` (and thus
/// inherit the page's `/Resources`).
fn scan_inheriting_appearances(d: &EditDoc, page: Ref, out: &mut std::collections::HashSet<Named>) {
    fn walk(d: &EditDoc, o: &Obj, out: &mut std::collections::HashSet<Named>, depth: usize) {
        if depth > 4 {
            return;
        }
        match o {
            Obj::Stream(s) => {
                if d.dget(&s.dict, b"Resources").is_none()
                    && let Some(bytes) = d.stream_decoded(s)
                {
                    scan_used_names(&bytes, out);
                }
            }
            Obj::Dict(m) => {
                for (_, v) in &m.0 {
                    walk(d, &d.resolve(v), out, depth + 1);
                }
            }
            _ => {}
        }
    }
    let Some(annots) = d.key(page, b"Annots").map(|a| d.resolve(&a)) else { return };
    let Some(list) = annots.as_array() else { return };
    for a in list.iter().take(1_000) {
        let Some(ad) = d.resolve(a).as_dict().cloned() else { continue };
        let Some(ap) = d.dget(&ad, b"AP").and_then(|o| o.as_dict().cloned()) else { continue };
        for k in [b"N".as_slice(), b"R", b"D"] {
            if let Some(v) = ap.get(k) {
                walk(d, &d.resolve(v), out, 0);
            }
        }
    }
}

/// Transitively add resource names used by inheriting sub-streams referenced in `used`: Form
/// XObjects, tiling patterns, Type 3 font `/CharProcs`, and ExtGState `/SMask /G` groups that
/// omit `/Resources`.
fn expand_inheriting(d: &EditDoc, res: &Dict, used: &mut std::collections::HashSet<Named>, cache: &mut HashMap<(&'static [u8], Ref), Vec<Named>>) {
    let mut queue: Vec<Named> = used.iter().filter(|(cat, _)| matches!(*cat, b"XObject" | b"Font" | b"ExtGState" | b"Pattern")).cloned().collect();
    if queue.is_empty() {
        return;
    }
    let mut visited: std::collections::HashSet<Named> = queue.iter().cloned().collect();
    let mut cat_dicts: [Option<Dict>; 4] = [None, None, None, None];
    let mut cat_loaded = [false; 4];
    let mut steps = 0usize;
    while let Some((cat, name)) = queue.pop() {
        steps += 1;
        if steps > 1024 {
            break;
        }
        let slot = match cat {
            b"XObject" => 0,
            b"Font" => 1,
            b"ExtGState" => 2,
            b"Pattern" => 3,
            _ => continue,
        };
        if !cat_loaded[slot] {
            cat_loaded[slot] = true;
            cat_dicts[slot] = d.dget(res, cat).and_then(|c| c.as_dict().cloned());
        }
        let Some(cd) = &cat_dicts[slot] else { continue };
        let Some(entry) = cd.get(&name) else { continue };
        let found: Vec<Named> = match resolve_ref(d, entry) {
            Some(r) => cache.entry((cat, r)).or_insert_with(|| inheriting_sub_names(d, cat, entry)).clone(),
            None => inheriting_sub_names(d, cat, entry),
        };
        for item in found {
            used.insert(item.clone());
            if matches!(item.0, b"XObject" | b"Font" | b"ExtGState" | b"Pattern") && visited.insert(item.clone()) {
                queue.push(item);
            }
        }
    }
}

/// Direct resource names drawn by an inheriting sub-stream entry (`XObject` Form, `Pattern` tiling
/// cell, `Font` Type 3, or `ExtGState` `/SMask /G`) when it omits its own `/Resources`.
fn inheriting_sub_names(d: &EditDoc, cat: &[u8], entry: &Obj) -> Vec<Named> {
    let mut out = std::collections::HashSet::new();
    match (cat, d.resolve(entry)) {
        (b"XObject", Obj::Stream(s)) => {
            if s.dict.name(b"Subtype") == Some(b"Form")
                && d.dget(&s.dict, b"Resources").is_none()
                && let Some(bytes) = d.stream_decoded(&s)
            {
                scan_used_names(&bytes, &mut out);
            }
        }
        (b"Font", Obj::Dict(fd)) => {
            if fd.name(b"Subtype") == Some(b"Type3")
                && d.dget(&fd, b"Resources").is_none()
                && let Some(procs) = d.dget(&fd, b"CharProcs").and_then(|p| p.as_dict().cloned())
            {
                for (_, pv) in &procs.0 {
                    if let Obj::Stream(ps) = d.resolve(pv)
                        && d.dget(&ps.dict, b"Resources").is_none()
                        && let Some(bytes) = d.stream_decoded(&ps)
                    {
                        scan_used_names(&bytes, &mut out);
                    }
                }
            }
        }
        (b"ExtGState", Obj::Dict(eg)) => {
            if let Some(sm) = d.dget(&eg, b"SMask").and_then(|s| s.as_dict().cloned())
                && let Some(Obj::Stream(g)) = d.dget(&sm, b"G")
                && d.dget(&g.dict, b"Resources").is_none()
                && let Some(bytes) = d.stream_decoded(&g)
            {
                scan_used_names(&bytes, &mut out);
            }
        }
        (b"Pattern", Obj::Stream(s)) => {
            if s.dict.get(b"PatternType").and_then(|t| t.as_f64()) == Some(1.0)
                && d.dget(&s.dict, b"Resources").is_none()
                && let Some(bytes) = d.stream_decoded(&s)
            {
                scan_used_names(&bytes, &mut out);
            }
        }
        _ => {}
    }
    out.into_iter().collect()
}

/// A page's content, its streams decoded and joined.
fn page_content(d: &EditDoc, page: Ref) -> Vec<u8> {
    let parts: Vec<Obj> = match d.get_dict(page).and_then(|p| p.get(b"Contents").map(|c| d.resolve(c))) {
        Some(Obj::Array(a)) => a,
        Some(s @ Obj::Stream(_)) => vec![s],
        _ => vec![],
    };
    let mut out = Vec::new();
    for p in parts {
        if let Obj::Stream(s) = d.resolve(&p) {
            out.extend(d.stream_decoded(&s).unwrap_or_default());
            out.push(b'\n');
        }
    }
    out
}

/// Decode a PDF name token's `#XX` hex escapes, matching `hayro-syntax`.
fn decode_pdf_name(raw: &[u8]) -> Vec<u8> {
    let hex = |b: Option<&u8>| b.and_then(|b| (*b as char).to_digit(16)).map(|v| v as u8);
    let mut name = Vec::with_capacity(raw.len());
    let mut k = 0;
    while k < raw.len() {
        match (raw[k], hex(raw.get(k + 1)), hex(raw.get(k + 2))) {
            (b'#', Some(a), Some(b)) => {
                name.push(a << 4 | b);
                k += 3;
            }
            (c, ..) => {
                name.push(c);
                k += 1;
            }
        }
    }
    name
}

/// Lex a PDF content stream without building an AST and record `(category, name)` for every
/// resource-consuming operator (`Tf`, `Do`, `gs`, `sh`, `scn`/`SCN`, `BDC`/`DP`). Skips literal
/// strings, hex strings, comments, inline dictionaries/arrays, and inline image bodies (`BI..EI`)
/// so `/Name` bytes inside text or comments never keep a retired resource alive.
fn scan_used_names(content: &[u8], out: &mut std::collections::HashSet<Named>) {
    let ws = |b: u8| matches!(b, 0 | b' ' | b'\t' | b'\n' | b'\r' | 0x0c);
    let delim = |b: u8| matches!(b, b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%');
    let mut args: Vec<Option<&[u8]>> = Vec::with_capacity(8);
    let mut nest = 0usize;
    let mut i = 0;
    while i < content.len() {
        let b = content[i];
        if ws(b) {
            i += 1;
            continue;
        }
        match b {
            b'%' => {
                i += 1;
                while i < content.len() && !matches!(content[i], b'\n' | b'\r') {
                    i += 1;
                }
            }
            b'(' => {
                i += 1;
                let mut depth = 1usize;
                while i < content.len() && depth > 0 {
                    match content[i] {
                        b'\\' => i = (i + 2).min(content.len()),
                        b'(' => {
                            depth += 1;
                            i += 1;
                        }
                        b')' => {
                            depth -= 1;
                            i += 1;
                        }
                        _ => i += 1,
                    }
                }
                if nest == 0 {
                    args.push(None);
                }
            }
            b'<' if content.get(i + 1) == Some(&b'<') => {
                if nest == 0 {
                    args.push(None);
                }
                nest += 1;
                i += 2;
            }
            b'<' => {
                i += 1;
                while i < content.len() && content[i] != b'>' {
                    i += 1;
                }
                if i < content.len() {
                    i += 1;
                }
                if nest == 0 {
                    args.push(None);
                }
            }
            b'>' if content.get(i + 1) == Some(&b'>') => {
                nest = nest.saturating_sub(1);
                i += 2;
            }
            b'[' => {
                if nest == 0 {
                    args.push(None);
                }
                nest += 1;
                i += 1;
            }
            b']' => {
                nest = nest.saturating_sub(1);
                i += 1;
            }
            b'/' => {
                i += 1;
                let s = i;
                while i < content.len() && !ws(content[i]) && !delim(content[i]) {
                    i += 1;
                }
                if nest == 0 {
                    args.push(Some(&content[s..i]));
                }
            }
            b')' | b'>' | b'{' | b'}' => i += 1,
            _ => {
                let s = i;
                while i < content.len() && !ws(content[i]) && !delim(content[i]) {
                    i += 1;
                }
                if nest > 0 {
                    continue;
                }
                let word = &content[s..i];
                if matches!(word[0], b'0'..=b'9' | b'+' | b'-' | b'.') || matches!(word, b"true" | b"false" | b"null") {
                    args.push(None);
                } else if word == b"BI" {
                    // Skip inline image dict (`BI..ID`) and binary payload (`ID..EI`).
                    let mut j = i;
                    let mut found_id = false;
                    while j + 2 <= content.len() {
                        if &content[j..j + 2] == b"ID"
                            && (j == i || ws(content[j - 1]) || delim(content[j - 1]))
                            && content.get(j + 2).is_some_and(|&c| ws(c))
                        {
                            j += 3;
                            found_id = true;
                            break;
                        }
                        j += 1;
                    }
                    if !found_id {
                        j = i;
                    }
                    let end = loop {
                        if j + 2 > content.len() {
                            break content.len();
                        }
                        if &content[j..j + 2] == b"EI" && j > 0 && ws(content[j - 1]) && content.get(j + 2).is_none_or(|&c| ws(c) || delim(c)) {
                            break j + 2;
                        }
                        j += 1;
                    };
                    i = end;
                    args.clear();
                } else {
                    match word {
                        b"Tf" => {
                            if let Some(Some(n)) = args.first() {
                                out.insert((b"Font", decode_pdf_name(n)));
                            }
                        }
                        b"Do" => {
                            if let Some(Some(n)) = args.first() {
                                out.insert((b"XObject", decode_pdf_name(n)));
                            }
                        }
                        b"gs" => {
                            if let Some(Some(n)) = args.first() {
                                out.insert((b"ExtGState", decode_pdf_name(n)));
                            }
                        }
                        b"sh" => {
                            if let Some(Some(n)) = args.first() {
                                out.insert((b"Shading", decode_pdf_name(n)));
                            }
                        }
                        b"scn" | b"SCN" => {
                            if let Some(Some(n)) = args.last() {
                                out.insert((b"Pattern", decode_pdf_name(n)));
                            }
                        }
                        b"BDC" | b"DP" => {
                            if let Some(Some(n)) = args.get(1) {
                                out.insert((b"Properties", decode_pdf_name(n)));
                            }
                        }
                        _ => {}
                    }
                    args.clear();
                }
            }
        }
    }
}

/// Follow indirect references to the final object `Ref` (for identifying an XObject stream).
fn resolve_ref(d: &EditDoc, o: &Obj) -> Option<Ref> {
    let mut cur = o.as_ref()?;
    for _ in 0..32 {
        match d.edited_obj(cur) {
            Some(Obj::Ref(next)) => cur = *next,
            _ => return Some(cur),
        }
    }
    Some(cur)
}

/// An image XObject's pixel corners (TL, TR, BR, BL) under `ctm` (unit square `[0, 1]^2`).
fn ctm_quad(ctm: Affine) -> [[f64; 2]; 4] {
    [(0.0, 1.0), (1.0, 1.0), (1.0, 0.0), (0.0, 0.0)].map(|(u, v)| {
        let p = ctm * Point::new(u, v);
        [p.x, p.y]
    })
}

/// Whether `target` (an image `Ref`) is still reachable anywhere from page `pid`'s `/Resources`
/// graph (through Form XObjects, tiling patterns, Type 3 fonts, and ExtGState `/SMask` groups).
/// Used to guard the fallback path so a stale ref already replaced on `pid` never mutates a shared
/// image still used by another page.
fn ref_reachable_from_page(d: &EditDoc, pid: Ref, target: Ref) -> bool {
    let Some(res_obj) = d.inherited(pid, b"Resources") else { return false };
    let Some(res) = d.resolve(&res_obj).as_dict().cloned() else { return false };
    let mut stack = vec![res];
    let mut seen: HashSet<Ref> = HashSet::new();
    let mut seen_res: HashSet<Ref> = HashSet::new();
    let mut seen_g: HashSet<Ref> = HashSet::new();
    if let Some(r) = resolve_ref(d, &res_obj) {
        seen_res.insert(r);
    }
    let mut steps = 0usize;
    while let Some(res) = stack.pop() {
        steps += 1;
        if steps > 4096 {
            break;
        }
        if let Some(xo) = d.dget(&res, b"XObject").and_then(|o| o.as_dict().cloned()) {
            for (_, v) in xo.iter() {
                let r = resolve_ref(d, v);
                if r == Some(target) {
                    return true;
                }
                if r.is_some_and(|r| !seen.insert(r)) {
                    continue;
                }
                if let Obj::Stream(s) = d.resolve(v)
                    && s.dict.name(b"Subtype") == Some(b"Form")
                    && let Some(fres_obj) = s.dict.get(b"Resources").filter(|o| !matches!(o, Obj::Null))
                {
                    let fresh = match resolve_ref(d, fres_obj) {
                        Some(r) => seen_res.insert(r),
                        None => true,
                    };
                    if fresh
                        && let Some(fres) = d.resolve(fres_obj).as_dict().cloned()
                    {
                        stack.push(fres);
                    }
                }
            }
        }
        if let Some(patterns) = d.dget(&res, b"Pattern").and_then(|o| o.as_dict().cloned()) {
            for (_, v) in patterns.iter() {
                if resolve_ref(d, v).is_some_and(|r| !seen.insert(r)) {
                    continue;
                }
                if let Obj::Stream(s) = d.resolve(v)
                    && s.dict.get(b"PatternType").and_then(|t| t.as_f64()) == Some(1.0)
                    && let Some(pres_obj) = s.dict.get(b"Resources").filter(|o| !matches!(o, Obj::Null))
                {
                    let fresh = match resolve_ref(d, pres_obj) {
                        Some(r) => seen_res.insert(r),
                        None => true,
                    };
                    if fresh
                        && let Some(pres) = d.resolve(pres_obj).as_dict().cloned()
                    {
                        stack.push(pres);
                    }
                }
            }
        }
        if let Some(fonts) = d.dget(&res, b"Font").and_then(|o| o.as_dict().cloned()) {
            for (_, v) in fonts.iter() {
                if resolve_ref(d, v).is_some_and(|r| !seen.insert(r)) {
                    continue;
                }
                if let Obj::Dict(fd) = d.resolve(v)
                    && fd.name(b"Subtype") == Some(b"Type3")
                    && let Some(fres_obj) = fd.get(b"Resources").filter(|o| !matches!(o, Obj::Null))
                {
                    let fresh = match resolve_ref(d, fres_obj) {
                        Some(r) => seen_res.insert(r),
                        None => true,
                    };
                    if fresh
                        && let Some(fres) = d.resolve(fres_obj).as_dict().cloned()
                    {
                        stack.push(fres);
                    }
                }
            }
        }
        if let Some(egs) = d.dget(&res, b"ExtGState").and_then(|o| o.as_dict().cloned()) {
            for (_, v) in egs.iter() {
                if resolve_ref(d, v).is_some_and(|r| !seen.insert(r)) {
                    continue;
                }
                if let Obj::Dict(eg) = d.resolve(v)
                    && let Some(sm) = d.dget(&eg, b"SMask").and_then(|o| o.as_dict().cloned())
                    && let Some(raw_g) = sm.get(b"G")
                {
                    let fresh_g = match resolve_ref(d, raw_g) {
                        Some(r) => seen_g.insert(r),
                        None => true,
                    };
                    if fresh_g
                        && let Obj::Stream(g) = d.resolve(raw_g)
                        && let Some(gres_obj) = g.dict.get(b"Resources").filter(|o| !matches!(o, Obj::Null))
                    {
                        let fresh = match resolve_ref(d, gres_obj) {
                            Some(r) => seen_res.insert(r),
                            None => true,
                        };
                        if fresh
                            && let Some(gres) = d.resolve(gres_obj).as_dict().cloned()
                        {
                            stack.push(gres);
                        }
                    }
                }
            }
        }
    }
    false
}

/// Rewrite one content stream. Returns the new operations and form copies to register in its
/// resources (name, object), or None when nothing changed.
fn rewrite(d: &mut EditDoc, ops: Vec<Operation>, res: &Dict, base: Affine, cx: &mut Ctx) -> Option<Rewritten> {
    let font_dict = d.dget(res, b"Font").and_then(|f| f.as_dict().cloned()).unwrap_or_default();
    let xobjects = d.dget(res, b"XObject").and_then(|f| f.as_dict().cloned()).unwrap_or_default();
    let font_scope = cx.depth;
    let mut gs = GState { ctm: base, tr: 0.0, clip: None, fill_pat: None, stroke_pat: None, font: None, size: 0.0, tc: 0.0, tw: 0.0, th: 1.0, tl: 0.0, rise: 0.0 };
    let mut stack: Vec<GState> = Vec::new();
    let (mut tm, mut tlm) = (Affine::IDENTITY, Affine::IDENTITY);
    let mut out = Vec::with_capacity(ops.len());
    let mut changed = false;
    let mut forms: Vec<Added> = Vec::new();
    let mut taken: HashMap<&'static [u8], HashSet<Vec<u8>>> = HashMap::new();
    let mut path = super::redact_paths::PathBuild::default();
    // Patterns whose painting under an area became a picture.
    let mut pictured: std::collections::HashSet<Vec<u8>> = std::collections::HashSet::new();
    // Type 3 glyphs an area cut, drawn as forms after their text object: the form's name, and where
    // (glyph space to this content's space).
    let mut glyph_forms: Vec<(Vec<u8>, Affine)> = Vec::new();
    // Open marked-content spans: where their BDC is in `out` (when it has a dictionary), its MCID,
    // and whether something in the span went.
    let mut spans: Vec<(Option<usize>, Option<i64>, bool)> = Vec::new();
    let mark = |spans: &mut Vec<(Option<usize>, Option<i64>, bool)>| spans.iter_mut().for_each(|s| s.2 = true);
    for op in ops {
        // A path is held until what paints it, then cut to the outside of the areas.
        match op.operator.as_str() {
            "m" | "l" | "c" | "v" | "y" | "h" | "re" | "W" | "W*" => {
                path.push(op);
                continue;
            }
            "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" | "n" if !path.is_empty() => {
                let p = op.operator.as_str();
                let fills = matches!(p, "f" | "F" | "f*" | "B" | "B*" | "b" | "b*");
                let strokes = matches!(p, "S" | "s" | "B" | "B*" | "b" | "b*");
                let content = |pat: &Option<Vec<u8>>| pat.as_ref().is_some_and(|n| pattern_is_content(d, res, n));
                // Painted with a pattern that is content (a tiling cell, a mesh): drawn again as a
                // picture over the path's bounds, the areas blank; its clip, if any, cut as usual.
                if ((fills && content(&gs.fill_pat)) || (strokes && content(&gs.stroke_pat))) && path.touches(gs.ctm, cx.rects) {
                    pictured.extend([fills.then(|| gs.fill_pat.clone()).flatten(), strokes.then(|| gs.stroke_pat.clone()).flatten()].into_iter().flatten());
                    let mut region = path.bbox(gs.ctm).map(|b| b.inflate(1.0, 1.0));
                    if let (Some(r), Some(c)) = (region, gs.clip) {
                        region = Some(r.intersect(c));
                    }
                    let clip = if path.clips() { path.finish(Operation::new("n", vec![]), gs.ctm, cx.rects).0 } else {
                        // The path itself goes: the picture stands for what it painted.
                        let _ = path.take_ops();
                        Vec::new()
                    };
                    if let Some((ops, add)) = region.and_then(|r| raster_patch(d, cx, gs.ctm, r, &xobjects, &forms, &mut taken)) {
                        out.extend(ops);
                        forms.push(add);
                    }
                    out.extend(clip);
                    changed = true;
                    mark(&mut spans);
                    continue;
                }
                if path.clips()
                    && let Some(b) = path.bbox(gs.ctm)
                {
                    gs.clip = Some(gs.clip.map_or(b, |c| c.intersect(b)));
                }
                let (ops, cut) = path.finish(op, gs.ctm, cx.rects);
                if cut {
                    cx.report.paths_redacted += 1;
                    changed = true;
                    mark(&mut spans);
                }
                out.extend(ops);
                continue;
            }
            _ if !path.is_empty() => out.extend(path.take_ops()),
            _ => {}
        }
        // Alternate text of a span: gone when it holds the redacted text, or when its content lost
        // something (at its EMC).
        if op.operator == "BDC" {
            let mut op = op;
            let mut at = None;
            let mut mcid = None;
            // Properties named in the resources (not optional content's, which must stay named):
            // when they have alternate text, the span takes them inline, where it can lose it;
            // the named entry is left to other spans, or goes with the names the page no longer uses.
            if op.operands.first().and_then(|t| t.as_name()) != Some(b"OC")
                && let Some(Obj::Name(n)) = op.operands.get(1)
                && let Some(p) = d.dget(res, b"Properties").and_then(|ps| ps.as_dict().cloned()).and_then(|ps| d.dget(&ps, n)).and_then(|p| p.as_dict().cloned())
                && ALT.iter().any(|k| p.has(k))
                && alt_holds(&p, cx.terms)
            {
                op.operands[1] = Obj::Dict(p);
            }
            if let (Some(Obj::Name(n)), true) = (op.operands.get(1), op.operands.first().and_then(|t| t.as_name()) != Some(b"OC")) {
                let named = d.dget(res, b"Properties").and_then(|ps| ps.as_dict().cloned()).and_then(|ps| d.dget(&ps, n)).and_then(|p| p.as_dict().cloned());
                if let Some(p) = named.filter(|p| ALT.iter().any(|k| p.has(k))) {
                    mcid = p.get(b"MCID").and_then(|m| m.as_f64()).map(|m| m as i64);
                    at = Some(out.len());
                }
            }
            if let Some(Obj::Dict(p)) = op.operands.get_mut(1) {
                mcid = p.get(b"MCID").and_then(|m| m.as_f64()).map(|m| m as i64);
                if alt_holds(p, cx.terms) {
                    cx.report.alt_texts_removed += strip_alt(p);
                    changed = true;
                }
                if ALT.iter().any(|k| p.has(k)) {
                    at = Some(out.len());
                }
            }
            spans.push((at, mcid, false));
            out.push(op);
            continue;
        }
        if op.operator == "BMC" {
            spans.push((None, None, false));
        }
        if op.operator == "EMC"
            && let Some((at, mcid, lost)) = spans.pop()
            && lost
        {
            let named = at.and_then(|i| out.get(i)).and_then(|o| o.operands.get(1)).and_then(|p| p.as_name()).map(|n| n.to_vec());
            if let Some(n) = named
                && let Some(p) = d.dget(res, b"Properties").and_then(|ps| ps.as_dict().cloned()).and_then(|ps| d.dget(&ps, &n)).and_then(|p| p.as_dict().cloned())
                && let Some(o) = at.and_then(|i| out.get_mut(i))
            {
                o.operands[1] = Obj::Dict(p);
            }
            if let Some(Obj::Dict(p)) = at.and_then(|i| out.get_mut(i)).and_then(|o: &mut Operation| o.operands.get_mut(1)) {
                cx.report.alt_texts_removed += strip_alt(p);
                changed = true;
            }
            if let Some(m) = mcid.filter(|_| cx.depth == 0) {
                cx.mcids.push(m);
            }
            // An enclosing span lost what this one did.
            mark(&mut spans);
        }
        let o = op.operands.as_slice();
        let n = |i: usize| o.get(i).and_then(|x| x.as_f64()).unwrap_or(0.0);
        match op.operator.as_str() {
            "q" => stack.push(gs.clone()),
            "Q" => {
                if let Some(s) = stack.pop() {
                    gs = s;
                }
            }
            "cm" => {
                if let Some(m) = affine_of(o) {
                    gs.ctm *= m;
                }
            }
            "BT" => {
                tm = Affine::IDENTITY;
                tlm = Affine::IDENTITY;
            }
            // Which pattern fills and strokes paint with.
            "scn" => gs.fill_pat = o.last().and_then(|x| x.as_name()).map(|x| x.to_vec()),
            "SCN" => gs.stroke_pat = o.last().and_then(|x| x.as_name()).map(|x| x.to_vec()),
            "cs" | "sc" | "g" | "rg" | "k" => gs.fill_pat = None,
            "CS" | "SC" | "G" | "RG" | "K" => gs.stroke_pat = None,
            // A shading paints the clip: an axial or radial one is clipped to the outside of the
            // areas (its colours there follow from those around them); one of a function or a
            // mesh (data, a picture of anything) is drawn again as a picture.
            "sh" => {
                let name = o.first().and_then(|x| x.as_name()).map(|x| x.to_vec()).unwrap_or_default();
                if let Some(sh) = d.dget(res, b"Shading").and_then(|s| s.as_dict().cloned()).and_then(|s| d.dget(&s, &name)) {
                    let sd = match &sh {
                        Obj::Stream(s) => s.dict.clone(),
                        Obj::Dict(x) => x.clone(),
                        _ => Dict::new(),
                    };
                    let mut extent = sd.get(b"BBox").and_then(|b| rect_of(d, b)).map(|b| xbox(gs.ctm, b)).unwrap_or(cx.page_box);
                    if let Some(c) = gs.clip {
                        extent = extent.intersect(c);
                    }
                    if touches(cx.rects, extent) {
                        changed = true;
                        mark(&mut spans);
                        if matches!(shading_type(&sh), Some(2 | 3)) {
                            let back = gs.ctm.inverse();
                            let n = |v: f64| Obj::Real((v * 1000.0).round() / 1000.0);
                            out.push(Operation::new("q", vec![]));
                            for a in cx.rects {
                                let pb = cx.page_box;
                                for b in [[pb.x0, pb.y0, pb.x1, pb.y1], *a] {
                                    let pts = [(b[0], b[1]), (b[2], b[1]), (b[2], b[3]), (b[0], b[3])].map(|(x, y)| back * Point::new(x, y));
                                    for (i, p) in pts.iter().enumerate() {
                                        out.push(Operation::new(if i == 0 { "m" } else { "l" }, vec![n(p.x), n(p.y)]));
                                    }
                                    out.push(Operation::new("h", vec![]));
                                }
                                out.push(Operation::new("W*", vec![]));
                                out.push(Operation::new("n", vec![]));
                            }
                            out.push(op);
                            out.push(Operation::new("Q", vec![]));
                        } else if let Some((ops, add)) = raster_patch(d, cx, gs.ctm, extent, &xobjects, &forms, &mut taken) {
                            out.extend(ops);
                            forms.push(add);
                        }
                        continue;
                    }
                }
            }
            // Past the depth the redactor reads, a form under an area is drawn again as a picture;
            // an image XObject never recurses and is still redacted directly at any depth.
            "Do" if cx.depth >= 12 => {
                let name = o.first().and_then(|x| x.as_name()).map(|x| x.to_vec()).unwrap_or_default();
                let raw = xobjects.get(&name);
                if let Some(Obj::Stream(s)) = raw.map(|v| d.resolve(v)) {
                    if s.dict.name(b"Subtype") == Some(b"Form") {
                        let m = dict_matrix(d, &s.dict, b"Matrix");
                        let bbox = s.dict.get(b"BBox").and_then(|b| rect_of(d, b)).unwrap_or([-1e9, -1e9, 1e9, 1e9]);
                        let mut region = xbox(gs.ctm * m, bbox);
                        if let Some(c) = gs.clip {
                            region = region.intersect(c);
                        }
                        if touches(cx.rects, region) {
                            if let Some((ops, add)) = raster_patch(d, cx, gs.ctm, region, &xobjects, &forms, &mut taken) {
                                out.extend(ops);
                                forms.push(add);
                            }
                            changed = true;
                            mark(&mut spans);
                            continue;
                        }
                    } else if s.dict.name(b"Subtype") == Some(b"Image")
                        && bbox_hits(cx.rects, gs.ctm, [0.0, 0.0, 1.0, 1.0])
                        && let Some(img_ref) = raw.and_then(|v| resolve_ref(d, v))
                        && let Some(src_img) = cx.images.get(&img_ref)
                    {
                        let view = ImagePixels {
                            image: img_ref,
                            width: src_img.width,
                            height: src_img.height,
                            channels: src_img.channels,
                            data: &src_img.data,
                            quad: ctm_quad(gs.ctm),
                        };
                        if let Some(stream) = build_redacted_image(d, &view, cx.rects, cx.report) {
                            let id = d.add(Obj::Stream(Box::new(stream)));
                            let new_name = fresh_res_name(&xobjects, &forms, &mut taken, b"XObject", "RdrI", id.num);
                            forms.push((b"XObject", new_name.clone(), id));
                            cx.rewritten_images.insert(img_ref);
                            changed = true;
                            mark(&mut spans);
                            out.push(Operation::new("Do", vec![Obj::Name(new_name)]));
                            continue;
                        }
                    }
                }
            }
            "Tf" => {
                gs.font = o.first().and_then(|x| x.as_name()).map(|x| x.to_vec());
                gs.size = n(1);
            }
            "Tc" => gs.tc = n(0),
            "Tw" => gs.tw = n(0),
            "Tz" => gs.th = n(0) / 100.0,
            "TL" => gs.tl = n(0),
            "Ts" => gs.rise = n(0),
            "Tr" => gs.tr = n(0),
            // Type 3 glyphs cut by an area are drawn after their text object (Do isn't allowed
            // inside one).
            "ET" => {
                out.push(op);
                for (name, m) in glyph_forms.drain(..) {
                    out.push(Operation::new("q", vec![]));
                    out.push(Operation::new("cm", m.as_coeffs().iter().map(|v| Obj::Real((v * 10000.0).round() / 10000.0)).collect()));
                    out.push(Operation::new("Do", vec![Obj::Name(name)]));
                    out.push(Operation::new("Q", vec![]));
                }
                continue;
            }
            "Td" => {
                tlm *= Affine::translate((n(0), n(1)));
                tm = tlm;
            }
            "TD" => {
                gs.tl = -n(1);
                tlm *= Affine::translate((n(0), n(1)));
                tm = tlm;
            }
            "Tm" => {
                if let Some(m) = affine_of(o) {
                    tm = m;
                    tlm = m;
                }
            }
            "T*" => {
                tlm *= Affine::translate((0.0, -gs.tl));
                tm = tlm;
            }
            "Tj" | "TJ" | "'" | "\"" => {
                let mut prefix = Vec::new();
                let items: Vec<Obj> = match op.operator.as_str() {
                    "TJ" => o.first().and_then(|a| a.as_array().cloned()).unwrap_or_default(),
                    "Tj" => o.first().cloned().into_iter().collect(),
                    "'" => {
                        tlm *= Affine::translate((0.0, -gs.tl));
                        tm = tlm;
                        prefix.push(Operation::new("T*", vec![]));
                        o.first().cloned().into_iter().collect()
                    }
                    _ => {
                        gs.tw = n(0);
                        gs.tc = n(1);
                        tlm *= Affine::translate((0.0, -gs.tl));
                        tm = tlm;
                        prefix.push(Operation::new("Tw", vec![o.first().cloned().unwrap_or(Obj::Int(0))]));
                        prefix.push(Operation::new("Tc", vec![o.get(1).cloned().unwrap_or(Obj::Int(0))]));
                        prefix.push(Operation::new("T*", vec![]));
                        o.get(2).cloned().into_iter().collect()
                    }
                };
                let fname = gs.font.clone().unwrap_or_default();
                let key = (fname.clone(), font_scope);
                if !cx.fonts.contains_key(&key) {
                    let fi = d.dget(&font_dict, &fname).and_then(|f| f.as_dict().cloned()).map(|f| font_info(d, &f)).unwrap_or(FontInfo { two_byte: false, widths: HashMap::new(), default: 500.0, scale: 0.001, ascent: 0.8, descent: -0.2, known: false });
                    cx.fonts.insert(key.clone(), fi);
                }
                if !cx.type3.contains_key(&key) {
                    let t3 = d.dget(&font_dict, &fname).and_then(|f| f.as_dict().cloned()).and_then(|f| type3_of(d, &f)).map(std::rc::Rc::new);
                    cx.type3.insert(key.clone(), t3);
                }
                let t3 = cx.type3[&key].clone().filter(|_| !matches!(gs.tr as i64, 3 | 7) && gs.size != 0.0);
                let f = &cx.fonts[&key].clone();
                let trm = |tm: Affine| gs.ctm * tm * Affine::new([gs.size * gs.th, 0.0, 0.0, gs.size, 0.0, gs.rise]);
                let mut new_items: Vec<Obj> = Vec::new();
                let mut removed_here = 0;
                let mut whole = false;
                // The shift standing for the run of glyphs being removed (with any kerning inside
                // it), written once the run ends: rounded to a quarter em, so the text after it
                // doesn't keep the removed glyphs' exact width.
                let mut run: Option<f64> = None;
                let end_run = |run: &mut Option<f64>, new_items: &mut Vec<Obj>| {
                    if let Some(adj) = run.take() {
                        let q = -((-adj / GAP_QUANTUM).ceil() * GAP_QUANTUM);
                        match new_items.last_mut() {
                            Some(Obj::Real(v)) => *v += q,
                            _ => new_items.push(Obj::Real(q)),
                        }
                    }
                };
                for it in &items {
                    match it {
                        Obj::Str(bytes) => {
                            let step = if f.two_byte { 2 } else { 1 };
                            let mut keep: Vec<u8> = Vec::new();
                            for code_bytes in bytes.chunks(step) {
                                let code = code_bytes.iter().fold(0u32, |a, &b| a << 8 | b as u32);
                                let w0 = f.widths.get(&code).copied().unwrap_or(f.default) * f.scale;
                                let center = trm(tm) * Point::new(w0 / 2.0, (f.ascent + f.descent) / 2.0);
                                let space = if step == 1 && code == 32 { gs.tw } else { 0.0 };
                                let tx = (w0 * gs.size + gs.tc + space) * gs.th;
                                // A Type 3 glyph reaching into an area (by its own box, not its
                                // advance): its procedure is cut like a form, drawn after the text
                                // object, and the glyph leaves the text.
                                if let Some(t) = &t3
                                    && let Some(pr) = t.procs.get(&code)
                                    && let Some(Obj::Stream(ps)) = d.get(*pr)
                                {
                                    let m = tm * Affine::new([gs.size * gs.th, 0.0, 0.0, gs.size, 0.0, gs.rise]) * t.matrix;
                                    let body = match d.stream_decoded(&ps) {
                                        Some(bytes) => {
                                            let (body, ok) = parse_complete(&bytes);
                                            if !ok {
                                                cx.complete = false;
                                            }
                                            body
                                        }
                                        None => {
                                            cx.complete = false;
                                            Vec::new()
                                        }
                                    };
                                    let gbox = body.first().filter(|o| o.operator == "d1").and_then(|o| {
                                        let v: Vec<f64> = o.operands.iter().filter_map(|x| x.as_f64()).collect();
                                        (v.len() == 6).then(|| [v[2].min(v[4]), v[3].min(v[5]), v[2].max(v[4]), v[3].max(v[5])])
                                    });
                                    let gbox = gbox.unwrap_or(t.bbox);
                                    if bbox_hits(cx.rects, gs.ctm * m, gbox) {
                                        let body: Vec<Operation> = body.into_iter().filter(|o| o.operator != "d0" && o.operator != "d1").collect();
                                        let gres = t.resources.clone().unwrap_or_else(|| res.clone());
                                        cx.depth += 1;
                                        let r = rewrite(d, body, &gres, gs.ctm * m, cx);
                                        cx.depth -= 1;
                                        if let Some((new_ops, sub)) = r {
                                            let gres = prune_resources(d, &gres, &new_ops, &sub, &[]).0;
                                            let mut nd = Dict::new();
                                            nd.set("Type", Obj::name(b"XObject"));
                                            nd.set("Subtype", Obj::name(b"Form"));
                                            nd.set("BBox", Obj::Array(gbox.iter().map(|v| Obj::Real(*v)).collect()));
                                            nd.set("Resources", Obj::Dict(gres));
                                            nd.set("Filter", Obj::name(b"FlateDecode"));
                                            let id = d.add(Obj::Stream(Box::new(StreamObj { dict: nd, data: Data::Bytes(crate::pdf::write::deflate(&encode(&new_ops), 6).into()) })));
                                            let name = fresh_res_name(&xobjects, &forms, &mut taken, b"XObject", "RdrT", id.num);
                                            forms.push((b"XObject", name.clone(), id));
                                            glyph_forms.push((name, m));
                                            if !keep.is_empty() {
                                                new_items.push(Obj::Str(std::mem::take(&mut keep)));
                                            }
                                            let space = if step == 1 && code == 32 { gs.tw } else { 0.0 };
                                            *run.get_or_insert(0.0) += -(w0 * gs.size + gs.tc + space) * 1000.0 / gs.size;
                                            removed_here += 1;
                                            tm *= Affine::translate((tx, 0.0));
                                            continue;
                                        }
                                    }
                                }
                                let inside = hit(cx.rects, center);
                                if inside && !f.known {
                                    whole = true;
                                }
                                if inside && f.known && gs.size != 0.0 {
                                    if !keep.is_empty() {
                                        new_items.push(Obj::Str(std::mem::take(&mut keep)));
                                    }
                                    let adj = -(w0 * gs.size + gs.tc + space) * 1000.0 / gs.size;
                                    *run.get_or_insert(0.0) += adj;
                                    removed_here += 1;
                                } else {
                                    if run.is_some() {
                                        if !keep.is_empty() {
                                            new_items.push(Obj::Str(std::mem::take(&mut keep)));
                                        }
                                        end_run(&mut run, &mut new_items);
                                    }
                                    keep.extend_from_slice(code_bytes);
                                }
                                tm *= Affine::translate((tx, 0.0));
                            }
                            if !keep.is_empty() {
                                new_items.push(Obj::Str(keep));
                            }
                        }
                        other => {
                            if let Some(v) = other.as_f64() {
                                tm *= Affine::translate((-v / 1000.0 * gs.size * gs.th, 0.0));
                                match (&mut run, new_items.last_mut()) {
                                    (Some(r), _) => *r += v,
                                    (None, Some(Obj::Real(x))) => *x += v,
                                    _ => new_items.push(Obj::Real(v)),
                                }
                            }
                        }
                    }
                }
                end_run(&mut run, &mut new_items);
                if whole {
                    cx.report.strings_removed_whole += 1;
                    changed = true;
                    mark(&mut spans);
                    out.extend(prefix);
                    continue;
                }
                if removed_here > 0 {
                    cx.report.glyphs_removed += removed_here;
                    changed = true;
                    mark(&mut spans);
                    out.extend(prefix);
                    out.push(Operation::new("TJ", vec![Obj::Array(new_items)]));
                    continue;
                }
            }
            "BI" => {
                if bbox_hits(cx.rects, gs.ctm, [0.0, 0.0, 1.0, 1.0]) {
                    cx.report.inline_images_removed += 1;
                    changed = true;
                    mark(&mut spans);
                    continue;
                }
            }
            // A soft mask's group is drawn where the mask is set, with the CTM at that moment: what
            // it draws under an area is cut like a form's, in a private copy of the mask and its
            // ExtGState (the original goes with the names the page no longer uses).
            "gs" if cx.depth < 12 => {
                let name = o.first().and_then(|x| x.as_name()).map(|x| x.to_vec()).unwrap_or_default();
                let eg_dict = d.dget(res, b"ExtGState").and_then(|e| e.as_dict().cloned()).unwrap_or_default();
                if let Some(eg) = d.dget(&eg_dict, &name).and_then(|e| e.as_dict().cloned())
                    && let Some(sm) = d.dget(&eg, b"SMask").and_then(|s| s.as_dict().cloned())
                    && let Some(Obj::Stream(g)) = d.dget(&sm, b"G")
                {
                    let m = dict_matrix(d, &g.dict, b"Matrix");
                    let bbox = g.dict.get(b"BBox").and_then(|b| rect_of(d, b)).unwrap_or([-1e9, -1e9, 1e9, 1e9]);
                    let ctm = gs.ctm * m;
                    if bbox_hits(cx.rects, ctm, bbox) {
                        match d.stream_decoded(&g) {
                            Some(content) => {
                                let gres = d.dget(&g.dict, b"Resources").and_then(|r| r.as_dict().cloned()).unwrap_or_else(|| res.clone());
                                let (gops, ok) = parse_complete(&content);
                                if !ok {
                                    cx.complete = false;
                                }
                                cx.depth += 1;
                                let r = rewrite(d, gops, &gres, ctm, cx);
                                cx.depth -= 1;
                                if let Some((new_ops, sub)) = r {
                                    let gres = prune_resources(d, &gres, &new_ops, &sub, &[]).0;
                                    let mut gd = g.dict.clone();
                                    gd.remove(b"DecodeParms");
                                    gd.set("Filter", Obj::name(b"FlateDecode"));
                                    gd.set("Resources", Obj::Dict(gres));
                                    let gid = d.add(Obj::Stream(Box::new(StreamObj { dict: gd, data: Data::Bytes(crate::pdf::write::deflate(&encode(&new_ops), 6).into()) })));
                                    let mut sm2 = sm.clone();
                                    sm2.set("G", gid);
                                    let mut eg2 = eg.clone();
                                    eg2.set("SMask", Obj::Dict(sm2));
                                    let eid = d.add(Obj::Dict(eg2));
                                    let new_name = fresh_res_name(&eg_dict, &forms, &mut taken, b"ExtGState", "RdrG", eid.num);
                                    forms.push((b"ExtGState", new_name.clone(), eid));
                                    cx.report.forms_rewritten += 1;
                                    changed = true;
                                    out.push(Operation::new("gs", vec![Obj::Name(new_name)]));
                                    continue;
                                }
                            }
                            None => cx.complete = false,
                        }
                    }
                }
            }
            "gs" if cx.depth >= 12 => {
                let name = o.first().and_then(|x| x.as_name()).map(|x| x.to_vec()).unwrap_or_default();
                let eg_dict = d.dget(res, b"ExtGState").and_then(|e| e.as_dict().cloned()).unwrap_or_default();
                if let Some(eg) = d.dget(&eg_dict, &name).and_then(|e| e.as_dict().cloned())
                    && let Some(sm) = d.dget(&eg, b"SMask").and_then(|s| s.as_dict().cloned())
                    && let Some(Obj::Stream(_)) = d.dget(&sm, b"G")
                {
                    cx.complete = false;
                }
            }
            "Do" if cx.depth < 12 => {
                let name = o.first().and_then(|x| x.as_name()).map(|x| x.to_vec()).unwrap_or_default();
                let raw = xobjects.get(&name);
                if let Some(Obj::Stream(s)) = raw.map(|v| d.resolve(v)) {
                    if s.dict.name(b"Subtype") == Some(b"Form") {
                        let m = dict_matrix(d, &s.dict, b"Matrix");
                        let bbox = s.dict.get(b"BBox").and_then(|b| rect_of(d, b)).unwrap_or([-1e9, -1e9, 1e9, 1e9]);
                        let ctm = gs.ctm * m;
                        if bbox_hits(cx.rects, ctm, bbox) {
                            match d.stream_decoded(&s) {
                                Some(content) => {
                                    let fres = d.dget(&s.dict, b"Resources").and_then(|r| r.as_dict().cloned()).unwrap_or_else(|| res.clone());
                                    let (fops, ok) = parse_complete(&content);
                                    if !ok {
                                        cx.complete = false;
                                    }
                                    cx.depth += 1;
                                    let r = rewrite(d, fops, &fres, ctm, cx);
                                    cx.depth -= 1;
                                    if let Some((new_ops, sub)) = r {
                                        // A private copy (the form may be drawn elsewhere too), its resources
                                        // only what it still draws: the originals it no longer names go.
                                        let fres = prune_resources(d, &fres, &new_ops, &sub, &[]).0;
                                        let mut nd = s.dict.clone();
                                        nd.remove(b"DecodeParms");
                                        nd.set("Filter", Obj::name(b"FlateDecode"));
                                        nd.set("Resources", Obj::Dict(fres));
                                        let id = d.add(Obj::Stream(Box::new(StreamObj { dict: nd, data: Data::Bytes(crate::pdf::write::deflate(&encode(&new_ops), 6).into()) })));
                                        let new_name = fresh_res_name(&xobjects, &forms, &mut taken, b"XObject", "RdrX", id.num);
                                        forms.push((b"XObject", new_name.clone(), id));
                                        cx.report.forms_rewritten += 1;
                                        changed = true;
                                        mark(&mut spans);
                                        out.push(Operation::new("Do", vec![Obj::Name(new_name)]));
                                        continue;
                                    }
                                }
                                None => cx.complete = false,
                            }
                        }
                    } else if s.dict.name(b"Subtype") == Some(b"Image")
                        && bbox_hits(cx.rects, gs.ctm, [0.0, 0.0, 1.0, 1.0])
                        && let Some(img_ref) = raw.and_then(|v| resolve_ref(d, v))
                        && let Some(src_img) = cx.images.get(&img_ref)
                    {
                        let view = ImagePixels {
                            image: img_ref,
                            width: src_img.width,
                            height: src_img.height,
                            channels: src_img.channels,
                            data: &src_img.data,
                            quad: ctm_quad(gs.ctm),
                        };
                        if let Some(stream) = build_redacted_image(d, &view, cx.rects, cx.report) {
                            // Private copy for this placement so other pages or unredacted
                            // placements sharing the same image XObject stay untouched; once no
                            // page references the original name, prune_resources + retire drop it.
                            let id = d.add(Obj::Stream(Box::new(stream)));
                            let new_name = fresh_res_name(&xobjects, &forms, &mut taken, b"XObject", "RdrI", id.num);
                            forms.push((b"XObject", new_name.clone(), id));
                            cx.rewritten_images.insert(img_ref);
                            changed = true;
                            mark(&mut spans);
                            out.push(Operation::new("Do", vec![Obj::Name(new_name)]));
                            continue;
                        }
                    }
                }
            }
            _ => {}
        }
        out.push(op);
    }
    out.extend(path.take_ops());
    // A pattern still painting elsewhere keeps being named: its cell loses what's under the areas.
    let rects = cx.rects.to_vec();
    for n in unset_pictured(&mut out, &pictured) {
        if let Some(add) = redact_cell(d, res, &n, base, &rects, cx) {
            forms.push(add);
        }
    }
    changed.then_some((out, forms))
}

/// Tiling pattern `name`, under `areas` (page user space) where content of `base` paints with it:
/// a copy whose cell lost what any tile shows under the areas (each tile repeats the cell, so the
/// cell loses it everywhere), to stand in for it under the same name.
fn redact_cell(d: &mut EditDoc, res: &Dict, name: &[u8], base: Affine, areas: &[[f64; 4]], cx: &mut Ctx) -> Option<Added> {
    let Some(Obj::Stream(p)) = d.dget(res, b"Pattern").and_then(|p| p.as_dict().cloned()).and_then(|p| d.dget(&p, name)) else { return None };
    if p.dict.get(b"PatternType").and_then(|t| t.as_f64()) != Some(1.0) {
        return None;
    }
    let m = dict_matrix(d, &p.dict, b"Matrix");
    let to_user = base * m;
    let bbox = p.dict.get(b"BBox").and_then(|b| rect_of(d, b))?;
    let (xs, ys) = (p.dict.get(b"XStep").and_then(|x| x.as_f64())?.abs(), p.dict.get(b"YStep").and_then(|x| x.as_f64())?.abs());
    if to_user.determinant().abs() < 1e-12 || xs < 1e-6 || ys < 1e-6 {
        return None;
    }
    let cell = kurbo::Rect::new(bbox[0], bbox[1], bbox[2], bbox[3]);
    // The areas in the cell: each one in pattern space, less every tile offset that reaches it.
    let mut rects: Vec<[f64; 4]> = Vec::new();
    for a in areas {
        let ap = xbox(to_user.inverse(), *a);
        let (i0, i1) = (((ap.x0 - cell.x1) / xs).floor() as i64, ((ap.x1 - cell.x0) / xs).ceil() as i64);
        let (j0, j1) = (((ap.y0 - cell.y1) / ys).floor() as i64, ((ap.y1 - cell.y0) / ys).ceil() as i64);
        if (i1 - i0 + 1).saturating_mul(j1 - j0 + 1) > 4096 {
            rects = vec![bbox];
            break;
        }
        for i in i0..=i1 {
            for j in j0..=j1 {
                let r = (ap - kurbo::Vec2::new(i as f64 * xs, j as f64 * ys)).intersect(cell);
                if r.width() > 0.0 && r.height() > 0.0 {
                    rects.push([r.x0, r.y0, r.x1, r.y1]);
                }
            }
        }
    }
    // Many small pieces: the whole cell goes (the pattern paints nothing).
    if rects.len() > 64 {
        rects = vec![bbox];
    }
    let Some(content) = d.stream_decoded(&p) else {
        cx.complete = false;
        return None;
    };
    let pres = d.dget(&p.dict, b"Resources").and_then(|r| r.as_dict().cloned()).unwrap_or_default();
    let terms = cx.terms;
    let (pops, ok) = parse_complete(&content);
    let mut sub = Ctx { page: cx.page, rects: &rects, report: &mut *cx.report, fonts: HashMap::new(), depth: cx.depth + 1, terms, mcids: Vec::new(), to_page: Affine::IDENTITY, page_box: kurbo::Rect::ZERO, raster: Vec::new(), type3: HashMap::new(), images: cx.images, rewritten_images: &mut *cx.rewritten_images, complete: ok };
    let res = rewrite(d, pops, &pres, Affine::IDENTITY, &mut sub);
    if !sub.complete {
        cx.complete = false;
    }
    let (ops, added) = res?;
    let pres = prune_resources(d, &pres, &ops, &added, &[]).0;
    let mut nd = p.dict.clone();
    nd.remove(b"DecodeParms");
    nd.set("Filter", Obj::name(b"FlateDecode"));
    nd.set("Resources", Obj::Dict(pres));
    let id = d.add(Obj::Stream(Box::new(StreamObj { dict: nd, data: Data::Bytes(crate::pdf::write::deflate(&encode(&ops), 6).into()) })));
    Some((b"Pattern", name.to_vec(), id))
}

/// A pattern whose painting became a picture and that nothing else in `out` paints with: the
/// operators choosing it choose plain black instead, so it's no longer named (and goes with the
/// names the content doesn't use). Returns those that still paint something.
fn unset_pictured(out: &mut [Operation], pictured: &std::collections::HashSet<Vec<u8>>) -> Vec<Vec<u8>> {
    if pictured.is_empty() {
        return Vec::new();
    }
    let name = |op: &Operation| op.operands.last().and_then(|x| x.as_name()).map(|x| x.to_vec());
    let (mut fill, mut stroke): (Option<Vec<u8>>, Option<Vec<u8>>) = (None, None);
    let mut painted = std::collections::HashSet::new();
    for op in out.iter() {
        match op.operator.as_str() {
            "scn" => fill = name(op),
            "SCN" => stroke = name(op),
            "cs" | "sc" | "g" | "rg" | "k" => fill = None,
            "CS" | "SC" | "G" | "RG" | "K" => stroke = None,
            "f" | "F" | "f*" | "Tj" | "TJ" | "'" | "\"" => painted.extend(fill.clone()),
            "S" | "s" => painted.extend(stroke.clone()),
            "B" | "B*" | "b" | "b*" => painted.extend(fill.clone().into_iter().chain(stroke.clone())),
            _ => {}
        }
    }
    for op in out.iter_mut() {
        let up = match op.operator.as_str() {
            "scn" => "g",
            "SCN" => "G",
            _ => continue,
        };
        if name(op).is_some_and(|n| pictured.contains(&n) && !painted.contains(&n)) {
            *op = Operation::new(up, vec![Obj::Int(0)]);
        }
    }
    pictured.iter().filter(|n| painted.contains(*n)).cloned().collect()
}

/// Borrowed decoded pixels and placement quad for painting an image (or soft mask) without
/// redundant cloning of the decoded buffer.
struct ImagePixels<'a> {
    image: Ref,
    width: u32,
    height: u32,
    channels: u8,
    data: &'a [u8],
    quad: [[f64; 2]; 4],
}

/// `img`'s pixels with those under `areas` (in the same coordinate space as `img.quad`) set to
/// `value` in each colour channel (the alpha of gray+alpha and RGBA data left), or None when none
/// are.
fn paint_image(img: &ImagePixels<'_>, areas: &[[f64; 4]], value: u8) -> Option<Vec<u8>> {
    let [tl, tr, _, bl] = img.quad;
    let to_space = Affine::new([(tr[0] - tl[0]) / img.width as f64, (tr[1] - tl[1]) / img.width as f64, (bl[0] - tl[0]) / img.height as f64, (bl[1] - tl[1]) / img.height as f64, tl[0], tl[1]]);
    if to_space.determinant().abs() < 1e-12 {
        return None;
    }
    let inv = to_space.inverse();
    let ch = img.channels as usize;
    let mut data: Option<Vec<u8>> = None;
    for r in areas {
        let pts = [(r[0], r[1]), (r[2], r[1]), (r[2], r[3]), (r[0], r[3])].map(|(x, y)| inv * Point::new(x, y));
        let x0 = pts.iter().map(|p| p.x).fold(f64::INFINITY, f64::min).floor().max(0.0) as u32;
        let x1 = pts.iter().map(|p| p.x).fold(f64::NEG_INFINITY, f64::max).ceil().min(img.width as f64) as u32;
        let y0 = pts.iter().map(|p| p.y).fold(f64::INFINITY, f64::min).floor().max(0.0) as u32;
        let y1 = pts.iter().map(|p| p.y).fold(f64::NEG_INFINITY, f64::max).ceil().min(img.height as f64) as u32;
        if x0 >= x1 || y0 >= y1 {
            continue;
        }
        let buf = data.get_or_insert_with(|| img.data.to_vec());
        for y in y0..y1 {
            for x in x0..x1 {
                let i = ((y * img.width + x) as usize) * ch;
                for c in 0..ch.clamp(1, 3) {
                    buf[i + c] = value;
                }
            }
        }
    }
    data
}

/// A copy of soft mask `sm` (of image `img`) opaque under `areas`: 8-bit gray, at its own size.
fn paint_mask(d: &mut EditDoc, sm: &Obj, img: &ImagePixels<'_>, areas: &[[f64; 4]]) -> Option<Ref> {
    let Obj::Stream(s) = d.resolve(sm) else { return None };
    let (w, h) = (s.dict.get(b"Width").and_then(|x| x.as_f64())? as u32, s.dict.get(b"Height").and_then(|x| x.as_f64())? as u32);
    if s.dict.get(b"BitsPerComponent").and_then(|x| x.as_f64()) != Some(8.0) || w == 0 || h == 0 {
        return None;
    }
    let data = d.stream_decoded(&s).filter(|x| x.len() == w as usize * h as usize)?;
    // Placed where the image is, at the mask's own resolution.
    let mask = ImagePixels { image: img.image, width: w, height: h, channels: 1, data: &data, quad: img.quad };
    let painted = paint_image(&mask, areas, 255).unwrap_or(data);
    let mut nd = Dict::new();
    nd.set("Type", Obj::name(b"XObject"));
    nd.set("Subtype", Obj::name(b"Image"));
    nd.set("Width", Obj::Int(w as i64));
    nd.set("Height", Obj::Int(h as i64));
    nd.set("ColorSpace", Obj::name(b"DeviceGray"));
    nd.set("BitsPerComponent", Obj::Int(8));
    nd.set("Filter", Obj::name(b"FlateDecode"));
    if let Some(m) = s.dict.get(b"Matte") {
        nd.set("Matte", m.clone());
    }
    Some(d.add(Obj::Stream(Box::new(StreamObj { dict: nd, data: Data::Bytes(crate::pdf::write::deflate(&painted, 6).into()) }))))
}

/// Build a redacted 8-bit FlateDecode image stream (and painted `/SMask` when present) for `img`
/// with `areas` (in the same coordinate space as `img.quad`) painted black.
fn build_redacted_image(d: &mut EditDoc, img: &ImagePixels<'_>, areas: &[[f64; 4]], report: &mut RedactReport) -> Option<StreamObj> {
    let data = paint_image(img, areas, 0)?;
    let old = d.get_dict(img.image).unwrap_or_default();
    let (cs, ch): (&[u8], usize) = if img.channels <= 2 { (b"DeviceGray", 1) } else { (b"DeviceRGB", 3) };
    let pixels: Vec<u8> = data.chunks_exact(img.channels as usize).flat_map(|px| px[..ch].to_vec()).collect();
    let mut nd = Dict::new();
    nd.set("Type", Obj::name(b"XObject"));
    nd.set("Subtype", Obj::name(b"Image"));
    nd.set("Width", Obj::Int(img.width as i64));
    nd.set("Height", Obj::Int(img.height as i64));
    nd.set("ColorSpace", Obj::name(cs));
    nd.set("BitsPerComponent", Obj::Int(8));
    nd.set("Filter", Obj::name(b"FlateDecode"));
    for k in [b"Interpolate".as_slice(), b"OC"] {
        if let Some(v) = old.get(k) {
            nd.set(k, v.clone());
        }
    }
    // The soft mask is the image's shape (a signature, a logo, text on a transparent ground):
    // painted opaque under the same areas, or dropped when it can't be read. An explicit mask
    // (an image) is dropped; a colour-key mask (numbers) shows nothing and stays.
    if let Some(sm) = old.get(b"SMask") {
        if let Some(r) = paint_mask(d, sm, img, areas) {
            nd.set("SMask", r);
        }
        report.masks_redacted += 1;
    }
    match old.get(b"Mask") {
        Some(Obj::Array(a)) => nd.set("Mask", Obj::Array(a.clone())),
        Some(_) => report.masks_redacted += 1,
        None => {}
    }
    report.images_redacted += 1;
    Some(StreamObj { dict: nd, data: Data::Bytes(crate::pdf::write::deflate(&pixels, 6).into()) })
}

type ImageQuad = [[f64; 2]; 4];
type PlacementAreas<'a> = (ImageQuad, &'a [[f64; 4]]);

/// Accumulative fallback builder: paint every `(quad, areas)` pair onto a single pixel buffer and
/// a single `/SMask` stream when an image XObject could not be rewritten via `Do` (e.g. malformed
/// content stream), so multiple pages or multiple placements sharing one `Ref` never revert each
/// other.
fn build_redacted_image_multi(
    d: &mut EditDoc,
    src: &RedactImage,
    placements: &[PlacementAreas<'_>],
    report: &mut RedactReport,
) -> Option<StreamObj> {
    let mut cur: Option<Vec<u8>> = None;
    for &(quad, areas) in placements {
        let slice = cur.as_deref().unwrap_or(&src.data);
        let view = ImagePixels { image: src.image, width: src.width, height: src.height, channels: src.channels, data: slice, quad };
        if let Some(next) = paint_image(&view, areas, 0) {
            cur = Some(next);
        }
    }
    let data = cur?;
    let old = d.get_dict(src.image).unwrap_or_default();
    let (cs, ch): (&[u8], usize) = if src.channels <= 2 { (b"DeviceGray", 1) } else { (b"DeviceRGB", 3) };
    let pixels: Vec<u8> = data.chunks_exact(src.channels as usize).flat_map(|px| px[..ch].to_vec()).collect();
    let mut nd = Dict::new();
    nd.set("Type", Obj::name(b"XObject"));
    nd.set("Subtype", Obj::name(b"Image"));
    nd.set("Width", Obj::Int(src.width as i64));
    nd.set("Height", Obj::Int(src.height as i64));
    nd.set("ColorSpace", Obj::name(cs));
    nd.set("BitsPerComponent", Obj::Int(8));
    nd.set("Filter", Obj::name(b"FlateDecode"));
    for k in [b"Interpolate".as_slice(), b"OC"] {
        if let Some(v) = old.get(k) {
            nd.set(k, v.clone());
        }
    }
    if let Some(sm) = old.get(b"SMask") {
        if let Obj::Stream(s) = d.resolve(sm)
            && s.dict.get(b"BitsPerComponent").and_then(|x| x.as_f64()) == Some(8.0)
            && let (Some(w), Some(h)) = (s.dict.get(b"Width").and_then(|x| x.as_f64()), s.dict.get(b"Height").and_then(|x| x.as_f64()))
            && w.is_finite()
            && h.is_finite()
            && (1.0..=u32::MAX as f64).contains(&w)
            && (1.0..=u32::MAX as f64).contains(&h)
        {
            let (w, h) = (w as u32, h as u32);
            if let Some(mut mask_data) = d.stream_decoded(&s).filter(|x| Some(x.len()) == (w as usize).checked_mul(h as usize)) {
                for &(quad, areas) in placements {
                    let mask = ImagePixels { image: src.image, width: w, height: h, channels: 1, data: &mask_data, quad };
                    if let Some(next) = paint_image(&mask, areas, 255) {
                        mask_data = next;
                    }
                }
                let mut md = Dict::new();
                md.set("Type", Obj::name(b"XObject"));
                md.set("Subtype", Obj::name(b"Image"));
                md.set("Width", Obj::Int(w as i64));
                md.set("Height", Obj::Int(h as i64));
                md.set("ColorSpace", Obj::name(b"DeviceGray"));
                md.set("BitsPerComponent", Obj::Int(8));
                md.set("Filter", Obj::name(b"FlateDecode"));
                if let Some(m) = s.dict.get(b"Matte") {
                    md.set("Matte", m.clone());
                }
                let sm_ref = d.add(Obj::Stream(Box::new(StreamObj { dict: md, data: Data::Bytes(crate::pdf::write::deflate(&mask_data, 6).into()) })));
                nd.set("SMask", sm_ref);
            }
        }
        report.masks_redacted += 1;
    }
    match old.get(b"Mask") {
        Some(Obj::Array(a)) => nd.set("Mask", Obj::Array(a.clone())),
        Some(_) => report.masks_redacted += 1,
        None => {}
    }
    report.images_redacted += 1;
    Some(StreamObj { dict: nd, data: Data::Bytes(crate::pdf::write::deflate(&pixels, 6).into()) })
}

/// What the surviving annotations draw through their appearance streams (N, then R and D as a
/// fallback): a form XObject may inherit the page's resources, so the names it draws with stay
/// when the page's are pruned.
fn appearance_ops(d: &EditDoc, annots: &[Obj]) -> Vec<Operation> {
    let mut out = Vec::new();
    for a in annots.iter().take(1_000) {
        let Some(ad) = d.resolve(a).as_dict().cloned() else { continue };
        let Some(ap) = d.dget(&ad, b"AP").and_then(|o| o.as_dict().cloned()) else { continue };
        for k in [b"N".as_slice(), b"R", b"D"] {
            if let Some(v) = ap.get(k) {
                appearance_stream(d, &d.resolve(v), &mut out, 0);
            }
        }
        if out.len() > 100_000 {
            break;
        }
    }
    out
}

fn appearance_stream(d: &EditDoc, o: &Obj, out: &mut Vec<Operation>, depth: usize) {
    if depth > 4 || out.len() > 100_000 {
        return;
    }
    match o {
        Obj::Stream(s) => {
            // Only an appearance stream without its own `/Resources` inherits the page's; one
            // with its own `/Resources` (e.g. a stamp/signature/widget naming its own `/Im0`)
            // never references the page's `/Im0` and must not keep an unredacted scan alive.
            if d.dget(&s.dict, b"Resources").is_none()
                && let Some(c) = d.stream_decoded(s)
            {
                out.extend(parse(&c));
            }
        }
        Obj::Dict(m) => {
            for (_, v) in &m.0 {
                appearance_stream(d, &d.resolve(v), out, depth + 1);
            }
        }
        _ => {}
    }
}

/// The file name and declared size of a media annotation's clip, read from its dictionary alone.
fn media_note(d: &EditDoc, ad: &Dict, subtype: String) -> (String, Option<String>, Option<u64>) {
    let mut file = None;
    let mut bytes = None;
    let spec = |d: &EditDoc, o: &Obj| -> (Option<String>, Option<u64>) {
        let x = d.resolve(o);
        let Some(fs) = x.as_dict() else { return (None, None) };
        let name = fs.get(b"UF").or_else(|| fs.get(b"F")).map(|v| d.resolve(v)).and_then(|v| if let Obj::Str(s) = v { Some(crate::util::decode_text(&s)) } else { None });
        let size = d
            .dget(fs, b"EF")
            .and_then(|ef| ef.as_dict().cloned())
            .and_then(|ef| ef.get(b"UF").or_else(|| ef.get(b"F")).cloned())
            .and_then(|s| match d.resolve(&s) {
                Obj::Stream(s) => Some(s),
                _ => None,
            })
            .and_then(|s| {
                d.dget(&s.dict, b"Params").and_then(|p| p.as_dict().cloned()).and_then(|p| d.dget(&p, b"Size")).and_then(|n| n.as_f64()).map(|n| n.max(0.0) as u64).or_else(|| d.dget(&s.dict, b"Length").and_then(|n| n.as_f64()).map(|n| n.max(0.0) as u64))
            });
        (name, size)
    };
    match subtype.as_str() {
        "Movie" => {
            if let Some(mv) = d.dget(ad, b"Movie").and_then(|m| m.as_dict().cloned())
                && let Some(f) = mv.get(b"F")
            {
                let (n, b) = spec(d, f);
                file = n;
                bytes = b;
            }
        }
        "Screen" => {
            if let Some(a) = d.dget(ad, b"A").and_then(|a| a.as_dict().cloned())
                && let Some(c) = rendition_clip_dict(d, &a)
                && let Some(target) = d.dget(&c, b"D")
            {
                if let Some(dd) = d.resolve(&target).as_dict().cloned() {
                    let (n, b) = spec(d, &Obj::Dict(dd));
                    file = n;
                    bytes = b;
                }
                if let Some(cname) = c.get(b"N").map(|v| d.resolve(v)).and_then(|v| if let Obj::Str(s) = v { Some(crate::util::decode_text(&s)) } else { None }) {
                    file = file.or(Some(cname));
                }
            }
        }
        "RichMedia" => {
            if let Some(rmc) = d.dget(ad, b"RichMediaContent").and_then(|o| o.as_dict().cloned())
                && let Some(inst) = d.dget(&rmc, b"Configurations").and_then(|c| c.as_array().cloned()).and_then(|c| c.first().cloned()).and_then(|c| d.resolve(&c).as_dict().cloned()).and_then(|c| d.dget(&c, b"Instances")).and_then(|i| i.as_array().cloned()).and_then(|i| i.first().cloned()).and_then(|i| d.resolve(&i).as_dict().cloned())
                && let Some(asset) = inst.get(b"Asset")
            {
                let (n, b) = spec(d, asset);
                file = n;
                bytes = b;
            }
        }
        _ => {}
    }
    (subtype, file, bytes)
}

/// A rendition action's first clip dictionary (`/R /S /MR /C`).
fn rendition_clip_dict(d: &EditDoc, a: &Dict) -> Option<Dict> {
    let r = d.dget(a, b"R")?.as_dict().cloned()?;
    match r.name(b"S") {
        Some(b"MR") => d.dget(&r, b"C").and_then(|c| c.as_dict().cloned()),
        _ => None,
    }
}

const ANNOT_SUBTYPES: &[&[u8]] = &[
    b"Text", b"Link", b"FreeText", b"Line", b"Square", b"Circle", b"Polygon", b"PolyLine",
    b"Highlight", b"Underline", b"Squiggly", b"StrikeOut", b"Stamp", b"Caret", b"Ink",
    b"Popup", b"FileAttachment", b"Sound", b"Movie", b"Widget", b"Screen", b"PrinterMark",
    b"TrapNet", b"Watermark", b"3D", b"Redact", b"RichMedia", b"Projection",
];

const NON_ANNOT_SUBTYPES: &[&[u8]] = &[
    b"Image", b"Form", b"PS", b"Type0", b"Type1", b"MMType1", b"Type3", b"TrueType",
    b"CIDFontType0", b"CIDFontType2", b"XML",
];

const NON_ANNOT_TYPES: &[&[u8]] = &[
    b"Catalog", b"Pages", b"Page", b"Font", b"XObject", b"ExtGState", b"Pattern",
    b"Action", b"Outlines", b"Filespec", b"StructTreeRoot", b"StructElem",
    b"Metadata", b"OCG",
];

fn is_subtype(d: &EditDoc, dict: &Dict, want: &[u8]) -> bool {
    d.dget(dict, b"Subtype").and_then(|o| o.as_name().map(|n| n == want)).unwrap_or(false)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AnnotKind {
    NonAnnot,
    Ambiguous,
    Annot,
    Popup,
}

fn classify_annot_fields(typ: Option<Obj>, sub: Option<Obj>, has_rect: bool) -> AnnotKind {
    let typ_name = typ.as_ref().and_then(|o| o.as_name());
    let sub_name = sub.as_ref().and_then(|o| o.as_name());
    if sub_name.is_some_and(|s| NON_ANNOT_SUBTYPES.contains(&s))
        || typ_name.is_some_and(|t| NON_ANNOT_TYPES.contains(&t))
    {
        return AnnotKind::NonAnnot;
    }
    if has_rect
        && let Some(s) = sub_name
    {
        if s == b"Popup" {
            return AnnotKind::Popup;
        }
        if ANNOT_SUBTYPES.contains(&s) {
            return AnnotKind::Annot;
        }
    }
    if typ.as_ref().is_some_and(|o| !matches!(o, Obj::Null) && o.as_name() != Some(b"Annot")) {
        return AnnotKind::Ambiguous;
    }
    match sub_name {
        Some(b"Popup") => AnnotKind::Popup,
        Some(s) if ANNOT_SUBTYPES.contains(&s) => AnnotKind::Annot,
        Some(_) => if has_rect { AnnotKind::Annot } else { AnnotKind::Ambiguous },
        None => if typ_name == Some(b"Annot") && has_rect { AnnotKind::Annot } else { AnnotKind::Ambiguous },
    }
}

fn classify_annot_dict(d: &EditDoc, ad: &Dict) -> AnnotKind {
    let typ = ad.get(b"Type").map(|o| d.resolve(o));
    let sub = ad.get(b"Subtype").map(|o| d.resolve(o));
    classify_annot_fields(typ, sub, ad.has(b"Rect"))
}

fn is_annot_dict(d: &EditDoc, ad: &Dict) -> bool {
    matches!(classify_annot_dict(d, ad), AnnotKind::Annot | AnnotKind::Popup)
}

/// Cached annotation/popup classifier reading only `/Type`, `/Subtype`, and `/Rect` via `d.key`.
#[derive(Default)]
struct AnnotKinds {
    cache: HashMap<Ref, AnnotKind>,
}

impl AnnotKinds {
    fn kind(&mut self, d: &EditDoc, r: Ref) -> AnnotKind {
        if let Some(&k) = self.cache.get(&r) {
            return k;
        }
        let typ = d.key(r, b"Type").map(|o| d.resolve(&o));
        let sub = d.key(r, b"Subtype").map(|o| d.resolve(&o));
        let k = classify_annot_fields(typ, sub, d.key(r, b"Rect").is_some());
        self.cache.insert(r, k);
        k
    }

    fn is_annot(&mut self, d: &EditDoc, r: Ref) -> bool {
        matches!(self.kind(d, r), AnnotKind::Annot | AnnotKind::Popup)
    }

    fn is_popup(&mut self, d: &EditDoc, r: Ref) -> bool {
        self.kind(d, r) == AnnotKind::Popup
    }

    fn is_non_annot(&mut self, d: &EditDoc, r: Ref) -> bool {
        self.kind(d, r) == AnnotKind::NonAnnot
    }
}

/// Record validated `/Popup` and `Popup -> /Parent` refs for a removed inline annotation dict.
fn record_inline_family(d: &EditDoc, ad: &Dict, kinds: &mut AnnotKinds, removed: &mut HashSet<Ref>) {
    if classify_annot_dict(d, ad) == AnnotKind::NonAnnot {
        return;
    }
    if let Some(pop) = ad.get(b"Popup").and_then(|o| resolve_ref(d, o))
        && kinds.is_popup(d, pop)
    {
        removed.insert(pop);
    }
    if is_subtype(d, ad, b"Popup")
        && let Some(par) = ad.get(b"Parent").and_then(|o| resolve_ref(d, o))
        && kinds.is_annot(d, par)
    {
        removed.insert(par);
    }
}

/// The annotations `removed` plus their indirect/inline popup and `/IRT` reply family (including
/// unlisted intermediates), out of every page's `/Annots`; returns how many entries that took.
fn purge_annots(d: &mut EditDoc, removed: &mut HashSet<Ref>) -> Result<usize> {
    if removed.is_empty() {
        return Ok(0);
    }
    #[derive(Clone, Copy)]
    enum Node {
        Indirect(Ref),
        Inline(usize),
    }
    let seeds: HashSet<Ref> = removed.clone();
    let mut kinds = AnnotKinds::default();
    let mut by_parent: HashMap<Ref, Vec<Node>> = HashMap::new();
    let mut by_popup: HashMap<Ref, Vec<Node>> = HashMap::new();
    let mut irt_rev: HashMap<Ref, Vec<Node>> = HashMap::new();
    let mut inline_meta: Vec<(Ref, usize, Dict)> = Vec::new();
    let mut index_q: Vec<Ref> = removed.iter().copied().collect();
    let mut pages: Vec<Ref> = Vec::with_capacity(d.page_count());
    let mut seen_pages: HashSet<Ref> = HashSet::with_capacity(d.page_count());
    let mut seen_holders: HashSet<Ref> = HashSet::new();

    for i in 0..d.page_count() {
        let Ok(pid) = d.page(i) else { continue };
        if !seen_pages.insert(pid) {
            continue;
        }
        pages.push(pid);
        let (holder, list) = super::annots::annots_on(d, pid);
        let hkey = holder.unwrap_or(pid);
        if list.is_empty() || !seen_holders.insert(hkey) {
            continue;
        }
        for (idx, item) in list.iter().enumerate() {
            if let Some(a) = resolve_ref(d, item) {
                if kinds.is_annot(d, a) || (seeds.contains(&a) && !kinds.is_non_annot(d, a)) {
                    index_q.push(a);
                }
            } else if let Obj::Dict(ad) = item
                && is_annot_dict(d, ad)
                && (ad.has(b"Popup") || ad.has(b"IRT") || (is_subtype(d, ad, b"Popup") && ad.has(b"Parent")))
            {
                let id = inline_meta.len();
                inline_meta.push((hkey, idx, ad.clone()));
                if let Some(pop) = ad.get(b"Popup").and_then(|o| resolve_ref(d, o))
                    && kinds.is_popup(d, pop)
                {
                    by_popup.entry(pop).or_default().push(Node::Inline(id));
                    index_q.push(pop);
                }
                if is_subtype(d, ad, b"Popup")
                    && let Some(par) = ad.get(b"Parent").and_then(|o| resolve_ref(d, o))
                    && (kinds.is_annot(d, par) || (seeds.contains(&par) && !kinds.is_non_annot(d, par)))
                {
                    by_parent.entry(par).or_default().push(Node::Inline(id));
                    index_q.push(par);
                }
                if let Some(irt) = ad.get(b"IRT").and_then(|o| resolve_ref(d, o))
                    && (kinds.is_annot(d, irt) || (seeds.contains(&irt) && !kinds.is_non_annot(d, irt)))
                {
                    irt_rev.entry(irt).or_default().push(Node::Inline(id));
                    index_q.push(irt);
                }
            }
        }
    }

    // Index every reachable validated family member once using `d.key` (catching unlisted replies).
    let mut indexed: HashSet<Ref> = HashSet::new();
    while let Some(a) = index_q.pop() {
        if !indexed.insert(a) || !(kinds.is_annot(d, a) || (seeds.contains(&a) && !kinds.is_non_annot(d, a))) {
            continue;
        }
        if let Some(pop) = d.key(a, b"Popup").and_then(|o| resolve_ref(d, &o))
            && kinds.is_popup(d, pop)
        {
            by_popup.entry(pop).or_default().push(Node::Indirect(a));
            index_q.push(pop);
        }
        if kinds.is_popup(d, a)
            && let Some(par) = d.key(a, b"Parent").and_then(|o| resolve_ref(d, &o))
            && (kinds.is_annot(d, par) || (seeds.contains(&par) && !kinds.is_non_annot(d, par)))
        {
            by_parent.entry(par).or_default().push(Node::Indirect(a));
            index_q.push(par);
        }
        if let Some(irt) = d.key(a, b"IRT").and_then(|o| resolve_ref(d, &o))
            && (kinds.is_annot(d, irt) || (seeds.contains(&irt) && !kinds.is_non_annot(d, irt)))
        {
            irt_rev.entry(irt).or_default().push(Node::Indirect(a));
            index_q.push(irt);
        }
    }

    // Single linear BFS closure from `removed` (only following `Popup -> /Parent` for removed popups).
    let mut visited: HashSet<Ref> = HashSet::new();
    let mut queue: Vec<Ref> = removed.iter().copied().collect();
    let mut inline_taken = vec![false; inline_meta.len()];
    let mut drop_inline: HashMap<Ref, HashSet<usize>> = HashMap::new();
    while let Some(r) = queue.pop() {
        if !visited.insert(r) {
            continue;
        }
        let allow_forward = kinds.is_annot(d, r) || (seeds.contains(&r) && !kinds.is_non_annot(d, r));
        if allow_forward
            && let Some(pop) = d.key(r, b"Popup").and_then(|o| resolve_ref(d, &o))
            && kinds.is_popup(d, pop)
            && removed.insert(pop)
        {
            queue.push(pop);
        }
        if kinds.is_popup(d, r)
            && let Some(par) = d.key(r, b"Parent").and_then(|o| resolve_ref(d, &o))
            && kinds.is_annot(d, par)
            && removed.insert(par)
        {
            queue.push(par);
        }
        for rev in [by_parent.remove(&r), by_popup.remove(&r), irt_rev.remove(&r)].into_iter().flatten() {
            for nxt in rev {
                match nxt {
                    Node::Indirect(nr) => {
                        if kinds.is_annot(d, nr) && removed.insert(nr) {
                            queue.push(nr);
                        }
                    }
                    Node::Inline(id) => {
                        if inline_taken[id] {
                            continue;
                        }
                        inline_taken[id] = true;
                        let (hkey, idx, ref ad) = inline_meta[id];
                        drop_inline.entry(hkey).or_default().insert(idx);
                        let before = removed.len();
                        record_inline_family(d, ad, &mut kinds, removed);
                        if removed.len() > before {
                            for key in [b"Popup".as_slice(), b"Parent"] {
                                if let Some(nr) = ad.get(key).and_then(|o| resolve_ref(d, o))
                                    && removed.contains(&nr)
                                    && !visited.contains(&nr)
                                {
                                    queue.push(nr);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let mut n = 0;
    let mut seen_write: HashSet<Ref> = HashSet::new();
    for &pid in &pages {
        let (holder, list) = super::annots::annots_on(d, pid);
        let hkey = holder.unwrap_or(pid);
        if list.is_empty() || !seen_write.insert(hkey) {
            continue;
        }
        let inline_drop = drop_inline.get(&hkey);
        let before = list.len();
        let keep: Vec<Obj> = list
            .into_iter()
            .enumerate()
            .filter(|(idx, a)| {
                !(inline_drop.is_some_and(|s| s.contains(idx))
                    || resolve_ref(d, a).is_some_and(|r| removed.contains(&r)))
            })
            .map(|(_, a)| a)
            .collect();
        if keep.len() != before {
            n += before - keep.len();
            super::annots::set_annots_on(d, pid, holder, keep)?;
        }
    }
    Ok(n)
}

/// Actions on pages and the catalog that name a removed annotation (`/AN`, `/TA`,
/// `/Annotation`) go with it, counted; a page's or annotation's `/AA` loses just that trigger.
fn sweep_actions(d: &mut EditDoc, removed: &std::collections::HashSet<Ref>) -> usize {
    let ids: std::collections::HashSet<(u32, u16)> = removed.iter().map(|r| (r.num, r.gn)).collect();
    let mut n = 0;
    for i in 0..d.page_count() {
        let Some(pid) = d.page(i).ok() else { continue };
        let Some(pd) = d.get_dict(pid) else { continue };
        let mut updates = Vec::new();
        if let Some(list) = pd.get(b"Annots").map(|a| d.resolve(a)).and_then(|o| o.as_array().cloned()) {
            for a in list.iter().filter_map(|a| a.as_ref()) {
                let Some(mut ad) = d.get_dict(a) else { continue };
                let mut changed = false;
                if ad.get(b"A").is_some_and(|a| action_hits(d, a, &ids, 0)) {
                    ad.remove(b"A");
                    n += 1;
                    changed = true;
                }
                if let Some(Obj::Dict(aa)) = ad.get(b"AA").map(|x| d.resolve(x)) {
                    let (kept, k) = prune_aa(d, &aa, &ids);
                    if k > 0 {
                        ad.set("AA", Obj::Dict(kept));
                        n += k;
                        changed = true;
                    }
                }
                if changed {
                    updates.push((a, Obj::Dict(ad)));
                }
            }
        }
        for (r, o) in updates {
            d.set(r, o);
        }
        let mut pd = d.get_dict(pid).unwrap_or_default();
        let mut changed = false;
        if pd.get(b"OpenAction").is_some_and(|a| action_hits(d, a, &ids, 0)) {
            pd.remove(b"OpenAction");
            n += 1;
            changed = true;
        }
        if let Some(Obj::Dict(aa)) = pd.get(b"AA").map(|x| d.resolve(x)) {
            let (kept, k) = prune_aa(d, &aa, &ids);
            if k > 0 {
                pd.set("AA", Obj::Dict(kept));
                n += k;
                changed = true;
            }
        }
        if changed {
            d.set(pid, Obj::Dict(pd));
        }
    }
    if let Some(root) = d.root()
        && let Some(mut cat) = d.get_dict(root)
    {
        let mut changed = false;
        if cat.get(b"OpenAction").is_some_and(|a| action_hits(d, a, &ids, 0)) {
            cat.remove(b"OpenAction");
            n += 1;
            changed = true;
        }
        if let Some(Obj::Dict(aa)) = cat.get(b"AA").map(|x| d.resolve(x)) {
            let (kept, k) = prune_aa(d, &aa, &ids);
            if k > 0 {
                cat.set("AA", Obj::Dict(kept));
                n += k;
                changed = true;
            }
        }
        if changed {
            d.set(root, Obj::Dict(cat));
        }
    }
    n
}

fn prune_aa(d: &EditDoc, aa: &Dict, ids: &std::collections::HashSet<(u32, u16)>) -> (Dict, usize) {
    let mut out = aa.clone();
    let mut n = 0;
    let keys: Vec<Vec<u8>> = aa.0.iter().map(|(k, _)| k.clone()).collect();
    for k in keys {
        if aa.get(&k).is_some_and(|a| action_hits(d, a, ids, 0)) {
            out.remove(&k);
            n += 1;
        }
    }
    (out, n)
}

/// Whether an action names a removed annotation, directly or along its `/Next` chain.
fn action_hits(d: &EditDoc, o: &Obj, ids: &std::collections::HashSet<(u32, u16)>, depth: usize) -> bool {
    if depth > 8 {
        return false;
    }
    let Some(a) = d.resolve(o).as_dict().cloned() else { return false };
    for k in [b"AN".as_slice(), b"TA", b"Annotation"] {
        if let Some(Obj::Ref(r)) = a.get(k)
            && ids.contains(&(r.num, r.gn))
        {
            return true;
        }
    }
    match a.get(b"Next") {
        Some(Obj::Ref(_) | Obj::Dict(_)) => a.get(b"Next").is_some_and(|n| action_hits(d, n, ids, depth + 1)),
        Some(Obj::Array(arr)) => arr.iter().any(|n| action_hits(d, n, ids, depth + 1)),
        _ => false,
    }
}

/// Redact `areas` (0-based page, page-space rectangles) with a `fill` colour box over each.
/// `terms` is the text removed (what was under the areas, or the searches' matches): form values
/// and alternate texts holding it go too; outline titles, metadata and annotations' text holding it
/// go when `remove_hidden`, and are listed in the report either way.
///
/// Runs atomically through [`EditDoc::apply_with`] so mid-run failures roll back, incremental
/// saves are forbidden, and undo/redo match [`super::Op::Redact`].
pub fn redact(d: &mut EditDoc, areas: &[(usize, Vec<[f64; 4]>)], images: &[RedactImage], fill: Option<[f64; 3]>, terms: &[String], remove_hidden: bool) -> Result<RedactReport> {
    d.apply_with(|d| {
        let report = redact_inner(d, areas, images, fill, terms, remove_hidden)?;
        let op = super::Op::Redact {
            areas: areas.to_vec(),
            images: images.to_vec(),
            fill,
            terms: terms.to_vec(),
            remove_hidden,
        };
        op.mark_removes_data(d);
        Ok((op, report))
    })
}

pub(crate) fn redact_inner(d: &mut EditDoc, areas: &[(usize, Vec<[f64; 4]>)], images: &[RedactImage], fill: Option<[f64; 3]>, terms: &[String], remove_hidden: bool) -> Result<RedactReport> {
    let mut report = RedactReport::default();
    // A term under three non-whitespace characters matches too much unrelated text to sweep the
    // document's other channels; it is named in the report rather than dropped without a trace,
    // so the caller can warn that it wasn't looked for outside the pages.
    let mut short = Vec::new();
    let terms: Vec<String> = terms
        .iter()
        .map(|t| norm(t))
        .filter(|t| {
            if t.is_empty() {
                return false;
            }
            if t.chars().filter(|c| !c.is_whitespace()).count() < 3 {
                short.push(t.clone());
                return false;
            }
            true
        })
        .collect();
    short.sort();
    short.dedup();
    report.short_terms = short;
    // What holds the text outside the pages is read before the annotations that name it go.
    report.hidden = hidden(d, &terms);
    // Widgets an area took (their fields' values go too) and, per page, the marked content that
    // lost something (its structure elements' alternate text goes).
    let mut gone: std::collections::HashSet<Ref> = std::collections::HashSet::new();
    // Every annotation an area took, by object: a malformed file can list one on two pages, and
    // the same video must not survive on the other page.
    let mut removed: std::collections::HashSet<Ref> = std::collections::HashSet::new();
    let mut lost: HashMap<Ref, Vec<i64>> = HashMap::new();
    let mut retired = Retired::new();
    // Merge areas targeting the same page object (e.g. duplicate `/Kids` entries) so a second
    // pass cannot overwrite the first pass's rewritten `/Contents` and `/Resources`.
    let mut by_page: Vec<(usize, Ref, Vec<[f64; 4]>)> = Vec::new();
    let mut by_pid: HashMap<Ref, usize> = HashMap::new();
    for (p, rects) in group_areas(areas) {
        let pid = d.page(p)?;
        if let Some(&idx) = by_pid.get(&pid) {
            by_page[idx].2.extend_from_slice(&rects);
        } else {
            by_pid.insert(pid, by_page.len());
            by_page.push((p, pid, rects));
        }
    }
    let images_by_ref: HashMap<Ref, &RedactImage> = images.iter().map(|img| (img.image, img)).collect();
    let mut handled_images: HashSet<(Ref, Ref)> = HashSet::new();
    for (p, pid, rects) in &by_page {
        let pid = *pid;
        let g = PageGeom::of(d, pid);
        let user: Vec<[f64; 4]> = rects.iter().map(|r| g.user_rect(*r)).collect();
        let mut pd = d.get_dict(pid).ok_or_else(|| Error::new(ErrorKind::InvalidPdf, "page object missing"))?;
        // The page's content, all of its streams decoded and joined.
        let mut content = Vec::new();
        let parts: Vec<Obj> = match pd.get(b"Contents").map(|c| d.resolve(c)) {
            Some(Obj::Array(a)) => a,
            Some(s @ Obj::Stream(_)) => vec![s],
            _ => vec![],
        };
        for part in parts {
            if let Obj::Stream(s) = d.resolve(&part) {
                content.extend(d.stream_decoded(&s).ok_or_else(|| Error::new(ErrorKind::Unsupported, format!("page {}: a content stream doesn't decode; nothing was redacted", p + 1)))?);
                content.push(b'\n');
            }
        }
        let res = d.inherited(pid, b"Resources").map(|o| d.resolve(&o)).and_then(|o| o.as_dict().cloned()).unwrap_or_default();
        let v = g.visible();
        let (parsed_ops, parsed_ok) = parse_complete(&content);
        let mut rewritten_images: HashSet<Ref> = HashSet::new();
        let mut cx = Ctx {
            page: *p,
            rects: &user,
            report: &mut report,
            fonts: HashMap::new(),
            depth: 0,
            terms: &terms,
            mcids: Vec::new(),
            to_page: g.to_page(),
            page_box: kurbo::Rect::new(v[0], v[1], v[2], v[3]),
            raster: Vec::new(),
            type3: HashMap::new(),
            images: &images_by_ref,
            rewritten_images: &mut rewritten_images,
            complete: parsed_ok,
        };
        let rewritten = rewrite(d, parsed_ops, &res, Affine::IDENTITY, &mut cx);
        let complete = cx.complete;
        lost.insert(pid, std::mem::take(&mut cx.mcids));
        // The pictures of what couldn't be cut, from the page as it still is in `d`.
        let patches = std::mem::take(&mut cx.raster);
        drop(cx);
        if complete {
            for r in rewritten_images {
                handled_images.insert((pid, r));
            }
        }
        fill_rasters(d, *p, &patches, rects)?;
        // Annotations touching an area go first: the resources of the ones that survive are
        // still needed when the page's are pruned below.
        let t = g.to_page();
        let (w, h) = g.size();
        let mut keep: Vec<Obj> = Vec::new();
        let mut kinds = AnnotKinds::default();
        let (holder, list) = super::annots::annots_on(d, pid);
        if !list.is_empty() {
            let mut changed_annots = false;
            for a in list {
                let Some(ad) = d.resolve(&a).as_dict().cloned() else { keep.push(a); continue };
                let subtype = d.dget(&ad, b"Subtype").and_then(|o| o.as_name().map(|n| String::from_utf8_lossy(n).into_owned())).unwrap_or_default();
                let media = reader_core::media::is_media_subtype(&subtype);
                let r = ad.get(b"Rect").cloned().and_then(|r| rect_of(d, &r));
                let b = r.map(|r| {
                    let pr = [(r[0], r[1]), (r[2], r[3])].map(|(x, y)| t * Point::new(x, y));
                    [pr[0].x.min(pr[1].x), pr[0].y.min(pr[1].y), pr[0].x.max(pr[1].x), pr[0].y.max(pr[1].y)]
                });
                let touches = b.is_some_and(|b| rects.iter().any(|q| b[0] <= q[2] && b[2] >= q[0] && b[1] <= q[3] && b[3] >= q[1]));
                // A media annotation with no area of its own (Rect [0 0 0 0], which writers use)
                // still plays if a click lands on it: it goes when an area covers its point or
                // the whole page.
                let degenerate = b.is_none_or(|b| b[2] - b[0] <= 1e-6 || b[3] - b[1] <= 1e-6);
                let point = media && degenerate && b.is_some_and(|b| rects.iter().any(|q| q[0] <= b[0] && b[0] <= q[2] && q[1] <= b[1] && b[1] <= q[3]));
                let whole_page = media && degenerate && rects.iter().any(|q| q[0] <= 0.5 && q[1] <= 0.5 && q[2] >= w - 0.5 && q[3] >= h - 0.5);
                if touches || point || whole_page {
                    report.annotations_removed += 1;
                    changed_annots = true;
                    if media {
                        let note = media_note(d, &ad, subtype);
                        report.media_removed.push(RemovedMedia { kind: note.0, page: *p + 1, file: note.1, bytes: note.2 });
                    }
                    if let Some(r) = resolve_ref(d, &a) {
                        removed.insert(r);
                        if is_subtype(d, &ad, b"Widget") {
                            gone.insert(r);
                        }
                    } else {
                        record_inline_family(d, &ad, &mut kinds, &mut removed);
                    }
                } else {
                    keep.push(a);
                }
            }
            if changed_annots {
                super::annots::set_annots_on(d, pid, holder, keep.clone())?;
                if let Some(fresh) = d.get_dict(pid) {
                    pd = fresh;
                }
            }
        }
        // What the surviving annotations' appearances draw: a form may inherit the page's
        // resources, so a name only they use must stay.
        let appearance = appearance_ops(d, &keep);
        if let Some((ops, added)) = rewritten {
            let cid = new_stream(d, &encode(&ops));
            pd.set("Contents", cid);
            // The page's own resources: what its new content draws (the copies made for it in), and
            // nothing it no longer names; those leave shared dictionaries too when no page uses them.
            let (own, gone) = prune_resources(d, &res, &ops, &added, &appearance);
            pd.set("Resources", Obj::Dict(own));
            d.set(pid, Obj::Dict(pd.clone()));
            for (cat, name, val) in gone {
                let val = canonical_res_val(d, &val);
                let vals = retired.entry((cat, name)).or_default();
                if !vals.contains(&val) {
                    vals.push(val);
                }
            }
        }
        if let Some([r, gg, b]) = fill {
            let mut s = format!("q {} {} {} rg\n", fmt(r), fmt(gg), fmt(b));
            for u in user.iter().map(padded_box) {
                s.push_str(&format!("{} {} {} {} re\n", fmt(u[0]), fmt(u[1]), fmt(u[2] - u[0]), fmt(u[3] - u[1])));
            }
            s.push_str("f Q\n");
            add_content(d, &mut pd, s.as_bytes(), false);
        }
        // The page's thumbnail is a picture of it as it was.
        pd.remove(b"Thumb");
        d.set(pid, Obj::Dict(pd));
    }
    // The removed annotations, their popups and their replies, out of every page (one object
    // can be listed on two pages), then the actions that pointed at them. Runs before `retire` so
    // a purged annotation's appearance stream on another page cannot keep a dropped resource alive.
    if !removed.is_empty() {
        report.annotations_removed += purge_annots(d, &mut removed)?;
        for &r in &removed {
            if d.key(r, b"Subtype").and_then(|o| d.resolve(&o).as_name().map(|n| n == b"Widget")) == Some(true) {
                gone.insert(r);
            }
        }
        report.actions_removed = sweep_actions(d, &removed);
    }
    retire(d, retired);
    // Fallback for any image still reachable from its redacted page that was not completely
    // rewritten via `Do` (e.g. a malformed content stream that stopped parsing early): group by
    // image `Ref` and accumulate every unhandled page's/placement's areas into one painted stream
    // so shared refs never revert each other and stale refs never corrupt unredacted pages.
    let mut fallback_order: Vec<Ref> = Vec::new();
    let mut fallback_by_ref: HashMap<Ref, (&RedactImage, Vec<PlacementAreas<'_>>)> = HashMap::new();
    for img in images {
        let Ok(pid) = d.page(img.page) else { continue };
        if handled_images.contains(&(pid, img.image)) {
            continue;
        }
        let Some(&idx) = by_pid.get(&pid) else { continue };
        let page_rects = &by_page[idx].2;
        if !ref_reachable_from_page(d, pid, img.image) {
            continue;
        }
        if !fallback_by_ref.contains_key(&img.image) {
            fallback_order.push(img.image);
        }
        let entry = fallback_by_ref.entry(img.image).or_insert_with(|| (img, Vec::new()));
        entry.1.push((img.quad, page_rects.as_slice()));
        for &q in &img.extra_quads {
            entry.1.push((q, page_rects.as_slice()));
        }
    }
    for img_ref in fallback_order {
        let Some((first, placements)) = fallback_by_ref.remove(&img_ref) else { continue };
        if let Some(stream) = build_redacted_image_multi(d, first, &placements, &mut report) {
            d.set(img_ref, Obj::Stream(Box::new(stream)));
        }
    }
    scrub_form(d, &gone, &terms, &mut report);
    scrub_structure(d, &lost, &terms, &mut report);
    if remove_hidden {
        if !report.hidden.is_empty() {
            remove_hidden_text(d, &terms, &report.hidden)?;
        }
        remove_hidden_media(d, &terms, &mut report)?;
        report.hidden.iter_mut().for_each(|h| h.removed = true);
    }
    Ok(report)
}

/// Form fields whose widget an area took, or whose value holds the redacted text: their values go,
/// with the appearances that draw them; the widgets taken leave the form. The XFA, which holds every
/// value again, goes.
fn scrub_form(d: &mut EditDoc, gone: &std::collections::HashSet<Ref>, terms: &[String], report: &mut RedactReport) {
    let Some(cat_ref) = d.root() else { return };
    let Some(mut cat) = d.get_dict(cat_ref) else { return };
    let Some(af_obj) = cat.get(b"AcroForm").cloned() else { return };
    let mut af = d.resolve(&af_obj).as_dict().cloned().unwrap_or_default();
    let mut af_changed = false;
    if af.remove(b"XFA").is_some() {
        af.remove(b"NeedsRendering");
        report.xfa_removed = true;
        af_changed = true;
    }
    let value_holds = |v: Option<&Obj>, d: &EditDoc| match v.map(|v| d.resolve(v)) {
        Some(Obj::Str(s)) => holds(&crate::util::decode_text(&s), terms),
        Some(Obj::Array(a)) => a.iter().any(|x| matches!(d.resolve(x), Obj::Str(s) if holds(&crate::util::decode_text(&s), terms))),
        _ => false,
    };
    let keep = |list: &[Obj]| -> Vec<Obj> { list.iter().filter(|o| !matches!(o, Obj::Ref(r) if gone.contains(r))).cloned().collect() };
    // A widget taken that is a field of its own (named): the field goes with it, value and all.
    for r in gone {
        if d.get_dict(*r).is_some_and(|w| w.has(b"T")) {
            report.fields_cleared += 1;
        }
    }
    if let Some(Obj::Array(fields)) = af.get(b"Fields").map(|f| d.resolve(f)) {
        let kept = keep(&fields);
        if kept.len() != fields.len() {
            af.set("Fields", Obj::Array(kept.clone()));
            af_changed = true;
        }
        let mut stack: Vec<Ref> = kept.iter().filter_map(|o| o.as_ref()).collect();
        let mut seen = std::collections::HashSet::new();
        while let Some(r) = stack.pop() {
            if !seen.insert(r) || seen.len() > 100_000 {
                continue;
            }
            let Some(mut f) = d.get_dict(r) else { continue };
            let kids: Vec<Obj> = match f.get(b"Kids").map(|k| d.resolve(k)) {
                Some(Obj::Array(k)) => k,
                _ => vec![],
            };
            // Its widgets: itself (a field and widget in one) or its kids without a name of their own.
            let widget_kids: Vec<Ref> = kids.iter().filter_map(|k| k.as_ref()).filter(|k| d.get_dict(*k).is_some_and(|w| !w.has(b"T"))).collect();
            let took = widget_kids.iter().any(|w| gone.contains(w));
            let mut changed = false;
            if !kids.is_empty() {
                let k = keep(&kids);
                if k.len() != kids.len() {
                    f.set("Kids", Obj::Array(k.clone()));
                    changed = true;
                }
                stack.extend(k.iter().filter_map(|o| o.as_ref()));
            }
            if took || value_holds(f.get(b"V"), d) || value_holds(f.get(b"DV"), d) {
                let had = [b"V".as_slice(), b"DV", b"RV"].iter().filter(|k| f.remove(k).is_some()).count();
                // What the remaining widgets draw is the value: drawn again empty by readers.
                for w in widget_kids.iter().filter(|w| !gone.contains(w)) {
                    if let Some(mut wd) = d.get_dict(*w)
                        && (wd.remove(b"AP").is_some() | wd.remove(b"AS").is_some())
                    {
                        d.set(*w, Obj::Dict(wd));
                    }
                }
                if f.name(b"Subtype") == Some(b"Widget") {
                    f.remove(b"AP");
                    f.remove(b"AS");
                }
                if had > 0 || took {
                    report.fields_cleared += 1;
                }
                changed = true;
            }
            if changed {
                d.set(r, Obj::Dict(f));
            }
        }
    }
    if af_changed {
        match af_obj {
            Obj::Ref(ar) => d.set(ar, Obj::Dict(af)),
            _ => {
                cat.set("AcroForm", Obj::Dict(af));
                d.set(cat_ref, Obj::Dict(cat));
            }
        }
    }
}

/// Structure elements whose content lost something (a marked-content id in `lost` for their page),
/// those around them, and those whose alternate text holds the redacted text: their /ActualText,
/// /Alt and /E go.
fn scrub_structure(d: &mut EditDoc, lost: &HashMap<Ref, Vec<i64>>, terms: &[String], report: &mut RedactReport) {
    let Some(root) = d.catalog().and_then(|c| c.get(b"StructTreeRoot").cloned()) else { return };
    /// The walk's state: what it looks for, where it's been, what it took.
    struct Walk<'a> {
        lost: &'a HashMap<Ref, Vec<i64>>,
        terms: &'a [String],
        seen: std::collections::HashSet<Ref>,
        report: &'a mut RedactReport,
    }
    impl Walk<'_> {
        /// Whether `o` (under page `pg`) holds marked content that lost something; the elements in
        /// it that do, or whose alternate text holds the redacted text, lose theirs.
        fn walk(&mut self, d: &mut EditDoc, o: &Obj, pg: Option<Ref>, depth: usize) -> bool {
            if depth > 64 {
                return false;
            }
            let lost_at = |pg: Option<Ref>, m: i64| pg.and_then(|p| self.lost.get(&p)).is_some_and(|l| l.contains(&m));
            match o {
                Obj::Int(m) => lost_at(pg, *m),
                Obj::Array(a) => a.iter().fold(false, |acc, x| self.walk(d, x, pg, depth + 1) | acc),
                Obj::Dict(e) => {
                    let pg = e.get(b"Pg").and_then(|p| p.as_ref()).or(pg);
                    if e.name(b"Type") == Some(b"MCR") {
                        return e.get(b"MCID").and_then(|m| m.as_f64()).is_some_and(|m| lost_at(pg, m as i64));
                    }
                    e.get(b"K").cloned().is_some_and(|k| self.walk(d, &k, pg, depth + 1))
                }
                Obj::Ref(r) => {
                    if !self.seen.insert(*r) {
                        return false;
                    }
                    let Some(mut e) = d.get_dict(*r) else { return false };
                    if e.name(b"Type") == Some(b"OBJR") {
                        return false;
                    }
                    let pg2 = e.get(b"Pg").and_then(|p| p.as_ref()).or(pg);
                    let inner = e.get(b"K").cloned().is_some_and(|k| self.walk(d, &k, pg2, depth + 1));
                    if (inner || alt_holds(&e, self.terms)) && ALT.iter().any(|k| e.has(k)) {
                        self.report.alt_texts_removed += strip_alt(&mut e);
                        d.set(*r, Obj::Dict(e));
                    }
                    inner
                }
                _ => false,
            }
        }
    }
    let root = d.resolve(&root);
    if let Some(k) = root.as_dict().and_then(|r| r.get(b"K").cloned()) {
        Walk { lost, terms, seen: std::collections::HashSet::new(), report }.walk(d, &k, None, 0);
    }
}

/// Whether a value reachable from `o` holds a term: dictionaries, arrays, streams (their
/// dictionary and decoded data) and strings. The visited set and depth guard keep a malformed
/// file's cycle or deep tree from hanging the sweep.
fn value_holds(d: &EditDoc, o: &Obj, terms: &[String], seen: &mut std::collections::HashSet<Ref>, depth: usize) -> bool {
    if depth > 32 {
        return false;
    }
    match o {
        Obj::Str(s) => holds(&crate::util::decode_text(s), terms),
        Obj::Array(a) => a.iter().any(|x| value_holds(d, x, terms, seen, depth + 1)),
        Obj::Dict(x) => x.iter().any(|(_, v)| value_holds(d, v, terms, seen, depth + 1)),
        Obj::Stream(s) => {
            s.dict.iter().any(|(_, v)| value_holds(d, v, terms, seen, depth + 1))
                || d.stream_decoded(s).is_some_and(|b| holds(&String::from_utf8_lossy(&b), terms))
        }
        Obj::Ref(r) => seen.insert(*r) && d.get(*r).is_some_and(|v| value_holds(d, &v, terms, seen, depth + 1)),
        _ => false,
    }
}

/// Whether a /PieceInfo (or what its entries reach) holds a term.
fn piece_holds(d: &EditDoc, o: &Obj, terms: &[String]) -> bool {
    value_holds(d, o, terms, &mut std::collections::HashSet::new(), 0)
}

/// The strings in a layer order array: writers nest arrays, and an element can be an indirect
/// string (or array) a bypass would use. A reference to a dictionary names a group, whose /Name
/// the OCGs walk already reads, so it is not descended into here.
fn order_strings(d: &EditDoc, o: &Obj, out: &mut Vec<String>, seen: &mut std::collections::HashSet<Ref>, depth: usize) {
    if depth > 32 {
        return;
    }
    match o {
        Obj::Str(s) => out.push(crate::util::decode_text(s)),
        Obj::Array(a) => a.iter().for_each(|x| order_strings(d, x, out, seen, depth + 1)),
        Obj::Ref(r) => {
            if !seen.insert(*r) {
                return;
            }
            match d.get(*r) {
                Some(v @ Obj::Str(_)) | Some(v @ Obj::Array(_)) => order_strings(d, &v, out, seen, depth + 1),
                _ => {}
            }
        }
        _ => {}
    }
}

/// Outline titles, document properties, XMP metadata, /PieceInfo, layer names and annotations'
/// text that hold the redacted text.
pub fn hidden(d: &EditDoc, terms: &[String]) -> Vec<Hidden> {
    let terms: Vec<String> = terms.iter().map(|t| norm(t)).filter(|t| t.chars().filter(|c| !c.is_whitespace()).count() >= 3).collect();
    let mut out = Vec::new();
    if terms.is_empty() {
        return out;
    }
    for (_, title) in outline_items(d) {
        if holds(&title, &terms) {
            out.push(Hidden { place: "outline".into(), name: title, removed: false });
        }
    }
    if let Some(info) = d.info_ref().and_then(|r| d.get_dict(r)) {
        for (k, v) in info.iter() {
            if let Obj::Str(s) = d.resolve(v)
                && holds(&crate::util::decode_text(&s), &terms)
            {
                out.push(Hidden { place: "info".into(), name: String::from_utf8_lossy(k).into_owned(), removed: false });
            }
        }
    }
    if let Some(Obj::Stream(x)) = d.catalog().and_then(|c| c.get(b"Metadata").cloned()).map(|m| d.resolve(&m))
        && d.stream_decoded(&x).is_some_and(|b| holds(&String::from_utf8_lossy(&b), &terms))
    {
        out.push(Hidden { place: "xmp".into(), name: "XMP".into(), removed: false });
    }
    // Every reachable string that can hold page text must be swept (or listed): /PieceInfo, OCG
    // names and page /Metadata mirror what the pages say.
    if let Some(cat) = d.catalog()
        && cat.get(b"PieceInfo").is_some_and(|p| piece_holds(d, p, &terms))
    {
        out.push(Hidden { place: "pieceinfo".into(), name: "PieceInfo".into(), removed: false });
    }
    if let Some(cat) = d.catalog()
        && let Some(ocp) = d.dget(&cat, b"OCProperties").and_then(|o| o.as_dict().cloned())
    {
        if let Some(ocgs) = d.dget(&ocp, b"OCGs").and_then(|o| o.as_array().cloned()) {
            for o in ocgs {
                let Some(g) = d.resolve(&o).as_dict().cloned() else { continue };
                if let Some(Obj::Str(name)) = d.dget(&g, b"Name") {
                    let name = crate::util::decode_text(&name);
                    if holds(&name, &terms) {
                        out.push(Hidden { place: "ocg".into(), name, removed: false });
                    }
                }
            }
        }
        // A configuration's own name, and order strings when a writer put text there.
        if let Some(cfg) = d.dget(&ocp, b"D").and_then(|o| o.as_dict().cloned()) {
            if let Some(Obj::Str(name)) = d.dget(&cfg, b"Name") {
                let name = crate::util::decode_text(&name);
                if holds(&name, &terms) {
                    out.push(Hidden { place: "ocg".into(), name, removed: false });
                }
            }
            if let Some(order) = d.dget(&cfg, b"Order") {
                let mut names = Vec::new();
                order_strings(d, &order, &mut names, &mut std::collections::HashSet::new(), 0);
                for name in names.into_iter().filter(|n| holds(n, &terms)) {
                    out.push(Hidden { place: "ocg".into(), name, removed: false });
                }
            }
        }
    }
    for (p, r) in d.pages().iter().enumerate() {
        let Some(pd) = d.get_dict(*r) else { continue };
        if pd.get(b"PieceInfo").is_some_and(|x| piece_holds(d, x, &terms)) {
            out.push(Hidden { place: "pieceinfo".into(), name: format!("PieceInfo on page {}", p + 1), removed: false });
        }
        if let Some(Obj::Stream(x)) = pd.get(b"Metadata").map(|m| d.resolve(m))
            && d.stream_decoded(&x).is_some_and(|b| holds(&String::from_utf8_lossy(&b), &terms))
        {
            out.push(Hidden { place: "page-xmp".into(), name: format!("XMP on page {}", p + 1), removed: false });
        }
        if let Some(Obj::Array(arr)) = pd.get(b"VP").map(|v| d.resolve(v)) {
            for entry in arr {
                let Some(vp) = d.resolve(&entry).as_dict().cloned() else { continue };
                let name_hit = value_text(d, &vp, b"Name").is_some_and(|t| holds(&t, &terms));
                let measure_hit = d
                    .dget(&vp, b"Measure")
                    .and_then(|o| o.as_dict().cloned())
                    .and_then(|m| value_text(d, &m, b"R"))
                    .is_some_and(|t| holds(&t, &terms));
                if name_hit || measure_hit {
                    out.push(Hidden { place: "viewport".into(), name: format!("Viewport on page {}", p + 1), removed: false });
                    break;
                }
            }
        }
    }
    let (shared_specs, shared_streams) = shared_media(d);
    for (p, _, a) in annot_items(d) {
        let in_measure = d.dget(&a, b"ReaderMeasure").and_then(|o| o.as_dict().cloned()).and_then(|rm| annot_text(d, &rm, b"Label")).is_some_and(|t| holds(&t, &terms))
            || d.dget(&a, b"Measure").and_then(|o| o.as_dict().cloned()).and_then(|m| value_text(d, &m, b"R")).is_some_and(|t| holds(&t, &terms));
        let subtype = d.dget(&a, b"Subtype").and_then(|o| o.as_name().map(|n| String::from_utf8_lossy(n).into_owned())).unwrap_or_else(|| "Annot".into());
        if in_measure || ANNOT_TEXT.iter().any(|k| annot_text(d, &a, k).is_some_and(|t| holds(&t, &terms))) {
            out.push(Hidden { place: "annotation".into(), name: format!("{subtype} on page {}", p + 1), removed: false });
        }
        // A clip's file name, title or /Alt names the person or the document as plainly as a
        // note does, and the same bytes may sit in the attachment list, where removing the
        // annotation leaves them.
        if reader_core::media::is_media_subtype(&subtype) {
            let (names, refs) = media_clip(d, &a);
            let also = refs.iter().any(|r| shared_specs.contains(r) || shared_streams.contains(r));
            let named = names.iter().find(|n| holds(n, &terms));
            if named.is_some() || also {
                let what = named.or_else(|| names.first()).cloned().unwrap_or_else(|| "a clip".into());
                let tail = if also { " (also an attachment)" } else { "" };
                out.push(Hidden { place: "media".into(), name: format!("{subtype} on page {}: {what}{tail}", p + 1), removed: false });
            }
        }
    }
    out
}

/// What an annotation says besides its look: the note, its author, its subject, its rich text,
/// and the words another editor's redaction mark carries.
const ANNOT_TEXT: [&[u8]; 5] = [b"Contents", b"T", b"Subj", b"RC", b"OverlayText"];

/// The file specifications and streams of `/Names /EmbeddedFiles` and `/AF`.
fn shared_media(d: &EditDoc) -> (std::collections::HashSet<Ref>, std::collections::HashSet<Ref>) {
    let mut specs = std::collections::HashSet::new();
    let mut streams = std::collections::HashSet::new();
    for (_, v) in embedded_files(d) {
        if let Some(r) = v.as_ref() {
            specs.insert(r);
        }
        if let Some(ef) = d.dget(&d.resolve(&v).as_dict().cloned().unwrap_or_default(), b"EF").and_then(|e| e.as_dict().cloned()) {
            for k in [b"UF".as_slice(), b"F", b"Unix", b"DOS", b"Mac"] {
                if let Some(r) = ef.get(k).and_then(|s| s.as_ref()) {
                    streams.insert(r);
                }
            }
        }
    }
    if let Some(cat) = d.catalog()
        && let Some(af) = d.dget(&cat, b"AF").and_then(|a| a.as_array().cloned())
    {
        specs.extend(af.iter().filter_map(|o| o.as_ref()));
    }
    (specs, streams)
}

/// Every `/Names /EmbeddedFiles` entry as (key, file specification), name trees walked.
fn embedded_files(d: &EditDoc) -> Vec<(Vec<u8>, Obj)> {
    let mut out = Vec::new();
    let Some(cat) = d.catalog() else { return out };
    let Some(tree) = d.dget(&cat, b"Names").and_then(|n| n.as_dict().cloned()).and_then(|n| n.get(b"EmbeddedFiles").cloned()) else { return out };
    let mut stack = vec![(tree, 0)];
    let mut seen = std::collections::HashSet::new();
    while let Some((node, depth)) = stack.pop() {
        if depth > 32 {
            continue;
        }
        if let Some(r) = node.as_ref()
            && !seen.insert(r)
        {
            continue;
        }
        let Some(nd) = d.resolve(&node).as_dict().cloned() else { continue };
        if let Some(arr) = nd.get(b"Names").and_then(|a| d.resolve(a).as_array().cloned()) {
            for pair in arr.chunks(2) {
                if let [k, v] = pair
                    && let Some(key) = match d.resolve(k) {
                        Obj::Str(s) => Some(crate::util::decode_text(&s)),
                        _ => None,
                    }
                {
                    out.push((key.into_bytes(), v.clone()));
                }
            }
        }
        if let Some(kids) = nd.get(b"Kids").and_then(|a| d.resolve(a).as_array().cloned()) {
            stack.extend(kids.into_iter().rev().map(|k| (k, depth + 1)));
        }
    }
    out
}

/// A media annotation's clip names (file, `/N`, `/Alt`) and references (its file specification
/// and embedded stream), read from dictionaries alone.
fn media_clip(d: &EditDoc, ad: &Dict) -> (Vec<String>, Vec<Ref>) {
    let mut names = Vec::new();
    let mut refs = Vec::new();
    let subtype = d.dget(ad, b"Subtype");
    match subtype.as_ref().and_then(Obj::as_name) {
        Some(b"Movie") => {
            if let Some(mv) = d.dget(ad, b"Movie").and_then(|m| m.as_dict().cloned())
                && let Some(f) = mv.get(b"F")
            {
                spec_names(d, f, &mut names, &mut refs);
            }
        }
        Some(b"Screen") => {
            if let Some(a) = d.dget(ad, b"A").and_then(|a| a.as_dict().cloned())
                && let Some(c) = rendition_clip_dict(d, &a)
            {
                clip_names(d, &c, &mut names, &mut refs);
            }
        }
        Some(b"RichMedia") => {
            if let Some(rmc) = d.dget(ad, b"RichMediaContent").and_then(|o| o.as_dict().cloned()) {
                let first = d.dget(&rmc, b"Configurations").and_then(|c| c.as_array().cloned()).and_then(|c| c.first().cloned()).and_then(|c| d.resolve(&c).as_dict().cloned()).and_then(|c| d.dget(&c, b"Instances")).and_then(|i| i.as_array().cloned()).and_then(|i| i.first().cloned()).and_then(|i| d.resolve(&i).as_dict().cloned());
                if let Some(inst) = first
                    && let Some(asset) = inst.get(b"Asset")
                {
                    spec_names(d, asset, &mut names, &mut refs);
                }
            }
        }
        _ => {}
    }
    (names, refs)
}

/// A file specification's names and the references a shared clip may be known by.
fn spec_names(d: &EditDoc, o: &Obj, names: &mut Vec<String>, refs: &mut Vec<Ref>) {
    if let Some(r) = o.as_ref() {
        refs.push(r);
    }
    let x = d.resolve(o);
    let Some(fs) = x.as_dict() else { return };
    for k in [b"UF".as_slice(), b"F"] {
        if let Some(v) = fs.get(k)
            && let Obj::Str(s) = d.resolve(v)
        {
            names.push(crate::util::decode_text(&s));
        }
    }
    if let Some(ef) = d.dget(fs, b"EF").and_then(|e| e.as_dict().cloned()) {
        for k in [b"UF".as_slice(), b"F", b"Unix", b"DOS", b"Mac"] {
            if let Some(r) = ef.get(k).and_then(|s| s.as_ref()) {
                refs.push(r);
            }
        }
    }
}

/// A media clip dictionary's names and references.
fn clip_names(d: &EditDoc, c: &Dict, names: &mut Vec<String>, refs: &mut Vec<Ref>) {
    for k in [b"N".as_slice(), b"CT"] {
        if let Some(Obj::Str(s)) = c.get(k).map(|v| d.resolve(v)) {
            names.push(crate::util::decode_text(&s));
        }
    }
    if let Some(alt) = c.get(b"Alt").and_then(|a| d.resolve(a).as_array().cloned()).and_then(|a| a.first().cloned())
        && let Obj::Str(s) = d.resolve(&alt)
    {
        names.push(crate::util::decode_text(&s));
    }
    if let Some(data) = c.get(b"D") {
        match d.resolve(data) {
            Obj::Dict(_) => spec_names(d, data, names, refs),
            Obj::Str(s) => names.push(crate::util::decode_text(&s)),
            Obj::Stream(_) => {
                if let Some(r) = data.as_ref() {
                    refs.push(r);
                }
            }
            _ => {}
        }
    }
}

fn annot_text(d: &EditDoc, a: &Dict, key: &[u8]) -> Option<String> {
    match a.get(key).map(|v| d.resolve(v)) {
        Some(Obj::Str(s)) => Some(crate::util::decode_text(&s)),
        _ => None,
    }
}

fn value_text(d: &EditDoc, a: &Dict, key: &[u8]) -> Option<String> {
    match a.get(key).map(|v| d.resolve(v)) {
        Some(Obj::Str(s)) => Some(crate::util::decode_text(&s)),
        Some(Obj::Name(n)) => Some(String::from_utf8_lossy(&n).into_owned()),
        _ => None,
    }
}

/// Where a page annotation lives: its own indirect object, or inline at `index` of its page's
/// `/Annots` array.
enum AnnotLoc {
    Indirect(Ref),
    Inline { page: usize, index: usize },
}

/// The pages' annotations (page, location, dictionary), each once. Widgets aside: their text is
/// the form's (`scrub_form`).
fn annot_items(d: &EditDoc) -> Vec<(usize, AnnotLoc, Dict)> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut seen_arrays = std::collections::HashSet::new();
    for p in 0..d.page_count() {
        let Ok(pr) = d.page(p) else { continue };
        let (holder, list) = super::annots::annots_on(d, pr);
        if list.is_empty() || !seen_arrays.insert(holder.unwrap_or(pr)) {
            continue;
        }
        for (index, item) in list.iter().enumerate() {
            match item {
                Obj::Ref(r) => {
                    if let Some(a) = d.get_dict(*r).filter(|a| a.name(b"Subtype") != Some(b"Widget"))
                        && seen.insert(*r)
                    {
                        out.push((p, AnnotLoc::Indirect(*r), a));
                    }
                }
                Obj::Dict(a) if a.name(b"Subtype") != Some(b"Widget") => {
                    out.push((p, AnnotLoc::Inline { page: p, index }, a.clone()));
                }
                _ => {}
            }
        }
    }
    out
}

/// `text` with each match of a term as written (case aside) made "█"; a match with other spacing
/// takes the whole text.
fn blot(text: &str, terms: &[String]) -> String {
    let mut t = text.to_string();
    for term in terms {
        while let Some(i) = t.to_lowercase().find(term.as_str()).filter(|i| t.is_char_boundary(*i) && t.is_char_boundary(i + term.len())) {
            t.replace_range(i..i + term.len(), "█");
        }
    }
    if holds(&t, terms) {
        t = "█".into();
    }
    t
}

/// The outline's items (reference, title), depth first.
fn outline_items(d: &EditDoc) -> Vec<(Ref, String)> {
    let mut out = Vec::new();
    let Some(first) = d.catalog().and_then(|c| c.get(b"Outlines").cloned()).and_then(|o| d.resolve(&o).as_dict().cloned()).and_then(|o| o.get(b"First").and_then(|f| f.as_ref())) else { return out };
    let mut stack = vec![first];
    let mut seen = std::collections::HashSet::new();
    while let Some(r) = stack.pop() {
        if !seen.insert(r) || seen.len() > 100_000 {
            continue;
        }
        let Some(item) = d.get_dict(r) else { continue };
        if let Some(Obj::Str(t)) = item.get(b"Title").map(|t| d.resolve(t)) {
            out.push((r, crate::util::decode_text(&t)));
        }
        stack.extend(item.get(b"Next").and_then(|n| n.as_ref()));
        stack.extend(item.get(b"First").and_then(|n| n.as_ref()));
    }
    out
}

/// Blot every string reachable from `o` that holds a term, following references (whose objects
/// are written back) through dictionaries, arrays and streams; guarded like `value_holds`.
/// Returns whether anything changed.
fn blot_value(d: &mut EditDoc, o: &mut Obj, terms: &[String], seen: &mut std::collections::HashSet<Ref>, depth: usize) -> bool {
    if depth > 32 {
        return false;
    }
    match o {
        Obj::Str(s) => {
            let text = crate::util::decode_text(s);
            if holds(&text, terms) {
                *s = crate::util::encode_text(&blot(&text, terms));
                true
            } else {
                false
            }
        }
        Obj::Array(a) => a.iter_mut().fold(false, |changed, x| blot_value(d, x, terms, seen, depth + 1) | changed),
        Obj::Dict(x) => {
            let keys: Vec<Vec<u8>> = x.iter().map(|(k, _)| k.clone()).collect();
            keys.into_iter().fold(false, |changed, k| x.get_mut(&k).is_some_and(|v| blot_value(d, v, terms, seen, depth + 1)) | changed)
        }
        Obj::Stream(s) => {
            let keys: Vec<Vec<u8>> = s.dict.iter().map(|(k, _)| k.clone()).collect();
            keys.into_iter().fold(false, |changed, k| s.dict.get_mut(&k).is_some_and(|v| blot_value(d, v, terms, seen, depth + 1)) | changed)
        }
        Obj::Ref(r) => {
            let r = *r;
            if !seen.insert(r) {
                return false;
            }
            let Some(mut v) = d.get(r) else { return false };
            if blot_value(d, &mut v, terms, seen, depth + 1) {
                d.set(r, v);
                true
            } else {
                false
            }
        }
        _ => false,
    }
}

/// Drop a catalog or page /PieceInfo that holds a term: the application's private data (and any
/// stream it reaches) is gone, not blotched, since it is optional.
fn remove_piece_info(d: &mut EditDoc, terms: &[String]) -> Result<()> {
    if let Ok((root, mut cat)) = catalog_of(d)
        && cat.get(b"PieceInfo").is_some_and(|p| piece_holds(d, p, terms))
    {
        cat.remove(b"PieceInfo");
        d.set(root, Obj::Dict(cat));
    }
    for p in d.pages() {
        let Some(mut pd) = d.get_dict(p) else { continue };
        if pd.get(b"PieceInfo").is_some_and(|x| piece_holds(d, x, terms)) {
            pd.remove(b"PieceInfo");
            d.set(p, Obj::Dict(pd));
        }
    }
    Ok(())
}

/// Drop a page's own /Metadata stream when it holds a term (the document's is handled with the
/// other XMP).
fn remove_page_metadata(d: &mut EditDoc, terms: &[String]) -> Result<()> {
    for p in d.pages() {
        let Some(mut pd) = d.get_dict(p) else { continue };
        let holds_text = match pd.get(b"Metadata").map(|m| d.resolve(m)) {
            Some(Obj::Stream(x)) => d.stream_decoded(&x).is_some_and(|b| holds(&String::from_utf8_lossy(&b), terms)),
            _ => false,
        };
        if holds_text {
            pd.remove(b"Metadata");
            d.set(p, Obj::Dict(pd));
        }
    }
    Ok(())
}

/// Blot the layer names (and any strings in the default configuration's order) holding a term.
fn remove_ocg_names(d: &mut EditDoc, terms: &[String]) -> Result<()> {
    let Ok((root, mut cat)) = catalog_of(d) else { return Ok(()) };
    let (ocp_ref, mut ocp) = sub_dict(d, &cat, b"OCProperties");
    if ocp.0.is_empty() {
        return Ok(());
    }
    let mut value = Obj::Dict(ocp);
    let changed = blot_value(d, &mut value, terms, &mut std::collections::HashSet::new(), 0);
    if changed && let Obj::Dict(new) = value {
        ocp = new;
        put_sub(d, &mut cat, b"OCProperties", ocp_ref, ocp);
        d.set(root, Obj::Dict(cat));
    }
    Ok(())
}

/// Take the redacted text out of what `hidden` found: out of outline titles and annotations' text
/// (each match becomes "█"), the properties holding it, the XMP metadata, /PieceInfo, layer names
/// and page metadata.
fn remove_hidden_text(d: &mut EditDoc, terms: &[String], found: &[Hidden]) -> Result<()> {
    for (r, title) in outline_items(d) {
        if !holds(&title, terms) {
            continue;
        }
        if let Some(mut item) = d.get_dict(r) {
            item.set("Title", Obj::Str(crate::util::encode_text(&blot(&title, terms))));
            d.set(r, Obj::Dict(item));
        }
    }
    let mut inline_updates: std::collections::BTreeMap<usize, Vec<(usize, Dict)>> = std::collections::BTreeMap::new();
    for (_, loc, mut a) in annot_items(d) {
        let mut changed = false;
        for k in ANNOT_TEXT {
            if let Some(t) = annot_text(d, &a, k).filter(|t| holds(t, terms)) {
                a.set(k, Obj::Str(crate::util::encode_text(&blot(&t, terms))));
                changed = true;
            }
        }
        if let Some(mut rm) = d.dget(&a, b"ReaderMeasure").and_then(|o| o.as_dict().cloned())
            && let Some(t) = annot_text(d, &rm, b"Label").filter(|t| holds(t, terms))
        {
            rm.set("Label", Obj::Str(crate::util::encode_text(&blot(&t, terms))));
            a.set("ReaderMeasure", Obj::Dict(rm));
            changed = true;
        }
        if let Some(mut m) = d.dget(&a, b"Measure").and_then(|o| o.as_dict().cloned())
            && let Some(t) = value_text(d, &m, b"R").filter(|t| holds(t, terms))
        {
            m.set("R", Obj::Str(crate::util::encode_text(&blot(&t, terms))));
            a.set("Measure", Obj::Dict(m));
            changed = true;
        }
        // A text box or measurement appearance draws its text/caption: drop it so readers redraw
        // from what's left instead of keeping the redacted words inside /AP.
        let dimension = matches!(
            a.get(b"IT").map(|o| d.resolve(o)),
            Some(Obj::Name(n)) if matches!(n.as_slice(), b"LineDimension" | b"PolyLineDimension" | b"PolygonDimension" | b"CountDimension")
        );
        let capped = matches!(a.get(b"Cap").map(|o| d.resolve(o)), Some(Obj::Bool(true)));
        if changed && (a.name(b"Subtype") == Some(b"FreeText") || d.dget(&a, b"ReaderMeasure").is_some() || capped || dimension) {
            a.remove(b"AP");
        }
        if changed {
            match loc {
                AnnotLoc::Indirect(r) => d.set(r, Obj::Dict(a)),
                AnnotLoc::Inline { page, index } => inline_updates.entry(page).or_default().push((index, a)),
            }
        }
    }
    for (page, updates) in inline_updates {
        let Ok(pr) = d.page(page) else { continue };
        let (holder, mut list) = super::annots::annots_on(d, pr);
        for (index, dict) in updates {
            if let Some(slot) = list.get_mut(index) {
                *slot = Obj::Dict(dict);
            }
        }
        super::annots::set_annots_on(d, pr, holder, list)?;
    }
    for p in 0..d.page_count() {
        let Ok(pr) = d.page(p) else { continue };
        let Some(mut pd) = d.get_dict(pr) else { continue };
        let (vp_ref, mut arr) = match pd.get(b"VP") {
            Some(Obj::Ref(r)) => match d.get(*r) {
                Some(Obj::Array(a)) => (Some(*r), a),
                _ => continue,
            },
            Some(Obj::Array(a)) => (None, a.clone()),
            _ => continue,
        };
        let mut array_changed = false;
        for entry in &mut arr {
            let (entry_ref, mut vp) = match entry {
                Obj::Ref(r) => match d.get_dict(*r) {
                    Some(vp) => (Some(*r), vp),
                    None => continue,
                },
                Obj::Dict(vp) => (None, vp.clone()),
                _ => continue,
            };
            let mut vp_changed = false;
            if let Some(t) = value_text(d, &vp, b"Name").filter(|t| holds(t, terms)) {
                vp.set("Name", Obj::Str(crate::util::encode_text(&blot(&t, terms))));
                vp_changed = true;
            }
            if let Some(mut m) = d.dget(&vp, b"Measure").and_then(|o| o.as_dict().cloned())
                && let Some(t) = value_text(d, &m, b"R").filter(|t| holds(t, terms))
            {
                m.set("R", Obj::Str(crate::util::encode_text(&blot(&t, terms))));
                vp.set("Measure", Obj::Dict(m));
                vp_changed = true;
            }
            if vp_changed {
                match entry_ref {
                    Some(r) => d.set(r, Obj::Dict(vp)),
                    None => {
                        *entry = Obj::Dict(vp);
                        array_changed = true;
                    }
                }
            }
        }
        if array_changed {
            match vp_ref {
                Some(r) => d.set(r, Obj::Array(arr)),
                None => {
                    pd.set("VP", Obj::Array(arr));
                    d.set(pr, Obj::Dict(pd));
                }
            }
        }
    }
    if found.iter().any(|h| h.place == "pieceinfo") {
        remove_piece_info(d, terms)?;
    }
    if found.iter().any(|h| h.place == "page-xmp") {
        remove_page_metadata(d, terms)?;
    }
    if found.iter().any(|h| h.place == "ocg") {
        remove_ocg_names(d, terms)?;
    }
    let keys: Vec<(String, Option<String>)> = found.iter().filter(|h| h.place == "info").map(|h| (h.name.clone(), None)).collect();
    let xmp = found.iter().any(|h| h.place == "xmp");
    if !keys.is_empty() || xmp {
        super::pages::set_metadata(d, &keys, false, xmp)?;
    }
    Ok(())
}


/// Group `areas` by 0-based page index, preserving first-seen page order and skipping empty pages.
fn group_areas(areas: &[(usize, Vec<[f64; 4]>)]) -> Vec<(usize, Vec<[f64; 4]>)> {
    let mut out: Vec<(usize, Vec<[f64; 4]>)> = Vec::new();
    for (p, rects) in areas {
        if rects.is_empty() {
            continue;
        }
        if let Some((_, existing)) = out.iter_mut().find(|(q, _)| *q == *p) {
            existing.extend_from_slice(rects);
        } else {
            out.push((*p, rects.clone()));
        }
    }
    out
}

fn quad_overlaps(quad: [[f64; 2]; 4], rects: &[[f64; 4]]) -> bool {
    let (xs, ys) = (quad.map(|q| q[0]), quad.map(|q| q[1]));
    let b = [
        xs.iter().copied().fold(f64::INFINITY, f64::min),
        ys.iter().copied().fold(f64::INFINITY, f64::min),
        xs.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        ys.iter().copied().fold(f64::NEG_INFINITY, f64::max),
    ];
    rects.iter().any(|r| b[0] < r[2] && b[2] > r[0] && b[1] < r[3] && b[3] > r[1])
}

/// Whether `page_ref`'s `/Contents` points to at least one newly created stream (directly or in a
/// stream array, e.g. after a prior redaction appended a fill-box stream).
fn has_new_content(d: &EditDoc, page_ref: Ref) -> bool {
    let Some(pd) = d.get_dict(page_ref) else { return false };
    match pd.get(b"Contents") {
        Some(Obj::Ref(r)) => {
            r.is_new()
                || matches!(d.resolve(&Obj::Ref(*r)), Obj::Array(a) if a.iter().any(|x| x.as_ref().is_some_and(|r| r.is_new())))
        }
        Some(Obj::Array(a)) => a.iter().any(|x| x.as_ref().is_some_and(|r| r.is_new())),
        _ => false,
    }
}

/// Decode an 8-bit `DeviceGray` or `DeviceRGB` stream stored directly in `d.st.objs` (as written
/// by an earlier redaction).
fn decode_edited_image(d: &EditDoc, r: Ref) -> Option<(u32, u32, u8, Vec<u8>)> {
    let Some(Obj::Stream(s)) = d.st.objs.get(&r) else { return None };
    if s.dict.get(b"BitsPerComponent").and_then(|x| x.as_f64()) != Some(8.0) {
        return None;
    }
    let (w, h) = (s.dict.get(b"Width").and_then(|x| x.as_f64())? as u32, s.dict.get(b"Height").and_then(|x| x.as_f64())? as u32);
    if w == 0 || h == 0 {
        return None;
    }
    let channels = match s.dict.name(b"ColorSpace") {
        Some(b"DeviceGray") => 1u8,
        Some(b"DeviceRGB") => 3u8,
        _ => return None,
    };
    let expected = (w as usize).checked_mul(h as usize)?.checked_mul(channels as usize)?;
    let data = d.stream_decoded(s).filter(|x| x.len() == expected)?;
    Some((w, h, channels, data))
}

struct PageImageWalkOut {
    live_refs: HashSet<Ref>,
    new_placements: Vec<(Ref, [[f64; 2]; 4])>,
    /// Newly created (`Ref::is_new()`) images inside auxiliary streams (tiling patterns, Type 3
    /// glyphs, ExtGState `/SMask` groups) that must stay decodable on sequential redactions.
    aux_new_refs: HashSet<Ref>,
    complete: bool,
}

/// Walk a page's current content in `d` (recursing into Form XObjects and ExtGState `/SMask`
/// groups, plus a linear visited-set scan of auxiliary resource streams) to find live image refs
/// and `Ref::is_new()` images from earlier edits.
struct PageImageWalk<'a> {
    d: &'a EditDoc,
    to_page: Affine,
    live_refs: HashSet<Ref>,
    new_placements: Vec<(Ref, [[f64; 2]; 4])>,
    aux_new_refs: HashSet<Ref>,
    /// Linear-time visited set for auxiliary resource scanning (prevents DAG blowup).
    visited_res: HashSet<Ref>,
    /// Raw `/Resources` dictionary refs already scanned or queued.
    scanned_res: HashSet<Ref>,
    /// `sm.get(b"G")` refs already queued.
    visited_g: HashSet<Ref>,
    complete: bool,
}

impl PageImageWalk<'_> {
    fn walk_page(d: &EditDoc, pid: Ref, to_page: Affine) -> PageImageWalkOut {
        let mut w = PageImageWalk {
            d,
            to_page,
            live_refs: HashSet::new(),
            new_placements: Vec::new(),
            aux_new_refs: HashSet::new(),
            visited_res: HashSet::new(),
            scanned_res: HashSet::new(),
            visited_g: HashSet::new(),
            complete: true,
        };
        let Some(pd) = d.get_dict(pid) else {
            return PageImageWalkOut { live_refs: w.live_refs, new_placements: w.new_placements, aux_new_refs: w.aux_new_refs, complete: false };
        };
        let parts: Vec<Obj> = match pd.get(b"Contents").map(|c| d.resolve(c)) {
            Some(Obj::Array(a)) => a,
            Some(s @ Obj::Stream(_)) => vec![s],
            _ => vec![],
        };
        let mut content = Vec::new();
        for part in parts {
            if let Obj::Stream(s) = d.resolve(&part) {
                match d.stream_decoded(&s) {
                    Some(bytes) => {
                        content.extend(bytes);
                        content.push(b'\n');
                    }
                    None => {
                        w.complete = false;
                    }
                }
            }
        }
        let res_raw = d.inherited(pid, b"Resources");
        let res = res_raw.as_ref().map(|o| d.resolve(o)).and_then(|o| o.as_dict().cloned()).unwrap_or_default();
        let (ops, ok) = parse_complete(&content);
        if !ok {
            w.complete = false;
        }
        let mut form_stack = Vec::new();
        w.walk_ops(&ops, &res, Affine::IDENTITY, 0, &mut form_stack);
        if let Some(raw) = res_raw.as_ref()
            && let Some(r) = resolve_ref(d, raw)
        {
            w.scanned_res.insert(r);
        }
        w.scan_resources(&res);
        PageImageWalkOut { live_refs: w.live_refs, new_placements: w.new_placements, aux_new_refs: w.aux_new_refs, complete: w.complete }
    }

    fn walk_ops(&mut self, ops: &[Operation], res: &Dict, base: Affine, depth: usize, stack: &mut Vec<Ref>) {
        let xobjects = self.d.dget(res, b"XObject").and_then(|x| x.as_dict().cloned()).unwrap_or_default();
        let egs = self.d.dget(res, b"ExtGState").and_then(|x| x.as_dict().cloned()).unwrap_or_default();
        let mut ctm = base;
        let mut saved: Vec<Affine> = Vec::new();
        for op in ops {
            match op.operator.as_str() {
                "q" => saved.push(ctm),
                "Q" => {
                    if let Some(c) = saved.pop() {
                        ctm = c;
                    }
                }
                "cm" => {
                    if let Some(m) = affine_of(&op.operands) {
                        ctm *= m;
                    }
                }
                "gs" => {
                    let Some(name) = op.operands.first().and_then(|x| x.as_name()) else { continue };
                    let Some(eg) = self.d.dget(&egs, name).and_then(|e| e.as_dict().cloned()) else { continue };
                    let Some(sm) = self.d.dget(&eg, b"SMask").and_then(|s| s.as_dict().cloned()) else { continue };
                    let Some(raw_g) = sm.get(b"G") else { continue };
                    let Obj::Stream(g) = self.d.resolve(raw_g) else { continue };
                    let g_ref = resolve_ref(self.d, raw_g);
                    if g_ref.is_some_and(|r| stack.contains(&r)) {
                        continue;
                    }
                    if depth >= 12 {
                        self.complete = false;
                        continue;
                    }
                    let m = dict_matrix(self.d, &g.dict, b"Matrix");
                    let g_raw_res = g.dict.get(b"Resources").filter(|o| !matches!(o, Obj::Null)).cloned();
                    let gres = g_raw_res.as_ref().map(|o| self.d.resolve(o)).and_then(|o| o.as_dict().cloned()).unwrap_or_else(|| res.clone());
                    let Some(bytes) = self.d.stream_decoded(&g) else {
                        self.complete = false;
                        continue;
                    };
                    let (gops, ok) = parse_complete(&bytes);
                    if !ok {
                        self.complete = false;
                    }
                    if let Some(r) = g_ref {
                        stack.push(r);
                    }
                    self.walk_ops(&gops, &gres, ctm * m, depth + 1, stack);
                    if let Some(raw) = g_raw_res.as_ref() {
                        self.scan_own_resources(raw, &gres);
                    }
                    if g_ref.is_some() {
                        stack.pop();
                    }
                }
                "Do" => {
                    let Some(name) = op.operands.first().and_then(|x| x.as_name()) else { continue };
                    let Some(raw) = xobjects.get(name) else { continue };
                    let Obj::Stream(s) = self.d.resolve(raw) else { continue };
                    match s.dict.name(b"Subtype") {
                        Some(b"Image") => {
                            if let Some(r) = resolve_ref(self.d, raw) {
                                self.live_refs.insert(r);
                                if r.is_new() {
                                    self.new_placements.push((r, ctm_quad(self.to_page * ctm)));
                                }
                            }
                        }
                        Some(b"Form") => {
                            let form_ref = resolve_ref(self.d, raw);
                            if form_ref.is_some_and(|r| stack.contains(&r)) {
                                continue;
                            }
                            if depth >= 12 {
                                self.complete = false;
                                continue;
                            }
                            let m = dict_matrix(self.d, &s.dict, b"Matrix");
                            let f_raw_res = s.dict.get(b"Resources").filter(|o| !matches!(o, Obj::Null)).cloned();
                            let fres = f_raw_res.as_ref().map(|o| self.d.resolve(o)).and_then(|o| o.as_dict().cloned()).unwrap_or_else(|| res.clone());
                            let Some(bytes) = self.d.stream_decoded(&s) else {
                                self.complete = false;
                                continue;
                            };
                            let (fops, ok) = parse_complete(&bytes);
                            if !ok {
                                self.complete = false;
                            }
                            if let Some(r) = form_ref {
                                stack.push(r);
                            }
                            self.walk_ops(&fops, &fres, ctm * m, depth + 1, stack);
                            if let Some(raw) = f_raw_res.as_ref() {
                                self.scan_own_resources(raw, &fres);
                            }
                            if form_ref.is_some() {
                                stack.pop();
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }

    /// Scan a sub-stream's own `/Resources` only once per indirect dictionary.
    fn scan_own_resources(&mut self, raw: &Obj, res: &Dict) {
        let fresh = match resolve_ref(self.d, raw) {
            Some(r) => self.scanned_res.insert(r),
            None => true,
        };
        if fresh {
            self.scan_resources(res);
        }
    }

    /// Queue a raw `/Resources` dictionary unless its indirect ref was already scanned or queued.
    fn queue_resources(&mut self, raw: &Obj, queue: &mut Vec<Dict>) {
        let fresh = match resolve_ref(self.d, raw) {
            Some(r) => self.scanned_res.insert(r),
            None => true,
        };
        if fresh
            && let Some(res) = self.d.resolve(raw).as_dict().cloned()
        {
            queue.push(res);
        }
    }

    /// Linear-time graph scan of auxiliary resource streams (tiling patterns, Type 3 glyphs,
    /// ExtGState SMask groups) so live source images are never falsely treated as retired and
    /// newly created `RdrI...` images inside them remain available on sequential redactions.
    fn scan_resources(&mut self, res: &Dict) {
        let mut queue: Vec<Dict> = Vec::new();
        self.enqueue_aux(res, &mut queue);
        let mut steps = 0usize;
        while let Some(sub) = queue.pop() {
            steps += 1;
            if steps > 4096 {
                self.complete = false;
                break;
            }
            if let Some(xo) = self.d.dget(&sub, b"XObject").and_then(|o| o.as_dict().cloned()) {
                for (_, v) in xo.iter() {
                    let r = resolve_ref(self.d, v);
                    if let Some(r) = r
                        && !self.visited_res.insert(r)
                    {
                        continue;
                    }
                    let Obj::Stream(s) = self.d.resolve(v) else { continue };
                    match s.dict.name(b"Subtype") {
                        Some(b"Image") => {
                            if let Some(r) = r {
                                self.live_refs.insert(r);
                                if r.is_new() {
                                    self.aux_new_refs.insert(r);
                                }
                            }
                        }
                        Some(b"Form") => {
                            if let Some(raw) = s.dict.get(b"Resources").filter(|o| !matches!(o, Obj::Null)).cloned() {
                                self.queue_resources(&raw, &mut queue);
                            }
                        }
                        _ => {}
                    }
                }
            }
            self.enqueue_aux(&sub, &mut queue);
        }
    }

    fn enqueue_aux(&mut self, res: &Dict, queue: &mut Vec<Dict>) {
        if let Some(patterns) = self.d.dget(res, b"Pattern").and_then(|o| o.as_dict().cloned()) {
            for (_, v) in patterns.iter() {
                if resolve_ref(self.d, v).is_some_and(|r| !self.visited_res.insert(r)) {
                    continue;
                }
                if let Obj::Stream(s) = self.d.resolve(v)
                    && s.dict.get(b"PatternType").and_then(|n| n.as_f64()) == Some(1.0)
                    && let Some(raw) = s.dict.get(b"Resources").filter(|o| !matches!(o, Obj::Null)).cloned()
                {
                    self.queue_resources(&raw, queue);
                }
            }
        }
        if let Some(fonts) = self.d.dget(res, b"Font").and_then(|o| o.as_dict().cloned()) {
            for (_, v) in fonts.iter() {
                if resolve_ref(self.d, v).is_some_and(|r| !self.visited_res.insert(r)) {
                    continue;
                }
                if let Obj::Dict(fd) = self.d.resolve(v)
                    && fd.name(b"Subtype") == Some(b"Type3")
                    && let Some(raw) = fd.get(b"Resources").filter(|o| !matches!(o, Obj::Null)).cloned()
                {
                    self.queue_resources(&raw, queue);
                }
            }
        }
        if let Some(egs) = self.d.dget(res, b"ExtGState").and_then(|o| o.as_dict().cloned()) {
            for (_, v) in egs.iter() {
                if resolve_ref(self.d, v).is_some_and(|r| !self.visited_res.insert(r)) {
                    continue;
                }
                if let Obj::Dict(eg) = self.d.resolve(v)
                    && let Some(sm) = self.d.dget(&eg, b"SMask").and_then(|o| o.as_dict().cloned())
                    && let Some(raw_g) = sm.get(b"G").cloned()
                {
                    let fresh_g = match resolve_ref(self.d, &raw_g) {
                        Some(r) => self.visited_g.insert(r),
                        None => true,
                    };
                    if fresh_g
                        && let Obj::Stream(g) = self.d.resolve(&raw_g)
                        && let Some(raw) = g.dict.get(b"Resources").filter(|o| !matches!(o, Obj::Null)).cloned()
                    {
                        self.queue_resources(&raw, queue);
                    }
                }
            }
        }
    }
}

/// The images drawn under `areas` (pages of `d` as edited, page space), decoded, for
/// [`super::Op::Redact`] to paint their pixels over. They're found in each page's own file and placed
/// through the page as it is now (turned or cropped since); an image an earlier redaction already
/// painted is taken as painted, so painting again keeps what that one removed. Inline images
/// aren't listed (the redactor removes them).
pub fn images_under(d: &EditDoc, areas: &[(usize, Vec<[f64; 4]>)]) -> Result<Vec<RedactImage>> {
    use crate::inspect::{ExtractMode, Inspector, PixelData};
    use std::sync::Mutex;
    let picks = d.picks();
    let by_page = group_areas(areas);
    let mut inspectors: HashMap<usize, Inspector> = HashMap::new();
    let mut decoded_cache: HashMap<Ref, (u32, u32, u8, Vec<u8>)> = HashMap::new();
    let mut out: Vec<RedactImage> = Vec::new();
    for (p, rects) in &by_page {
        let Some(pick) = picks.get(*p).copied() else { return Err(Error::page(*p, picks.len())) };
        let src = d.sources[pick.source].clone();
        if let std::collections::hash_map::Entry::Vacant(e) = inspectors.entry(pick.source) {
            e.insert(Inspector::open(src.bytes.clone(), src.password())?);
        }
        let insp = &inspectors[&pick.source];
        // From the file's own page space to the page's as edited. A page inserted since opening
        // (from images) isn't in the file the inspector reads: refused rather than leave its
        // pixels unpainted.
        let page_ref = d.source_pages(pick.source)[pick.page];
        let file_ref = d.st.copy_of.get(&page_ref).copied().unwrap_or(page_ref);
        let Some(file_page) = src.page_refs().iter().position(|r| *r == file_ref) else {
            return Err(Error::new(reader_core::ErrorKind::Unsupported, format!("page {} was added since the document was opened: save it before redacting there", p + 1)));
        };
        let was = PageGeom::of(&EditDoc::open(src.clone()), file_ref);
        let now = PageGeom::of(d, page_ref);
        let map = now.to_page() * was.to_page().inverse();
        let mut page_slots: HashMap<Ref, usize> = HashMap::new();

        // If earlier edits replaced or appended to this page's content (e.g. a prior redaction
        // that made a private copy `RdrI...` of an image, or appended a fill box stream so
        // `/Contents` became an array), walk the page's current content so we pick up those new
        // images with their already-redacted pixels and skip source refs this page no longer draws.
        let page_rewritten = !d.st.objs.is_empty() && has_new_content(d, page_ref);
        let mut live_filter: Option<HashSet<Ref>> = None;
        if page_rewritten {
            let walk = PageImageWalk::walk_page(d, page_ref, now.to_page());
            for (r, quad) in walk.new_placements {
                if !quad_overlaps(quad, rects) {
                    continue;
                }
                if let Some(&idx) = page_slots.get(&r) {
                    out[idx].extra_quads.push(quad);
                    continue;
                }
                let decoded = if let Some(cached) = decoded_cache.get(&r) {
                    Some(cached.clone())
                } else if let Some(dec) = decode_edited_image(d, r) {
                    decoded_cache.insert(r, dec.clone());
                    Some(dec)
                } else {
                    None
                };
                if let Some((width, height, channels, data)) = decoded {
                    page_slots.insert(r, out.len());
                    out.push(RedactImage { page: *p, image: r, width, height, channels, data, quad, extra_quads: Vec::new() });
                }
            }
            for r in walk.aux_new_refs {
                if page_slots.contains_key(&r) {
                    continue;
                }
                let decoded = if let Some(cached) = decoded_cache.get(&r) {
                    Some(cached.clone())
                } else if let Some(dec) = decode_edited_image(d, r) {
                    decoded_cache.insert(r, dec.clone());
                    Some(dec)
                } else {
                    None
                };
                if let Some((width, height, channels, data)) = decoded {
                    page_slots.insert(r, out.len());
                    out.push(RedactImage { page: *p, image: r, width, height, channels, data, quad: [[0.0, 0.0]; 4], extra_quads: Vec::new() });
                }
            }
            if walk.complete {
                live_filter = Some(walk.live_refs);
            }
        }

        let none = Mutex::new(HashSet::new());
        let found = insp.page_images(file_page, None, &none)?;
        let id_ref = |id: &str| -> Option<Ref> {
            let (n, g) = id.split_once(' ')?;
            Some(Ref { src: pick.source as u16, num: n.parse().ok()?, gn: g.parse().ok()? })
        };
        let mut wanted_order: Vec<Ref> = Vec::new();
        let mut wanted: HashMap<Ref, (String, Vec<ImageQuad>)> = HashMap::new();
        for pl in found.placements.iter().filter(|pl| !pl.image.starts_with("inline")) {
            let Some(r) = id_ref(&pl.image) else { continue };
            if live_filter.as_ref().is_some_and(|live| !live.contains(&r)) {
                continue;
            }
            let quad = pl.quad.map(|q| {
                let t = map * Point::new(q[0] as f64, q[1] as f64);
                [t.x, t.y]
            });
            if !quad_overlaps(quad, rects) {
                continue;
            }
            if let Some(&idx) = page_slots.get(&r) {
                out[idx].extra_quads.push(quad);
                continue;
            }
            if !wanted.contains_key(&r) {
                wanted_order.push(r);
            }
            wanted.entry(r).or_insert_with(|| (pl.image.clone(), Vec::new())).1.push(quad);
        }
        if wanted_order.is_empty() {
            continue;
        }
        // Painted by an earlier redaction or already decoded on another page: reuse decoded pixels.
        let mut fresh: HashMap<String, (Ref, Vec<ImageQuad>)> = HashMap::new();
        for r in wanted_order {
            let Some((id, mut quads)) = wanted.remove(&r) else { continue };
            let first_quad = quads.remove(0);
            if let Some((width, height, channels, data)) = decoded_cache.get(&r) {
                page_slots.insert(r, out.len());
                out.push(RedactImage { page: *p, image: r, width: *width, height: *height, channels: *channels, data: data.clone(), quad: first_quad, extra_quads: quads });
                continue;
            }
            if let Some((width, height, channels, data)) = decode_edited_image(d, r) {
                decoded_cache.insert(r, (width, height, channels, data.clone()));
                page_slots.insert(r, out.len());
                out.push(RedactImage { page: *p, image: r, width, height, channels, data, quad: first_quad, extra_quads: quads });
                continue;
            }
            quads.insert(0, first_quad);
            fresh.insert(id, (r, quads));
        }
        if fresh.is_empty() {
            continue;
        }
        let skip: HashSet<String> = found.images.iter().map(|i| i.id.clone()).filter(|i| !fresh.contains_key(i)).collect();
        for (id, px) in insp.page_images(file_page, Some(ExtractMode::Decoded), &Mutex::new(skip))?.pixels {
            let (Some((r, mut quads)), PixelData::Raw { width, height, channels, data }) = (fresh.remove(&id), px) else { continue };
            let first_quad = quads.remove(0);
            decoded_cache.insert(r, (width, height, channels, data.clone()));
            page_slots.insert(r, out.len());
            out.push(RedactImage { page: *p, image: r, width, height, channels, data, quad: first_quad, extra_quads: quads });
        }
    }
    Ok(out)
}

/// The text under each area of `doc` (characters whose centres fall in it, in reading order), one
/// string per area: what a redaction takes away, for finding it elsewhere in the file (`terms`).
pub fn text_under(doc: &reader_core::Document, areas: &[(usize, Vec<[f64; 4]>)]) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for (p, rects) in areas {
        let tp = doc.text_page(*p)?;
        for a in rects {
            let mut s = String::new();
            for c in &tp.chars {
                if c.synthetic || c.c.is_whitespace() {
                    if !s.is_empty() && !s.ends_with(' ') {
                        s.push(' ');
                    }
                    continue;
                }
                let m = c.quad.bbox().center();
                if (m.x as f64) >= a[0] && (m.x as f64) <= a[2] && (m.y as f64) >= a[1] && (m.y as f64) <= a[3] {
                    s.push(c.c);
                } else if !s.is_empty() && !s.ends_with(' ') {
                    s.push(' ');
                }
            }
            let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
            if !s.is_empty() && !out.contains(&s) {
                out.push(s);
            }
        }
    }
    Ok(out)
}

/// Media annotations named by the text that went, and the attachment entries that are the same
/// clips: taken out whole (a name can't be blotted safely), so `--remove-hidden` leaves neither.
fn remove_hidden_media(d: &mut EditDoc, terms: &[String], report: &mut RedactReport) -> Result<()> {
    let mut rm = std::collections::HashSet::new();
    let mut kinds = AnnotKinds::default();
    let mut rm_inline: std::collections::BTreeMap<usize, std::collections::HashSet<usize>> = std::collections::BTreeMap::new();
    for (_, loc, a) in annot_items(d) {
        let subtype = d.dget(&a, b"Subtype").and_then(|o| o.as_name().map(|n| String::from_utf8_lossy(n).into_owned())).unwrap_or_default();
        if reader_core::media::is_media_subtype(&subtype) {
            let (names, _) = media_clip(d, &a);
            if names.iter().any(|n| holds(n, terms)) {
                match loc {
                    AnnotLoc::Indirect(r) => {
                        rm.insert(r);
                    }
                    AnnotLoc::Inline { page, index } => {
                        record_inline_family(d, &a, &mut kinds, &mut rm);
                        rm_inline.entry(page).or_default().insert(index);
                    }
                }
            }
        }
    }
    for (page, drop_indices) in rm_inline {
        let Ok(pr) = d.page(page) else { continue };
        let (holder, list) = super::annots::annots_on(d, pr);
        let kept: Vec<Obj> = list.into_iter().enumerate().filter(|(i, _)| !drop_indices.contains(i)).map(|(_, o)| o).collect();
        super::annots::set_annots_on(d, pr, holder, kept)?;
    }
    if !rm.is_empty() {
        purge_annots(d, &mut rm)?;
        let extra_gone: HashSet<Ref> = rm
            .iter()
            .copied()
            .filter(|&r| d.key(r, b"Subtype").and_then(|o| d.resolve(&o).as_name().map(|n| n == b"Widget")) == Some(true))
            .collect();
        if !extra_gone.is_empty() {
            scrub_form(d, &extra_gone, &[], report);
        }
        sweep_actions(d, &rm);
    }
    let files = embedded_files(d);
    let total = files.len();
    let kept: Vec<(Vec<u8>, Obj)> = files.into_iter().filter(|(k, v)| {
        let key = crate::util::decode_text(k);
        if holds(&key, terms) {
            return false;
        }
        let mut names = Vec::new();
        let mut refs = Vec::new();
        spec_names(d, v, &mut names, &mut refs);
        !names.iter().any(|n| holds(n, terms))
    }).collect();
    if kept.len() != total {
        set_embedded_files(d, &kept)?;
    }
    if let Some(root) = d.root()
        && let Some(mut cat) = d.get_dict(root)
        && let Some(af) = cat.get(b"AF").cloned().and_then(|a| d.resolve(&a).as_array().cloned())
    {
        let kept: Vec<Obj> = af.into_iter().filter(|v| {
            let mut names = Vec::new();
            let mut refs = Vec::new();
            spec_names(d, v, &mut names, &mut refs);
            !names.iter().any(|n| holds(n, terms))
        }).collect();
        cat.set("AF", Obj::Array(kept));
        d.set(root, Obj::Dict(cat));
    }
    Ok(())
}

/// Rebuild `/Names /EmbeddedFiles` flat from `entries` (its other name trees stay).
fn set_embedded_files(d: &mut EditDoc, entries: &[(Vec<u8>, Obj)]) -> Result<()> {
    let Some(root) = d.root() else { return Ok(()) };
    let Some(mut cat) = d.get_dict(root) else { return Ok(()) };
    let Some(names_obj) = cat.get(b"Names").cloned() else { return Ok(()) };
    let mut names = d.resolve(&names_obj).as_dict().cloned().unwrap_or_default();
    let mut arr = Vec::new();
    for (k, v) in entries {
        arr.push(Obj::Str(k.clone()));
        arr.push(v.clone());
    }
    let mut tree = Dict::new();
    tree.set("Names", Obj::Array(arr));
    match names.get(b"EmbeddedFiles").cloned() {
        Some(Obj::Ref(r)) => d.set(r, Obj::Dict(tree)),
        _ => {
            names.set("EmbeddedFiles", Obj::Dict(tree));
            match names_obj {
                Obj::Ref(r) => d.set(r, Obj::Dict(names)),
                _ => {
                    cat.set("Names", Obj::Dict(names));
                    d.set(root, Obj::Dict(cat));
                }
            }
        }
    }
    Ok(())
}

/// Re-opening proof for redaction: media annotations left on a redacted page whose area touches
/// theirs, or whose area covers a media annotation with no area of its own.
pub fn leftover_media(doc: &reader_core::Document, areas: &[(usize, Vec<[f64; 4]>)]) -> Result<usize> {
    let Some(pdf) = doc.engine_pdf() else { return Ok(0) };
    let insp = crate::inspect::Inspector::from_engine(pdf);
    let report = insp.media(&[])?;
    let mut n = 0;
    for it in &report.items {
        if it.kind == "3d" {
            continue;
        }
        let Some((_, rects)) = areas.iter().find(|(p, _)| p + 1 == it.page) else { continue };
        let b = it.rect.map(|v| v as f64);
        let touches = rects.iter().any(|r| b[0] <= r[2] && b[2] >= r[0] && b[1] <= r[3] && b[3] >= r[1]);
        let degenerate = b[2] - b[0] <= 1e-6 || b[3] - b[1] <= 1e-6;
        let point = degenerate && rects.iter().any(|r| r[0] <= b[0] && b[0] <= r[2] && r[1] <= b[1] && b[1] <= r[3]);
        if touches || point {
            n += 1;
        }
    }
    Ok(n)
}

/// Re-extraction: the characters of `doc` (the redacted document) whose centres fall in an area,
/// whitespace left out: how many, and the first few. Zero proves the text under the areas is gone.
pub fn leftover(doc: &reader_core::Document, areas: &[(usize, Vec<[f64; 4]>)]) -> Result<(usize, String)> {
    let (mut n, mut sample) = (0usize, String::new());
    for (p, rects) in areas {
        let tp = doc.text_page(*p)?;
        for c in tp.chars.iter().filter(|c| !c.synthetic && !c.c.is_whitespace()) {
            let m = c.quad.bbox().center();
            let (x, y) = (m.x as f64, m.y as f64);
            if rects.iter().any(|a| x >= a[0] && x <= a[2] && y >= a[1] && y <= a[3]) {
                n += 1;
                if sample.chars().count() < 40 {
                    sample.push(c.c);
                }
            }
        }
    }
    Ok((n, sample))
}
