//! Shared PDF object classification, cycle-safe `/Parent` traversal, and guarded dictionary/array
//! helpers for editing passes (forms, annotations, actions, and redaction).

use crate::pdf::{Dict, EditDoc, Obj, Ref};
use std::collections::{HashMap, HashSet};

/// `/Subtype` names that belong to streams, fonts, or metadata rather than annotations, fields,
/// or actions.
pub(crate) const NON_ANNOT_SUBTYPES: &[&[u8]] = &[
    b"Image", b"Form", b"PS", b"Type0", b"Type1", b"MMType1", b"Type3", b"TrueType",
    b"CIDFontType0", b"CIDFontType2", b"XML",
];

/// `/Type` names that belong to structural or resource objects rather than annotations or fields.
pub(crate) const NON_ANNOT_TYPES: &[&[u8]] = &[
    b"Catalog", b"Pages", b"Page", b"Font", b"XObject", b"ExtGState", b"Pattern",
    b"Action", b"Outlines", b"Filespec", b"StructTreeRoot", b"StructElem",
    b"Metadata", b"OCG",
];

/// Whether `r` carries a `/Type` or `/Subtype` proving it cannot be an annotation or form field
/// (or, when `allow_action` is true, cannot be an action, annotation, or form field).
pub(crate) fn is_non_annot_obj(d: &EditDoc, r: Ref, allow_action: bool) -> bool {
    let typ = d.key(r, b"Type").map(|o| d.resolve(&o));
    let sub = d.key(r, b"Subtype").map(|o| d.resolve(&o));
    typ.as_ref()
        .and_then(|o| o.as_name())
        .is_some_and(|t| !(allow_action && t == b"Action") && NON_ANNOT_TYPES.contains(&t))
        || sub.as_ref().and_then(|o| o.as_name()).is_some_and(|s| NON_ANNOT_SUBTYPES.contains(&s))
}

/// Whether indirect object `r` looks like a form field or widget annotation.
pub(crate) fn is_field_or_widget_ref(d: &EditDoc, r: Ref) -> bool {
    d.key_is_name(r, b"Subtype", b"Widget") || d.key(r, b"FT").is_some() || d.key(r, b"Kids").is_some()
}

/// Whether dictionary `ad` looks like a form field or widget annotation.
pub(crate) fn is_field_or_widget_dict(d: &EditDoc, ad: &Dict) -> bool {
    d.dict_is_name(ad, b"Subtype", b"Widget") || ad.has(b"FT") || ad.has(b"Kids")
}

/// Resolve `r`'s `/Parent` ref, falling back to a `/Kids`-derived map when `/Parent` is absent.
pub(crate) fn parent_of(d: &EditDoc, r: Ref, fallback: Option<&HashMap<Ref, Ref>>) -> Option<Ref> {
    d.key_ref(r, b"Parent").or_else(|| fallback.and_then(|m| m.get(&r).copied()))
}

/// Cycle-safe, step-bounded iterator yielding `start` followed by its `/Parent` chain.
/// Fetches each `/Parent` lazily on the following `next()` call so early stops avoid extra reads.
pub(crate) struct Ancestors<'a> {
    d: &'a EditDoc,
    next: Option<Ref>,
    prev: Option<Ref>,
    remaining: usize,
    fallback: Option<&'a HashMap<Ref, Ref>>,
    seen: HashSet<Ref>,
}

impl Iterator for Ancestors<'_> {
    type Item = Ref;

    fn next(&mut self) -> Option<Ref> {
        if self.remaining == 0 {
            return None;
        }
        let r = self.next.take().or_else(|| self.prev.take().and_then(|p| parent_of(self.d, p, self.fallback)))?;
        if !self.seen.insert(r) {
            return None;
        }
        self.remaining -= 1;
        self.prev = Some(r);
        Some(r)
    }
}

/// Walk `start` and its `/Parent` chain (with optional `/Kids`-derived fallback), stopping on
/// cycles or after `limit` nodes.
pub(crate) fn ancestors<'a>(
    d: &'a EditDoc,
    start: Ref,
    limit: usize,
    fallback: Option<&'a HashMap<Ref, Ref>>,
) -> Ancestors<'a> {
    Ancestors { d, next: Some(start), prev: None, remaining: limit, fallback, seen: HashSet::new() }
}

/// Resolve an optional array object at most once per indirect array `Ref`, breaking cyclic
/// indirect `/Kids` or `/Fields` arrays.
pub(crate) fn resolve_array_once(d: &EditDoc, raw: Option<&Obj>, seen_arrs: &mut HashSet<Ref>) -> Vec<Obj> {
    let Some(raw) = raw else { return Vec::new() };
    if let Some(ar) = d.resolve_ref(raw)
        && !seen_arrs.insert(ar)
    {
        return Vec::new();
    }
    match d.resolve(raw) {
        Obj::Array(a) => a,
        _ => Vec::new(),
    }
}

/// Return `list` without entries whose resolved `Ref` is in `drop_refs`.
pub(crate) fn filter_out_refs(d: &EditDoc, list: &[Obj], drop_refs: &HashSet<Ref>) -> Vec<Obj> {
    list.iter().filter(|o| !d.resolve_ref(o).is_some_and(|r| drop_refs.contains(&r))).cloned().collect()
}

/// Write `dict` back into indirect `r` when `r` is a plain, non-structural dictionary; otherwise
/// store it inline under `parent[key]`. Returns `true` when `parent` itself was mutated.
pub(crate) fn put_sub_safe(
    d: &mut EditDoc,
    parent: &mut Dict,
    key: &[u8],
    r: Option<Ref>,
    dict: Dict,
    allow_action: bool,
) -> bool {
    if let Some(r) = r
        && matches!(d.get(r), Some(Obj::Dict(_)))
        && !is_non_annot_obj(d, r, allow_action)
    {
        d.set(r, Obj::Dict(dict));
        false
    } else {
        parent.set(key, Obj::Dict(dict));
        true
    }
}

/// Non-empty page `/Annots` lists across unique active pages, deduplicated by array holder `Ref`
/// (or page `Ref` for inline `/Annots`).
pub(crate) fn unique_annot_holders(d: &EditDoc) -> Vec<(Ref, Option<Ref>, Vec<Obj>)> {
    let mut out = Vec::new();
    let mut seen_holders = HashSet::new();
    for pid in d.unique_pages() {
        let (holder, list) = super::annots::annots_on(d, pid);
        if !list.is_empty() && seen_holders.insert(holder.unwrap_or(pid)) {
            out.push((pid, holder, list));
        }
    }
    out
}
