use super::content::affine_of;
use super::resources::dict_matrix;
use super::{RedactImage, RedactReport, group_areas};
use crate::edit::content::{Operation, parse_complete};
use crate::edit::{EditDoc, PageGeom};
use crate::pdf::{Data, Dict, Obj, Ref, StreamObj};
use kurbo::{Affine, Point};
use reader_core::{Error, Result};
use std::collections::{HashMap, HashSet};

/// An image XObject's pixel corners (TL, TR, BR, BL) under `ctm` (unit square `[0, 1]^2`).
pub(super) fn ctm_quad(ctm: Affine) -> [[f64; 2]; 4] {
    [(0.0, 1.0), (1.0, 1.0), (1.0, 0.0), (0.0, 0.0)].map(|(u, v)| {
        let p = ctm * Point::new(u, v);
        [p.x, p.y]
    })
}

/// Borrowed decoded pixels and placement quad for painting an image (or soft mask) without
/// redundant cloning of the decoded buffer.
pub(super) struct ImagePixels<'a> {
    pub(super) image: Ref,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) channels: u8,
    pub(super) data: &'a [u8],
    pub(super) quad: [[f64; 2]; 4],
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
pub(super) fn build_redacted_image(d: &mut EditDoc, img: &ImagePixels<'_>, areas: &[[f64; 4]], report: &mut RedactReport) -> Option<StreamObj> {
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

pub(super) type ImageQuad = [[f64; 2]; 4];
pub(super) type PlacementAreas<'a> = (ImageQuad, &'a [[f64; 4]]);

/// Accumulative fallback builder: paint every `(quad, areas)` pair onto a single pixel buffer and
/// a single `/SMask` stream when an image XObject could not be rewritten via `Do` (e.g. malformed
/// content stream), so multiple pages or multiple placements sharing one `Ref` never revert each
/// other.
pub(super) fn build_redacted_image_multi(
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
            && let Some(r) = d.resolve_ref(raw)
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
                    let g_ref = self.d.resolve_ref(raw_g);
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
                            if let Some(r) = self.d.resolve_ref(raw) {
                                self.live_refs.insert(r);
                                if r.is_new() {
                                    self.new_placements.push((r, ctm_quad(self.to_page * ctm)));
                                }
                            }
                        }
                        Some(b"Form") => {
                            let form_ref = self.d.resolve_ref(raw);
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
        let fresh = match self.d.resolve_ref(raw) {
            Some(r) => self.scanned_res.insert(r),
            None => true,
        };
        if fresh {
            self.scan_resources(res);
        }
    }

    /// Queue a raw `/Resources` dictionary unless its indirect ref was already scanned or queued.
    fn queue_resources(&mut self, raw: &Obj, queue: &mut Vec<Dict>) {
        let fresh = match self.d.resolve_ref(raw) {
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
                    let r = self.d.resolve_ref(v);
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
                if self.d.resolve_ref(v).is_some_and(|r| !self.visited_res.insert(r)) {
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
                if self.d.resolve_ref(v).is_some_and(|r| !self.visited_res.insert(r)) {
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
                if self.d.resolve_ref(v).is_some_and(|r| !self.visited_res.insert(r)) {
                    continue;
                }
                if let Obj::Dict(eg) = self.d.resolve(v)
                    && let Some(sm) = self.d.dget(&eg, b"SMask").and_then(|o| o.as_dict().cloned())
                    && let Some(raw_g) = sm.get(b"G").cloned()
                {
                    let fresh_g = match self.d.resolve_ref(&raw_g) {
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
/// [`crate::edit::Op::Redact`] to paint their pixels over. They're found in each page's own file and placed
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
