use super::images::{ImagePixels, build_redacted_image, ctm_quad};
use super::resources::{dict_matrix, fresh_res_name, prune_resources};
use super::{ALT, RedactImage, RedactReport, alt_holds, strip_alt};
use crate::edit::content::{Operation, encode, parse_complete};
use crate::edit::redact_paths::PathBuild;
use crate::edit::stamp::standard_width;
use crate::edit::{EditDoc, rect_of};
use crate::pdf::{Data, Dict, Obj, Ref, StreamObj};
use kurbo::{Affine, Point};
use reader_core::{Error, ErrorKind, Result};
use std::collections::{HashMap, HashSet};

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
            if standard_width(&base, b'a').is_some() {
                for c in 0..=255u8 {
                    f.widths.insert(c as u32, standard_width(&base, c).unwrap_or(556.0));
                }
            } else {
                f.known = false;
            }
        }
    }
    f
}

/// A Type 3 font's glyphs: little content streams, drawn through the font matrix.
pub(super) struct Type3 {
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

/// Cached font metrics and optional Type 3 glyph table for a font dictionary.
pub(super) type FontEntry = (std::rc::Rc<FontInfo>, Option<std::rc::Rc<Type3>>);

fn unknown_font_info() -> FontInfo {
    FontInfo { two_byte: false, widths: HashMap::new(), default: 500.0, scale: 0.001, ascent: 0.8, descent: -0.2, known: false }
}

fn resolve_font(d: &EditDoc, font_dict: &Dict, fname: &[u8], local: &mut HashMap<Vec<u8>, FontEntry>, cx: &mut Ctx) -> FontEntry {
    if let Some((f, t3)) = local.get(fname) {
        return (std::rc::Rc::clone(f), t3.clone());
    }
    let parse = || {
        let dict = d.dget(font_dict, fname).and_then(|o| o.as_dict().cloned());
        let f = std::rc::Rc::new(dict.as_ref().map(|fd| font_info(d, fd)).unwrap_or_else(unknown_font_info));
        let t3 = dict.as_ref().and_then(|fd| type3_of(d, fd)).map(std::rc::Rc::new);
        (f, t3)
    };
    let entry = if let Some(fref) = font_dict.get(fname).and_then(|v| d.resolve_ref(v)) {
        let (f, t3) = cx.fonts.entry(fref).or_insert_with(parse);
        (std::rc::Rc::clone(f), t3.clone())
    } else {
        parse()
    };
    local.insert(fname.to_vec(), (std::rc::Rc::clone(&entry.0), entry.1.clone()));
    entry
}

pub(super) struct Ctx<'a> {
    pub(super) page: usize,
    pub(super) rects: &'a [[f64; 4]],
    pub(super) report: &'a mut RedactReport,
    /// Parsed indirect font metrics and Type 3 glyph tables keyed by indirect font object `Ref`
    /// (never by resource name/depth) so sibling Form XObjects, SMask groups, and Type 3
    /// CharProcs cannot collide while still sharing parses for the same indirect font object.
    pub(super) fonts: HashMap<Ref, FontEntry>,
    pub(super) depth: usize,
    /// The redacted text, normalised (`norm`).
    pub(super) terms: &'a [String],
    /// Marked-content ids of the page whose content lost something (for the structure tree).
    pub(super) mcids: Vec<i64>,
    /// The page's user space to its page space (the displayed page), and its visible box (user).
    pub(super) to_page: Affine,
    pub(super) page_box: kurbo::Rect,
    /// Pictures to draw for regions that can't be cut exactly: the placeholder image, the region's
    /// pixels on the page at the scale, and the scale.
    pub(super) raster: Vec<(Ref, reader_core::PixelRect, f32)>,
    /// Decoded pixels of source/prior images available for copy-on-write per-placement redaction.
    pub(super) images: &'a HashMap<Ref, &'a RedactImage>,
    /// Image refs whose `Do` operator was rewritten on this page.
    pub(super) rewritten_images: &'a mut HashSet<Ref>,
    /// True while every content stream / Form visited on this page parsed completely.
    pub(super) complete: bool,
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
pub(super) fn fill_rasters(d: &mut EditDoc, page: usize, patches: &[(Ref, reader_core::PixelRect, f32)], areas: &[[f64; 4]]) -> Result<()> {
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

/// What the gap left by removed glyphs is rounded up to, in thousandths of an em (a quarter em):
/// the exact width of what was removed would tell what it was (Bland et al., PoPETs 2023).
const GAP_QUANTUM: f64 = 250.0;

/// A box drawn over an area, its sides rounded up to a quarter of its shorter side (from its
/// lower-left corner), for the same reason: a box hugging a removed word has the word's width.
pub(super) fn padded_box(u: &[f64; 4]) -> [f64; 4] {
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

pub(super) fn affine_of(ops: &[Obj]) -> Option<Affine> {
    let v: Vec<f64> = ops.iter().filter_map(|o| o.as_f64()).collect();
    (v.len() == 6).then(|| Affine::new([v[0], v[1], v[2], v[3], v[4], v[5]]))
}

/// New operations and the form copies to register in the stream's resources (name, object).
pub(super) type Rewritten = (Vec<Operation>, Vec<Added>);

/// A resource the rewritten content draws that its resources don't have yet: category, name, object.
pub(super) type Added = (&'static [u8], Vec<u8>, Ref);

/// Rewrite one content stream. Returns the new operations and form copies to register in its
/// resources (name, object), or None when nothing changed.
pub(super) fn rewrite(d: &mut EditDoc, ops: Vec<Operation>, res: &Dict, base: Affine, cx: &mut Ctx) -> Option<Rewritten> {
    let font_dict = d.dget(res, b"Font").and_then(|f| f.as_dict().cloned()).unwrap_or_default();
    let xobjects = d.dget(res, b"XObject").and_then(|f| f.as_dict().cloned()).unwrap_or_default();
    let mut local_fonts: HashMap<Vec<u8>, FontEntry> = HashMap::new();
    let mut gs = GState { ctm: base, tr: 0.0, clip: None, fill_pat: None, stroke_pat: None, font: None, size: 0.0, tc: 0.0, tw: 0.0, th: 1.0, tl: 0.0, rise: 0.0 };
    let mut stack: Vec<GState> = Vec::new();
    let (mut tm, mut tlm) = (Affine::IDENTITY, Affine::IDENTITY);
    let mut out = Vec::with_capacity(ops.len());
    let mut changed = false;
    let mut forms: Vec<Added> = Vec::new();
    let mut taken: HashMap<&'static [u8], HashSet<Vec<u8>>> = HashMap::new();
    let mut path = PathBuild::default();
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
                        && let Some(img_ref) = raw.and_then(|v| d.resolve_ref(v))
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
                let fname = gs.font.as_deref().unwrap_or(&[]);
                let (f, t3) = resolve_font(d, &font_dict, fname, &mut local_fonts, cx);
                let t3 = t3.filter(|_| !matches!(gs.tr as i64, 3 | 7) && gs.size != 0.0);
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
                        && let Some(img_ref) = raw.and_then(|v| d.resolve_ref(v))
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
    let mut sub = Ctx { page: cx.page, rects: &rects, report: &mut *cx.report, fonts: HashMap::new(), depth: cx.depth + 1, terms, mcids: Vec::new(), to_page: Affine::IDENTITY, page_box: kurbo::Rect::ZERO, raster: Vec::new(), images: cx.images, rewritten_images: &mut *cx.rewritten_images, complete: ok };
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
