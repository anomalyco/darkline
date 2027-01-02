//! Annotation removal and family closure for redaction: appearance-stream operations of
//! surviving annotations, annotation kind classification, recording of removed inline
//! annotations, and the purge pass over every page's `/Annots`.

use crate::edit::annots::set_annots_on;
use crate::edit::content::{Operation, parse};
use crate::edit::tree::{
    NON_ANNOT_SUBTYPES, NON_ANNOT_TYPES, is_field_or_widget_dict, unique_annot_holders,
};
use crate::pdf::{Dict, EditDoc, Obj, Ref};
use reader_core::Result;
use std::collections::{HashMap, HashSet};

/// What the surviving annotations draw through their appearance streams (N, then R and D as a
/// fallback): a form XObject may inherit the page's resources, so the names it draws with stay
/// when the page's are pruned.
pub(super) fn appearance_ops(d: &EditDoc, annots: &[Obj]) -> Vec<Operation> {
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

const ANNOT_SUBTYPES: &[&[u8]] = &[
    b"Text", b"Link", b"FreeText", b"Line", b"Square", b"Circle", b"Polygon", b"PolyLine",
    b"Highlight", b"Underline", b"Squiggly", b"StrikeOut", b"Stamp", b"Caret", b"Ink",
    b"Popup", b"FileAttachment", b"Sound", b"Movie", b"Widget", b"Screen", b"PrinterMark",
    b"TrapNet", b"Watermark", b"3D", b"Redact", b"RichMedia", b"Projection",
];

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
pub(super) struct AnnotKinds {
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

/// A removed annotation is a valid family member when it is an annotation, or when it is one of
/// the removed seeds and nothing proves it is not an annotation.
fn is_family_member(kinds: &mut AnnotKinds, d: &EditDoc, seeds: &HashSet<Ref>, r: Ref) -> bool {
    kinds.is_annot(d, r) || (seeds.contains(&r) && !kinds.is_non_annot(d, r))
}

/// Record validated `/Popup` and `Popup -> /Parent` refs for a removed inline annotation dict.
pub(super) fn record_inline_family(d: &EditDoc, ad: &Dict, kinds: &mut AnnotKinds, removed: &mut HashSet<Ref>) {
    if classify_annot_dict(d, ad) == AnnotKind::NonAnnot {
        return;
    }
    if let Some(pop) = d.dict_ref(ad, b"Popup")
        && kinds.is_popup(d, pop)
    {
        removed.insert(pop);
    }
    if d.dict_is_name(ad, b"Subtype", b"Popup")
        && let Some(par) = d.dict_ref(ad, b"Parent")
        && kinds.is_annot(d, par)
    {
        removed.insert(par);
    }
}

/// Removed inline widget/movie metadata for form scrubbing and action sweeping.
#[derive(Default)]
pub(super) struct RemovedInline {
    pub(super) gone_parents: HashSet<Ref>,
    pub(super) widgets: Vec<Dict>,
    pub(super) movies: Vec<String>,
}

impl RemovedInline {
    pub(super) fn record(&mut self, d: &EditDoc, ad: &Dict) {
        if d.dict_is_name(ad, b"Subtype", b"Movie")
            && let Some(Obj::Str(t)) = ad.get(b"T").map(|o| d.resolve(o))
        {
            let s = crate::util::decode_text(&t);
            if !s.is_empty() {
                self.movies.push(s);
            }
        }
        if is_field_or_widget_dict(d, ad) {
            if ad.has(b"T") {
                self.widgets.push(ad.clone());
            } else if let Some(par) = d.dict_ref(ad, b"Parent") {
                self.gone_parents.insert(par);
            }
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.gone_parents.is_empty() && self.widgets.is_empty() && self.movies.is_empty()
    }
}

#[derive(Clone, Copy)]
enum Node {
    Indirect(Ref),
    Inline(usize),
}

/// The `/Popup`, `/Parent` and `/IRT` edges of an annotation dict.
struct Links {
    popup: Option<Ref>,
    parent: Option<Ref>,
    irt: Option<Ref>,
}

/// Reverse edge index over the annotation/popup family members reachable from the removed set.
struct FamilyGraph {
    kinds: AnnotKinds,
    seeds: HashSet<Ref>,
    by_parent: HashMap<Ref, Vec<Node>>,
    by_popup: HashMap<Ref, Vec<Node>>,
    irt_rev: HashMap<Ref, Vec<Node>>,
    index_q: Vec<Ref>,
    indexed: HashSet<Ref>,
    inline_meta: Vec<(Ref, usize, Dict)>,
}

impl FamilyGraph {
    fn new(seeds: HashSet<Ref>) -> Self {
        FamilyGraph {
            kinds: AnnotKinds::default(),
            seeds,
            by_parent: HashMap::new(),
            by_popup: HashMap::new(),
            irt_rev: HashMap::new(),
            index_q: Vec::new(),
            indexed: HashSet::new(),
            inline_meta: Vec::new(),
        }
    }

    fn is_member(&mut self, d: &EditDoc, r: Ref) -> bool {
        let kinds = &mut self.kinds;
        is_family_member(kinds, d, &self.seeds, r)
    }

    fn index_edges(&mut self, d: &EditDoc, node: Node, is_popup: bool, links: Links) {
        if let Some(pop) = links.popup
            && self.kinds.is_popup(d, pop)
        {
            self.by_popup.entry(pop).or_default().push(node);
            self.index_q.push(pop);
        }
        if is_popup
            && let Some(par) = links.parent
            && self.is_member(d, par)
        {
            self.by_parent.entry(par).or_default().push(node);
            self.index_q.push(par);
        }
        if let Some(irt) = links.irt
            && self.is_member(d, irt)
        {
            self.irt_rev.entry(irt).or_default().push(node);
            self.index_q.push(irt);
        }
    }
}

/// The annotations `removed` plus their indirect/inline popup and `/IRT` reply family (including
/// unlisted intermediates), out of every page's `/Annots`; returns how many entries that took.
pub(super) fn purge_annots(d: &mut EditDoc, removed: &mut HashSet<Ref>, removed_inline: &mut Vec<Dict>) -> Result<usize> {
    if removed.is_empty() {
        return Ok(0);
    }
    let holders = unique_annot_holders(d);
    let mut graph = FamilyGraph::new(removed.clone());
    graph.index_q.extend(removed.iter().copied());

    for (pid, holder, list) in &holders {
        let hkey = holder.unwrap_or(*pid);
        for (idx, item) in list.iter().enumerate() {
            if let Some(a) = d.resolve_ref(item) {
                if graph.is_member(d, a) {
                    graph.index_q.push(a);
                }
            } else if let Obj::Dict(ad) = item
                && is_annot_dict(d, ad)
                && (ad.has(b"Popup") || ad.has(b"IRT") || (d.dict_is_name(ad, b"Subtype", b"Popup") && ad.has(b"Parent")))
            {
                let id = graph.inline_meta.len();
                graph.inline_meta.push((hkey, idx, ad.clone()));
                let is_popup = d.dict_is_name(ad, b"Subtype", b"Popup");
                graph.index_edges(
                    d,
                    Node::Inline(id),
                    is_popup,
                    Links { popup: d.dict_ref(ad, b"Popup"), parent: d.dict_ref(ad, b"Parent"), irt: d.dict_ref(ad, b"IRT") },
                );
            }
        }
    }

    // Index every reachable validated family member once using `d.key` (catching unlisted replies).
    while let Some(a) = graph.index_q.pop() {
        if !graph.indexed.insert(a) {
            continue;
        }
        if !graph.is_member(d, a) {
            continue;
        }
        let is_popup = graph.kinds.is_popup(d, a);
        graph.index_edges(
            d,
            Node::Indirect(a),
            is_popup,
            Links { popup: d.key_ref(a, b"Popup"), parent: is_popup.then(|| d.key_ref(a, b"Parent")).flatten(), irt: d.key_ref(a, b"IRT") },
        );
    }

    let FamilyGraph { mut kinds, seeds, mut by_parent, mut by_popup, mut irt_rev, inline_meta, .. } = graph;

    // Single linear BFS closure from `removed` (only following `Popup -> /Parent` for removed popups).
    let mut visited: HashSet<Ref> = HashSet::new();
    let mut queue: Vec<Ref> = removed.iter().copied().collect();
    let mut inline_taken = vec![false; inline_meta.len()];
    let mut drop_inline: HashMap<Ref, HashSet<usize>> = HashMap::new();
    while let Some(r) = queue.pop() {
        if !visited.insert(r) {
            continue;
        }
        let allow_forward = is_family_member(&mut kinds, d, &seeds, r);
        if allow_forward
            && let Some(pop) = d.key_ref(r, b"Popup")
            && kinds.is_popup(d, pop)
            && removed.insert(pop)
        {
            queue.push(pop);
        }
        if kinds.is_popup(d, r)
            && let Some(par) = d.key_ref(r, b"Parent")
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
                        removed_inline.push(ad.clone());
                        let before = removed.len();
                        record_inline_family(d, ad, &mut kinds, removed);
                        if removed.len() > before {
                            for key in [b"Popup".as_slice(), b"Parent"] {
                                if let Some(nr) = d.dict_ref(ad, key)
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
    for (pid, holder, list) in holders {
        let hkey = holder.unwrap_or(pid);
        let inline_drop = drop_inline.get(&hkey);
        let before = list.len();
        let keep: Vec<Obj> = list
            .into_iter()
            .enumerate()
            .filter(|(idx, a)| {
                !(inline_drop.is_some_and(|s| s.contains(idx))
                    || d.resolve_ref(a).is_some_and(|r| removed.contains(&r)))
            })
            .map(|(_, a)| a)
            .collect();
        if keep.len() != before {
            n += before - keep.len();
            set_annots_on(d, pid, holder, keep)?;
        }
    }
    Ok(n)
}

/// Purge the removed annotations' family and record any purged inline widget/movie metadata.
pub(super) fn purge_and_record(d: &mut EditDoc, removed: &mut HashSet<Ref>, inline: &mut RemovedInline) -> Result<usize> {
    let mut purged_inline = Vec::new();
    let n = purge_annots(d, removed, &mut purged_inline)?;
    for ad in &purged_inline {
        inline.record(d, ad);
    }
    Ok(n)
}
