//! Images as drawn: each placement with its page-space box and effective resolution, and the
//! pixels, in the file's own encoding (JPEG, JPEG 2000) or decoded to RGB(A) or gray.

use super::{Inspector, id_str, image_dpi, image_pixels_per_unit, name, page_transform, page_user_unit, round_dpi, transform_has_area};
use crate::util::r2;
use hayro_interpret::font::GlyphRun;
use hayro_interpret::hayro_syntax::content::TypedIter;
use hayro_interpret::hayro_syntax::content::ops::TypedInstruction;
use hayro_interpret::hayro_syntax::object::{Array, Dict, Object, ObjectIdentifier, Stream};
use hayro_interpret::hayro_syntax::page::{Page, Resources};
use hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageData, ImageDrawProps, InterpreterCache, InterpreterSettings, LumaData,
    SoftMask, interpret_page,
};
use kurbo::{Affine, BezPath, Rect as KRect};
use reader_core::{Error, ErrorKind, Point, Result};
use serde::Serialize;
use std::collections::HashSet;
use std::sync::Mutex;

/// How to hand back an image's pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtractMode {
    /// The stored bytes when they are a standalone image file (JPEG, JPEG 2000), else decoded.
    Original,
    /// Always decoded (colour converted to RGB or gray, with alpha from soft masks).
    Decoded,
}

#[derive(Clone, Debug, PartialEq, Serialize, schemars::JsonSchema)]
pub struct ImageInfo {
    /// Object id (`"12 0"`), or `inline-p<page>-<n>` for an inline image.
    pub id: String,
    pub width: u32,
    pub height: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bits_per_component: Option<i32>,
    /// `DeviceRGB`, `DeviceGray`, `DeviceCMYK`, `ICCBased(3)`, `Indexed(DeviceRGB)`, `stencil`...
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color_space: Option<String>,
    /// Stream filters in order (`DCTDecode` is JPEG, `JPXDecode` JPEG 2000, `FlateDecode` zlib...).
    pub filters: Vec<String>,
    /// Bytes stored in the file.
    pub encoded_bytes: usize,
    /// A one-bit mask painted with the current colour.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub stencil: bool,
    /// Has a soft mask (alpha channel) or a colour-key / stencil mask.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub masked: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub inline: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, schemars::JsonSchema)]
pub struct ImagePlacement {
    pub page: usize,
    /// The image drawn (`ImageInfo::id`).
    pub image: String,
    /// `[x0, y0, x1, y1]` in page space.
    pub bbox: [f32; 4],
    /// The image's corners in page space: its top-left, top-right, bottom-right, bottom-left pixel corners.
    pub quad: [[f32; 2]; 4],
    /// Effective resolution as drawn, pixels per inch along the image's width and height.
    pub dpi: [f32; 2],
    /// Test the transform before rounding the quad. With a large UserUnit even
    /// a drawing several inches wide can round to a single point.
    #[serde(skip)]
    pub(crate) has_area: bool,
    /// Unrounded minimum axis DPI in `f64`, kept separate from the `f32` JSON field so
    /// an overflowing or subnormal axis never hides a valid resolution from compression.
    #[serde(skip)]
    pub(crate) min_dpi: f64,
}

/// Decoded or stored pixels of one image.
pub enum PixelData {
    /// A standalone file as stored: `ext` is `jpg` or `jp2`.
    Encoded { bytes: Vec<u8>, ext: &'static str },
    /// 8-bit samples, row-major: 1 gray, 2 gray+alpha, 3 RGB, 4 RGBA.
    Raw { width: u32, height: u32, channels: u8, data: Vec<u8> },
}

/// What one page draws.
pub struct PageImages {
    pub placements: Vec<ImagePlacement>,
    /// Each image drawn on the page, once.
    pub images: Vec<ImageInfo>,
    /// Pixels of the images asked for (not those in `already`).
    pub pixels: Vec<(String, PixelData)>,
}

/// An image drawn on a page, with its visible clipped bounds and orientation for point hit-testing
/// and copy/save actions.
#[derive(Clone, Debug, PartialEq)]
pub struct PageImageHit {
    /// 0-based page index.
    pub page: usize,
    /// 1-based ordinal on the page in drawing order, used for suggested save filenames.
    pub ordinal: usize,
    pub info: ImageInfo,
    pub placement: ImagePlacement,
    /// Native render scale in page space, independent of the physical size of a user unit.
    pub pixels_per_unit: f32,
    /// Visible bounding box `[x0, y0, x1, y1]` in page space (intersected with active clips and
    /// page bounds).
    pub visible_bbox: [f32; 4],
    /// Whether active clip paths or the page crop box hide more than 5% of the placement's box.
    pub clipped: bool,
    /// Whether the image is drawn upright and axis-aligned (unrotated, unskewed, unflipped).
    pub upright: bool,
}

impl PageImageHit {
    /// Whether page-space point `point` lies inside the visible part of this image placement.
    pub fn contains(&self, point: [f32; 2]) -> bool {
        let [px, py] = point;
        let [vx0, vy0, vx1, vy1] = self.visible_bbox;
        if !(px >= vx0 && px <= vx1 && py >= vy0 && py <= vy1) {
            return false;
        }
        point_in_quad(point, self.placement.quad)
    }
}

/// The topmost image placement in `hits` (last in drawing order) containing page-space `point`.
pub fn hit_in(hits: &[PageImageHit], point: [f32; 2]) -> Option<&PageImageHit> {
    hits.iter().rev().find(|h| h.contains(point))
}

fn point_in_quad(point: [f32; 2], quad: [[f32; 2]; 4]) -> bool {
    let [px, py] = point;
    let [p0, p1, _p2, p3] = quad;
    let ux = (p1[0] - p0[0]) as f64;
    let uy = (p1[1] - p0[1]) as f64;
    let vx = (p3[0] - p0[0]) as f64;
    let vy = (p3[1] - p0[1]) as f64;
    let det = ux * vy - uy * vx;
    if det.abs() <= 1e-6 {
        return false;
    }
    let dx = (px - p0[0]) as f64;
    let dy = (py - p0[1]) as f64;
    let s = (dx * vy - dy * vx) / det;
    let t = (ux * dy - uy * dx) / det;
    const EPS: f64 = 1e-3;
    (-EPS..=1.0 + EPS).contains(&s) && (-EPS..=1.0 + EPS).contains(&t)
}

fn is_upright(corners: &[Point; 4]) -> bool {
    let ux = corners[1].x - corners[0].x;
    let uy = corners[1].y - corners[0].y;
    let vx = corners[3].x - corners[0].x;
    let vy = corners[3].y - corners[0].y;
    ux > 0.0 && vy > 0.0 && uy.abs() <= 1e-3 * ux && vx.abs() <= 1e-3 * vy
}

fn quad_area(corners: &[Point; 4]) -> f64 {
    let ux = (corners[1].x - corners[0].x) as f64;
    let uy = (corners[1].y - corners[0].y) as f64;
    let vx = (corners[3].x - corners[0].x) as f64;
    let vy = (corners[3].y - corners[0].y) as f64;
    (ux * vy - uy * vx).abs()
}

struct Stop;

const MAX_CALLS: u64 = 2_000_000;

struct Collect<'s> {
    page: usize,
    user_unit: f64,
    page_rect: KRect,
    clips: Vec<KRect>,
    calls: u64,
    inline: usize,
    seen: HashSet<String>,
    out: PageImages,
    collect_hits: bool,
    hits: Vec<PageImageHit>,
    extract: Option<ExtractMode>,
    already: &'s Mutex<HashSet<String>>,
    /// Extract only this image's pixels (`figure_image_within`, `extract_image`): the others are
    /// listed, not decoded.
    only: Option<String>,
    /// Skip pixel decoding for decoded images above this pixel count (standalone JPEG/JP2 are
    /// never decoded so they ignore this cap).
    max_pixels: Option<u64>,
}

/// The kind of standalone file an image's stored bytes are (its filters alone: JPEG, JPEG 2000),
/// handed back as stored rather than decoded.
fn stored_file(filters: &[String]) -> Option<&'static str> {
    match filters.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["DCTDecode"] | ["DCT"] => Some("jpg"),
        ["JPXDecode"] => Some("jp2"),
        _ => None,
    }
}

impl Collect<'_> {
    fn charge(&mut self) {
        self.calls += 1;
        if self.calls > MAX_CALLS {
            std::panic::resume_unwind(Box::new(Stop));
        }
    }
}

fn names_of(o: Option<Object<'_>>) -> Vec<String> {
    match o {
        Some(Object::Name(n)) => vec![String::from_utf8_lossy(&n).into_owned()],
        Some(Object::Array(a)) => a.iter::<hayro_interpret::hayro_syntax::object::Name<'_>>().map(|n| String::from_utf8_lossy(&n).into_owned()).collect(),
        _ => vec![],
    }
}

fn color_space(d: &Dict<'_>) -> Option<String> {
    if d.get::<bool>(b"ImageMask").unwrap_or(false) {
        return Some("stencil".into());
    }
    match d.get::<Object<'_>>(b"ColorSpace")? {
        Object::Name(n) => Some(String::from_utf8_lossy(&n).into_owned()),
        Object::Array(a) => {
            let mut it = a.iter::<Object<'_>>();
            let head = match it.next()? {
                Object::Name(n) => String::from_utf8_lossy(&n).into_owned(),
                _ => return None,
            };
            Some(match (head.as_str(), it.next()) {
                ("ICCBased", Some(Object::Stream(s))) => format!("ICCBased({})", s.dict().get::<i32>(b"N").unwrap_or(0)),
                ("Indexed", Some(Object::Name(b))) => format!("Indexed({})", String::from_utf8_lossy(&b)),
                ("Indexed", Some(Object::Array(b))) => format!("Indexed({})", b.iter::<hayro_interpret::hayro_syntax::object::Name<'_>>().next().map(|n| String::from_utf8_lossy(&n).into_owned()).unwrap_or_default()),
                _ => head,
            })
        }
        _ => None,
    }
}

fn info_of(id: &str, s: &Stream<'_>, w: u32, h: u32, stencil: bool, inline: bool) -> ImageInfo {
    let d = s.dict();
    ImageInfo {
        id: id.to_string(),
        width: d.get::<i32>(b"Width").map(|v| v.max(0) as u32).unwrap_or(w),
        height: d.get::<i32>(b"Height").map(|v| v.max(0) as u32).unwrap_or(h),
        bits_per_component: d.get::<i32>(b"BitsPerComponent"),
        color_space: color_space(d),
        filters: names_of(d.get::<Object<'_>>(b"Filter")),
        encoded_bytes: s.raw_data().len(),
        stencil,
        masked: d.contains_key(b"SMask") || d.contains_key(b"Mask"),
        inline,
    }
}

fn pt(t: Affine, x: f64, y: f64) -> Point {
    let q = t * kurbo::Point::new(x, y);
    Point::new(q.x as f32, q.y as f32)
}

fn luma_to(alpha: &LumaData, w: u32, h: u32) -> Vec<u8> {
    if alpha.width == w && alpha.height == h {
        return alpha.data.clone();
    }
    let mut out = Vec::with_capacity((w * h) as usize);
    for y in 0..h {
        let sy = (y as u64 * alpha.height as u64 / h.max(1) as u64) as u32;
        for x in 0..w {
            let sx = (x as u64 * alpha.width as u64 / w.max(1) as u64) as u32;
            out.push(alpha.data.get((sy * alpha.width + sx) as usize).copied().unwrap_or(255));
        }
    }
    out
}

fn raw_pixels(img: ImageData, alpha: Option<LumaData>) -> PixelData {
    let (w, h) = (img.width(), img.height());
    let alpha = alpha.map(|a| luma_to(&a, w, h)).filter(|a| a.iter().any(|&v| v != 255));
    match (img, alpha) {
        (ImageData::Rgb(d), None) => PixelData::Raw { width: w, height: h, channels: 3, data: d.data },
        (ImageData::Luma(d), None) => PixelData::Raw { width: w, height: h, channels: 1, data: d.data },
        (ImageData::Rgb(d), Some(a)) => {
            let mut out = Vec::with_capacity((w * h * 4) as usize);
            for (px, a) in d.data.as_chunks::<3>().0.iter().zip(a) {
                out.extend_from_slice(&[px[0], px[1], px[2], a]);
            }
            PixelData::Raw { width: w, height: h, channels: 4, data: out }
        }
        (ImageData::Luma(d), Some(a)) => {
            let mut out = Vec::with_capacity((w * h * 2) as usize);
            for (g, a) in d.data.iter().zip(a) {
                out.extend_from_slice(&[*g, a]);
            }
            PixelData::Raw { width: w, height: h, channels: 2, data: out }
        }
    }
}

impl<'a> Device<'a> for Collect<'_> {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {
        self.charge();
    }
    fn push_clip_path(&mut self, clip: &ClipPath) {
        if self.collect_hits {
            let b = kurbo::Shape::bounding_box(&clip.path);
            let inside = self.clips.last().map_or(b, |c| c.intersect(b));
            self.clips.push(inside);
        }
    }
    fn push_clip_rect(&mut self, rect: &KRect) {
        if self.collect_hits {
            let inside = self.clips.last().map_or(*rect, |c| c.intersect(*rect));
            self.clips.push(inside);
        }
    }
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
    fn draw_glyph_run(&mut self, _: &GlyphRun<'_, 'a>, _: DrawProps<'a>, _: &DrawMode) {
        self.charge();
    }
    fn draw_image(&mut self, image: Image<'a, '_>, props: ImageDrawProps<'a>) {
        self.charge();
        let (w, h) = (image.width(), image.height());
        let (stream, stencil) = match &image {
            Image::Raster(r) => (r.stream().clone(), false),
            Image::Stencil(s) => (s.stream().clone(), true),
        };
        let oid = stream.obj_id();
        let inline = oid.obj_number == 0;
        let id = if inline {
            self.inline += 1;
            format!("inline-p{}-{}", self.page + 1, self.inline)
        } else {
            id_str(oid)
        };
        let t = props.transform;
        let corners = [pt(t, 0.0, 0.0), pt(t, w as f64, 0.0), pt(t, w as f64, h as f64), pt(t, 0.0, h as f64)];
        let mut bbox = reader_core::Rect::EMPTY;
        for c in corners {
            bbox.add_point(c);
        }
        let scales = image_pixels_per_unit(t);
        let dpis = image_dpi(t, self.user_unit);
        let has_area = transform_has_area(t);
        let min_dpi = if has_area { dpis[0].min(dpis[1]) } else { 0.0 };
        let placement = ImagePlacement {
            page: self.page + 1,
            image: id.clone(),
            bbox: crate::util::rect4(bbox),
            quad: corners.map(|p| [r2(p.x as f64), r2(p.y as f64)]),
            dpi: dpis.map(|d| round_dpi(d) as f32),
            has_area,
            min_dpi,
        };
        self.out.placements.push(placement.clone());
        let first = self.seen.insert(id.clone());
        let info = if first {
            Some(info_of(&id, &stream, w, h, stencil, inline))
        } else {
            None
        };
        if self.collect_hits && quad_area(&corners) > 1e-4 {
            let unclipped = KRect::new(bbox.x0 as f64, bbox.y0 as f64, bbox.x1 as f64, bbox.y1 as f64);
            let visible = self.clips.last().map_or(unclipped, |c| unclipped.intersect(*c)).intersect(self.page_rect);
            let vw = visible.width().max(0.0);
            let vh = visible.height().max(0.0);
            if vw > 0.0 && vh > 0.0 {
                let unclipped_area = unclipped.width().max(0.0) * unclipped.height().max(0.0);
                let clipped = unclipped_area > 0.0 && (vw * vh) < 0.95 * unclipped_area;
                let hit_info = info
                    .clone()
                    .or_else(|| self.out.images.iter().find(|i| i.id == id).cloned())
                    .unwrap_or_else(|| info_of(&id, &stream, w, h, stencil, inline));
                let ordinal = self.hits.len() + 1;
                self.hits.push(PageImageHit {
                    page: self.page,
                    ordinal,
                    info: hit_info,
                    placement,
                    pixels_per_unit: scales[0].max(scales[1]) as f32,
                    visible_bbox: [visible.x0 as f32, visible.y0 as f32, visible.x1 as f32, visible.y1 as f32],
                    clipped,
                    upright: is_upright(&corners),
                });
            }
        }
        let Some(info) = info else {
            return;
        };
        let Some(mode) = self.extract.filter(|_| self.only.as_ref().is_none_or(|o| *o == id)) else {
            self.out.images.push(info);
            return;
        };
        if !inline && !self.already.lock().unwrap().insert(id.clone()) {
            self.out.images.push(info);
            return;
        }
        let stored = stored_file(&info.filters);
        let mut px = None;
        if mode == ExtractMode::Original
            && let Some(ext) = stored
        {
            px = Some(PixelData::Encoded { bytes: stream.raw_data().into_owned(), ext });
        }
        let over_cap = self.max_pixels.is_some_and(|max| u64::from(info.width.max(w)) * u64::from(info.height.max(h)) > max);
        if px.is_none() && !over_cap {
            match &image {
                Image::Raster(r) => r.with_rgba(|img, alpha| px = Some(raw_pixels(img, alpha)), None),
                Image::Stencil(s) => s.with_stencil(
                    |mask, _| {
                        // Painted where the mask is set: black on transparent.
                        let data = mask.data.iter().flat_map(|&a| [0u8, a]).collect();
                        px = Some(PixelData::Raw { width: mask.width, height: mask.height, channels: 2, data });
                    },
                    None,
                ),
            }
        }
        self.out.images.push(info);
        if let Some(px) = px {
            self.out.pixels.push((id, px));
        }
    }
    fn pop_clip(&mut self) {
        if self.collect_hits {
            self.clips.pop();
        }
    }
    fn pop_transparency_group(&mut self) {}
}

const PROBE_MAX_DEPTH: u32 = 50;
const PROBE_BUDGET: usize = 50_000;

/// Whether `page` can draw an image at all, without interpreting its content. A page with no
/// image XObject in its reachable resources or forms, no inline-image `BI` operator in any
/// stream it can run, and no image annotation appearance or movie poster cannot produce an
/// image placement. Anything uncertain counts as possibly drawing and keeps the full
/// interpreter path: streams that fail to decode might hold one, and deep or huge resource
/// graphs give up rather than risk missing one.
fn page_may_draw_images(page: &Page<'_>) -> bool {
    let mut probe = ImageProbe::new();
    if probe.resources_may_draw(page.resources(), 0) {
        return true;
    }
    if let Some(bytes) = page.page_stream()
        && content_may_have_inline_image(bytes)
    {
        return true;
    }
    if let Some(annots) = page.raw().get::<Array<'_>>(b"Annots") {
        for item in annots.raw_iter() {
            let annot = match item {
                hayro_interpret::hayro_syntax::object::MaybeRef::Ref(r) => match annots.resolve_ref(r) {
                    Some(Object::Dict(d)) => d,
                    _ => continue,
                },
                hayro_interpret::hayro_syntax::object::MaybeRef::NotRef(Object::Dict(d)) => d,
                _ => continue,
            };
            if probe.annotation_may_draw(&annot, 0) {
                return true;
            }
        }
    }
    false
}

fn content_may_have_inline_image(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    if !bytes.contains(&b'#') {
        return has_bi_token(bytes);
    }
    // A '#' can escape a letter of an operator name (`B#49` is `BI`), so let the content parser
    // decide on the rare streams that use one.
    let mut ops = TypedIter::new(bytes);
    while let Some(op) = ops.next() {
        if matches!(op, TypedInstruction::InlineImage(_)) {
            return true;
        }
    }
    false
}

fn has_bi_token(b: &[u8]) -> bool {
    let boundary = |c: u8| matches!(c, b'\0' | b'\t' | b'\n' | b'\x0c' | b'\r' | b' ' | b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%');
    (0..b.len().saturating_sub(1)).any(|i| {
        b[i] == b'B'
            && b[i + 1] == b'I'
            && (i == 0 || boundary(b[i - 1]) || matches!(b[i - 1], b'-' | b'.') || b[..i].ends_with(b"endstream"))
            && (i + 2 == b.len() || boundary(b[i + 2]))
    })
}

struct ImageProbe {
    seen: HashSet<(ObjectIdentifier, usize)>,
    budget: usize,
}

impl ImageProbe {
    fn new() -> Self {
        Self { seen: HashSet::new(), budget: PROBE_BUDGET }
    }

    fn spend(&mut self, depth: u32) -> bool {
        if depth > PROBE_MAX_DEPTH || self.budget == 0 {
            return false;
        }
        self.budget -= 1;
        true
    }

    fn resources_may_draw<'a>(&mut self, res: &Resources<'a>, depth: u32) -> bool {
        if !self.spend(depth) {
            return true;
        }
        // Only a Form or Image XObject can reach `draw_image`. Tiled patterns are painted from
        // `draw_path`, Type 3 glyph programs from `draw_glyph_run`, and soft masks from
        // `push_transparency_group`, all no-ops in `Collect`; probing fonts, patterns and
        // ExtGState would only keep pages on the full interpreter path for images never drawn.
        for (k, _) in res.x_objects.entries() {
            if !self.spend(depth) {
                return true;
            }
            let Some(s) = res.x_objects.get::<Stream<'_>>(&k) else { continue };
            let subtype = name(s.dict(), b"Subtype");
            if subtype.as_deref() == Some("Image") {
                return true;
            }
            if subtype.as_deref() == Some("Form") && self.stream_may_draw(&s, depth + 1) {
                return true;
            }
        }
        false
    }

    fn stream_may_draw<'a>(&mut self, s: &Stream<'a>, depth: u32) -> bool {
        let id = s.obj_id();
        if id.obj_number != 0
            && !s.dict().is_empty()
            && !self.seen.insert((id, s.dict().data().as_ptr() as usize))
        {
            return false;
        }
        if !self.spend(depth) {
            return true;
        }
        if let Some(r) = s.dict().get::<Dict<'_>>(b"Resources")
            && self.resources_may_draw(&Resources::new(r), depth + 1)
        {
            return true;
        }
        match s.decoded_data() {
            Ok(bytes) => content_may_have_inline_image(bytes.as_ref()),
            Err(_) => true,
        }
    }

    fn annotation_may_draw<'a>(&mut self, a: &Dict<'a>, depth: u32) -> bool {
        if !self.spend(depth) {
            return true;
        }
        if let Some(ap) = a.get::<Dict<'_>>(b"AP") {
            match ap.get::<Object<'_>>(b"N") {
                Some(Object::Stream(s)) => {
                    if name(s.dict(), b"Subtype").as_deref() == Some("Image") || self.stream_may_draw(&s, depth + 1) {
                        return true;
                    }
                }
                Some(Object::Dict(states)) => {
                    for (k, _) in states.entries() {
                        if !self.spend(depth) {
                            return true;
                        }
                        let Some(s) = states.get::<Stream<'_>>(&k) else { continue };
                        if name(s.dict(), b"Subtype").as_deref() == Some("Image") || self.stream_may_draw(&s, depth + 1) {
                            return true;
                        }
                    }
                }
                _ => {}
            }
            return false;
        }
        // Without /AP, a Movie annotation's /Poster stream is drawn as an image.
        if name(a, b"Subtype").as_deref() == Some("Movie")
            && let Some(movie) = a.get::<Dict<'_>>(b"Movie")
            && matches!(movie.get::<Object<'_>>(b"Poster"), Some(Object::Stream(_)))
        {
            return true;
        }
        false
    }
}

impl Inspector {
    /// The image a figure is, when it's exactly one: the one image drawn over `rect` (`[x0, y0,
    /// x1, y1]` in page space) on `page`, covering nine tenths of it and lying mostly inside it,
    /// with its pixels as stored when they're a standalone file (JPEG, JPEG 2000), else decoded.
    /// None for a figure that's drawn, or two images, or part of a bigger one: a viewer saves
    /// the image itself, or else the region rendered.
    pub fn figure_image(&self, page: usize, rect: [f32; 4]) -> Result<Option<(ImageInfo, PixelData)>> {
        self.figure_image_within(page, rect, None)
    }

    /// [`Self::figure_image`], but None for an image that would be decoded (not a JPEG or JPEG 2000
    /// as stored) and has more than `max_pixels`: told from its size before it's decoded, so a
    /// phone renders the figure's region instead of holding the whole image (a 24-megapixel image
    /// stored decoded peaked at 300 MB, made into a PNG). Only the figure's own image is decoded.
    pub fn figure_image_within(&self, page: usize, rect: [f32; 4], max_pixels: Option<u64>) -> Result<Option<(ImageInfo, PixelData)>> {
        let area = |b: [f32; 4]| (b[2] - b[0]).max(0.0) * (b[3] - b[1]).max(0.0);
        let common = |a: [f32; 4], b: [f32; 4]| area([a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])]);
        let none = Mutex::new(HashSet::new());
        let drawn = self.page_images(page, None, &none)?;
        let over: Vec<&ImagePlacement> = drawn.placements.iter().filter(|p| common(p.bbox, rect) > 0.05 * area(rect)).collect();
        let [p] = over.as_slice() else { return Ok(None) };
        if common(p.bbox, rect) < 0.9 * area(rect) || common(p.bbox, rect) < 0.6 * area(p.bbox) {
            return Ok(None);
        }
        let (id, info) = (p.image.clone(), drawn.images.iter().find(|i| i.id == p.image).cloned());
        if let (Some(max), Some(i)) = (max_pixels, &info)
            && stored_file(&i.filters).is_none()
            && u64::from(i.width) * u64::from(i.height) > max
        {
            return Ok(None);
        }
        let mut got = self.images_of(page, Some(ExtractMode::Original), &none, Some(id.clone()), max_pixels)?;
        let px = got.pixels.iter().position(|(i, _)| *i == id).map(|k| got.pixels.swap_remove(k).1);
        Ok(info.zip(px))
    }

    /// All visible image placements on `page` (0-based) in drawing order, without decoding pixels,
    /// for hit-testing pointer coordinates against page images.
    pub fn page_image_hits(&self, page: usize) -> Result<Vec<PageImageHit>> {
        let none = Mutex::new(HashSet::new());
        Ok(self.collect_page(page, None, &none, None, None, true)?.1)
    }

    /// The topmost visible image drawn at page-space `point` on `page` (0-based), without
    /// decoding pixels.
    pub fn image_at(&self, page: usize, point: [f32; 2]) -> Result<Option<PageImageHit>> {
        let hits = self.page_image_hits(page)?;
        Ok(hit_in(&hits, point).cloned())
    }

    /// Extract the pixels of one image (`image_id`, from `PageImageHit::info.id`) on `page`
    /// (0-based) in `mode`, skipping pixel decoding when `max_pixels` is exceeded.
    pub fn extract_image(&self, page: usize, image_id: &str, mode: ExtractMode, max_pixels: Option<u64>) -> Result<Option<(ImageInfo, PixelData)>> {
        let none = Mutex::new(HashSet::new());
        let mut got = self.images_of(page, Some(mode), &none, Some(image_id.to_string()), max_pixels)?;
        let info = got.images.into_iter().find(|i| i.id == image_id);
        let px = got.pixels.iter().position(|(i, _)| i == image_id).map(|k| got.pixels.swap_remove(k).1);
        Ok(info.zip(px))
    }

    /// The images `page` (0-based) draws, by interpreting its content. With `extract`, also
    /// their pixels, except for ids already in `already` (shared across pages so an image
    /// repeated on every page is decoded once; ids decoded here are added).
    pub fn page_images(&self, page: usize, extract: Option<ExtractMode>, already: &Mutex<HashSet<String>>) -> Result<PageImages> {
        self.images_of(page, extract, already, None, None)
    }

    /// [`Self::page_images`], extracting only image `only`'s pixels when it's given.
    fn images_of(&self, page: usize, extract: Option<ExtractMode>, already: &Mutex<HashSet<String>>, only: Option<String>, max_pixels: Option<u64>) -> Result<PageImages> {
        Ok(self.collect_page(page, extract, already, only, max_pixels, false)?.0)
    }

    fn collect_page(
        &self,
        page: usize,
        extract: Option<ExtractMode>,
        already: &Mutex<HashSet<String>>,
        only: Option<String>,
        max_pixels: Option<u64>,
        collect_hits: bool,
    ) -> Result<(PageImages, Vec<PageImageHit>)> {
        let p = self.page(page)?;
        if !page_may_draw_images(p) {
            return Ok((PageImages { placements: vec![], images: vec![], pixels: vec![] }, vec![]));
        }
        let (w, h) = p.render_dimensions();
        let page_rect = KRect::new(0.0, 0.0, w as f64, h as f64);
        let cache = InterpreterCache::new();
        let mut settings = InterpreterSettings::default();
        if let Some(vis) = &self.ocg_visibility {
            settings.ocg_visibility = Some(vis.clone());
        }
        let mut ctx = Context::new(page_transform(p), page_rect, &cache, p.xref(), settings);
        let mut dev = Collect {
            page,
            user_unit: page_user_unit(p),
            page_rect,
            clips: Vec::new(),
            calls: 0,
            inline: 0,
            seen: HashSet::new(),
            out: PageImages { placements: vec![], images: vec![], pixels: vec![] },
            collect_hits,
            hits: Vec::new(),
            extract,
            already,
            only,
            max_pixels,
        };
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| interpret_page(p, &mut ctx, &mut dev))) {
            Ok(()) => {}
            Err(e) if e.is::<Stop>() => {}
            Err(_) => return Err(Error::new(ErrorKind::Render, format!("interpreting page {} failed", page + 1))),
        }
        Ok((dev.out, dev.hits))
    }

    /// Distinct image objects in the resources of `pages`, without interpreting content (fast;
    /// no placements, and images a page lists but never draws are included).
    pub fn image_objects(&self, pages: &[usize]) -> Vec<(ImageInfo, Vec<usize>)> {
        let mut out: Vec<(ImageInfo, Vec<usize>)> = Vec::new();
        let mut index = std::collections::HashMap::new();
        for (i, &pg) in pages.iter().enumerate() {
            self.relax(i);
            let mut ids = Vec::new();
            self.walk_page(pg, &mut |r| {
                if let super::resources::Res::Image(id) = r {
                    ids.push(id);
                }
            });
            for id in ids {
                let slot = match index.get(&id) {
                    Some(&i) => i,
                    None => {
                        let Some(s) = self.pdf.xref().get::<Stream<'_>>(id) else { continue };
                        let stencil = s.dict().get::<bool>(b"ImageMask").unwrap_or(false);
                        out.push((info_of(&id_str(id), &s, 0, 0, stencil, false), vec![]));
                        index.insert(id, out.len() - 1);
                        out.len() - 1
                    }
                };
                if !out[slot].1.contains(&(pg + 1)) {
                    out[slot].1.push(pg + 1);
                }
            }
        }
        out
    }
}
