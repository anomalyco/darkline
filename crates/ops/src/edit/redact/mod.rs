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

mod actions;
mod annots;
mod content;
mod forms;
mod hidden;
mod images;
mod resources;

pub(crate) use content::{FontInfo, font_info};
pub use hidden::hidden;
pub use images::images_under;
pub(crate) use resources::retire_xobject;

use super::content::{encode, parse_complete};
use super::images::fmt;
use super::stamp::{add_content, new_stream};
use super::{EditDoc, PageGeom, rect_of};
use crate::pdf::{Dict, Obj, Ref};
use actions::sweep_actions;
use annots::{AnnotKinds, RemovedInline, appearance_ops, purge_and_record, record_inline_family};
use content::{Ctx, fill_rasters, padded_box, rewrite};
use forms::scrub_form;
use hidden::{media_note, remove_hidden_media, remove_hidden_text, scrub_structure};
use images::{PlacementAreas, build_redacted_image_multi};
use kurbo::{Affine, Point};
use reader_core::{Error, ErrorKind, Result};
use resources::{Retired, canonical_res_val, prune_resources, ref_reachable_from_page, retire};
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

/// Lower case, whitespace runs as one space: how redacted text is matched elsewhere.
pub(super) fn norm(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

pub(super) fn holds(text: &str, terms: &[String]) -> bool {
    let t = norm(text);
    terms.iter().any(|x| !x.is_empty() && t.contains(x.as_str()))
}

/// Keys of alternate text: what a reader or a search uses in place of the content.
pub(super) const ALT: [&[u8]; 3] = [b"ActualText", b"Alt", b"E"];

/// Whether `d` has alternate text holding a term.
pub(super) fn alt_holds(d: &Dict, terms: &[String]) -> bool {
    ALT.iter().any(|k| matches!(d.get(k), Some(Obj::Str(s)) if holds(&crate::util::decode_text(s), terms)))
}

/// Remove `d`'s alternate texts; how many there were.
pub(super) fn strip_alt(d: &mut Dict) -> usize {
    ALT.iter().filter(|k| d.remove(k).is_some()).count()
}

/// Group `areas` by 0-based page index, preserving first-seen page order and skipping empty pages.
pub(super) fn group_areas(areas: &[(usize, Vec<[f64; 4]>)]) -> Vec<(usize, Vec<[f64; 4]>)> {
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
    let mut gone: HashSet<Ref> = HashSet::new();
    let mut removed_inline = RemovedInline::default();
    // Every annotation an area took, by object: a malformed file can list one on two pages, and
    // the same video must not survive on the other page.
    let mut removed: HashSet<Ref> = HashSet::new();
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
                    if let Some(r) = d.resolve_ref(&a) {
                        removed.insert(r);
                        if d.dict_is_name(&ad, b"Subtype", b"Widget") {
                            gone.insert(r);
                        }
                    } else {
                        record_inline_family(d, &ad, &mut kinds, &mut removed);
                        removed_inline.record(d, &ad);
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
            let (own, dropped) = prune_resources(d, &res, &ops, &added, &appearance);
            pd.set("Resources", Obj::Dict(own));
            d.set(pid, Obj::Dict(pd.clone()));
            for (cat, name, val) in dropped {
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
    if !removed.is_empty() || !removed_inline.widgets.is_empty() || !removed_inline.movies.is_empty() {
        if !removed.is_empty() {
            report.annotations_removed += purge_and_record(d, &mut removed, &mut removed_inline)?;
            for &r in &removed {
                if d.key_is_name(r, b"Subtype", b"Widget") {
                    gone.insert(r);
                }
            }
        }
        report.actions_removed = sweep_actions(d, &removed, &removed_inline);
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
    scrub_form(d, &gone, &removed_inline, &terms, &mut report);
    scrub_structure(d, &lost, &terms, &mut report);
    if remove_hidden {
        // Remove hidden media before blotting annotation text so `sweep_actions` sees the
        // original `/T` titles on removed Movie/Widget annotations.
        remove_hidden_media(d, &terms, &mut report)?;
        if !report.hidden.is_empty() {
            remove_hidden_text(d, &terms, &report.hidden)?;
        }
        report.hidden.iter_mut().for_each(|h| h.removed = true);
    }
    Ok(report)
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
