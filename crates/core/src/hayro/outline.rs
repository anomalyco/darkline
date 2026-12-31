//! Outline (bookmarks), links within the document, and destinations.

use super::strings::{decode_text_lines, decode_text_raw, decode_text_string, pdf_date};
use crate::DestPlace;
use crate::gotor::{FileSpec, RemoteDest};
use crate::layers::{LayerId, OcgStateOp, SetOcgStateAction};
use crate::outline::{LinkTarget, OutlineItem, PageAnnot, PageLink};
use hayro_interpret::OcgVisibility;
use hayro_interpret::util::TransformExt;
use hayro_interpret::hayro_syntax::Pdf;
use hayro_interpret::hayro_syntax::object::{Array, Dict, MaybeRef, Name, Object, ObjectIdentifier, ObjRef, String as PdfString};
use std::collections::{HashMap, HashSet};

const MAX_ITEMS: usize = 20_000;
/// A `/JS` string or stream read for a link or widget action: past this, the action is not run.
const MAX_JS_BYTES: usize = 256 * 1024;

struct Ctx<'a> {
    pdf: &'a Pdf,
    root: Dict<'a>,
    pages: &'a PageRefs,
    /// Pages found from their own objects (`page_index`), before every page's is known.
    found: std::cell::RefCell<HashMap<ObjRef, Option<usize>>>,
    seen: HashSet<ObjRef>,
    count: usize,
    /// Name tree nodes read this pass.
    nodes: std::cell::RefCell<HashMap<ObjRef, std::rc::Rc<Node<'a>>>>,
}

/// Each page's object and number, for resolving destinations, kept with the document: every
/// page's once something needs them all (the outline), or once finding pages one at a time has
/// read as many page tree entries as there are pages. A link's page is counted from its siblings,
/// so a pass over the links of PostgreSQL's manual (3,120 pages under one node) read that node's
/// kids for each link's target: a third of reading its pages for an export.
#[derive(Default)]
pub(crate) struct PageRefs {
    all: std::sync::OnceLock<HashMap<ObjRef, usize>>,
    /// Page tree entries read so far finding pages one at a time.
    read: std::sync::atomic::AtomicUsize,
}

impl PageRefs {
    /// Every page's object and number, read the first time.
    fn all(&self, pdf: &Pdf) -> &HashMap<ObjRef, usize> {
        self.all.get_or_init(|| pdf.pages().iter().enumerate().filter_map(|(i, p)| p.raw().obj_id().map(|id| (ObjRef::from(id), i))).collect())
    }

    /// The number of the page whose object is `r`.
    fn find(&self, pdf: &Pdf, r: ObjRef) -> Option<usize> {
        use std::sync::atomic::Ordering::Relaxed;
        if self.all.get().is_none() && self.read.load(Relaxed) <= pdf.pages().len() {
            let mut read = 0;
            let found = page_index(pdf, r, &mut read);
            self.read.fetch_add(read, Relaxed);
            if found.is_some() {
                return found;
            }
        }
        self.all(pdf).get(&r).copied()
    }
}

/// The number of the page whose object is `r`, read up its tree: the pages under each earlier kid
/// of each node above it (`/Count`, or 1 for a page). Checked against the page found at that number
/// (a tree whose counts lie gives None, and `PageRefs::find` reads every page instead). A link's target
/// costs a few nodes, not the whole tree (the Arm manual's 17,150 pages took 130 ms: its first page
/// of contents waited on them). `read` counts the entries read.
fn page_index(pdf: &Pdf, r: ObjRef, read: &mut usize) -> Option<usize> {
    let xref = pdf.xref();
    let (mut child, mut dict, mut index) = (r, xref.get::<Dict<'_>>(r.into())?, 0usize);
    for _ in 0..64 {
        let Some(MaybeRef::Ref(up)) = dict.get_raw::<Dict<'_>>(b"Parent") else {
            let page = pdf.pages().get(index)?;
            return (page.raw().obj_id().map(ObjRef::from) == Some(r)).then_some(index);
        };
        let parent = xref.get::<Dict<'_>>(up.into())?;
        let mut kids = parent.get::<Array<'_>>(b"Kids")?.raw_iter();
        loop {
            *read += 1;
            let size = match kids.next()? {
                MaybeRef::Ref(k) if k == child => break,
                MaybeRef::Ref(k) => xref.get::<Dict<'_>>(k.into()).map(|d| pages_under(&d)),
                MaybeRef::NotRef(Object::Dict(d)) => Some(pages_under(&d)),
                MaybeRef::NotRef(_) => Some(0),
            };
            index += size?;
        }
        (child, dict) = (up, parent);
    }
    None
}

/// How many pages a page-tree node holds: its `/Count`, or 1 for a page.
fn pages_under(d: &Dict<'_>) -> usize {
    match d.get::<Name<'_>>(b"Type").as_ref().map(|n| n.as_str()) {
        Some("Pages") => d.get::<i64>(b"Count").map_or(0, |c| c.max(0) as usize),
        _ => 1,
    }
}

fn context<'a>(pdf: &'a Pdf, pages: &'a PageRefs) -> Option<Ctx<'a>> {
    let xref = pdf.xref();
    let root = xref.get::<Dict<'_>>(xref.root_id())?;
    Some(Ctx { pdf, root, pages, found: Default::default(), seen: HashSet::new(), count: 0, nodes: Default::default() })
}

impl Ctx<'_> {
    /// The number of the page whose object is `r`.
    fn page_of(&self, r: ObjRef) -> Option<usize> {
        *self.found.borrow_mut().entry(r).or_insert_with(|| self.pages.find(self.pdf, r))
    }
}

pub(crate) fn read(pdf: &Pdf, pages: &PageRefs) -> Vec<OutlineItem> {
    // An outline names pages all over the document.
    pages.all(pdf);
    let Some(mut ctx) = context(pdf, pages) else { return Vec::new() };
    let Some(outlines) = ctx.root.get::<Dict<'_>>(b"Outlines") else { return Vec::new() };
    children(&mut ctx, &outlines, 0)
}

/// Every dictionary entry in an `/Annots` array (indirect refs and direct dictionaries), skipping
/// nulls, dangling references and non-dictionaries instead of stopping early. Direct dictionaries
/// yield `None` for their ref so callers do not mistake the enclosing page's object id for the
/// annotation's own.
fn annot_dicts<'a>(pdf: &'a Pdf, annots: &Array<'a>) -> impl Iterator<Item = (Option<ObjRef>, Dict<'a>)> + 'a {
    annots.raw_iter().take(MAX_ITEMS).filter_map(|item| match item {
        MaybeRef::Ref(r) => pdf.xref().get::<Dict<'_>>(r.into()).map(|d| (Some(r), d)),
        MaybeRef::NotRef(Object::Dict(d)) => Some((None, d)),
        MaybeRef::NotRef(_) => None,
    })
}

/// Whether page `page` has annotations other than links, form fields and popups.
pub(crate) fn has_markup(pdf: &Pdf, page: usize) -> bool {
    let Some(p) = pdf.pages().get(page) else { return false };
    let Some(annots) = p.raw().get::<Array<'_>>(b"Annots") else { return false };
    annot_dicts(pdf, &annots).any(|(_, a)| {
        a.get::<Name<'_>>(b"Subtype").is_some_and(|s| !matches!(s.as_str(), "Link" | "Widget" | "Popup") && !crate::media::is_media_subtype(s.as_str()))
    })
}

/// Page `page`'s annotations a click could pick, bottom to top, in page space.
pub(crate) fn annots(pdf: &Pdf, page: usize, vis: &OcgVisibility) -> Vec<PageAnnot> {
    let Some(p) = pdf.pages().get(page) else { return Vec::new() };
    let Some(list) = p.raw().get::<Array<'_>>(b"Annots") else { return Vec::new() };
    let tr = p.initial_transform(true).to_kurbo();
    let bounds = |pts: &[(f64, f64)]| {
        let pts: Vec<kurbo::Point> = pts.iter().map(|&(x, y)| tr * kurbo::Point::new(x, y)).collect();
        let (xs, ys) = (pts.iter().map(|p| p.x as f32), pts.iter().map(|p| p.y as f32));
        [xs.clone().fold(f32::MAX, f32::min), ys.clone().fold(f32::MAX, f32::min), xs.fold(f32::MIN, f32::max), ys.fold(f32::MIN, f32::max)]
    };
    // Every entry counts for its place, whatever it is: the editor's list is the same array.
    let items: Vec<(usize, Option<ObjRef>, Dict<'_>)> = list
        .raw_iter()
        .take(MAX_ITEMS)
        .enumerate()
        .filter_map(|(index, item)| match item {
            MaybeRef::Ref(r) => pdf.xref().get::<Dict<'_>>(r.into()).map(|d| (index, Some(r), d)),
            MaybeRef::NotRef(Object::Dict(d)) => Some((index, None, d)),
            MaybeRef::NotRef(_) => None,
        })
        // A mark whose optional content is off draws nothing, so there is nothing to pick (its
        // true place in `/Annots` is kept: `index` counts every entry).
        .filter(|(_, _, annot)| shown_by_layers(annot, vis))
        .collect();
    // A reply names what it answers by object: its place in this list.
    let places: HashMap<ObjRef, usize> = items.iter().filter_map(|(i, r, _)| r.map(|r| (r, *i))).collect();
    let mut out = Vec::new();
    for (index, _, a) in items {
        let Some(subtype) = a.get::<Name<'_>>(b"Subtype").map(|s| s.as_str().to_string()) else { continue };
        let reply_to = a.get_ref(b"IRT").and_then(|r| places.get(&r).copied()).filter(|&i| i != index);
        // Hidden (annotation flag 2) draws nothing and takes no clicks; a reply is listed with what
        // it answers all the same (a review state is always hidden).
        if matches!(subtype.as_str(), "Link" | "Widget" | "Popup") || crate::media::is_media_subtype(&subtype) || (reply_to.is_none() && a.get::<i64>(b"F").is_some_and(|f| f & 2 != 0)) {
            continue;
        }
        let Some(r) = a.get::<Array<'_>>(b"Rect").map(|r| r.iter::<f64>().collect::<Vec<_>>()).filter(|r| r.len() == 4) else { continue };
        let rect = bounds(&[(r[0], r[1]), (r[2], r[1]), (r[0], r[3]), (r[2], r[3])]);
        let text = |k: &[u8]| a.get::<PdfString<'_>>(k).map(|s| decode_text_lines(s.as_bytes())).filter(|s| !s.is_empty());
        let color = a.get::<Array<'_>>(b"C").map(|c| c.iter::<f32>().map(|v| v.clamp(0.0, 1.0)).collect::<Vec<_>>()).and_then(|c| match c[..] {
            [g] => Some([g; 3]),
            [r, g, b] => Some([r, g, b]),
            [c, m, y, k] => Some([(1.0 - c) * (1.0 - k), (1.0 - m) * (1.0 - k), (1.0 - y) * (1.0 - k)]),
            _ => None,
        });
        let is_measurement = a.get::<Object<'_>>(b"ReaderMeasure").is_some_and(|o| !matches!(o, Object::Null(_)))
            || a.get::<Name<'_>>(b"IT").is_some_and(|n| matches!(n.as_str(), "LineDimension" | "PolyLineDimension" | "PolygonDimension" | "CountDimension"));
        let mut annot = PageAnnot {
            subtype,
            index,
            rect,
            lines: Vec::new(),
            // A stamp placed by the editor (reader-ops' edit/stamps.rs, its /ReaderStamp): its words
            // are for screen readers, not a comment on it (in /Contents when placed before they
            // went to /Subj).
            contents: text(b"Contents").filter(|_| a.get::<Dict<'_>>(b"ReaderStamp").is_none()),
            author: text(b"T"),
            modified: a.get::<PdfString<'_>>(b"M").and_then(|s| pdf_date(s.as_bytes())),
            color,
            reply_to,
            state: text(b"State"),
            is_measurement,
        };
        if annot.text_mark() {
            let q: Vec<f64> = a.get::<Array<'_>>(b"QuadPoints").map(|q| q.iter::<f64>().collect()).unwrap_or_default();
            annot.lines = q.as_chunks::<8>().0.iter().map(|c| bounds(&[(c[0], c[1]), (c[2], c[3]), (c[4], c[5]), (c[6], c[7])])).collect();
        }
        out.push(annot);
    }
    out
}

/// How many form fields' boxes (widget annotations) page `page` has.
pub(crate) fn form_fields(pdf: &Pdf, page: usize) -> usize {
    let Some(p) = pdf.pages().get(page) else { return 0 };
    let Some(annots) = p.raw().get::<Array<'_>>(b"Annots") else { return 0 };
    annot_dicts(pdf, &annots).filter(|(_, a)| a.get::<Name<'_>>(b"Subtype").is_some_and(|s| s.as_str() == "Widget")).count()
}

/// Page `page`'s links to places in the document and to URIs.
pub(crate) fn links(pdf: &Pdf, page: usize, pages: &PageRefs, vis: &OcgVisibility) -> Vec<PageLink> {
    let Some(p) = pdf.pages().get(page) else { return Vec::new() };
    let Some(annots) = p.raw().get::<Array<'_>>(b"Annots") else { return Vec::new() };
    let Some(ctx) = context(pdf, pages) else { return Vec::new() };
    let tr = p.initial_transform(true).to_kurbo();
    let mut out = Vec::new();
    for (r, a) in annot_dicts(pdf, &annots) {
        if a.get::<Name<'_>>(b"Subtype").is_none_or(|s| s.as_str() != "Link") || !shown_by_layers(&a, vis) {
            continue;
        }
        let action = a.get::<Dict<'_>>(b"A");
        // A link can carry a media action (a rendition on a text link, the media9 button's
        // RichMediaExecute behind a skipped script): a media target when it isn't navigation.
        let owner = r.map(|id| crate::media::ObjId::new(id.obj_number, id.gen_number.max(0) as u16));
        let media = crate::media::rendition::activation(pdf, &a, owner, &crate::media::rendition::Capabilities::default());
        // The action's own target (URI, GoTo, GoToR, Named, JavaScript), then what it chains to.
        // A media action is reported only when the link has no navigation target of its own.
        let mut decoded = Vec::new();
        if let Some(act) = &action {
            decode_chain(&ctx, act, &mut decoded);
        }
        let own = decoded.first().cloned();
        let mut next = if decoded.len() > 1 { decoded[1..].to_vec() } else { Vec::new() };
        // A 3D view, navigation action, media action, /Dest, or fallback /Next target.
        let dest = destination(&ctx, &a);
        let target = match (go_to_3d_view(&ctx, &a), own, media, dest) {
            (Some(view), _, _, _) => view,
            (None, Some(target), _, _) => target,
            (None, None, Some(action), _) => LinkTarget::Media(Box::new(action)),
            (None, None, None, Some(Dest { page: Some(page), top, .. })) => LinkTarget::Page { page, top },
            (None, None, None, _) if !next.is_empty() => next.remove(0),
            _ => continue,
        };
        let Some(r) = a.get::<Array<'_>>(b"Rect").map(|r| r.iter::<f64>().collect::<Vec<_>>()).filter(|r| r.len() == 4) else { continue };
        let pts = [(r[0], r[1]), (r[2], r[1]), (r[0], r[3]), (r[2], r[3])].map(|(x, y)| tr * kurbo::Point::new(x, y));
        let (xs, ys) = (pts.map(|p| p.x as f32), pts.map(|p| p.y as f32));
        let rect = [xs.iter().copied().fold(f32::MAX, f32::min), ys.iter().copied().fold(f32::MAX, f32::min), xs.iter().copied().fold(f32::MIN, f32::max), ys.iter().copied().fold(f32::MIN, f32::max)];
        // A place in the `/Next` chain has only its top.
        let place = match (&target, dest) {
            (LinkTarget::Page { page, top }, Some(d)) if d.page == Some(*page) && d.top == *top => d.place,
            _ => DestPlace::default(),
        };
        out.push(PageLink { rect, target, next, place });
    }
    out
}


/// The actions a form widget (a `/Subtype /Widget` annotation) carries: its `/A`, else its
/// `/AA /U`, then each `/Next` target in order, then a media action it names. A push button with
/// no script still acts through these (`SetOCGState`, `Sound`, `Named`, `GoTo`, `URI`, …).
pub(crate) fn widget_actions(pdf: &Pdf, page: usize, annot_obj: u32, pages: &PageRefs, vis: &OcgVisibility) -> Vec<LinkTarget> {
    let Some(p) = pdf.pages().get(page) else { return Vec::new() };
    let Some(annots) = p.raw().get::<Array<'_>>(b"Annots") else { return Vec::new() };
    let Some(ctx) = context(pdf, pages) else { return Vec::new() };
    for (r, a) in annot_dicts(pdf, &annots) {
        if r.map(|id| id.obj_number) != Some(annot_obj) {
            continue;
        }
        if a.get::<Name<'_>>(b"Subtype").is_none_or(|s| s.as_str() != "Widget") || !shown_by_layers(&a, vis) {
            return Vec::new();
        }
        let action = a.get::<Dict<'_>>(b"A").or_else(|| a.get::<Dict<'_>>(b"AA").and_then(|aa| aa.get::<Dict<'_>>(b"U")));
        let mut out = Vec::new();
        if let Some(action) = action {
            decode_chain(&ctx, &action, &mut out);
            if let Some(view) = go_to_3d_view_action(&ctx, &action) {
                out.push(view);
            }
        }
        // A media action anywhere in `/A` or `/Next` (a rendition, sound, movie or
        // RichMediaExecute) is data for the media player, never run here.
        let owner = r.map(|id| crate::media::ObjId::new(id.obj_number, id.gen_number.max(0) as u16));
        if let Some(action) = crate::media::rendition::activation(pdf, &a, owner, &crate::media::rendition::Capabilities::default()) {
            out.push(LinkTarget::Media(Box::new(action)));
        }
        return out;
    }
    Vec::new()
}
/// Link annotations' `/Contents` text and page-space rectangle: labels for links without
/// visible text. Hidden links and links on hidden layers are left out like in `links`.
pub(crate) fn link_contents(pdf: &Pdf, page: usize, vis: &OcgVisibility) -> Vec<(crate::geom::Rect, String)> {
    let Some(p) = pdf.pages().get(page) else { return Vec::new() };
    let Some(annots) = p.raw().get::<Array<'_>>(b"Annots") else { return Vec::new() };
    let tr = p.initial_transform(true).to_kurbo();
    let mut out = Vec::new();
    for (_, a) in annot_dicts(pdf, &annots) {
        if a.get::<Name<'_>>(b"Subtype").is_none_or(|s| s.as_str() != "Link") || !shown_by_layers(&a, vis) {
            continue;
        }
        let Some(text) = a.get::<PdfString<'_>>(b"Contents").map(|s| decode_text_lines(s.as_bytes())).filter(|s| !s.is_empty()) else { continue };
        let Some(r) = a.get::<Array<'_>>(b"Rect").map(|r| r.iter::<f64>().collect::<Vec<_>>()).filter(|r| r.len() == 4) else { continue };
        let pts = [(r[0], r[1]), (r[2], r[1]), (r[0], r[3]), (r[2], r[3])].map(|(x, y)| tr * kurbo::Point::new(x, y));
        let (xs, ys) = (pts.map(|p| p.x as f32), pts.map(|p| p.y as f32));
        let rect = crate::geom::Rect::new(
            xs.iter().copied().fold(f32::MAX, f32::min),
            ys.iter().copied().fold(f32::MAX, f32::min),
            xs.iter().copied().fold(f32::MIN, f32::max),
            ys.iter().copied().fold(f32::MIN, f32::max),
        );
        out.push((rect, text));
    }
    out
}

/// A named destination in this document (`/Names /Dests`, then the catalog's `/Dests`) as a page
/// and the top in page space.
pub(crate) fn resolve_named(pdf: &Pdf, name: &str, pages: &PageRefs) -> Option<(usize, Option<f32>)> {
    let ctx = context(pdf, pages)?;
    let dest = named(&ctx, name.as_bytes())?;
    let Dest { page, top, .. } = resolve(&ctx, dest, 0)?;
    page.map(|page| (page, top))
}

/// Resolve a `/GoToR` destination against this document: named destinations via `resolve_named`,
/// explicit 0-based pages clamped to the page count with user-space `top` transformed to page space.
pub(crate) fn resolve_remote(pdf: &Pdf, dest: &RemoteDest, pages: &PageRefs) -> Option<(usize, Option<f32>)> {
    match dest {
        RemoteDest::Named(name) => resolve_named(pdf, name, pages),
        RemoteDest::Explicit { page, top } => {
            let n = pdf.pages().len();
            if n == 0 {
                return None;
            }
            let p = (*page).min(n - 1);
            let page_top = top.and_then(|t| {
                let page_obj = pdf.pages().get(p)?;
                let tr = page_obj.initial_transform(true).to_kurbo();
                let pt = tr * kurbo::Point::new(0.0, f64::from(t));
                Some(pt.y.max(0.0) as f32)
            });
            Some((p, page_top))
        }
    }
}

/// The target of one action dictionary, decoded as data. Media and 3D views are handled
/// elsewhere; this is the navigation or script a link or widget can mean.
fn action_target(ctx: &Ctx<'_>, action: &Dict<'_>) -> Option<LinkTarget> {
    match action.get::<Name<'_>>(b"S")?.as_str() {
        "URI" => action.get::<PdfString<'_>>(b"URI").map(|u| LinkTarget::Uri(String::from_utf8_lossy(u.as_bytes()).into_owned())),
        "GoTo" => match resolve(ctx, action.get::<Object<'_>>(b"D")?, 0)? {
            Dest { page: Some(page), top, .. } => Some(LinkTarget::Page { page, top }),
            _ => None,
        },
        "GoToR" => Some(goto_r(action)),
        "Named" => action.get::<Name<'_>>(b"N").map(|n| LinkTarget::Named(crate::action::NamedAction::from_pdf_name(n.as_str()))),
        "SetOCGState" => ocg_state(action).map(LinkTarget::SetOcgState),
        "JavaScript" => javascript(action).map(LinkTarget::JavaScript),
        "SubmitForm" => Some(LinkTarget::SubmitForm {
            url: action.get::<Object<'_>>(b"F").and_then(file_text).unwrap_or_default(),
            fields: submit_fields(ctx, action),
            flags: action.get::<i64>(b"Flags").unwrap_or(0).clamp(0, u32::MAX as i64) as u32,
        }),
        "Launch" => launch_target(action).map(|target| LinkTarget::Launch { target }),
        _ => None,
    }
}

/// A `/JS` string or stream: UTF-16BE/LE and UTF-8 BOMs honoured, else PDFDocEncoding or UTF-8,
/// bounded so a bomb costs no more than the bound.
fn javascript(action: &Dict<'_>) -> Option<String> {
    match action.get::<Object<'_>>(b"JS")? {
        Object::String(s) => {
            let bytes = s.as_bytes();
            Some(crate::decode_js_bytes(&bytes[..bytes.len().min(MAX_JS_BYTES)]))
        }
        Object::Name(n) => Some(String::from_utf8_lossy(n.as_ref()).into_owned()),
        Object::Stream(s) => {
            let data = hayro_interpret::hayro_syntax::with_max_decoded_len(MAX_JS_BYTES, || s.decoded_data().ok().map(|d| d.into_owned()))?;
            Some(crate::decode_js_bytes(&data))
        }
        _ => None,
    }
}

/// A string or file-spec dictionary's text: its /UF, then /F.
fn file_text(object: Object<'_>) -> Option<String> {
    match object {
        Object::String(s) => Some(decode_text_string(s.as_bytes())),
        Object::Dict(d) => d.get::<PdfString<'_>>(b"UF").or_else(|| d.get::<PdfString<'_>>(b"F")).map(|s| decode_text_string(s.as_bytes())),
        _ => None,
    }
}

/// A SubmitForm action's /Fields: strings as written, and field references resolved to /T.
fn submit_fields(ctx: &Ctx<'_>, action: &Dict<'_>) -> Vec<String> {
    let Some(fields) = action.get::<Array<'_>>(b"Fields") else { return Vec::new() };
    let text = |s: &PdfString<'_>| decode_text_string(s.as_bytes());
    let mut out = Vec::new();
    for item in fields.raw_iter().take(1024) {
        let name = match item {
            MaybeRef::NotRef(Object::String(s)) => Some(text(&s)),
            MaybeRef::NotRef(Object::Dict(d)) => d.get::<PdfString<'_>>(b"T").map(|s| text(&s)),
            MaybeRef::Ref(r) => ctx.pdf.xref().get::<Dict<'_>>(r.into()).and_then(|d| d.get::<PdfString<'_>>(b"T")).map(|s| text(&s)),
            _ => None,
        };
        if let Some(name) = name.filter(|n| !n.is_empty()) {
            out.push(name);
        }
    }
    out
}

/// A Launch action's target: its /F, or the /F of its /Win.
fn launch_target(action: &Dict<'_>) -> Option<String> {
    action
        .get::<Object<'_>>(b"F")
        .and_then(file_text)
        .or_else(|| action.get::<Dict<'_>>(b"Win").and_then(|w| w.get::<Object<'_>>(b"F")).and_then(file_text))
        .filter(|target| !target.is_empty())
}

/// One action dictionary's own target, then its `/Next` chain, in order: what a link or a
/// widget's `/A` (else `/AA /U`) means.
fn decode_chain(ctx: &Ctx<'_>, action: &Dict<'_>, out: &mut Vec<LinkTarget>) {
    if let Some(target) = action_target(ctx, action) {
        out.push(target);
    }
    next_chain(ctx, action, out);
}

/// `/S /SetOCGState`: its `/State` array is a flat sequence of operation names (`/ON`, `/OFF`,
/// `/Toggle`) each followed by indirect OCG references until the next name (ISO 32000-2 §12.6.4.13).
/// `/PreserveRB` defaults to `true` when absent.
fn ocg_state(action: &Dict<'_>) -> Option<SetOcgStateAction> {
    let state = action.get::<Array<'_>>(b"State")?;
    let preserve_rb = action.get::<bool>(b"PreserveRB").unwrap_or(true);
    let mut ops: Vec<OcgStateOp> = Vec::new();
    let mut mode: Option<fn(Vec<LayerId>) -> OcgStateOp> = None;
    let mut pending: Vec<LayerId> = Vec::new();
    let flush = |mode: Option<fn(Vec<LayerId>) -> OcgStateOp>, pending: &mut Vec<LayerId>, ops: &mut Vec<OcgStateOp>| {
        if let Some(op) = mode && !pending.is_empty() {
            ops.push(op(std::mem::take(pending)));
        } else {
            pending.clear();
        }
    };
    let mut resolved = state.flex_iter();
    for item in state.raw_iter() {
        // Advance `resolved` on every element so it stays in lockstep with `raw_iter`.
        let value = resolved.next::<Object<'_>>();
        match (&item, &value) {
            (_, Some(Object::Name(name))) => {
                flush(mode, &mut pending, &mut ops);
                mode = match name.as_ref() {
                    b"ON" => Some(OcgStateOp::On),
                    b"OFF" => Some(OcgStateOp::Off),
                    b"Toggle" => Some(OcgStateOp::Toggle),
                    _ => None,
                };
            }
            // Tolerate a nested array of OCG refs if a writer wrapped them, while preserving order.
            (_, Some(Object::Array(ids))) => {
                if mode.is_some() {
                    for sub in ids.raw_iter() {
                        if let Some(r) = sub.as_obj_ref() {
                            pending.push(LayerId::from(ObjectIdentifier::from(r)));
                        }
                    }
                }
            }
            (MaybeRef::Ref(r), _) if mode.is_some() => {
                pending.push(LayerId::from(ObjectIdentifier::from(*r)));
            }
            _ => {}
        }
    }
    flush(mode, &mut pending, &mut ops);
    (!ops.is_empty()).then_some(SetOcgStateAction { ops, preserve_rb })
}

/// Whether an annotation's or link's `/OC` shows it: the same test the interpreter applies to
/// marked content.
fn shown_by_layers(annot: &Dict<'_>, vis: &OcgVisibility) -> bool {
    annot.get::<Dict<'_>>(b"OC").is_none_or(|oc| vis.evaluate_oc_dict(&oc, annot.get_ref(b"OC").map(ObjectIdentifier::from)))
}

/// `/S /GoToR`: the file specification, the destination as the other document wrote it (its page
/// is not checked against this document's count), and `/NewWindow`.
fn goto_r(action: &Dict<'_>) -> LinkTarget {
    let file = action.get::<Object<'_>>(b"F").map(file_spec).unwrap_or_default();
    let dest = action.get::<Object<'_>>(b"D").and_then(|d| remote_dest(d, 0));
    LinkTarget::GoToR { file, dest, new_window: action.get::<bool>(b"NewWindow") }
}

fn file_spec(spec: Object<'_>) -> FileSpec {
    match spec {
        Object::String(s) => FileSpec::from_plain(decode_text_string(s.as_bytes())),
        Object::Dict(d) => {
            let text = |key: &[u8]| d.get::<PdfString<'_>>(key).map(|s| decode_text_string(s.as_bytes()));
            FileSpec {
                unicode: text(b"UF"),
                platform: text(b"F"),
                unix: text(b"Unix"),
                mac: text(b"Mac"),
                dos: text(b"DOS"),
                system: d.get::<Name<'_>>(b"FS").map(|n| n.as_str().to_string()),
            }
        }
        _ => FileSpec::default(),
    }
}

/// A `/D` in a `/GoToR`: an explicit destination in *that* file (a 0-based page and, for the
/// fits that name one, a top in its user space), a named destination, or a dictionary holding one.
fn remote_dest(dest: Object<'_>, depth: u8) -> Option<RemoteDest> {
    if depth > 4 {
        return None;
    }
    match dest {
        Object::Array(a) => {
            // A page reference has no meaning across files; only an integer is a destination.
            let page = match a.raw_iter().next()? {
                MaybeRef::NotRef(Object::Number(n)) => {
                    let v = n.as_f64();
                    if !v.is_finite() || v < 0.0 {
                        return None;
                    }
                    v.trunc() as usize
                }
                _ => return None,
            };
            let mut flex = a.flex_iter();
            let _ = flex.next::<Object<'_>>();
            let kind = flex.next::<Name<'_>>();
            // In user space: there is no target page here to transform through.
            let top = match kind.as_ref().map(|n| n.as_str()) {
                Some("XYZ") => {
                    let _left = next_num(&mut flex);
                    next_num(&mut flex)
                }
                Some("FitH") | Some("FitBH") => next_num(&mut flex),
                Some("FitR") => {
                    let _left = next_num(&mut flex);
                    let bottom = next_num(&mut flex);
                    let _right = next_num(&mut flex);
                    let top = next_num(&mut flex);
                    match (bottom, top) {
                        (Some(b), Some(t)) => Some(b.max(t)),
                        _ => None,
                    }
                }
                _ => None,
            }
            .map(|v| v as f32)
            .filter(|v| v.is_finite());
            Some(RemoteDest::Explicit { page, top })
        }
        Object::Dict(d) => remote_dest(d.get::<Object<'_>>(b"D")?, depth + 1),
        Object::Name(n) => Some(RemoteDest::Named(String::from_utf8_lossy(n.as_ref()).into_owned())),
        Object::String(s) => Some(RemoteDest::Named(decode_text_string(s.as_bytes()))),
        Object::Number(n) => {
            let v = n.as_f64();
            (v.is_finite() && v >= 0.0).then_some(RemoteDest::Explicit { page: v.trunc() as usize, top: None })
        }
        _ => None,
    }
}

/// The targets a link's `/Next` chain adds, in order: one dictionary or an array, 16 deep, each
/// action dictionary once (a cycle ends the walk).
/// Each action dictionary once: identified by where its bytes are, since a direct dictionary
/// nested in another reports its parent's object number (a cycle of references ends the walk).
type Walked = (usize, usize);

fn identity(action: &Dict<'_>) -> Walked {
    (action.data().as_ptr() as usize, action.data().len())
}

fn next_chain(ctx: &Ctx<'_>, action: &Dict<'_>, out: &mut Vec<LinkTarget>) {
    let mut seen = HashSet::new();
    seen.insert(identity(action));
    walk_next(ctx, action, 0, &mut seen, out);
}

fn walk_next(ctx: &Ctx<'_>, action: &Dict<'_>, depth: usize, seen: &mut HashSet<Walked>, out: &mut Vec<LinkTarget>) {
    if depth >= 16 {
        return;
    }
    let mut chain: Vec<Dict<'_>> = Vec::new();
    if let Some(next) = action.get::<Dict<'_>>(b"Next") {
        chain.push(next);
    } else if let Some(nodes) = action.get::<Array<'_>>(b"Next") {
        chain.extend(nodes.iter::<Dict<'_>>());
    }
    for next in chain {
        if !seen.insert(identity(&next)) {
            continue;
        }
        if let Some(target) = action_target(ctx, &next) {
            out.push(target);
        }
        walk_next(ctx, &next, depth + 1, seen, out);
    }
}

/// A `GoTo3DView` action on annotation `annot`: `/TA` resolved to its page and place in
/// `/Annots`, `/V` to the view it selects. Never executed; the target must be a 3D annotation.
fn go_to_3d_view(ctx: &Ctx<'_>, annot: &Dict<'_>) -> Option<LinkTarget> {
    let action = annot.get::<Dict<'_>>(b"A")?;
    go_to_3d_view_action(ctx, &action)
}

/// A `GoTo3DView` action dictionary on annotation `annot`.
fn go_to_3d_view_action(ctx: &Ctx<'_>, action: &Dict<'_>) -> Option<LinkTarget> {
    use reader_3d::GoTo3DViewTarget;
    if action.get::<Name<'_>>(b"S").is_none_or(|s| s.as_str() != "GoTo3DView") {
        return None;
    }
    let ta_ref = match action.get_raw::<Object<'_>>(b"TA") {
        Some(MaybeRef::Ref(r)) => Some(r),
        _ => None,
    };
    let ta = action.get::<Dict<'_>>(b"TA")?;
    if ta.get::<Name<'_>>(b"Subtype").is_none_or(|s| s.as_str() != "3D") {
        return None;
    }
    // The annotation's page comes from its /P; its place from the page's own /Annots, so a
    // viewer finds it exactly as annotation indices are reported elsewhere.
    let page = match ta.get_raw::<Object<'_>>(b"P") {
        Some(MaybeRef::Ref(r)) => ctx.page_of(r),
        _ => None,
    };
    let target = ta.obj_id().map(ObjRef::from).or(ta_ref);
    let annot_index = page
        .and_then(|p| ctx.pdf.pages().get(p))
        .and_then(|p| p.raw().get::<Array<'_>>(b"Annots"))
        .and_then(|list| {
            list.raw_iter().position(|m| match m {
                MaybeRef::Ref(r) => Some(r) == target,
                MaybeRef::NotRef(Object::Dict(d)) => target.is_some() && d.obj_id().map(ObjRef::from) == target,
                _ => false,
            })
        })
        .map(|i| i as u32);
    let view = match action.get::<Object<'_>>(b"V")? {
        Object::Number(n) => {
            let v = n.as_f64();
            if !v.is_finite() || v < 0.0 || v.fract() != 0.0 {
                return None;
            }
            GoTo3DViewTarget::Index(v as usize)
        }
        Object::String(s) => GoTo3DViewTarget::Name(decode_text_string(s.as_bytes())),
        Object::Name(n) => match n.as_str() {
            "F" => GoTo3DViewTarget::First,
            "L" => GoTo3DViewTarget::Last,
            "N" => GoTo3DViewTarget::Next,
            "P" => GoTo3DViewTarget::Prev,
            "D" => GoTo3DViewTarget::Default,
            _ => return None,
        },
        Object::Dict(d) => GoTo3DViewTarget::Direct(Box::new(super::pdf3d::read_view(ctx.pdf, &d, 0))),
        _ => return None,
    };
    Some(LinkTarget::View3D { page, annot: annot_index, view })
}

/// Resolve an outline link (`/First` or `/Next`) through the xref with a fresh context so a long
/// sibling list doesn't chain every prior sibling into hayro-syntax's `parent_chain` (and trip its
/// resolution depth cap); cycles are guarded by the caller's `seen` set.
fn outline_step<'a>(pdf: &'a Pdf, d: &Dict<'a>, key: &[u8]) -> Option<Dict<'a>> {
    match d.get_raw::<Dict<'a>>(key)? {
        MaybeRef::Ref(r) => pdf.xref().get::<Dict<'a>>(r.into()),
        MaybeRef::NotRef(d) => Some(d),
    }
}

fn children<'a>(ctx: &mut Ctx<'a>, parent: &Dict<'a>, depth: usize) -> Vec<OutlineItem> {
    let mut out = Vec::new();
    if depth > 64 {
        return out;
    }
    let mut next = outline_step(ctx.pdf, parent, b"First");
    while let Some(item) = next {
        if let Some(id) = item.obj_id()
            && !ctx.seen.insert(id.into()) {
                break;
            }
        ctx.count += 1;
        if ctx.count > MAX_ITEMS {
            break;
        }
        let title = item.get::<PdfString<'_>>(b"Title").map(|s| decode_text_string(s.as_bytes())).unwrap_or_default();
        let action = item.get::<Dict<'_>>(b"A");
        // The item's own action when it isn't a destination (a SetOCGState); its destination,
        // else a GoTo its action's `/Next` chain still has.
        let own = action.as_ref().filter(|a| a.get::<Name<'_>>(b"S").is_some_and(|s| s.as_str() == "SetOCGState")).and_then(|a| action_target(ctx, a));
        let Dest { page, top, .. } = destination(ctx, &item).or_else(|| action.as_ref().and_then(|a| next_goto(ctx, a, 0))).unwrap_or_default();
        let kids = children(ctx, &item, depth + 1);
        let open = item.get::<i64>(b"Count").is_some_and(|n| n > 0);
        out.push(OutlineItem { title, page, top, open, action: own, children: kids });
        next = outline_step(ctx.pdf, &item, b"Next");
    }
    out
}

/// A destination in this document, in page space.
#[derive(Clone, Copy, Default)]
struct Dest {
    page: Option<usize>,
    top: Option<f32>,
    place: DestPlace,
}

fn destination(ctx: &Ctx<'_>, item: &Dict<'_>) -> Option<Dest> {
    if let Some(d) = item.get::<Object<'_>>(b"Dest") {
        return resolve(ctx, d, 0);
    }
    let action = item.get::<Dict<'_>>(b"A")?;
    let kind = action.get::<Name<'_>>(b"S")?;
    if kind.as_str() != "GoTo" {
        return None;
    }
    resolve(ctx, action.get::<Object<'_>>(b"D")?, 0)
}

/// The first `GoTo` in an action's `/Next` chain: a `SetOCGState` item that also moves the view
/// keeps its page when the layers change.
fn next_goto(ctx: &Ctx<'_>, action: &Dict<'_>, depth: usize) -> Option<Dest> {
    if depth >= 16 {
        return None;
    }
    let mut chain: Vec<Dict<'_>> = Vec::new();
    if let Some(next) = action.get::<Dict<'_>>(b"Next") {
        chain.push(next);
    } else if let Some(nodes) = action.get::<Array<'_>>(b"Next") {
        chain.extend(nodes.iter::<Dict<'_>>());
    }
    for next in chain {
        if next.get::<Name<'_>>(b"S").is_some_and(|s| s.as_str() == "GoTo")
            && let Some(found) = next.get::<Object<'_>>(b"D").and_then(|d| resolve(ctx, d, 0))
        {
            return Some(found);
        }
        if let Some(found) = next_goto(ctx, &next, depth + 1) {
            return Some(found);
        }
    }
    None
}

fn resolve(ctx: &Ctx<'_>, dest: Object<'_>, depth: u8) -> Option<Dest> {
    if depth > 4 {
        return None;
    }
    match dest {
        Object::Array(a) => Some(explicit(ctx, &a)),
        Object::Dict(d) => resolve(ctx, d.get::<Object<'_>>(b"D")?, depth + 1),
        Object::Name(n) => resolve(ctx, named(ctx, n.as_ref())?, depth + 1),
        Object::String(s) => resolve(ctx, named(ctx, s.as_bytes())?, depth + 1),
        _ => None,
    }
}

fn explicit(ctx: &Ctx<'_>, a: &Array<'_>) -> Dest {
    let mut it = a.raw_iter();
    let page = match it.next() {
        Some(MaybeRef::Ref(r)) => ctx.page_of(r),
        Some(MaybeRef::NotRef(Object::Number(n))) => Some(n.as_f64().max(0.0) as usize),
        _ => None,
    };
    let page = page.filter(|p| *p < ctx.pdf.pages().len().max(1));
    let mut flex = a.flex_iter();
    let _ = flex.next::<Object<'_>>();
    let kind = flex.next::<Name<'_>>();
    let mut place = DestPlace::default();
    let page_obj = page.and_then(|p| ctx.pdf.pages().get(p));
    let top = match (page_obj, kind.as_ref().map(|n| n.as_str())) {
        (Some(page_obj), Some("XYZ")) => {
            let left = next_num(&mut flex);
            next_num(&mut flex).and_then(|t| {
                let tr = page_obj.initial_transform(true).to_kurbo();
                let pt = tr * kurbo::Point::new(left.unwrap_or(0.0), t);
                place.left = left.and_then(|_| Some(pt.x as f32).filter(|v| v.is_finite()));
                Some(pt.y.max(0.0) as f32).filter(|v| v.is_finite())
            })
        }
        (Some(page_obj), Some("FitH") | Some("FitBH")) => next_num(&mut flex).and_then(|t| {
            let tr = page_obj.initial_transform(true).to_kurbo();
            let pt = tr * kurbo::Point::new(0.0, t);
            Some(pt.y.max(0.0) as f32).filter(|v| v.is_finite())
        }),
        (Some(page_obj), Some("FitR")) => {
            let left = next_num(&mut flex);
            let bottom = next_num(&mut flex);
            let right = next_num(&mut flex);
            let top = next_num(&mut flex);
            let tr = page_obj.initial_transform(true).to_kurbo();
            let (fl, ft, area) = fitr_bounds(tr, left, bottom, right, top);
            place.left = fl;
            place.area = area;
            ft
        }
        _ => None,
    };
    Dest { page, top, place }
}

/// Read one item from a destination array as a finite number, always advancing past `null` or
/// non-numeric placeholders so later coordinates keep their positions.
fn next_num(flex: &mut hayro_interpret::hayro_syntax::object::array::FlexArrayIter<'_>) -> Option<f64> {
    match flex.next::<Object<'_>>() {
        Some(Object::Number(n)) => Some(n.as_f64()).filter(|v| v.is_finite()),
        _ => None,
    }
}

/// Normalized page-space `(left, top, area)` for `/FitR [left bottom right top]`.
/// Transforming every available corner normalizes reversed vertical (`bottom > top`) or horizontal
/// (`left > right`) coordinates as well as page rotations (`90`, `180`, `270`) and non-zero crop
/// origins so previews (`place.area`) and click navigation (`top`) agree.
fn fitr_bounds(tr: kurbo::Affine, left: Option<f64>, bottom: Option<f64>, right: Option<f64>, top: Option<f64>) -> (Option<f32>, Option<f32>, Option<[f32; 4]>) {
    let mut xs = [0.0; 2];
    let mut nx = 0;
    if let Some(x) = left.filter(|v| v.is_finite()) {
        xs[nx] = x;
        nx += 1;
    }
    if let Some(x) = right.filter(|v| v.is_finite()) {
        xs[nx] = x;
        nx += 1;
    }
    let mut ys = [0.0; 2];
    let mut ny = 0;
    if let Some(y) = bottom.filter(|v| v.is_finite()) {
        ys[ny] = y;
        ny += 1;
    }
    if let Some(y) = top.filter(|v| v.is_finite()) {
        ys[ny] = y;
        ny += 1;
    }
    if nx == 0 && ny == 0 {
        return (None, None, None);
    }
    let [a, b, c, d, _, _] = tr.as_coeffs();
    // Require both endpoints of every user-space axis that contributes to a page-space axis:
    // otherwise a single surviving `bottom` or `right` edge would be promoted to `top` or `left`.
    let have_x = (a.abs() <= 1e-12 || nx == 2) && (c.abs() <= 1e-12 || ny == 2);
    let have_y = (b.abs() <= 1e-12 || nx == 2) && (d.abs() <= 1e-12 || ny == 2);
    if !have_x && !have_y {
        return (None, None, None);
    }
    let x_vals = if nx == 2 { &xs[..2] } else { &[0.0][..] };
    let y_vals = if ny == 2 { &ys[..2] } else { &[0.0][..] };
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for &x in x_vals {
        for &y in y_vals {
            let p = tr * kurbo::Point::new(x, y);
            if !(p.x.is_finite() && p.y.is_finite()) {
                return (None, None, None);
            }
            min_x = min_x.min(p.x);
            min_y = min_y.min(p.y);
            max_x = max_x.max(p.x);
            max_y = max_y.max(p.y);
        }
    }
    let fl = have_x.then_some(min_x as f32).filter(|v| v.is_finite());
    let ft = have_y.then_some(min_y.max(0.0) as f32).filter(|v| v.is_finite());
    let area = (nx == 2 && ny == 2)
        .then_some([min_x as f32, min_y as f32, max_x as f32, max_y as f32])
        .filter(|r| r.iter().all(|v| v.is_finite()));
    (fl, ft, area)
}

fn named<'a>(ctx: &Ctx<'a>, name: &[u8]) -> Option<Object<'a>> {
    if let Some(names) = ctx.root.get::<Dict<'_>>(b"Names")
        && let Some(tree) = names.get::<Dict<'_>>(b"Dests")
        && let Some(found) = name_tree(ctx, &tree, names.get_ref(b"Dests"), name, 0)
    {
        return Some(found);
    }
    ctx.root.get::<Dict<'_>>(b"Dests")?.get::<Object<'_>>(name)
}

/// A name tree's node as one pass reads it (`Ctx::nodes`): a leaf's names, or its kids with
/// their limits (none where a kid has none).
enum Node<'a> {
    Leaf(Vec<(Vec<u8>, Object<'a>)>),
    Kids(Vec<(Option<Limits>, Dict<'a>, Option<ObjRef>)>),
}

/// A name tree node's first and last names.
type Limits = (Vec<u8>, Vec<u8>);

fn node<'a>(ctx: &Ctx<'a>, dict: &Dict<'a>, id: Option<ObjRef>) -> std::rc::Rc<Node<'a>> {
    if let Some(n) = id.and_then(|id| ctx.nodes.borrow().get(&id).cloned()) {
        return n;
    }
    let n = std::rc::Rc::new(if let Some(names) = dict.get::<Array<'_>>(b"Names") {
        let mut it = names.flex_iter();
        let mut out = Vec::new();
        while let (Some(k), Some(v)) = (it.next::<PdfString<'_>>(), it.next::<Object<'_>>()) {
            out.push((k.as_bytes().to_vec(), v));
        }
        Node::Leaf(out)
    } else {
        let kids = dict.get::<Array<'_>>(b"Kids").map(|kids| {
            kids.raw_iter()
                .filter_map(|k| {
                    let (kid, id) = match k {
                        MaybeRef::Ref(r) => (ctx.pdf.xref().get::<Dict<'a>>(r.into())?, Some(r)),
                        MaybeRef::NotRef(Object::Dict(d)) => (d, None),
                        _ => return None,
                    };
                    let limits = kid.get::<Array<'_>>(b"Limits").and_then(|l| {
                        let mut l = l.flex_iter();
                        Some((l.next::<PdfString<'_>>()?.as_bytes().to_vec(), l.next::<PdfString<'_>>()?.as_bytes().to_vec()))
                    });
                    Some((limits, kid, id))
                })
                .collect()
        });
        Node::Kids(kids.unwrap_or_default())
    });
    if let Some(id) = id {
        ctx.nodes.borrow_mut().insert(id, n.clone());
    }
    n
}

/// `key` in a name tree. Each node is read once a pass and searched by halving (names and
/// limits are in order): an index page of the PDF reference resolves 420 named destinations,
/// which reading the tree again for each made 22 ms. A tree out of order is searched in full.
fn name_tree<'a>(ctx: &Ctx<'a>, dict: &Dict<'a>, id: Option<ObjRef>, key: &[u8], depth: u8) -> Option<Object<'a>> {
    if depth > 32 {
        return None;
    }
    match &*node(ctx, dict, id) {
        Node::Leaf(names) => match names.binary_search_by(|(k, _)| k.as_slice().cmp(key)) {
            Ok(i) => Some(names[i].1.clone()),
            Err(_) => names.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone()),
        },
        Node::Kids(kids) if kids.iter().all(|k| k.0.is_some()) => {
            let i = kids.partition_point(|k| k.0.as_ref().is_some_and(|l| l.1.as_slice() < key));
            let (_, kid, id) = kids.get(i).filter(|k| k.0.as_ref().is_some_and(|l| l.0.as_slice() <= key))?;
            name_tree(ctx, kid, *id, key, depth + 1)
        }
        Node::Kids(kids) => kids
            .iter()
            .filter(|(l, _, _)| l.as_ref().is_none_or(|(lo, hi)| key >= lo.as_slice() && key <= hi.as_slice()))
            .find_map(|(_, kid, id)| name_tree(ctx, kid, *id, key, depth + 1)),
    }
}

/// Maximum raw bytes read from a `/PageLabels` `/P` prefix before decoding (guards against
/// multi-megabyte prefix strings in untrusted PDFs).
const MAX_PREFIX_BYTES: usize = 512;

/// One entry in the catalog's `/PageLabels` number tree (ISO 32000-1 §12.4.2).
#[derive(Clone, Debug)]
pub(crate) struct PageLabelRange {
    start_page: usize,
    style: PageLabelStyle,
    prefix: String,
    start_num: u32,
}

#[derive(Clone, Copy, Debug)]
enum PageLabelStyle {
    Decimal,
    UpperRoman,
    LowerRoman,
    UpperAlpha,
    LowerAlpha,
    None,
}

struct PageLabelWalk {
    seen_nodes: HashSet<Walked>,
    seen_node_refs: HashSet<ObjRef>,
    seen_array_refs: HashSet<ObjRef>,
    key_cache: HashMap<ObjRef, Option<usize>>,
    style_cache: HashMap<ObjRef, PageLabelStyle>,
    start_cache: HashMap<ObjRef, u32>,
    prefix_cache: HashMap<ObjRef, String>,
    dict_cache: HashMap<ObjRef, Option<(PageLabelStyle, String, u32)>>,
    budget: usize,
    out: std::collections::BTreeMap<usize, PageLabelRange>,
}

/// Read the catalog's `/PageLabels` number tree once, sorted by 0-based `start_page`.
pub(crate) fn read_page_labels(pdf: &Pdf) -> Vec<PageLabelRange> {
    let Some(root) = pdf.xref().get::<Dict<'_>>(pdf.xref().root_id()) else { return Vec::new() };
    let mut walk = PageLabelWalk {
        seen_nodes: HashSet::new(),
        seen_node_refs: HashSet::new(),
        seen_array_refs: HashSet::new(),
        key_cache: HashMap::new(),
        style_cache: HashMap::new(),
        start_cache: HashMap::new(),
        prefix_cache: HashMap::new(),
        dict_cache: HashMap::new(),
        budget: 0,
        out: std::collections::BTreeMap::new(),
    };
    let tree = match root.get_raw::<Dict<'_>>(b"PageLabels") {
        Some(MaybeRef::Ref(r)) => {
            walk.seen_node_refs.insert(r);
            pdf.xref().get::<Dict<'_>>(r.into())
        }
        Some(MaybeRef::NotRef(d)) => Some(d),
        None => None,
    };
    let Some(tree) = tree else { return Vec::new() };
    walk_page_labels(pdf, &tree, 0, &mut walk);
    walk.out.into_values().collect()
}

fn decode_label_prefix(raw: &[u8]) -> String {
    let cap = raw.len().min(MAX_PREFIX_BYTES);
    let bounded = if cap >= 2 && matches!(&raw[..2], [0xFE, 0xFF] | [0xFF, 0xFE]) {
        // Keep an even byte count after the 2-byte UTF-16 BOM so code units aren't split.
        &raw[..(cap & !1)]
    } else if raw.starts_with(&[0xEF, 0xBB, 0xBF]) && cap < raw.len() {
        // Don't split a UTF-8 scalar value at the byte cap.
        let mut end = cap;
        while end > 3 && (raw[end] & 0xC0) == 0x80 {
            end -= 1;
        }
        &raw[..end]
    } else {
        &raw[..cap]
    };
    // Use `decode_text_raw` rather than `decode_text_string` so intentional trailing/internal
    // spaces in `/P` (e.g. `(Chapter )` -> `"Chapter 1"`) are preserved while control, bidi and
    // zero-width characters are still stripped.
    decode_text_raw(bounded)
        .chars()
        .filter(|c| !c.is_control() && !matches!(*c as u32, 0x061C | 0x200B..=0x200F | 0x202A..=0x202E | 0x2066..=0x2069 | 0xFEFF))
        .take(64)
        .collect()
}

fn read_label_prefix(pdf: &Pdf, d: &Dict<'_>, cache: &mut HashMap<ObjRef, String>) -> String {
    match d.get_raw::<PdfString<'_>>(b"P") {
        Some(MaybeRef::Ref(r)) => {
            if let Some(cached) = cache.get(&r) {
                return cached.clone();
            }
            let decoded = pdf.xref().get::<PdfString<'_>>(r.into()).map(|s| decode_label_prefix(s.as_bytes())).unwrap_or_default();
            if cache.len() < MAX_ITEMS {
                cache.insert(r, decoded.clone());
            }
            decoded
        }
        Some(MaybeRef::NotRef(s)) => decode_label_prefix(s.as_bytes()),
        None => String::new(),
    }
}

fn parse_label_style(name: Option<&str>) -> PageLabelStyle {
    match name {
        Some("D") => PageLabelStyle::Decimal,
        Some("R") => PageLabelStyle::UpperRoman,
        Some("r") => PageLabelStyle::LowerRoman,
        Some("A") => PageLabelStyle::UpperAlpha,
        Some("a") => PageLabelStyle::LowerAlpha,
        _ => PageLabelStyle::None,
    }
}

fn read_label_style(pdf: &Pdf, d: &Dict<'_>, cache: &mut HashMap<ObjRef, PageLabelStyle>) -> PageLabelStyle {
    match d.get_raw::<Name<'_>>(b"S") {
        Some(MaybeRef::Ref(r)) => {
            if let Some(&cached) = cache.get(&r) {
                return cached;
            }
            let style = parse_label_style(pdf.xref().get::<Name<'_>>(r.into()).as_ref().map(|s| s.as_str()));
            if cache.len() < MAX_ITEMS {
                cache.insert(r, style);
            }
            style
        }
        Some(MaybeRef::NotRef(s)) => parse_label_style(Some(s.as_str())),
        None => PageLabelStyle::None,
    }
}

fn read_label_start(pdf: &Pdf, d: &Dict<'_>, cache: &mut HashMap<ObjRef, u32>) -> u32 {
    match d.get_raw::<i64>(b"St") {
        Some(MaybeRef::Ref(r)) => {
            if let Some(&cached) = cache.get(&r) {
                return cached;
            }
            let start = pdf.xref().get::<i64>(r.into()).unwrap_or(1).clamp(1, 1_000_000_000) as u32;
            if cache.len() < MAX_ITEMS {
                cache.insert(r, start);
            }
            start
        }
        Some(MaybeRef::NotRef(n)) => n.clamp(1, 1_000_000_000) as u32,
        None => 1,
    }
}

fn parse_label_dict(pdf: &Pdf, d: &Dict<'_>, walk: &mut PageLabelWalk) -> (PageLabelStyle, String, u32) {
    let style = read_label_style(pdf, d, &mut walk.style_cache);
    let prefix = read_label_prefix(pdf, d, &mut walk.prefix_cache);
    let start_num = read_label_start(pdf, d, &mut walk.start_cache);
    (style, prefix, start_num)
}

fn parse_label_key(obj: Option<Object<'_>>) -> Option<usize> {
    let Object::Number(n) = obj? else { return None };
    let f = n.as_f64();
    (f.is_finite() && f >= 0.0 && f <= u32::MAX as f64).then(|| f.trunc() as usize)
}

fn get_unique_array<'a>(pdf: &'a Pdf, node: &Dict<'a>, key: &[u8], seen_array_refs: &mut HashSet<ObjRef>) -> Option<Array<'a>> {
    match node.get_raw::<Array<'a>>(key)? {
        MaybeRef::Ref(r) => {
            if !seen_array_refs.insert(r) {
                return None;
            }
            pdf.xref().get::<Array<'a>>(r.into())
        }
        MaybeRef::NotRef(a) => Some(a),
    }
}

fn walk_page_labels<'a>(pdf: &'a Pdf, node: &Dict<'a>, depth: usize, walk: &mut PageLabelWalk) {
    if depth > 64 || walk.budget >= MAX_ITEMS {
        return;
    }
    walk.budget += 1;
    // Key visited nodes by byte slice identity (like `walk_next`) so direct inline `/Kids`
    // dictionaries don't collide on their enclosing object's id.
    if !walk.seen_nodes.insert(identity(node)) {
        return;
    }
    if let Some(nums) = get_unique_array(pdf, node, b"Nums", &mut walk.seen_array_refs) {
        let mut it = nums.raw_iter();
        while let (Some(k_raw), Some(v_raw)) = (it.next(), it.next()) {
            if walk.budget >= MAX_ITEMS {
                return;
            }
            walk.budget += 1;
            let start_page = match k_raw {
                MaybeRef::Ref(r) => {
                    if let Some(&cached) = walk.key_cache.get(&r) {
                        cached
                    } else {
                        let parsed = parse_label_key(pdf.xref().get::<Object<'_>>(r.into()));
                        if walk.key_cache.len() < MAX_ITEMS {
                            walk.key_cache.insert(r, parsed);
                        }
                        parsed
                    }
                }
                MaybeRef::NotRef(o) => parse_label_key(Some(o)),
            };
            let Some(start_page) = start_page else { continue };
            let parsed = match v_raw {
                MaybeRef::Ref(r) => {
                    if let Some(cached) = walk.dict_cache.get(&r) {
                        cached.clone()
                    } else {
                        let entry = pdf.xref().get::<Dict<'_>>(r.into()).map(|d| parse_label_dict(pdf, &d, walk));
                        if walk.dict_cache.len() < MAX_ITEMS {
                            walk.dict_cache.insert(r, entry.clone());
                        }
                        entry
                    }
                }
                MaybeRef::NotRef(Object::Dict(d)) => Some(parse_label_dict(pdf, &d, walk)),
                _ => None,
            };
            let Some((style, prefix, start_num)) = parsed else { continue };
            walk.out.insert(start_page, PageLabelRange { start_page, style, prefix, start_num });
        }
    }
    if let Some(kids) = get_unique_array(pdf, node, b"Kids", &mut walk.seen_array_refs) {
        for item in kids.raw_iter() {
            if walk.budget >= MAX_ITEMS {
                return;
            }
            // Charge every `/Kids` entry against the global budget before resolving references.
            walk.budget += 1;
            let kid = match item {
                MaybeRef::Ref(r) => {
                    if !walk.seen_node_refs.insert(r) {
                        continue;
                    }
                    pdf.xref().get::<Dict<'_>>(r.into())
                }
                MaybeRef::NotRef(Object::Dict(d)) => Some(d),
                _ => None,
            };
            if let Some(kid) = kid {
                walk_page_labels(pdf, &kid, depth + 1, walk);
            }
        }
    }
}

/// Format page `page`'s label from sorted `/PageLabels` ranges, or `None` when none applies or
/// the label is empty.
pub(crate) fn format_page_label(ranges: &[PageLabelRange], page: usize) -> Option<String> {
    let idx = ranges.partition_point(|r| r.start_page <= page).checked_sub(1)?;
    let r = &ranges[idx];
    let n = u64::from(r.start_num).saturating_add((page - r.start_page) as u64);
    let mut s = r.prefix.clone();
    match r.style {
        PageLabelStyle::Decimal => s.push_str(&n.to_string()),
        PageLabelStyle::UpperRoman => push_roman(&mut s, n, false),
        PageLabelStyle::LowerRoman => push_roman(&mut s, n, true),
        PageLabelStyle::UpperAlpha => push_alpha(&mut s, n, b'A'),
        PageLabelStyle::LowerAlpha => push_alpha(&mut s, n, b'a'),
        PageLabelStyle::None => {}
    }
    (!s.trim().is_empty()).then_some(s)
}

fn push_roman(out: &mut String, mut n: u64, lower: bool) {
    // Cap Roman conversion at 3999 so a huge `/St` can never allocate unbounded "MMMM..." runs.
    if n == 0 || n > 3999 {
        out.push_str(&n.to_string());
        return;
    }
    const UPPER: [(u64, &str); 13] = [
        (1000, "M"), (900, "CM"), (500, "D"), (400, "CD"),
        (100, "C"), (90, "XC"), (50, "L"), (40, "XL"),
        (10, "X"), (9, "IX"), (5, "V"), (4, "IV"), (1, "I"),
    ];
    const LOWER: [(u64, &str); 13] = [
        (1000, "m"), (900, "cm"), (500, "d"), (400, "cd"),
        (100, "c"), (90, "xc"), (50, "l"), (40, "xl"),
        (10, "x"), (9, "ix"), (5, "v"), (4, "iv"), (1, "i"),
    ];
    for (val, sym) in if lower { LOWER } else { UPPER } {
        while n >= val {
            out.push_str(sym);
            n -= val;
        }
    }
}

fn push_alpha(out: &mut String, n: u64, base: u8) {
    // ISO 32000-1 Table 159: A..Z for 1..26, AA..ZZ for 27..52, etc. Cap repeats at 26.
    if n == 0 {
        out.push('0');
        return;
    }
    let repeat = (n - 1) / 26 + 1;
    if repeat > 26 {
        out.push_str(&n.to_string());
        return;
    }
    let ch = (base + ((n - 1) % 26) as u8) as char;
    for _ in 0..repeat as usize {
        out.push(ch);
    }
}
