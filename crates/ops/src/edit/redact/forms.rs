//! Redaction of form fields: clearing values and appearances, isolating inherited values on surviving fields, and dropping XFA and calculation-order entries.

use super::annots::RemovedInline;
use super::{RedactReport, holds};
use crate::edit::tree;
use crate::pdf::{Dict, EditDoc, Obj, Ref};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

const MAX_RV_BYTES: usize = 8 * 1024 * 1024;
const INHERITED_VALUE_KEYS: [&[u8]; 4] = [b"V", b"DV", b"RV", b"I"];

/// Strict allowlist of non-terminal/inheritable field dictionary keys kept on a retained hybrid
/// widget parent after its widget/annotation identity is redacted. All annotation, widget, media,
/// metadata, associated-file, action, and private keys outside this list are stripped.
const RETAINED_HYBRID_FIELD_KEYS: &[&[u8]] = &[
    b"Parent", b"Kids", b"FT", b"T", b"TU", b"TM", b"Ff", b"V", b"DV", b"RV", b"Opt", b"MaxLen",
    b"Q", b"DA", b"DS", b"DR", b"I", b"TI", b"Lock", b"SV", b"ReaderFontFile", b"ReaderFontIndex",
    b"ReaderFontFamily",
];

type OptList = Rc<Vec<Obj>>;
type FormStackEntry = (Ref, Option<OptList>, bool);
type InlinePushValues = [Option<Obj>; 4];
type InlinePageNamed = (Ref, Option<Ref>, usize, Ref, u8);

fn is_non_field(d: &EditDoc, r: Ref) -> bool { tree::is_non_annot_obj(d, r, false) }
fn clear_widget_ap(wd: &mut Dict) -> bool { wd.remove(b"AP").is_some() | wd.remove(b"AS").is_some() | wd.remove(b"I").is_some() }

fn clear_widget_ap_ref(d: &mut EditDoc, r: Ref) {
    if let Some(mut wd) = d.get_only_dict(r)
        && clear_widget_ap(&mut wd)
    {
        d.set(r, Obj::Dict(wd));
    }
}

fn field_value_holds(d: &EditDoc, v: Option<&Obj>, terms: &[String]) -> bool {
    if terms.is_empty() {
        return false;
    }
    match v.map(|v| d.resolve(v)) {
        Some(Obj::Str(s)) => holds(&crate::util::decode_text(&s), terms),
        Some(Obj::Name(n)) => holds(&String::from_utf8_lossy(&n), terms),
        Some(Obj::Stream(s)) => d.stream_decoded_bounded(&s, MAX_RV_BYTES).is_some_and(|b| holds(&crate::util::decode_text(&b), terms)),
        Some(Obj::Array(a)) => a.iter().any(|x| match d.resolve(x) {
            Obj::Str(s) => holds(&crate::util::decode_text(&s), terms),
            Obj::Name(n) => holds(&String::from_utf8_lossy(&n), terms),
            _ => false,
        }),
        _ => false,
    }
}

fn resolve_opt_array(d: &EditDoc, opt: Option<&Obj>) -> Option<OptList> {
    match d.resolve(opt?) {
        Obj::Array(arr) => Some(Rc::new(arr)),
        _ => None,
    }
}

/// Whether a choice field's `/I` selected-index array points at an `/Opt` entry holding `terms`.
fn choice_index_holds(d: &EditDoc, f: &Dict, opt: Option<&[Obj]>, terms: &[String]) -> bool {
    if terms.is_empty() { return false; }
    let Some(opts) = opt else { return false };
    let Some(Obj::Array(idxs)) = f.get(b"I").map(|i| d.resolve(i)) else { return false };
    idxs.iter().any(|idx_obj| {
        let Some(v) = d.resolve(idx_obj).as_f64() else { return false };
        if !v.is_finite() || v < 0.0 || v.fract() != 0.0 { return false; }
        let Some(entry) = opts.get(v as usize) else { return false };
        match d.resolve(entry) {
            Obj::Str(s) => holds(&crate::util::decode_text(&s), terms),
            Obj::Array(pair) => pair.iter().any(|el| matches!(d.resolve(el), Obj::Str(s) if holds(&crate::util::decode_text(&s), terms))),
            _ => false,
        }
    })
}

fn dict_values_hold(d: &EditDoc, f: &Dict, opt: Option<&[Obj]>, terms: &[String]) -> bool {
    field_value_holds(d, f.get(b"V"), terms) || field_value_holds(d, f.get(b"DV"), terms)
        || field_value_holds(d, f.get(b"RV"), terms) || choice_index_holds(d, f, opt, terms)
}

fn inherited_opt(d: &EditDoc, cur: Ref) -> Option<OptList> {
    tree::ancestors(d, cur, 32, None)
        .take_while(|&r| !is_non_field(d, r))
        .find_map(|r| resolve_opt_array(d, d.key(r, b"Opt").as_ref()))
}

/// Whether an unnamed widget's immediate or ancestor `/Parent` (walking through unnamed
/// intermediates) is in `cleared_fields`.
fn ancestor_cleared(d: &EditDoc, start: Ref, cleared_fields: &HashSet<Ref>) -> bool {
    for r in tree::ancestors(d, start, 32, None) {
        if is_non_field(d, r) { return false; }
        if cleared_fields.contains(&r) { return true; }
        if d.key(r, b"T").is_some() { return false; }
    }
    false
}

fn own_value_key_mask(dict: &Dict) -> u8 {
    INHERITED_VALUE_KEYS.iter().enumerate().fold(0u8, |m, (i, k)| if dict.has(k) { m | (1 << i) } else { m })
}

fn obj_refs_dropped(d: &EditDoc, o: &Obj, drop_refs: &HashSet<Ref>) -> bool {
    if drop_refs.is_empty() { return false; }
    if let Some(r) = d.resolve_ref(o) && drop_refs.contains(&r) { return true; }
    let mut refs = Vec::new();
    o.refs(&mut refs);
    refs.iter().any(|r| drop_refs.contains(r) || d.resolve_ref(&Obj::Ref(*r)).is_some_and(|t| drop_refs.contains(&t)))
}

/// Whether a choice `/V` export string matches an `/Opt` pair whose display text holds `terms`.
fn choice_value_pair_holds(d: &EditDoc, v: &Obj, opts: &[Obj], terms: &[String]) -> bool {
    if terms.is_empty() { return false; }
    let mut vals: Vec<String> = Vec::new();
    match d.resolve(v) {
        Obj::Str(s) => vals.push(crate::util::decode_text(&s)),
        Obj::Array(a) => {
            for el in &a {
                if let Obj::Str(s) = d.resolve(el) { vals.push(crate::util::decode_text(&s)); }
            }
        }
        _ => return false,
    }
    if vals.is_empty() { return false; }
    opts.iter().any(|entry| {
        if let Obj::Array(pair) = d.resolve(entry)
            && pair.len() >= 2
            && let Obj::Str(exp) = d.resolve(&pair[0])
            && let Obj::Str(disp) = d.resolve(&pair[1])
        {
            let exp_t = crate::util::decode_text(&exp);
            vals.iter().any(|x| x == &exp_t) && holds(&crate::util::decode_text(&disp), terms)
        } else {
            false
        }
    })
}

fn holder_value_is_pushable(d: &EditDoc, holder: Ref, key: &[u8], drop_refs: &HashSet<Ref>, terms: &[String]) -> bool {
    let Some(v) = d.key(holder, key) else { return false };
    if obj_refs_dropped(d, &v, drop_refs) { return false; }
    if terms.is_empty() { return true; }
    if key != b"I" && field_value_holds(d, Some(&v), terms) { return false; }
    if (key == b"V" || key == b"I") && let Some(hd) = d.get_only_dict(holder) {
        let opt = inherited_opt(d, holder);
        if choice_index_holds(d, &hd, opt.as_deref().map(Vec::as_slice), terms) { return false; }
        if key == b"V" && let Some(opts) = opt.as_deref() && choice_value_pair_holds(d, &v, opts, terms) { return false; }
    }
    true
}

/// Find the nearest ancestor (including `start`) defining `key`, and whether any node on the path
/// `start ..= holder` belongs to `redacted_own`. Memoized O(N) across the field graph.
fn nearest_key_holder(d: &EditDoc, start: Ref, key: &[u8], redacted_own: &HashSet<Ref>, parent_map: &HashMap<Ref, Ref>, cache: &mut HashMap<Ref, (Option<Ref>, bool)>) -> (Option<Ref>, bool) {
    let (mut path, mut seen) = (Vec::new(), HashSet::new());
    let (mut cur, mut found, mut hits_red) = (Some(start), None, false);
    while let Some(r) = cur {
        if let Some(&cached) = cache.get(&r) {
            (found, hits_red) = cached;
            break;
        }
        if !seen.insert(r) || is_non_field(d, r) { break; }
        if d.key(r, key).is_some() {
            found = Some(r);
            hits_red = redacted_own.contains(&r);
            cache.insert(r, (found, hits_red));
            break;
        }
        path.push(r);
        cur = tree::parent_of(d, r, Some(parent_map));
    }
    for &r in path.iter().rev() {
        hits_red |= redacted_own.contains(&r);
        cache.insert(r, (found, hits_red));
    }
    (found, hits_red)
}

fn inherited_ft(d: &EditDoc, start: Ref, parent_map: &HashMap<Ref, Ref>, cache: &mut HashMap<Ref, Option<Vec<u8>>>) -> Option<Vec<u8>> {
    let (mut path, mut seen) = (Vec::new(), HashSet::new());
    let (mut cur, mut found) = (Some(start), None);
    while let Some(r) = cur {
        if let Some(cached) = cache.get(&r) {
            found = cached.clone();
            break;
        }
        if !seen.insert(r) || is_non_field(d, r) { break; }
        if let Some(ft) = d.key(r, b"FT").map(|o| d.resolve(&o)) && let Some(name) = ft.as_name() {
            found = Some(name.to_vec());
            path.push(r);
            break;
        }
        path.push(r);
        cur = tree::parent_of(d, r, Some(parent_map));
    }
    for r in path { cache.insert(r, found.clone()); }
    found
}

fn shared_value(d: &mut EditDoc, holder: Ref, key: &'static [u8], cache: &mut HashMap<(Ref, &'static [u8]), Obj>) -> Option<Obj> {
    if let Some(cached) = cache.get(&(holder, key)) { return Some(cached.clone()); }
    let v = d.key(holder, key)?;
    let shared = if matches!(v, Obj::Ref(_)) { v } else { Obj::Ref(d.add(v)) };
    cache.insert((holder, key), shared.clone());
    Some(shared)
}

fn owning_field(d: &EditDoc, start: Ref, parent_map: &HashMap<Ref, Ref>, cache: &mut HashMap<Ref, Ref>) -> Ref {
    let (mut path, mut seen, mut cur) = (Vec::new(), HashSet::new(), start);
    let owner = loop {
        if let Some(&known) = cache.get(&cur) { break known; }
        if !seen.insert(cur) { break cur; }
        path.push(cur);
        if d.key(cur, b"T").is_some() { break cur; }
        let Some(par) = tree::parent_of(d, cur, Some(parent_map)) else { break cur };
        if is_non_field(d, par) { break cur; }
        cur = par;
    };
    for r in path { cache.insert(r, owner); }
    owner
}

fn mark_removed_ancestors(d: &EditDoc, start: Option<Ref>, removed: &mut HashSet<Ref>) {
    let mut cur = start;
    while let Some(r) = cur {
        if !removed.insert(r) || is_non_field(d, r) { break; }
        cur = tree::parent_of(d, r, None);
    }
}

#[derive(Clone, Copy)]
struct InlineScan {
    parent: Option<Ref>,
    named_between: bool,
    own_mask: u8,
    depth: usize,
}

struct ScrubCtx<'a> {
    self_ref: Option<Ref>,
    inh_opt: Option<&'a OptList>,
    parent_cleared: bool,
    parent_push: Option<&'a InlinePushValues>,
    depth: usize,
}

struct FormScrub<'a> {
    gone: &'a HashSet<Ref>,
    inline: &'a RemovedInline,
    terms: &'a [String],
    report: &'a mut RedactReport,
    retained_hybrids: HashSet<Ref>,
    retained_order: Vec<Ref>,
    drop_refs: HashSet<Ref>,
    parent_map: HashMap<Ref, Ref>,
    live_readers: Vec<Ref>,
    inline_live_parents: Vec<(Ref, bool, u8)>,
    inline_page_named: Vec<InlinePageNamed>,
    unnamed_gone_seeds: Vec<Ref>,
    parent_took: HashSet<Ref>,
    redacted_own: HashSet<Ref>,
    inline_push_map: HashMap<Ref, InlinePushValues>,
    cleared_fields: HashSet<Ref>,
    counted_fields: HashSet<Ref>,
    clear_ap_refs: HashSet<Ref>,
    stack: Vec<FormStackEntry>,
    seen: HashSet<Ref>,
    saw_form: bool,
}

impl FormScrub<'_> {
    fn mark_retained_ancestors(&mut self, d: &EditDoc, start: Option<Ref>, checked: &mut HashSet<Ref>) {
        let mut cur = start;
        while let Some(r) = cur {
            if !checked.insert(r) || is_non_field(d, r) { break; }
            if self.gone.contains(&r) && matches!(d.get(r), Some(Obj::Dict(_))) && self.retained_hybrids.insert(r) {
                self.retained_order.push(r);
            }
            cur = tree::parent_of(d, r, Some(&self.parent_map));
        }
    }

    fn discover_live_graph(&mut self, d: &EditDoc, catalogs: &[Ref]) {
        let whole = d.is_whole_single_source();
        let active_pages: HashSet<Ref> = d.unique_pages().into_iter().collect();
        let (mut page_widget_set, mut checked_retained, mut live_reader_set) = (HashSet::new(), HashSet::new(), HashSet::new());
        for (pid, holder, list) in tree::unique_annot_holders(d) {
            for (item_idx, item) in list.iter().enumerate() {
                if let Some(wr) = d.resolve_ref(item) {
                    if self.gone.contains(&wr) || is_non_field(d, wr) { continue; }
                    let is_w = tree::is_field_or_widget_ref(d, wr)
                        || (d.key(wr, b"Subtype").is_none_or(|o| matches!(d.resolve(&o), Obj::Null)) && d.key(wr, b"Parent").is_some());
                    if !is_w { continue; }
                    if page_widget_set.insert(wr) && live_reader_set.insert(wr) { self.live_readers.push(wr); }
                    let par = tree::parent_of(d, wr, None);
                    self.mark_retained_ancestors(d, par, &mut checked_retained);
                } else if let Obj::Dict(wd) = item
                    && tree::is_field_or_widget_dict(d, wd)
                    && let Some(par) = d.dict_ref(wd, b"Parent")
                    && !is_non_field(d, par)
                {
                    self.mark_retained_ancestors(d, Some(par), &mut checked_retained);
                    let (has_t, own_mask) = (wd.has(b"T"), own_value_key_mask(wd));
                    self.inline_live_parents.push((par, has_t, own_mask));
                    if has_t { self.inline_page_named.push((pid, holder, item_idx, par, own_mask)); }
                }
            }
        }
        // Record non-widget ancestors reached via `/Parent` from removed widgets so a `/Parent`-only
        // container with no `/Kids` is not mistaken for a surviving widget-less calculated field.
        let mut removed_ancestors: HashSet<Ref> = HashSet::new();
        for &r in self.gone { mark_removed_ancestors(d, tree::parent_of(d, r, None), &mut removed_ancestors); }
        for &p in &self.inline.gone_parents { mark_removed_ancestors(d, Some(p), &mut removed_ancestors); }
        for ad in &self.inline.widgets { mark_removed_ancestors(d, d.dict_ref(ad, b"Parent"), &mut removed_ancestors); }
        // Walk active catalogs' `/Fields` trees to pick up form-only surviving widgets/fields
        // (even if absent from `/Annots`) and record `/Kids -> parent` links.
        let (mut fstack, mut seen_af_scan, mut seen_scan_arrs) = (Vec::new(), HashSet::new(), HashSet::new());
        for &cat_ref in catalogs {
            let Some(cat) = d.get_only_dict(cat_ref) else { continue };
            let Some(af_obj) = cat.get(b"AcroForm") else { continue };
            if let Some(ar) = d.resolve_ref(af_obj) && !seen_af_scan.insert(ar) { continue; }
            if let Some(af) = d.resolve_only_dict(af_obj)
                && let Some(Obj::Array(fields)) = af.get(b"Fields").map(|f| d.resolve(f))
            {
                for o in fields.into_iter().rev() {
                    if let Some(r) = d.resolve_ref(&o) {
                        fstack.push(r);
                    } else if let Obj::Dict(fd) = o {
                        let ctx = InlineScan { parent: None, named_between: fd.has(b"T"), own_mask: own_value_key_mask(&fd), depth: 0 };
                        self.scan_inline_kids(d, &fd, ctx, &mut fstack, &mut seen_scan_arrs);
                    }
                }
            }
        }
        let mut seen_scan: HashSet<Ref> = HashSet::new();
        let mut active_form_nodes: Vec<Ref> = Vec::new();
        while let Some(r) = fstack.pop() {
            if !seen_scan.insert(r) || is_non_field(d, r) { continue; }
            let kids_raw = d.key(r, b"Kids");
            let kids = tree::resolve_array_once(d, kids_raw.as_ref(), &mut seen_scan_arrs);
            let mut has_inline_kid = false;
            for k in kids.iter().rev() {
                if let Some(kr) = d.resolve_ref(k) {
                    self.parent_map.entry(kr).or_insert(r);
                    if self.gone.contains(&kr) && d.key(kr, b"T").is_none() { self.unnamed_gone_seeds.push(r); }
                    fstack.push(kr);
                } else if let Obj::Dict(kd) = k {
                    has_inline_kid = true;
                    if self.gone.contains(&r) && matches!(d.get(r), Some(Obj::Dict(_))) && self.retained_hybrids.insert(r) {
                        self.retained_order.push(r);
                    }
                    let (kd_has_t, kd_mask) = (kd.has(b"T"), own_value_key_mask(kd));
                    self.inline_live_parents.push((r, kd_has_t, kd_mask));
                    let ctx = InlineScan { parent: Some(r), named_between: kd_has_t, own_mask: kd_mask, depth: 0 };
                    self.scan_inline_kids(d, kd, ctx, &mut fstack, &mut seen_scan_arrs);
                }
            }
            if self.gone.contains(&r) { continue; }
            let is_active = whole || page_widget_set.contains(&r) || d.key_ref(r, b"P").is_some_and(|p| active_pages.contains(&p));
            if is_active {
                active_form_nodes.push(r);
                let is_terminal = page_widget_set.contains(&r)
                    || d.key_is_name(r, b"Subtype", b"Widget")
                    || d.key(r, b"Rect").is_some()
                    || (kids.is_empty() && !has_inline_kid && !removed_ancestors.contains(&r));
                if is_terminal && live_reader_set.insert(r) { self.live_readers.push(r); }
            }
        }
        // Reset memo set now that `parent_map` includes `/Kids` fallback links for nodes without
        // `/Parent`, and retain hit ancestors above both surviving form nodes and inline-retained hybrids.
        checked_retained.clear();
        let initial_retained: Vec<Ref> = self.retained_order.clone();
        for r in active_form_nodes.into_iter().chain(initial_retained) {
            let par = tree::parent_of(d, r, Some(&self.parent_map));
            self.mark_retained_ancestors(d, par, &mut checked_retained);
        }
    }

    fn scan_inline_kids(&mut self, d: &EditDoc, dict: &Dict, ctx: InlineScan, fstack: &mut Vec<Ref>, seen_arrs: &mut HashSet<Ref>) {
        if ctx.depth >= 32 { return; }
        let kids = tree::resolve_array_once(d, dict.get(b"Kids"), seen_arrs);
        for k in kids.iter().rev() {
            if let Some(kr) = d.resolve_ref(k) {
                if let Some(par) = ctx.parent {
                    self.parent_map.entry(kr).or_insert(par);
                    if !ctx.named_between && self.gone.contains(&kr) && d.key(kr, b"T").is_none() { self.unnamed_gone_seeds.push(par); }
                }
                fstack.push(kr);
            } else if let Obj::Dict(sub) = k {
                let sub_has_t = sub.has(b"T");
                let sub_mask = ctx.own_mask | own_value_key_mask(sub);
                if let Some(par) = ctx.parent { self.inline_live_parents.push((par, ctx.named_between || sub_has_t, sub_mask)); }
                let next = InlineScan { parent: ctx.parent, named_between: ctx.named_between || sub_has_t, own_mask: sub_mask, depth: ctx.depth + 1 };
                self.scan_inline_kids(d, sub, next, fstack, seen_arrs);
            }
        }
    }

    fn scrub_catalog_forms(&mut self, d: &mut EditDoc, catalogs: &[Ref]) {
        let mut seen_af: HashSet<Ref> = HashSet::new();
        let has_removed_widgets = !self.gone.is_empty() || !self.inline.gone_parents.is_empty() || !self.inline.widgets.is_empty();
        let has_terms = !self.terms.is_empty();
        for &cat_ref in catalogs {
            let Some(mut cat) = d.get_only_dict(cat_ref) else { continue };
            let Some(af_obj) = cat.get(b"AcroForm").cloned() else { continue };
            let af_ref = d.resolve_ref(&af_obj);
            if let Some(ar) = af_ref && !seen_af.insert(ar) { continue; }
            let Some(mut af) = d.resolve_only_dict(&af_obj) else { continue };
            self.saw_form = true;
            let mut af_changed = false;
            if af.remove(b"XFA").is_some() {
                af.remove(b"NeedsRendering");
                self.report.xfa_removed = true;
                af_changed = true;
            }
            if has_removed_widgets || has_terms {
                if let Some(Obj::Array(co)) = af.get(b"CO").map(|c| d.resolve(c)) {
                    // Retained hybrids have `/AA` and `/Subtype /Widget` stripped, so every hit widget leaves `/CO`.
                    let kept_co = tree::filter_out_refs(d, &co, self.gone);
                    if kept_co.len() != co.len() {
                        if kept_co.is_empty() { af.remove(b"CO"); } else { af.set("CO", Obj::Array(kept_co)); }
                        af_changed = true;
                    }
                }
                let mut seen_arrs: HashSet<Ref> = HashSet::new();
                let fields = tree::resolve_array_once(d, af.get(b"Fields"), &mut seen_arrs);
                if !fields.is_empty() {
                    let mut kept = tree::filter_out_refs(d, &fields, &self.drop_refs);
                    let mut fields_changed = kept.len() != fields.len();
                    for o in &mut kept {
                        if let Some(r) = d.resolve_ref(o) {
                            self.stack.push((r, None, false));
                        } else if let Obj::Dict(fd) = o {
                            let ctx = ScrubCtx { self_ref: None, inh_opt: None, parent_cleared: false, parent_push: None, depth: 0 };
                            let (ch, _) = self.scrub_dict(d, fd, ctx, &mut seen_arrs);
                            fields_changed |= ch;
                        }
                    }
                    if fields_changed {
                        af.set("Fields", Obj::Array(kept));
                        af_changed = true;
                    }
                }
            }
            if af_changed && tree::put_sub_safe(d, &mut cat, b"AcroForm", af_ref, af, false) {
                d.set(cat_ref, Obj::Dict(cat));
            }
        }
    }

    fn collect_redacted_parents(&mut self, d: &EditDoc) {
        for &r in self.gone {
            if let Some(wd) = d.get_only_dict(r) {
                if wd.has(b"T") {
                    if self.saw_form && !self.retained_hybrids.contains(&r) && self.counted_fields.insert(r) {
                        self.report.fields_cleared += 1;
                    }
                } else if let Some(par) = tree::parent_of(d, r, Some(&self.parent_map)) {
                    self.unnamed_gone_seeds.push(par);
                }
            }
        }
        let seeds = std::mem::take(&mut self.unnamed_gone_seeds);
        for par in seeds { self.mark_parent_chain(d, par); }
        let mut own = self.parent_took.clone();
        own.extend(self.retained_hybrids.iter().copied());
        self.redacted_own = own;
    }

    /// Walk `/Parent` (or `/Kids`-derived `parent_map`) upward through unnamed intermediate fields to
    /// the enclosing named field, recording each visited field in `parent_took` so multi-level unnamed chains clear `/V` and `/AP`.
    fn mark_parent_chain(&mut self, d: &EditDoc, start: Ref) {
        for r in tree::ancestors(d, start, 32, Some(&self.parent_map)) {
            if is_non_field(d, r) || !matches!(d.get(r), Some(Obj::Dict(_))) { break; }
            self.parent_took.insert(r);
            if d.key(r, b"T").is_some() { break; }
        }
    }

    fn isolate_inherited_values(&mut self, d: &mut EditDoc) {
        let (mut shared_cache, mut owner_cache) = (HashMap::new(), HashMap::new());
        for (ki, &key) in INHERITED_VALUE_KEYS.iter().enumerate() {
            let mut nh_cache: HashMap<Ref, (Option<Ref>, bool)> = HashMap::new();
            let mut live_holders: HashSet<Ref> = HashSet::new();
            let mut push_users_of: HashMap<Ref, Vec<Ref>> = HashMap::new();
            let mut push_seen: HashSet<(Ref, Ref)> = HashSet::new();
            let (mut inline_push_needs, mut inline_need_seen) = (Vec::new(), HashSet::new());
            for &w in &self.live_readers {
                let owner = owning_field(d, w, &self.parent_map, &mut owner_cache);
                if self.redacted_own.contains(&owner) { continue; }
                let (holder, hits_red) = nearest_key_holder(d, w, key, &self.redacted_own, &self.parent_map, &mut nh_cache);
                if let Some(h) = holder {
                    live_holders.insert(h);
                    if h != w && h != owner && hits_red && push_seen.insert((h, owner)) {
                        push_users_of.entry(h).or_default().push(owner);
                    }
                }
            }
            for &(par, has_t, own_mask) in &self.inline_live_parents {
                if (own_mask & (1 << ki)) != 0 { continue; }
                if has_t {
                    // Inline named field is its own unredacted field even when nested under a redacted parent.
                    let (holder, hits_red) = nearest_key_holder(d, par, key, &self.redacted_own, &self.parent_map, &mut nh_cache);
                    if let Some(h) = holder {
                        live_holders.insert(h);
                        if hits_red && inline_need_seen.insert(par) { inline_push_needs.push((par, h)); }
                    }
                } else {
                    let owner = owning_field(d, par, &self.parent_map, &mut owner_cache);
                    if self.redacted_own.contains(&owner) { continue; }
                    let (holder, hits_red) = nearest_key_holder(d, par, key, &self.redacted_own, &self.parent_map, &mut nh_cache);
                    if let Some(h) = holder {
                        live_holders.insert(h);
                        if h != owner && hits_red && push_seen.insert((h, owner)) {
                            push_users_of.entry(h).or_default().push(owner);
                        }
                    }
                }
            }
            let mut sorted_gone: Vec<Ref> = self.gone.iter().copied().collect();
            sorted_gone.sort();
            let mut sorted_gp: Vec<Ref> = self.inline.gone_parents.iter().copied().collect();
            for ad in &self.inline.widgets {
                if !ad.has(key) && let Some(par) = d.dict_ref(ad, b"Parent") { sorted_gp.push(par); }
            }
            sorted_gp.sort();
            sorted_gp.dedup();
            let (mut dead_holders, mut dead_holder_set) = (Vec::new(), HashSet::new());
            for seed in sorted_gone.into_iter().chain(sorted_gp) {
                if let (Some(h), _) = nearest_key_holder(d, seed, key, &self.redacted_own, &self.parent_map, &mut nh_cache)
                    && dead_holder_set.insert(h)
                {
                    dead_holders.push(h);
                }
            }
            // 2a. Preserve non-term, non-dropped inherited values for surviving unredacted
            //     descendants whenever either the holder or an intermediate ancestor is redacted
            //     (so clearing or Phase 3 shadowing cannot wipe or clobber their value).
            let mut push_holders: Vec<Ref> = push_users_of.keys().copied().collect();
            push_holders.sort();
            for h in push_holders {
                if !holder_value_is_pushable(d, h, key, &self.drop_refs, self.terms) { continue; }
                let Some(val) = shared_value(d, h, key, &mut shared_cache) else { continue };
                let Some(users) = push_users_of.get(&h) else { continue };
                for &u in users {
                    if d.key(u, key).is_some() { continue; }
                    if let Some(mut ud) = d.get_only_dict(u) {
                        ud.set(key, val.clone());
                        d.set(u, Obj::Dict(ud));
                    }
                }
            }
            inline_push_needs.sort_by_key(|&(par, _)| par);
            for (par, h) in inline_push_needs {
                if !holder_value_is_pushable(d, h, key, &self.drop_refs, self.terms) { continue; }
                if let Some(val) = shared_value(d, h, key, &mut shared_cache) {
                    self.inline_push_map.entry(par).or_default()[ki] = Some(val);
                }
            }
            // 2b. For non-redacted surviving ancestors whose `key` was read ONLY by removed widgets
            //     (zero surviving unredacted readers), remove `key` directly without touching other keys.
            for h in dead_holders {
                if self.gone.contains(&h) || self.redacted_own.contains(&h) || live_holders.contains(&h) || is_non_field(d, h) { continue; }
                if let Some(mut hd) = d.get_only_dict(h) && hd.remove(key).is_some() {
                    if key == b"V" || key == b"I" { self.cleared_fields.insert(h); }
                    d.set(h, Obj::Dict(hd));
                    if self.counted_fields.insert(h) { self.report.fields_cleared += 1; }
                }
            }
        }
    }

    /// Write pre-captured inherited values onto surviving inline named widgets in page `/Annots`.
    fn apply_inline_page_pushes(&self, d: &mut EditDoc) {
        if self.inline_page_named.is_empty() || self.inline_push_map.is_empty() { return; }
        type InlinePageEdits = (Option<Ref>, Vec<(usize, Ref, u8)>);
        let (mut by_page, mut page_order): (HashMap<Ref, InlinePageEdits>, Vec<Ref>) = (HashMap::new(), Vec::new());
        for &(pid, holder, item_idx, par, own_mask) in &self.inline_page_named {
            let Some(push) = self.inline_push_map.get(&par) else { continue };
            if !(0..INHERITED_VALUE_KEYS.len()).any(|ki| (own_mask & (1 << ki)) == 0 && push[ki].is_some()) { continue; }
            if !by_page.contains_key(&pid) { page_order.push(pid); }
            by_page.entry(pid).or_insert_with(|| (holder, Vec::new())).1.push((item_idx, par, own_mask));
        }
        for pid in page_order {
            let Some((holder, edits)) = by_page.remove(&pid) else { continue };
            let (cur_holder, mut list) = crate::edit::annots::annots_on(d, pid);
            let mut page_changed = false;
            for (idx, par, own_mask) in edits {
                let Some(push) = self.inline_push_map.get(&par) else { continue };
                if let Some(Obj::Dict(wd)) = list.get_mut(idx) {
                    for (ki, &key) in INHERITED_VALUE_KEYS.iter().enumerate() {
                        if (own_mask & (1 << ki)) == 0 && !wd.has(key) && let Some(val) = &push[ki] {
                            wd.set(key, val.clone());
                            page_changed = true;
                        }
                    }
                }
            }
            if page_changed { let _ = crate::edit::annots::set_annots_on(d, pid, cur_holder.or(holder), list); }
        }
    }

    fn scrub_fields(&mut self, d: &mut EditDoc) {
        let mut parent_seeded = false;
        loop {
            while let Some((r, inh_opt, parent_cleared)) = self.stack.pop() {
                if !self.seen.insert(r) || is_non_field(d, r) { continue; }
                let Some(mut f) = d.get_only_dict(r) else { continue };
                let ctx = ScrubCtx { self_ref: Some(r), inh_opt: inh_opt.as_ref(), parent_cleared, parent_push: None, depth: 0 };
                let (changed, _) = self.scrub_dict(d, &mut f, ctx, &mut HashSet::new());
                if changed { d.set(r, Obj::Dict(f)); }
            }
            if parent_seeded { break; }
            parent_seeded = true;
            for &par in &self.parent_took {
                if !self.seen.contains(&par) {
                    let opt = inherited_opt(d, par);
                    self.stack.push((par, opt, false));
                }
            }
            for &rh in &self.retained_order {
                if !self.seen.contains(&rh) {
                    let opt = inherited_opt(d, rh);
                    self.stack.push((rh, opt, false));
                }
            }
            if self.stack.is_empty() { break; }
        }
    }

    fn clear_field_values(&mut self, d: &mut EditDoc, f: &mut Dict, named: bool, widget_kids: &[Ref]) -> (usize, bool) {
        let had = INHERITED_VALUE_KEYS.iter().filter(|k| f.remove(k).is_some()).count();
        for &w in widget_kids {
            if !self.gone.contains(&w) { clear_widget_ap_ref(d, w); }
        }
        let mut ap_removed = false;
        if !named || d.dict_is_name(f, b"Subtype", b"Widget") {
            ap_removed |= f.remove(b"AP").is_some();
            ap_removed |= f.remove(b"AS").is_some();
        }
        (had, ap_removed)
    }

    fn scrub_dict(&mut self, d: &mut EditDoc, f: &mut Dict, ctx: ScrubCtx<'_>, seen_arrs: &mut HashSet<Ref>) -> (bool, bool) {
        let self_ref = ctx.self_ref;
        if self_ref.is_none() && ctx.depth >= 32 { return (false, false); }
        let named = f.has(b"T");
        let opt = resolve_opt_array(d, f.get(b"Opt")).or_else(|| ctx.inh_opt.cloned());
        let mut changed = false;
        if self_ref.is_none() && named && let Some(push) = ctx.parent_push {
            for (ki, &key) in INHERITED_VALUE_KEYS.iter().enumerate() {
                if !f.has(key) && let Some(val) = &push[ki] { f.set(key, val.clone()); changed = true; }
            }
        }
        let kids = tree::resolve_array_once(d, f.get(b"Kids"), seen_arrs);
        let widget_kids: Vec<Ref> = kids
            .iter()
            .filter_map(|k| d.resolve_ref(k))
            .filter(|k| !is_non_field(d, *k) && d.key(*k, b"T").is_none())
            .collect();
        let mut took = widget_kids.iter().any(|w| self.gone.contains(w));
        let is_retained = self_ref.is_some_and(|r| self.retained_hybrids.contains(&r));
        if let Some(r) = self_ref {
            took |= is_retained || self.parent_took.contains(&r);
        }
        let mut clear = took
            || (!named && ctx.parent_cleared)
            || dict_values_hold(d, f, opt.as_deref().map(Vec::as_slice), self.terms);
        if is_retained {
            let drop_keys: Vec<Vec<u8>> = f.iter().filter(|(k, _)| !RETAINED_HYBRID_FIELD_KEYS.contains(&k.as_slice())).map(|(k, _)| k.clone()).collect();
            for k in drop_keys { changed |= f.remove(&k).is_some(); }
            for &k in &[b"TU".as_slice(), b"TM"] {
                if field_value_holds(d, f.get(k), self.terms) { changed |= f.remove(k).is_some(); }
            }
        }
        let child_push = match self_ref {
            None if named => None,
            None => ctx.parent_push.cloned(),
            Some(r) => self.inline_push_map.get(&r).cloned(),
        };
        if !kids.is_empty() {
            let mut kept = tree::filter_out_refs(d, &kids, &self.drop_refs);
            let mut kids_changed = kept.len() != kids.len();
            let mut sub_took = false;
            for item in &mut kept {
                if let Some(kr) = d.resolve_ref(item) {
                    let prop_clear = clear && d.key(kr, b"T").is_none();
                    if prop_clear && (self_ref.is_none() || self.seen.contains(&kr)) { self.clear_ap_refs.insert(kr); }
                    if !self.seen.contains(&kr) { self.stack.push((kr, opt.clone(), prop_clear)); }
                } else if let Obj::Dict(kd) = item {
                    let next = ScrubCtx {
                        self_ref: None,
                        inh_opt: opt.as_ref(),
                        parent_cleared: clear,
                        parent_push: child_push.as_ref(),
                        depth: if self_ref.is_some() { 0 } else { ctx.depth + 1 },
                    };
                    let (ch, child_took) = self.scrub_dict(d, kd, next, seen_arrs);
                    kids_changed |= ch;
                    if child_took && !kd.has(b"T") { sub_took = true; }
                }
            }
            if sub_took {
                took = true;
                clear = true;
                for item in &kept {
                    if let Some(kr) = d.resolve_ref(item) && d.key(kr, b"T").is_none() { self.clear_ap_refs.insert(kr); }
                }
            }
            if kids_changed {
                f.set("Kids", Obj::Array(kept));
                changed = true;
            }
        }
        if clear {
            if let Some(r) = self_ref { self.cleared_fields.insert(r); }
            let (had, ap_removed) = self.clear_field_values(d, f, named, &widget_kids);
            match self_ref {
                Some(r) => {
                    if (had > 0 || took) && self.counted_fields.insert(r) { self.report.fields_cleared += 1; }
                }
                None => {
                    if named && (had > 0 || took) { self.report.fields_cleared += 1; }
                }
            }
            if had > 0 || ap_removed { changed = true; }
        }
        (changed, took)
    }

    /// Shadow redacted surviving fields independently per key (`/V`, `/DV`, `/RV`, `/I`)
    /// when an unredacted ancestor still carries a live value so the redacted field does not inherit it.
    fn shadow_redacted_fields(&self, d: &mut EditDoc) {
        if self.redacted_own.is_empty() { return; }
        let mut redacted_sorted: Vec<Ref> = self.redacted_own.iter().copied().collect();
        redacted_sorted.sort();
        let mut ft_cache: HashMap<Ref, Option<Vec<u8>>> = HashMap::new();
        for &key in &INHERITED_VALUE_KEYS {
            let mut nh_cache: HashMap<Ref, (Option<Ref>, bool)> = HashMap::new();
            for &r in &redacted_sorted {
                if is_non_field(d, r) || d.key(r, key).is_some() { continue; }
                let Some(par) = tree::parent_of(d, r, Some(&self.parent_map)) else { continue };
                if nearest_key_holder(d, par, key, &self.redacted_own, &self.parent_map, &mut nh_cache).0.is_some()
                    && let Some(mut fd) = d.get_only_dict(r)
                {
                    let empty = match key {
                        b"RV" => Obj::Str(Vec::new()),
                        b"I" => Obj::Array(Vec::new()),
                        _ => match inherited_ft(d, r, &self.parent_map, &mut ft_cache).as_deref() {
                            Some(b"Btn") => Obj::name(b"Off"),
                            Some(b"Ch") => Obj::Array(Vec::new()),
                            Some(b"Sig") => Obj::Null,
                            _ => Obj::Str(Vec::new()),
                        },
                    };
                    fd.set(key, empty);
                    d.set(r, Obj::Dict(fd));
                }
            }
        }
    }

    fn clear_orphan_appearances(&mut self, d: &mut EditDoc) {
        // Propagate appearance clearing through indirect unnamed subtrees queued via `clear_ap_refs`.
        let mut ap_work: Vec<Ref> = std::mem::take(&mut self.clear_ap_refs).into_iter().collect();
        let mut ap_seen: HashSet<Ref> = HashSet::new();
        while let Some(wr) = ap_work.pop() {
            if !ap_seen.insert(wr) || self.gone.contains(&wr) || is_non_field(d, wr) { continue; }
            let Some(mut wd) = d.get_only_dict(wr) else { continue };
            if wd.has(b"T") { continue; }
            self.cleared_fields.insert(wr);
            let changed = clear_widget_ap(&mut wd);
            if let Some(Obj::Array(kids)) = wd.get(b"Kids").map(|k| d.resolve(k)) {
                for k in &kids {
                    if let Some(kr) = d.resolve_ref(k) { ap_work.push(kr); }
                }
            }
            if changed { d.set(wr, Obj::Dict(wd)); }
        }
        // Clear appearances on surviving `/Parent`-only unnamed widgets (listed on a page, not in `/Kids`),
        // walking through multi-level unnamed `/Parent` chains.
        if self.cleared_fields.is_empty() { return; }
        let mut cleared_widgets: HashSet<Ref> = HashSet::new();
        for (pid, holder, mut list) in tree::unique_annot_holders(d) {
            let mut list_changed = false;
            for item in &mut list {
                if let Some(wr) = d.resolve_ref(item) {
                    if self.gone.contains(&wr) || is_non_field(d, wr) || !cleared_widgets.insert(wr) { continue; }
                    if d.key(wr, b"T").is_some() { continue; }
                    if d.key_ref(wr, b"Parent").is_some_and(|p| ancestor_cleared(d, p, &self.cleared_fields)) {
                        clear_widget_ap_ref(d, wr);
                    }
                } else if let Obj::Dict(wd) = item
                    && !wd.has(b"T")
                    && d.dict_ref(wd, b"Parent").is_some_and(|p| ancestor_cleared(d, p, &self.cleared_fields))
                    && clear_widget_ap(wd)
                {
                    list_changed = true;
                }
            }
            if list_changed { let _ = crate::edit::annots::set_annots_on(d, pid, holder, list); }
        }
    }
}

/// Form fields whose widget an area took, or whose value holds the redacted text: their values go,
/// with the appearances that draw them; the widgets taken leave the form and `/CO` (or, for hybrid
/// parent widgets with surviving descendants, remain as annotation-stripped field containers with
/// inherited `/V`, `/DV`, `/RV`, and `/I` isolated per key). The XFA, which holds every value
/// again, goes across all active catalogs.
pub(super) fn scrub_form(d: &mut EditDoc, gone: &HashSet<Ref>, inline: &RemovedInline, terms: &[String], report: &mut RedactReport) {
    let catalogs = d.catalog_refs(true);
    let has_removed_widgets = !gone.is_empty() || !inline.gone_parents.is_empty() || !inline.widgets.is_empty();
    let removed_inline_widgets = inline.widgets.len();
    let mut s = FormScrub {
        gone,
        inline,
        terms,
        report,
        retained_hybrids: HashSet::new(),
        retained_order: Vec::new(),
        drop_refs: HashSet::new(),
        parent_map: HashMap::new(),
        live_readers: Vec::new(),
        inline_live_parents: Vec::new(),
        inline_page_named: Vec::new(),
        unnamed_gone_seeds: inline.gone_parents.iter().copied().collect(),
        parent_took: HashSet::new(),
        redacted_own: HashSet::new(),
        inline_push_map: HashMap::new(),
        cleared_fields: HashSet::new(),
        counted_fields: HashSet::new(),
        clear_ap_refs: HashSet::new(),
        stack: Vec::new(),
        seen: HashSet::new(),
        saw_form: false,
    };
    if has_removed_widgets { s.discover_live_graph(d, &catalogs); }
    s.drop_refs = gone.iter().copied().filter(|r| !s.retained_hybrids.contains(r)).collect();
    s.scrub_catalog_forms(d, &catalogs);
    if s.saw_form { s.report.fields_cleared += removed_inline_widgets; }
    if !has_removed_widgets && terms.is_empty() { return; }
    s.collect_redacted_parents(d);
    if has_removed_widgets {
        s.isolate_inherited_values(d);
        s.apply_inline_page_pushes(d);
    }
    s.scrub_fields(d);
    s.shadow_redacted_fields(d);
    s.clear_orphan_appearances(d);
}
