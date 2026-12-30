//! A tagged PDF's structure tree, for its headings (`H1`-`H6`, `H`).

use super::HayroBackend;
use super::strings::decode_text_string;
use crate::a11y::{self, PageSemantics, SemanticNode, SemanticRole, SemanticSource, MAX_DEPTH, MAX_NODES_PER_PAGE, MAX_STRUCT_ELEMENTS};
use crate::backend::{Backend, RawGlyph, StructHeading};
use crate::geom::{Point, Quad, Rect, Size};
use crate::outline::PageLink;
use crate::text::TextPage;
use hayro_interpret::hayro_syntax::Pdf;
use hayro_interpret::hayro_syntax::object::{Array, Dict, MaybeRef, Name, Object, ObjRef, ObjectIdentifier, String as PdfString};
use hayro_interpret::hayro_syntax::page::Page;
use hayro_interpret::hayro_syntax::xref::XRef;
use std::collections::{HashMap, HashSet};

/// Elements visited at most (a huge tree is cut short rather than read for seconds).
const MAX_ELEMENTS: usize = 1_000_000;

struct Ctx<'a> {
    pages: HashMap<ObjRef, usize>,
    roles: Option<Dict<'a>>,
    out: Vec<StructHeading>,
    seen: usize,
}

pub(crate) fn headings(pdf: &Pdf) -> Vec<StructHeading> {
    let xref = pdf.xref();
    let Some(root) = xref.get::<Dict<'_>>(xref.root_id()) else { return Vec::new() };
    let Some(tree) = root.get::<Dict<'_>>(b"StructTreeRoot") else { return Vec::new() };
    let pages = pdf.pages().iter().enumerate().filter_map(|(i, p)| p.raw().obj_id().map(|id| (ObjRef::from(id), i))).collect();
    let mut ctx = Ctx { pages, roles: tree.get::<Dict<'_>>(b"RoleMap"), out: Vec::new(), seen: 0 };
    kids(&mut ctx, &tree, None, None, 0);
    ctx.out
}

/// The headings on page `page` (0-based), found from its marked content up: the page's
/// /StructParents in the tree's /ParentTree gives the element behind each marked-content id, and an
/// element's /P chain its heading, if any. A page's headings without walking the whole tree (the
/// PDF Reference's has 367,000 elements: 150 ms).
pub(crate) fn page_headings(pdf: &Pdf, page: usize) -> Vec<StructHeading> {
    let xref = pdf.xref();
    let Some(root) = xref.get::<Dict<'_>>(xref.root_id()) else { return Vec::new() };
    let Some(tree) = root.get::<Dict<'_>>(b"StructTreeRoot") else { return Vec::new() };
    let Some(key) = pdf.pages().get(page).and_then(|p| p.raw().get::<i64>(b"StructParents")) else { return Vec::new() };
    let Some(elems) = tree.get::<Dict<'_>>(b"ParentTree").and_then(|t| number(xref, &t, key, 0)) else { return Vec::new() };
    let roles = tree.get::<Dict<'_>>(b"RoleMap");
    let mut out: Vec<(ObjectIdentifier, StructHeading)> = Vec::new();
    let mut memo = HashMap::new();
    for (mcid, e) in elems.iter::<Object<'_>>().enumerate().take(MAX_ELEMENTS) {
        let Object::Dict(d) = e else { continue };
        let Some(Some((id, l))) = heading_above(xref, &d, root.get_ref(b"StructTreeRoot"), roles.as_ref(), &mut memo, 0) else { continue };
        match out.iter_mut().find(|(i, _)| *i == id) {
            Some((_, s)) => s.mcids.push(mcid as i32),
            None => {
                let text = xref.get::<Dict<'_>>(id).and_then(|h| heading_text(&h));
                out.push((id, StructHeading { level: l, page: Some(page), mcids: vec![mcid as i32], text }));
            }
        }
    }
    out.into_iter().map(|(_, h)| h).collect()
}

/// The outermost heading element `d` is in, itself included (a heading inside a heading is part
/// of it, as the walk reads it): its object and level. None when `d` isn't in the tree (no /P
/// chain up to the root: the 1040 has headings the tree doesn't hold, which the walk never
/// meets). Each element is answered once a call (`memo`): a page's marked content shares its
/// ancestors.
///
/// A parent is read afresh from its reference, `tree` the root's: read through its child, an
/// object in the object stream the child came from is taken for a cycle and not read (NASA's
/// slides: every element's chain broke at the root, so none was a heading).
type Above = Option<Option<(ObjectIdentifier, u8)>>;
fn heading_above(xref: &XRef, d: &Dict<'_>, tree: Option<ObjRef>, roles: Option<&Dict<'_>>, memo: &mut HashMap<ObjectIdentifier, Above>, depth: usize) -> Above {
    let id = d.obj_id();
    if let Some(r) = id.and_then(|id| memo.get(&id)) {
        return *r;
    }
    let p = match d.get_ref(b"P") {
        Some(r) if Some(r) == tree => None,
        Some(r) => xref.get::<Dict<'_>>(r.into()),
        None => d.get::<Dict<'_>>(b"P"),
    };
    let root = d.get_ref(b"P").is_some_and(|r| Some(r) == tree) || p.as_ref().is_some_and(|p| p.get::<Name<'_>>(b"Type").is_some_and(|t| t.as_ref() == b"StructTreeRoot"));
    let above = match p {
        _ if root => Some(None),
        Some(p) if depth < 32 => heading_above(xref, &p, tree, roles, memo, depth + 1),
        _ => None,
    };
    let r = above.map(|a| {
        a.or_else(|| {
            let s = d.get::<Name<'_>>(b"S").map(|n| standard(roles, n.as_ref())).unwrap_or_default();
            level(&s).zip(id).map(|(l, id)| (id, l))
        })
    });
    if let Some(id) = id {
        memo.insert(id, r);
    }
    r
}

/// Key `key`'s value in number tree `node`, an array (a page's elements by marked-content id).
/// Only that value is read: the others stay unread references.
fn number<'a>(xref: &'a XRef, node: &Dict<'a>, key: i64, depth: usize) -> Option<Array<'a>> {
    if depth > 32 {
        return None;
    }
    if let Some(nums) = node.get::<Array<'_>>(b"Nums") {
        let mut it = nums.raw_iter();
        while let Some(k) = it.next() {
            let v = it.next()?;
            if let MaybeRef::NotRef(Object::Number(k)) = k
                && k.as_i64() == key
            {
                return match v {
                    MaybeRef::Ref(r) => xref.get::<Array<'_>>(r.into()),
                    MaybeRef::NotRef(Object::Array(a)) => Some(a),
                    MaybeRef::NotRef(_) => None,
                };
            }
        }
        return None;
    }
    let kids = node.get::<Array<'_>>(b"Kids")?;
    for kid in kids.iter::<Dict<'_>>() {
        let inside = kid.get::<Array<'_>>(b"Limits").is_none_or(|l| {
            let v: Vec<i64> = l.iter::<i64>().collect();
            v.len() == 2 && v[0] <= key && key <= v[1]
        });
        if inside && let Some(a) = number(xref, &kid, key, depth + 1) {
            return Some(a);
        }
    }
    None
}

/// A heading element's own text, when it gives one.
fn heading_text(d: &Dict<'_>) -> Option<String> {
    [b"ActualText".as_slice(), b"Alt", b"T"].iter().find_map(|k| d.get::<PdfString<'_>>(*k)).map(|t| decode_text_string(t.as_bytes())).filter(|t| !t.trim().is_empty())
}

/// The standard type an element's /S maps to (through the role map, a few steps at most).
fn standard(roles: Option<&Dict<'_>>, s: &[u8]) -> Vec<u8> {
    let mut s = s.to_vec();
    for _ in 0..8 {
        match roles.and_then(|r| r.get::<Name<'_>>(s.as_slice())) {
            Some(n) if n.as_ref() != s.as_slice() => s = n.as_ref().to_vec(),
            _ => break,
        }
    }
    s
}

fn level(s: &[u8]) -> Option<u8> {
    match s {
        b"H" => Some(1),
        [b'H', d @ b'1'..=b'6'] => Some(d - b'0'),
        _ => None,
    }
}


/// Walk an element's /K. `heading` collects marked-content ids for the heading being read.
fn kids(ctx: &mut Ctx<'_>, elem: &Dict<'_>, page: Option<usize>, heading: Option<usize>, depth: usize) {
    if depth > 64 {
        return;
    }
    let page = elem.get_ref(b"Pg").and_then(|r| ctx.pages.get(&r).copied()).or(page);
    if let Some(a) = elem.get::<Array<'_>>(b"K") {
        for k in a.iter::<Object<'_>>() {
            kid(ctx, k, page, heading, depth);
        }
    } else if let Some(k) = elem.get::<Object<'_>>(b"K") {
        kid(ctx, k, page, heading, depth);
    }
}

fn kid(ctx: &mut Ctx<'_>, k: Object<'_>, page: Option<usize>, heading: Option<usize>, depth: usize) {
    ctx.seen += 1;
    if ctx.seen > MAX_ELEMENTS {
        return;
    }
    match k {
        Object::Number(n) => {
            if let Some(h) = heading {
                let h = &mut ctx.out[h];
                h.page = h.page.or(page);
                if h.page == page {
                    h.mcids.push(n.as_i64() as i32);
                }
            }
        }
        Object::Dict(d) => {
            if d.get::<Name<'_>>(b"Type").is_some_and(|t| t.as_ref() == b"MCR") {
                let pg = d.get_ref(b"Pg").and_then(|r| ctx.pages.get(&r).copied()).or(page);
                if let (Some(h), Some(id)) = (heading, d.get::<i32>(b"MCID")) {
                    let h = &mut ctx.out[h];
                    h.page = h.page.or(pg);
                    if h.page == pg {
                        h.mcids.push(id);
                    }
                }
                return;
            }
            if d.get::<Name<'_>>(b"Type").is_some_and(|t| t.as_ref() == b"OBJR") {
                return;
            }
            let s = d.get::<Name<'_>>(b"S").map(|n| standard(ctx.roles.as_ref(), n.as_ref())).unwrap_or_default();
            let mut heading = heading;
            if heading.is_none()
                && let Some(l) = level(&s)
            {
                let text = heading_text(&d);
                let pg = d.get_ref(b"Pg").and_then(|r| ctx.pages.get(&r).copied()).or(page);
                ctx.out.push(StructHeading { level: l, page: pg, mcids: Vec::new(), text });
                heading = Some(ctx.out.len() - 1);
            }
            kids(ctx, &d, page, heading, depth + 1);
        }
        Object::Array(a) => {
            for k in a.iter::<Object<'_>>() {
                kid(ctx, k, page, heading, depth + 1);
            }
        }
        _ => {}
    }
}


/// Extract the tagged semantic structure of `page`, with links matched against `links`.
/// Returns `None` when the document has no `/StructTreeRoot`, or when the tree yields no
/// semantic nodes for this page (the caller then falls back to reading order).
pub(crate) fn page_semantics(backend: &HayroBackend, page: usize, links: &[PageLink]) -> Option<PageSemantics> {
    let pdf: &Pdf = &backend.pdf;
    let xref = pdf.xref();
    let root = xref.get::<Dict<'_>>(xref.root_id())?;
    let tree = root.get::<Dict<'_>>(b"StructTreeRoot")?;
    let page_obj = pdf.pages().get(page)?;
    let page_ref = page_obj.raw().obj_id().map(ObjRef::from);
    let tree_ref = tree.obj_id().map(ObjRef::from);
    let roles = tree.get::<Dict<'_>>(b"RoleMap");
    let tr = page_obj.initial_transform(true).as_coeffs();
    let page_streams = page_stream_ids(xref, page_obj);
    let (page_annot_refs, page_annots) = page_annot_map(xref, page_obj, tr);
    let content = super::text::content(backend, page);
    let (w, h) = page_obj.render_dimensions();
    let text_page = TextPage::from_glyphs(page, Size::new(w, h), &content.glyphs);
    let link_contents = super::outline::link_contents(pdf, page, &backend.current_visibility());

    let parent_tree = tree.get::<Dict<'_>>(b"ParentTree");
    let mut seeds: Vec<(Option<ObjectIdentifier>, Dict<'_>)> = Vec::new();
    let mut elem_annots: HashMap<ObjectIdentifier, Vec<ObjRef>> = HashMap::new();
    let mut page_mcids: HashSet<i32> = HashSet::new();
    let mut unkeyed = false;

    if let (Some(pt), Some(key)) = (parent_tree.as_ref(), page_obj.raw().get::<i64>(b"StructParents"))
        && let Some(value) = number_raw(pt, key, 0)
    {
        let arr = match value {
            MaybeRef::Ref(r) => match xref.get::<Object<'_>>(r.into()) {
                Some(Object::Array(a)) => Some(a),
                _ => None,
            },
            MaybeRef::NotRef(Object::Array(a)) => Some(a),
            _ => None,
        };
        if let Some(arr) = arr {
            for (mcid, item) in arr.raw_iter().enumerate().take(MAX_STRUCT_ELEMENTS) {
                if matches!(&item, MaybeRef::NotRef(Object::Null(_))) {
                    continue;
                }
                if let Some((id, dict)) = resolve_elem(xref, item) {
                    page_mcids.insert(mcid as i32);
                    if id.is_none() {
                        unkeyed = true;
                    }
                    seeds.push((id, dict));
                }
            }
        }
    }
    if let Some(pt) = parent_tree.as_ref()
        && let Some(annots) = page_obj.raw().get::<Array<'_>>(b"Annots")
    {
        for item in annots.raw_iter().take(MAX_STRUCT_ELEMENTS) {
            let MaybeRef::Ref(ar) = item else { continue };
            let Some(ad) = xref.get::<Dict<'_>>(ar.into()) else { continue };
            let Some(key) = ad.get::<i64>(b"StructParent") else { continue };
            let Some(value) = number_raw(pt, key, 0) else { continue };
            let Some((id, dict)) = resolve_elem(xref, value) else { continue };
            if let Some(id) = id {
                elem_annots.entry(id).or_default().push(ar);
                seeds.push((Some(id), dict));
            } else {
                unkeyed = true;
                seeds.push((None, dict));
            }
        }
    }

    let mut touched: HashSet<ObjectIdentifier> = HashSet::new();
    for (id, dict) in &seeds {
        if let Some(id) = id {
            mark_ancestors(xref, tree_ref, *id, dict, &mut touched);
        }
    }

    let fast = !unkeyed && !touched.is_empty();
    let mut ctx = PageSemCtx {
        backend,
        xref,
        tree: tree.clone(),
        roles,
        page_ref,
        page_streams,
        page_annot_refs,
        page_annots: &page_annots,
        elem_annots: elem_annots.clone(),
        page_mcids,
        links,
        link_contents: &link_contents,
        used_links: HashSet::new(),
        glyphs: &content.glyphs,
        images: &content.images,
        image_mcids: &content.image_mcids,
        text_page: &text_page,
        tr,
        touched: fast.then_some(touched),
        visited: HashSet::new(),
        nodes: 0,
        steps: 0,
        truncated: false,
    };

    let mut nodes = Vec::new();
    ctx.build_root_kids(&mut nodes);
    if fast {
        if nodes.is_empty() {
            ctx.reset_for_fallback();
            ctx.build_root_kids(&mut nodes);
        } else {
            // The indexed build only walks elements this page's marked content touched. An
            // untagged figure can sit beside them; retry unindexed into a scratch tree and keep
            // the indexed nodes unless that retry finds a figure without exhausting the budget.
            let visuals_without_figure = (!content.images.is_empty() || content.paths > 0) && !has_role(&nodes, |r| matches!(r, SemanticRole::Figure));
            if visuals_without_figure {
                let fast_nodes = nodes;
                let fast_used_links = ctx.used_links.clone();
                let fast_nodes_count = ctx.nodes;
                let fast_truncated = ctx.truncated;
                ctx.reset_for_fallback();
                let mut fallback = Vec::new();
                ctx.build_root_kids(&mut fallback);
                let has_figure = has_role(&fallback, |r| matches!(r, SemanticRole::Figure));
                let hit_budget = ctx.steps > MAX_STRUCT_ELEMENTS;
                if has_figure && !hit_budget {
                    nodes = fallback;
                } else {
                    nodes = fast_nodes;
                    ctx.used_links = fast_used_links;
                    ctx.nodes = fast_nodes_count;
                    ctx.truncated = fast_truncated;
                }
            }
        }
    }
    if nodes.is_empty() {
        return None;
    }
    ctx.append_leftover_links(&mut nodes);
    Some(PageSemantics {
        page,
        source: SemanticSource::Tagged,
        nodes,
        links: links.to_vec(),
        truncated: ctx.truncated,
    })
}

fn has_role(nodes: &[SemanticNode], pred: impl Fn(SemanticRole) -> bool + Copy) -> bool {
    nodes.iter().any(|n| pred(n.role) || has_role(&n.children, pred))
}

fn resolve_elem<'a>(xref: &'a XRef, m: MaybeRef<Object<'a>>) -> Option<(Option<ObjectIdentifier>, Dict<'a>)> {
    match m {
        MaybeRef::Ref(r) => match xref.get::<Object<'a>>(r.into())? {
            Object::Dict(d) => Some((Some(r.into()), d)),
            _ => None,
        },
        MaybeRef::NotRef(Object::Dict(d)) => Some((None, d)),
        _ => None,
    }
}

fn mark_ancestors<'a>(xref: &'a XRef, tree_ref: Option<ObjRef>, seed_id: ObjectIdentifier, seed: &Dict<'a>, touched: &mut HashSet<ObjectIdentifier>) {
    touched.insert(seed_id);
    let mut seen = HashSet::new();
    seen.insert(seed_id);
    let mut cur = seed.clone();
    for _ in 0..MAX_DEPTH {
        let Some(pr) = cur.get_ref(b"P") else { break };
        if Some(pr) == tree_ref {
            break;
        }
        let Some(parent) = xref.get::<Dict<'a>>(pr.into()) else { break };
        if parent.get::<Name<'_>>(b"Type").is_some_and(|t| t.as_ref() == b"StructTreeRoot") {
            break;
        }
        let pid: ObjectIdentifier = pr.into();
        if !seen.insert(pid) {
            break;
        }
        touched.insert(pid);
        cur = parent;
    }
}

fn number_raw<'a>(node: &Dict<'a>, key: i64, depth: usize) -> Option<MaybeRef<Object<'a>>> {
    if depth > 32 {
        return None;
    }
    if let Some(nums) = node.get::<Array<'a>>(b"Nums") {
        let mut it = nums.raw_iter();
        while let Some(k) = it.next() {
            let v = it.next()?;
            if let MaybeRef::NotRef(Object::Number(kn)) = k
                && kn.as_i64() == key
            {
                return Some(v);
            }
        }
        return None;
    }
    let kids = node.get::<Array<'a>>(b"Kids")?;
    for kid in kids.iter::<Dict<'a>>() {
        let inside = kid.get::<Array<'a>>(b"Limits").is_none_or(|l| {
            let v: Vec<i64> = l.iter::<i64>().collect();
            v.len() == 2 && v[0] <= key && key <= v[1]
        });
        if inside && let Some(v) = number_raw(&kid, key, depth + 1) {
            return Some(v);
        }
    }
    None
}

fn page_stream_ids(xref: &XRef, page: &Page<'_>) -> HashSet<ObjectIdentifier> {
    let mut out = HashSet::new();
    let raw = page.raw();
    if let Some(r) = raw.get_ref(b"Contents") {
        match xref.get::<Object<'_>>(r.into()) {
            Some(Object::Stream(_)) => {
                out.insert(r.into());
            }
            Some(Object::Array(a)) => {
                for item in a.raw_iter() {
                    if let MaybeRef::Ref(sr) = item {
                        out.insert(sr.into());
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(a) = raw.get::<Array<'_>>(b"Contents") {
        for item in a.raw_iter() {
            if let MaybeRef::Ref(sr) = item {
                out.insert(sr.into());
            }
        }
    }
    out
}

#[derive(Clone)]
struct AnnotInfo {
    rect: Option<Rect>,
    contents: Option<String>,
}

fn transform_points(tr: [f64; 6], pts: &[[f64; 2]]) -> Option<Rect> {
    let mut rect = Rect::EMPTY;
    for &[x, y] in pts {
        let px = (tr[0] * x + tr[2] * y + tr[4]) as f32;
        let py = (tr[1] * x + tr[3] * y + tr[5]) as f32;
        if !px.is_finite() || !py.is_finite() {
            return None;
        }
        rect.add_point(Point::new(px, py));
    }
    (!rect.is_empty()).then_some(rect)
}

fn annot_info_from(d: &Dict<'_>, tr: [f64; 6]) -> AnnotInfo {
    let rect = d
        .get::<Array<'_>>(b"Rect")
        .and_then(|a| {
            let v: Vec<f64> = a.iter::<f64>().collect();
            (v.len() == 4).then_some([v[0], v[1], v[2], v[3]])
        })
        .and_then(|r| transform_points(tr, &[[r[0], r[1]], [r[2], r[1]], [r[0], r[3]], [r[2], r[3]]]));
    let contents = d.get::<PdfString<'_>>(b"Contents").map(|s| decode_text_string(s.as_bytes())).and_then(|s| a11y::clean_text(&s));
    AnnotInfo { rect, contents }
}

fn page_annot_map(xref: &XRef, page: &Page<'_>, tr: [f64; 6]) -> (HashSet<ObjRef>, HashMap<ObjRef, AnnotInfo>) {
    let mut refs = HashSet::new();
    let mut map = HashMap::new();
    let Some(annots) = page.raw().get::<Array<'_>>(b"Annots") else { return (refs, map) };
    for item in annots.raw_iter().take(MAX_STRUCT_ELEMENTS) {
        let MaybeRef::Ref(r) = item else { continue };
        refs.insert(r);
        if let Some(d) = xref.get::<Dict<'_>>(r.into()) {
            map.insert(r, annot_info_from(&d, tr));
        }
    }
    (refs, map)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Heading(u8),
    Paragraph,
    Figure,
    Link,
    List,
    ListItem,
    Table,
    Row,
    HeaderCell,
    DataCell,
    Flatten,
}

fn kind_of_s(s: &[u8]) -> Kind {
    match s {
        b"H" | b"Title" => Kind::Heading(1),
        [b'H', d @ b'1'..=b'6'] => Kind::Heading(d - b'0'),
        b"P" | b"Caption" | b"BlockQuote" | b"Note" | b"Code" => Kind::Paragraph,
        b"Figure" => Kind::Figure,
        b"Link" => Kind::Link,
        b"L" => Kind::List,
        b"LI" => Kind::ListItem,
        b"Table" => Kind::Table,
        b"TR" => Kind::Row,
        b"TH" => Kind::HeaderCell,
        b"TD" => Kind::DataCell,
        _ => Kind::Flatten,
    }
}

fn is_mcr(d: &Dict<'_>) -> bool {
    d.get::<Name<'_>>(b"Type").is_some_and(|t| t.as_ref() == b"MCR")
}

fn is_objr(d: &Dict<'_>) -> bool {
    d.get::<Name<'_>>(b"Type").is_some_and(|t| t.as_ref() == b"OBJR")
}

#[derive(Default, Clone)]
struct Scan {
    mcids: HashSet<i32>,
    objrs: Vec<ObjRef>,
    saw_other_page: bool,
}

enum Item<'a> {
    Elem(Option<ObjectIdentifier>, Dict<'a>),
    Mcid(i64),
    Array(Array<'a>),
    Other,
}

struct PageSemCtx<'a> {
    backend: &'a HayroBackend,
    xref: &'a XRef,
    tree: Dict<'a>,
    roles: Option<Dict<'a>>,
    page_ref: Option<ObjRef>,
    page_streams: HashSet<ObjectIdentifier>,
    page_annot_refs: HashSet<ObjRef>,
    page_annots: &'a HashMap<ObjRef, AnnotInfo>,
    elem_annots: HashMap<ObjectIdentifier, Vec<ObjRef>>,
    page_mcids: HashSet<i32>,
    links: &'a [PageLink],
    link_contents: &'a [(Rect, String)],
    used_links: HashSet<u32>,
    glyphs: &'a [RawGlyph],
    images: &'a [Quad],
    image_mcids: &'a [(i32, Quad)],
    text_page: &'a TextPage,
    tr: [f64; 6],
    touched: Option<HashSet<ObjectIdentifier>>,
    visited: HashSet<ObjectIdentifier>,
    nodes: usize,
    steps: usize,
    truncated: bool,
}

impl<'a> PageSemCtx<'a> {
    fn reset_for_fallback(&mut self) {
        self.touched = None;
        self.visited.clear();
        self.nodes = 0;
        self.steps = 0;
        self.truncated = false;
        self.used_links.clear();
    }

    fn charge(&mut self) -> bool {
        self.steps += 1;
        if self.steps > MAX_STRUCT_ELEMENTS {
            self.truncated = true;
            false
        } else {
            true
        }
    }

    fn reserve_node(&mut self) -> bool {
        if self.nodes >= MAX_NODES_PER_PAGE {
            self.truncated = true;
            false
        } else {
            self.nodes += 1;
            true
        }
    }

    fn classify(&self, m: MaybeRef<Object<'a>>) -> Item<'a> {
        let xref = self.xref;
        match m {
            MaybeRef::Ref(r) => match xref.get::<Object<'a>>(r.into()) {
                Some(Object::Dict(d)) => Item::Elem(Some(r.into()), d),
                Some(Object::Array(a)) => Item::Array(a),
                Some(Object::Number(n)) => Item::Mcid(n.as_i64()),
                _ => Item::Other,
            },
            MaybeRef::NotRef(o) => match o {
                Object::Dict(d) => Item::Elem(None, d),
                Object::Array(a) => Item::Array(a),
                Object::Number(n) => Item::Mcid(n.as_i64()),
                _ => Item::Other,
            },
        }
    }

    fn raw_kids(&mut self, elem: &Dict<'a>) -> Vec<MaybeRef<Object<'a>>> {
        let mut out = Vec::new();
        let push = |m: MaybeRef<Object<'a>>, out: &mut Vec<MaybeRef<Object<'a>>>, truncated: &mut bool| {
            if out.len() >= MAX_STRUCT_ELEMENTS {
                *truncated = true;
            } else {
                out.push(m);
            }
        };
        if let Some(a) = elem.get::<Array<'a>>(b"K") {
            for it in a.raw_iter() {
                push(it, &mut out, &mut self.truncated);
            }
        } else if let Some(k) = elem.get_raw::<Object<'a>>(b"K") {
            match k {
                MaybeRef::Ref(r) => push(MaybeRef::Ref(r), &mut out, &mut self.truncated),
                MaybeRef::NotRef(Object::Array(a)) => {
                    for it in a.raw_iter() {
                        push(it, &mut out, &mut self.truncated);
                    }
                }
                other => push(other, &mut out, &mut self.truncated),
            }
        }
        out
    }

    fn child_page(&self, d: &Dict<'a>, inherited: Option<bool>) -> Option<bool> {
        match d.get_ref(b"Pg") {
            Some(r) => Some(self.page_ref.is_some_and(|p| p == r)),
            None => inherited,
        }
    }

    fn mcid_on_page(&self, pg: Option<bool>, mcid: i32) -> bool {
        match pg {
            Some(v) => v,
            None => self.touched.is_some() || self.page_mcids.contains(&mcid),
        }
    }

    fn standard_s(&self, d: &Dict<'a>) -> Vec<u8> {
        d.get::<Name<'a>>(b"S").map(|n| standard(self.roles.as_ref(), n.as_ref())).unwrap_or_default()
    }

    fn explicit_text(&self, d: &Dict<'a>) -> Option<String> {
        [b"Alt".as_slice(), b"ActualText"].iter().find_map(|k| {
            d.get::<PdfString<'a>>(*k)
                .map(|s| decode_text_string(s.as_bytes()))
                .and_then(|s| a11y::clean_text(&s))
        })
    }

    fn annot_info(&self, r: ObjRef) -> Option<AnnotInfo> {
        if let Some(i) = self.page_annots.get(&r) {
            return Some(i.clone());
        }
        let d = self.xref.get::<Dict<'a>>(r.into())?;
        Some(annot_info_from(&d, self.tr))
    }

    fn scan_value(&mut self, m: MaybeRef<Object<'a>>, page_ctx: Option<bool>, include_semantic: bool, depth: usize, seen: &mut HashSet<ObjectIdentifier>, out: &mut Scan) {
        if depth > MAX_DEPTH {
            self.truncated = true;
            return;
        }
        if !self.charge() {
            return;
        }
        match self.classify(m) {
            Item::Mcid(n) => {
                if let Ok(mcid) = i32::try_from(n)
                    && self.mcid_on_page(page_ctx, mcid)
                {
                    out.mcids.insert(mcid);
                }
            }
            Item::Array(a) => {
                for it in a.raw_iter() {
                    self.scan_value(it, page_ctx, include_semantic, depth + 1, seen, out);
                    if self.steps > MAX_STRUCT_ELEMENTS {
                        break;
                    }
                }
            }
            Item::Elem(id, dict) => {
                if matches!(self.child_page(&dict, None), Some(false)) {
                    out.saw_other_page = true;
                }
                if is_mcr(&dict) {
                    let pg = self.child_page(&dict, page_ctx);
                    // Only MCIDs of the page's own content streams map through /StructParents;
                    // an /MCR naming a Form XObject's /Stm keeps that stream's numbering.
                    let stm_ok = match dict.get_ref(b"Stm") {
                        Some(s) => self.page_streams.contains(&s.into()),
                        None => true,
                    };
                    if stm_ok
                        && let Some(mcid) = dict.get::<i32>(b"MCID")
                        && self.mcid_on_page(pg, mcid)
                    {
                        out.mcids.insert(mcid);
                    }
                    return;
                }
                if is_objr(&dict) {
                    let ar = dict.get_ref(b"Obj");
                    let pg = self.child_page(&dict, page_ctx);
                    let on = match pg {
                        Some(v) => v,
                        None => ar.is_some_and(|r| self.page_annot_refs.contains(&r)),
                    };
                    if on
                        && let Some(r) = ar
                        && !out.objrs.contains(&r)
                    {
                        out.objrs.push(r);
                    }
                    return;
                }
                let s = self.standard_s(&dict);
                if s.as_slice() == b"Artifact" {
                    return;
                }
                let semantic = !matches!(kind_of_s(&s), Kind::Flatten);
                if semantic && !include_semantic {
                    return;
                }
                if let Some(id) = id
                    && !seen.insert(id)
                {
                    return;
                }
                let child_page = self.child_page(&dict, page_ctx);
                let kids = self.raw_kids(&dict);
                for k in kids {
                    self.scan_value(k, child_page, include_semantic, depth + 1, seen, out);
                    if self.steps > MAX_STRUCT_ELEMENTS {
                        break;
                    }
                }
            }
            Item::Other => {}
        }
    }

    fn scan_element_kids(&mut self, elem: &Dict<'a>, page_ctx: Option<bool>, include_semantic: bool, depth: usize, seen: &mut HashSet<ObjectIdentifier>, out: &mut Scan) {
        let kids = self.raw_kids(elem);
        for k in kids {
            self.scan_value(k, page_ctx, include_semantic, depth + 1, seen, out);
            if self.steps > MAX_STRUCT_ELEMENTS {
                break;
            }
        }
    }

    fn scan_text(&self, mcids: &HashSet<i32>) -> Option<String> {
        if mcids.is_empty() {
            return None;
        }
        let list: Vec<i32> = mcids.iter().copied().collect();
        crate::outline::heading_text(self.glyphs, &list).map(|(t, _)| t).and_then(|t| a11y::clean_text(&t))
    }

    fn mcid_rect(&self, mcids: &HashSet<i32>) -> Rect {
        let mut rect = Rect::EMPTY;
        for g in self.glyphs {
            if !g.invisible && g.mcid.is_some_and(|m| mcids.contains(&m)) {
                rect = rect.union(&g.quad.bbox());
            }
        }
        for (mcid, q) in self.image_mcids {
            if mcids.contains(mcid) {
                rect = rect.union(&q.bbox());
            }
        }
        rect
    }

    fn scan_rect(&self, scan: &Scan) -> Rect {
        let mut rect = self.mcid_rect(&scan.mcids);
        for ar in &scan.objrs {
            if let Some(info) = self.annot_info(*ar)
                && let Some(r) = info.rect
            {
                rect = if rect.is_empty() { r } else { rect.union(&r) };
            }
        }
        rect
    }

    fn bbox_rect(&self, dict: &Dict<'a>) -> Option<Rect> {
        let bbox_of = |d: &Dict<'a>| -> Option<[f64; 4]> {
            let a = d.get::<Array<'a>>(b"BBox")?;
            let v: Vec<f64> = a.iter::<f64>().collect();
            (v.len() == 4 && v.iter().all(|x| x.is_finite())).then_some([v[0], v[1], v[2], v[3]])
        };
        let layout_bbox = |d: &Dict<'a>| -> Option<[f64; 4]> {
            let is_layout = d.get::<Name<'a>>(b"O").is_none_or(|o| o.as_ref() == b"Layout");
            is_layout.then(|| bbox_of(d)).flatten()
        };
        let bbox = dict
            .get::<Dict<'a>>(b"A")
            .and_then(|a| layout_bbox(&a))
            .or_else(|| dict.get::<Array<'a>>(b"A").and_then(|arr| arr.iter::<Dict<'a>>().find_map(|a| layout_bbox(&a))))
            .or_else(|| bbox_of(dict))?;
        transform_points(self.tr, &[[bbox[0], bbox[1]], [bbox[2], bbox[1]], [bbox[0], bbox[3]], [bbox[2], bbox[3]]])
    }

    fn fallback_image_rect(&self) -> Option<Rect> {
        let mut unmatched = Vec::new();
        for q in self.images {
            if !self.image_mcids.iter().any(|(_, mq)| mq == q) {
                let r = q.bbox();
                if !r.is_empty() {
                    unmatched.push(r);
                }
            }
        }
        if unmatched.len() == 1 {
            return Some(unmatched[0]);
        }
        if self.images.len() == 1 {
            let r = self.images[0].bbox();
            if !r.is_empty() {
                return Some(r);
            }
        }
        None
    }

    fn build_root_kids(&mut self, out: &mut Vec<SemanticNode>) {
        let root = self.tree.clone();
        let kids = self.raw_kids(&root);
        for k in kids {
            self.build_item(k, None, false, 0, true, out);
            if self.steps > MAX_STRUCT_ELEMENTS {
                break;
            }
        }
    }

    fn build_item(&mut self, m: MaybeRef<Object<'a>>, inherited: Option<bool>, parent_touched: bool, depth: usize, top_level: bool, out: &mut Vec<SemanticNode>) {
        if depth > MAX_DEPTH {
            self.truncated = true;
            return;
        }
        if !self.charge() {
            return;
        }
        match self.classify(m) {
            Item::Array(a) => {
                for it in a.raw_iter() {
                    self.build_item(it, inherited, parent_touched, depth + 1, top_level, out);
                    if self.steps > MAX_STRUCT_ELEMENTS {
                        break;
                    }
                }
            }
            Item::Elem(id, dict) => {
                if is_mcr(&dict) || is_objr(&dict) {
                    return;
                }
                let child_page = self.child_page(&dict, inherited);
                let allowed = match &self.touched {
                    Some(touched) => match id {
                        Some(id) => touched.contains(&id) || (parent_touched && child_page == Some(true)),
                        None => parent_touched,
                    },
                    None => true,
                };
                if !allowed {
                    return;
                }
                if let Some(id) = id
                    && !self.visited.insert(id)
                {
                    return;
                }
                let s = self.standard_s(&dict);
                if s.as_slice() == b"Artifact" {
                    return;
                }
                let kind = kind_of_s(&s);
                if kind == Kind::Flatten {
                    let before = out.len();
                    let kids = self.raw_kids(&dict);
                    for k in kids {
                        self.build_item(k, child_page, true, depth + 1, top_level, out);
                        if self.steps > MAX_STRUCT_ELEMENTS {
                            break;
                        }
                    }
                    if top_level && out.len() == before {
                        let mut scan = Scan::default();
                        let mut seen = HashSet::new();
                        if let Some(id) = id {
                            seen.insert(id);
                        }
                        self.scan_element_kids(&dict, child_page, false, depth + 1, &mut seen, &mut scan);
                        let explicit = self.explicit_text(&dict);
                        let label = explicit.or_else(|| self.scan_text(&scan.mcids));
                        let rect = self.scan_rect(&scan);
                        out.extend(self.finish_node(SemanticRole::Paragraph, rect, label, None, None, Vec::new()));
                    }
                } else {
                    let nodes = self.build_role_node(kind, id, &dict, child_page, depth + 1);
                    out.extend(nodes);
                }
            }
            _ => {}
        }
    }

    fn build_children(&mut self, dict: &Dict<'a>, own_page: Option<bool>, depth: usize) -> Vec<SemanticNode> {
        if depth > MAX_DEPTH {
            self.truncated = true;
            return Vec::new();
        }
        let mut out = Vec::new();
        let kids = self.raw_kids(dict);
        for k in kids {
            self.build_item(k, own_page, true, depth + 1, false, &mut out);
            if self.steps > MAX_STRUCT_ELEMENTS {
                break;
            }
        }
        out
    }

    fn build_role_node(&mut self, kind: Kind, id: Option<ObjectIdentifier>, dict: &Dict<'a>, own_page: Option<bool>, depth: usize) -> Vec<SemanticNode> {
        if depth > MAX_DEPTH {
            self.truncated = true;
            return Vec::new();
        }
        if !self.charge() {
            return Vec::new();
        }
        let explicit = self.explicit_text(dict);
        let include_semantic = !matches!(kind, Kind::ListItem);
        let mut scan = Scan::default();
        let mut seen = HashSet::new();
        if let Some(id) = id {
            seen.insert(id);
        }
        self.scan_element_kids(dict, own_page, include_semantic, depth + 1, &mut seen, &mut scan);
        let full_scan = if include_semantic {
            None
        } else {
            let mut full = Scan::default();
            let mut seen_full = HashSet::new();
            if let Some(id) = id {
                seen_full.insert(id);
            }
            self.scan_element_kids(dict, own_page, true, depth + 1, &mut seen_full, &mut full);
            Some(full)
        };
        let children = match kind {
            Kind::Figure | Kind::Link => Vec::new(),
            _ => self.build_children(dict, own_page, depth + 1),
        };

        match kind {
            Kind::Heading(level) => {
                let label = explicit.clone().or_else(|| self.scan_text(&scan.mcids));
                let rect = self.scan_rect(&scan);
                self.finish_node(SemanticRole::Heading { level }, rect, label, None, None, children)
            }
            Kind::Paragraph => {
                let label = explicit.or_else(|| self.scan_text(&scan.mcids));
                let rect = self.scan_rect(&scan);
                self.finish_node(SemanticRole::Paragraph, rect, label, None, None, children)
            }
            Kind::HeaderCell => {
                let label = explicit.or_else(|| self.scan_text(&scan.mcids));
                let rect = self.scan_rect(&scan);
                self.finish_node(SemanticRole::HeaderCell, rect, label, None, None, children)
            }
            Kind::DataCell => {
                let label = explicit.or_else(|| self.scan_text(&scan.mcids));
                let rect = self.scan_rect(&scan);
                self.finish_node(SemanticRole::DataCell, rect, label, None, None, children)
            }
            Kind::List | Kind::Table | Kind::Row => {
                let role = match kind {
                    Kind::List => SemanticRole::List,
                    Kind::Table => SemanticRole::Table,
                    _ => SemanticRole::Row,
                };
                let rect = self.scan_rect(&scan);
                self.finish_node(role, rect, explicit, None, None, children)
            }
            Kind::ListItem => {
                let label = explicit.or_else(|| self.scan_text(&scan.mcids));
                let rect = self.scan_rect(full_scan.as_ref().unwrap_or(&scan));
                self.finish_node(SemanticRole::ListItem, rect, label, None, None, children)
            }
            Kind::Figure => {
                if scan.mcids.is_empty() && own_page == Some(false) {
                    return Vec::new();
                }
                let mut rect = self.mcid_rect(&scan.mcids);
                let other_page = own_page == Some(false) || (own_page.is_none() && scan.mcids.is_empty() && scan.saw_other_page);
                if rect.is_empty()
                    && !other_page
                    && let Some(r) = self.bbox_rect(dict)
                {
                    rect = r;
                }
                if rect.is_empty()
                    && !other_page
                    && let Some(r) = self.fallback_image_rect()
                {
                    rect = r;
                }
                self.finish_node(SemanticRole::Figure, rect, explicit, None, None, children)
            }
            Kind::Link => {
                let mut annot_refs = scan.objrs.clone();
                if let Some(id) = id
                    && let Some(more) = self.elem_annots.get(&id)
                {
                    for r in more {
                        if !annot_refs.contains(r) {
                            annot_refs.push(*r);
                        }
                    }
                }
                let mut annot_rect = Rect::EMPTY;
                let mut annot_contents: Option<String> = None;
                for r in &annot_refs {
                    if let Some(info) = self.annot_info(*r) {
                        if let Some(ar) = info.rect {
                            annot_rect = if annot_rect.is_empty() { ar } else { annot_rect.union(&ar) };
                        }
                        if annot_contents.is_none() {
                            annot_contents = info.contents;
                        }
                    }
                }
                let text_rect = self.scan_rect(&scan);
                let rect = if !annot_rect.is_empty() { annot_rect } else { text_rect };
                let mut matched: Option<usize> = None;
                if !rect.is_empty() {
                    for (i, l) in self.links.iter().enumerate() {
                        let iu = u32::try_from(i).unwrap_or(u32::MAX);
                        if self.used_links.contains(&iu) {
                            continue;
                        }
                        if let Some(lr) = a11y::link_rect(l)
                            && a11y::rect_close(&rect, &lr, 1.0)
                        {
                            matched = Some(i);
                            break;
                        }
                    }
                }
                let target = matched
                    .and_then(|i| self.links.get(i))
                    .and_then(|l| a11y::target_label(&l.target, &|p| self.backend.page_label(p)));
                let label_raw = explicit
                    .clone()
                    .or_else(|| self.scan_text(&scan.mcids))
                    .or_else(|| a11y::text_in_rect(self.text_page, &rect))
                    .or(annot_contents)
                    .or_else(|| target.clone());
                let Some(label_raw) = label_raw.and_then(|s| a11y::clean_text(&s)) else { return Vec::new() };
                let target_clean = target.and_then(|s| a11y::clean_text(&s));
                let description = target_clean.filter(|t| t != &label_raw);
                let link = matched.and_then(|i| u32::try_from(i).ok());
                let out = self.finish_node(SemanticRole::Link, rect, Some(label_raw), description, link, children);
                if !out.is_empty()
                    && let Some(i) = matched
                    && let Ok(iu) = u32::try_from(i)
                {
                    self.used_links.insert(iu);
                }
                out
            }
            Kind::Flatten => Vec::new(),
        }
    }

    fn finish_node(
        &mut self,
        role: SemanticRole,
        mut rect: Rect,
        label: Option<String>,
        description: Option<String>,
        link: Option<u32>,
        children: Vec<SemanticNode>,
    ) -> Vec<SemanticNode> {
        for c in &children {
            if valid_rect(&c.rect) {
                rect = if valid_rect(&rect) { rect.union(&c.rect) } else { c.rect };
            }
        }
        if !valid_rect(&rect) {
            return children;
        }
        let label = label.and_then(|s| a11y::clean_text(&s)).map(|s| a11y::cap_text(&s, &mut self.truncated));
        let description = description.and_then(|s| a11y::clean_text(&s)).map(|s| a11y::cap_text(&s, &mut self.truncated));
        if label.is_none() && children.is_empty() && !matches!(role, SemanticRole::Figure) {
            return Vec::new();
        }
        if !self.reserve_node() {
            return children;
        }
        vec![SemanticNode { role, rect, label, description, link, children }]
    }

    fn append_leftover_links(&mut self, out: &mut Vec<SemanticNode>) {
        for i in 0..self.links.len() {
            let iu = u32::try_from(i).unwrap_or(u32::MAX);
            if self.used_links.contains(&iu) {
                continue;
            }
            let Some(link) = self.links.get(i) else { continue };
            let Some(rect) = a11y::link_rect(link) else { continue };
            let target = a11y::target_label(&link.target, &|p| self.backend.page_label(p));
            let overlap = a11y::text_in_rect(self.text_page, &rect).and_then(|s| a11y::clean_text(&s));
            let contents = self
                .link_contents
                .iter()
                .find(|(r, _)| a11y::rect_close(r, &rect, 1.0))
                .and_then(|(_, s)| a11y::clean_text(s));
            let label_raw = overlap.or(contents).or_else(|| target.clone());
            let Some(label_raw) = label_raw.and_then(|s| a11y::clean_text(&s)) else { continue };
            let target_clean = target.and_then(|s| a11y::clean_text(&s));
            let description = target_clean.filter(|t| t != &label_raw);
            let nodes = self.finish_node(SemanticRole::Link, rect, Some(label_raw), description, u32::try_from(i).ok(), Vec::new());
            if nodes.is_empty() {
                continue;
            }
            self.used_links.insert(iu);
            out.extend(nodes);
        }
    }
}

fn valid_rect(r: &Rect) -> bool {
    r.x0.is_finite() && r.y0.is_finite() && r.x1.is_finite() && r.y1.is_finite() && r.x1 > r.x0 && r.y1 > r.y0
}
