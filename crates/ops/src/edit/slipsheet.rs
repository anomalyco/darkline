//! Slip-sheeting: matching revised pages to base pages by label or index, and moving every
//! preserved annotation from the base page onto the new page geometry.

use super::{EditDoc, PageGeom, Pick, real, rect_obj};
use crate::Bytes;
use crate::inspect::Inspector;
use crate::pdf::{Dict, Obj, Ref};
use crate::util::{decode_text, invalid};
use kurbo::{Affine, Point};
use reader_core::Result;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

/// How revised pages are matched to base pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub enum MatchMode {
    /// Trimmed, case-insensitive page labels.
    #[default]
    Label,
    /// 0-based page index.
    Index,
}

/// One base page's slip-sheet row.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct SlipSheetRow {
    pub base_page: usize,
    pub base_label: String,
    pub revised_page: Option<usize>,
    pub revised_label: Option<String>,
    pub markup_count: usize,
    pub size_differs: bool,
}

/// What a slip-sheet plan found.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct SlipSheetPlan {
    pub rows: Vec<SlipSheetRow>,
    pub unmatched_revised: Vec<(usize, String)>,
    pub matched_count: usize,
    pub total_markups_kept: usize,
}

struct LabelRange {
    start: i64,
    style: Option<String>,
    prefix: String,
    start_num: i64,
}

fn roman(mut n: i64) -> String {
    if n <= 0 || n > 3999 {
        return n.to_string();
    }
    const V: [(i64, &str); 13] = [
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];
    let mut s = String::new();
    for (value, glyph) in V {
        while n >= value {
            s.push_str(glyph);
            n -= value;
        }
    }
    s
}

fn alpha(mut n: i64) -> String {
    if n <= 0 {
        return n.to_string();
    }
    let mut s = String::new();
    while n > 0 {
        let r = (n - 1) % 26;
        s.insert(0, (b'A' + r as u8) as char);
        n = (n - 1) / 26;
    }
    s
}

fn label_number(style: &str, n: i64) -> String {
    match style {
        "R" => roman(n),
        "r" => roman(n).to_lowercase(),
        "A" => alpha(n),
        "a" => alpha(n).to_lowercase(),
        "D" => n.to_string(),
        _ => String::new(),
    }
}

fn label_ranges_in(doc: &EditDoc, cat: &Dict) -> Vec<LabelRange> {
    let Some(tree) = doc.dget(cat, b"PageLabels") else { return Vec::new() };
    let mut map = BTreeMap::new();
    for (start, value) in crate::pdf::trees::read_number_tree_obj(doc, &tree) {
        let Some(v) = doc.resolve(&value).as_dict().cloned() else { continue };
        let style = v.name(b"S").map(|n| String::from_utf8_lossy(n).into_owned());
        let prefix = match v.get(b"P") {
            Some(Obj::Str(p)) => decode_text(p),
            _ => String::new(),
        };
        let start_num = v.get(b"St").and_then(|o| doc.resolve(o).as_f64()).map(|n| n.max(1.0) as i64).unwrap_or(1);
        map.insert(start, LabelRange { start, style, prefix, start_num });
    }
    map.into_values().collect()
}

fn label_ranges(doc: &EditDoc) -> Vec<LabelRange> {
    let Some(cat) = doc.catalog() else { return Vec::new() };
    label_ranges_in(doc, &cat)
}

fn render_label(ranges: &[LabelRange], page: usize) -> Option<String> {
    let r = ranges.iter().rev().find(|r| r.start <= page as i64)?;
    let n = r.start_num.saturating_add((page as i64).saturating_sub(r.start));
    let mut s = r.prefix.clone();
    if let Some(style) = &r.style {
        s.push_str(&label_number(style, n));
    }
    Some(s)
}

/// Page labels from an open editor document (its catalog's `/PageLabels` number tree, through
/// the overlay), falling back to 1-based page numbers.
pub fn page_labels_from_doc(doc: &EditDoc) -> Vec<String> {
    let count = doc.page_count();
    if count == 0 {
        return Vec::new();
    }
    let ranges = label_ranges(doc);
    (0..count)
        .map(|p| render_label(&ranges, p).filter(|s| !s.trim().is_empty()).unwrap_or_else(|| (p + 1).to_string()))
        .collect()
}

/// Every page's rendered label from file bytes, falling back to 1-based page numbers.
pub fn page_labels_of(bytes: Arc<Bytes>, count: usize) -> Vec<String> {
    let labels: Vec<String> = Inspector::open(bytes, None)
        .ok()
        .map(|insp| insp.page_labels().1.into_iter().map(|l| l.label).collect())
        .unwrap_or_default();
    (0..count)
        .map(|i| labels.get(i).filter(|s| !s.trim().is_empty()).cloned().unwrap_or_else(|| (i + 1).to_string()))
        .collect()
}

fn normalized_label(s: &str) -> String {
    s.trim().to_lowercase()
}

/// How many annotations on `page_ref` a slip sheet carries: every annotation except widgets,
/// popups and replies (`/IRT`).
fn preserved_annot_count(doc: &EditDoc, page_ref: Ref) -> usize {
    let Some(pd) = doc.get_dict(page_ref) else { return 0 };
    let list = doc.dget(&pd, b"Annots").and_then(|a| a.as_array().cloned()).unwrap_or_default();
    let mut count = 0;
    for o in list {
        let resolved = doc.resolve(&o);
        let Some(ad) = resolved.as_dict() else { continue };
        if matches!(ad.name(b"Subtype"), Some(b"Widget" | b"Popup")) {
            continue;
        }
        if ad.has(b"IRT") {
            continue;
        }
        count += 1;
    }
    count
}

/// Match base pages of `base` to pages of the revised PDF `revised_bytes`.
pub fn plan_slipsheet(base: &EditDoc, revised_bytes: Arc<Bytes>, mode: MatchMode) -> Result<SlipSheetPlan> {
    plan_slipsheet_with_password(base, revised_bytes, None, mode)
}

/// Like [`plan_slipsheet`], opening an encrypted revised PDF with `revised_password`.
pub fn plan_slipsheet_with_password(base: &EditDoc, revised_bytes: Arc<Bytes>, revised_password: Option<&str>, mode: MatchMode) -> Result<SlipSheetPlan> {
    let src = super::source(revised_bytes, revised_password, None, 0)?;
    let revised = EditDoc::open(Arc::new(src));
    let base_pages = base.pages();
    let base_labels = page_labels_from_doc(base);
    let rev_pages = revised.pages();
    let rev_labels = page_labels_from_doc(&revised);
    let rev_count = rev_pages.len();
    let base_count = base_pages.len();
    let mut rev_by_label: HashMap<String, Vec<usize>> = HashMap::new();
    if mode == MatchMode::Label {
        for (j, label) in rev_labels.iter().enumerate() {
            rev_by_label.entry(normalized_label(label)).or_default().push(j);
        }
    }
    let mut rev_used = vec![false; rev_count];
    let mut rows = Vec::with_capacity(base_count);
    let mut matched_count = 0usize;
    let mut total_markups_kept = 0usize;
    for (i, &base_ref) in base_pages.iter().enumerate() {
        base.relax(i);
        let markup_count = preserved_annot_count(base, base_ref);
        let (bw, bh) = PageGeom::of(base, base_ref).size();
        let revised_page = match mode {
            MatchMode::Label => {
                let key = normalized_label(base_labels.get(i).map(String::as_str).unwrap_or(""));
                rev_by_label.get(&key).and_then(|list| list.iter().copied().find(|&j| !rev_used[j]))
            }
            MatchMode::Index => (i < rev_count).then_some(i),
        };
        let (revised_page, revised_label, size_differs) = match revised_page {
            Some(j) => {
                rev_used[j] = true;
                let (rw, rh) = PageGeom::of(&revised, rev_pages[j]).size();
                matched_count += 1;
                (
                    Some(j),
                    rev_labels.get(j).cloned(),
                    (bw - rw).abs() > 0.5 || (bh - rh).abs() > 0.5,
                )
            }
            None => (None, None, false),
        };
        total_markups_kept += markup_count;
        rows.push(SlipSheetRow {
            base_page: i,
            base_label: base_labels.get(i).cloned().unwrap_or_else(|| (i + 1).to_string()),
            revised_page,
            revised_label,
            markup_count,
            size_differs,
        });
    }
    let unmatched_revised: Vec<(usize, String)> = (0..rev_count)
        .filter(|&j| !rev_used[j])
        .map(|j| (j, rev_labels.get(j).cloned().unwrap_or_else(|| (j + 1).to_string())))
        .collect();
    Ok(SlipSheetPlan { rows, unmatched_revised, matched_count, total_markups_kept })
}

struct CopiedPage {
    base_idx: usize,
    old_ref: Ref,
    new_ref: Ref,
    xform: Affine,
}

fn map_point(p: &Affine, x: f64, y: f64) -> [f64; 2] {
    let q = *p * Point::new(x, y);
    [q.x, q.y]
}

fn map_rect(r: [f64; 4], m: &Affine) -> [f64; 4] {
    let pts = [(r[0], r[1]), (r[2], r[1]), (r[0], r[3]), (r[2], r[3])].map(|(x, y)| map_point(m, x, y));
    let xs = pts.map(|p| p[0]);
    let ys = pts.map(|p| p[1]);
    [
        xs.into_iter().fold(f64::INFINITY, f64::min),
        ys.into_iter().fold(f64::INFINITY, f64::min),
        xs.into_iter().fold(f64::NEG_INFINITY, f64::max),
        ys.into_iter().fold(f64::NEG_INFINITY, f64::max),
    ]
}

fn map_pairs(doc: &EditDoc, o: &Obj, m: &Affine) -> Option<Obj> {
    let Obj::Array(arr) = doc.resolve(o) else { return None };
    let nums: Vec<f64> = arr.iter().filter_map(|x| doc.resolve(x).as_f64()).collect();
    let mut out = Vec::with_capacity(nums.len());
    for c in nums.chunks(2) {
        let p = map_point(m, c[0], c.get(1).copied().unwrap_or(0.0));
        out.push(real(p[0]));
        out.push(real(p[1]));
    }
    Some(Obj::Array(out))
}

fn map_ink_list(doc: &EditDoc, o: &Obj, m: &Affine) -> Option<Obj> {
    let Obj::Array(strokes) = doc.resolve(o) else { return None };
    let mapped: Vec<Obj> = strokes.iter().filter_map(|st| map_pairs(doc, st, m)).collect();
    Some(Obj::Array(mapped))
}

fn map_dest_in(doc: &EditDoc, ad: &mut Dict, key: &[u8], old_to_new: &HashMap<Ref, Ref>, base_replace: &HashMap<usize, Ref>) -> bool {
    let Some(orig) = ad.get(key).cloned() else { return false };
    let Obj::Array(mut arr) = doc.resolve(&orig) else { return false };
    let Some(first) = arr.first() else { return false };
    let mapped = match first {
        Obj::Ref(r) => old_to_new.get(r).copied().map(Obj::Ref),
        Obj::Int(i) if *i >= 0 => base_replace.get(&(*i as usize)).copied().map(Obj::Ref),
        _ => None,
    };
    let Some(replacement) = mapped else { return false };
    arr[0] = replacement;
    ad.set(key, Obj::Array(arr));
    true
}

fn remap_destinations(doc: &EditDoc, ad: &mut Dict, old_to_new: &HashMap<Ref, Ref>, base_replace: &HashMap<usize, Ref>) {
    map_dest_in(doc, ad, b"Dest", old_to_new, base_replace);
    let Some(act) = ad.get(b"A").cloned() else { return };
    let Obj::Dict(mut action) = doc.resolve(&act) else { return };
    if action.name(b"S") == Some(b"GoTo") && map_dest_in(doc, &mut action, b"D", old_to_new, base_replace) {
        ad.set("A", Obj::Dict(action));
    }
}

/// Replace mapped base pages with copies of revised pages of `source`, carrying every preserved
/// annotation from each old page onto the new page geometry. Returns how many pages were replaced.
pub fn apply_slipsheet(doc: &mut EditDoc, source: usize, mappings: &[(usize, usize)], append_unmatched: bool) -> Result<usize> {
    let (id, date) = super::annots::stamp();
    apply_slipsheet_at(doc, source, mappings, append_unmatched, &id, &date)
}

/// Like [`apply_slipsheet`], with a caller-chosen annotation id prefix and PDF date so undo, redo
/// and journal replay rebuild the same objects.
pub fn apply_slipsheet_at(doc: &mut EditDoc, source: usize, mappings: &[(usize, usize)], append_unmatched: bool, id_prefix: &str, date: &str) -> Result<usize> {
    if source >= doc.source_count() {
        return Err(invalid(format!("source {source} doesn't exist")));
    }
    let base_pages = doc.pages();
    let base_picks = doc.picks();
    let base_count = base_pages.len();
    if base_count != base_picks.len() {
        return Err(invalid("the page list doesn't match the document's pages"));
    }
    let rev_count = doc.source_pages(source).len();
    let mut seen_base = HashSet::new();
    let mut used_rev = HashSet::new();
    for &(base_idx, rev_idx) in mappings {
        if base_idx >= base_count {
            return Err(invalid(format!("base page {base_idx} is out of range ({base_count} pages)")));
        }
        if rev_idx >= rev_count {
            return Err(invalid(format!("revised page {rev_idx} is out of range ({rev_count} pages)")));
        }
        if !seen_base.insert(base_idx) {
            return Err(invalid(format!("base page {base_idx} is mapped more than once")));
        }
        used_rev.insert(rev_idx);
    }
    let mut new_picks = base_picks.clone();
    let mut copied: Vec<CopiedPage> = Vec::with_capacity(mappings.len());
    let mut old_to_new: HashMap<Ref, Ref> = HashMap::new();
    let mut base_replace: HashMap<usize, Ref> = HashMap::new();
    let prefix = if id_prefix.is_empty() { "reader-ss" } else { id_prefix };
    let mut id_seq = 0usize;
    for &(base_idx, rev_idx) in mappings {
        doc.relax(base_idx);
        let old_ref = base_pages[base_idx];
        let g_old = PageGeom::of(doc, old_ref);
        let copied_idx = super::pages::copy(doc, source, rev_idx);
        let new_ref = doc.source_pages(source)[copied_idx];
        let g_new = PageGeom::of(doc, new_ref);
        let xform = g_new.to_page().inverse() * g_old.to_page();
        new_picks[base_idx] = Pick { source, page: copied_idx, rotate: 0 };
        old_to_new.insert(old_ref, new_ref);
        base_replace.insert(base_idx, new_ref);
        copied.push(CopiedPage { base_idx, old_ref, new_ref, xform });
    }
    let mut refreshed: Vec<(usize, Ref)> = Vec::new();
    for cp in &copied {
        let old_pd = doc.get_dict(cp.old_ref).unwrap_or_default();
        let old_annots = doc.dget(&old_pd, b"Annots").and_then(|a| a.as_array().cloned()).unwrap_or_default();
        let mut created: Vec<(Ref, Ref)> = Vec::new();
        let mut order: Vec<Ref> = Vec::new();
        for o in old_annots {
            let old_key = o.as_ref();
            let Some(mut ad) = doc.resolve(&o).as_dict().cloned() else { continue };
            if matches!(ad.name(b"Subtype"), Some(b"Widget" | b"Popup")) {
                continue;
            }
            let xform = &cp.xform;
            if let Some(rect) = ad.get(b"Rect").and_then(|r| super::rect_of(doc, r)) {
                ad.set("Rect", rect_obj(map_rect(rect, xform)));
            }
            for key in [b"QuadPoints".as_slice(), b"L", b"Vertices", b"CL"] {
                if let Some(v) = ad.get(key).cloned()
                    && let Some(mapped) = map_pairs(doc, &v, xform)
                {
                    ad.set(key, mapped);
                }
            }
            if let Some(v) = ad.get(b"InkList").cloned()
                && let Some(mapped) = map_ink_list(doc, &v, xform)
            {
                ad.set("InkList", mapped);
            }
            ad.remove(b"Popup");
            ad.remove(b"Parent");
            ad.set("P", Obj::Ref(cp.new_ref));
            id_seq += 1;
            let nm = format!("{prefix}-{id_seq}");
            ad.set("NM", Obj::Str(nm.into_bytes()));
            remap_destinations(doc, &mut ad, &old_to_new, &base_replace);
            let new_aref = doc.add(Obj::Dict(ad));
            if let Some(old_key) = old_key {
                created.push((old_key, new_aref));
            }
            order.push(new_aref);
        }
        if !created.is_empty() {
            let map: HashMap<Ref, Ref> = created.iter().copied().collect();
            for &(_, new_aref) in &created {
                let Some(mut ad) = doc.get_dict(new_aref) else { continue };
                let mut changed = false;
                if let Some(Obj::Ref(t)) = ad.get(b"IRT").cloned() {
                    match map.get(&t) {
                        Some(r) => ad.set("IRT", Obj::Ref(*r)),
                        None => {
                            ad.remove(b"IRT");
                            ad.remove(b"RT");
                        }
                    }
                    changed = true;
                }
                if let Some(mut act) = ad.get(b"A").and_then(|x| doc.resolve(x).as_dict().cloned()) {
                    let mut action_changed = false;
                    for (key, expected) in [(b"TA".as_slice(), b"GoTo3DView".as_slice()), (b"AN", b"Rendition")] {
                        if act.name(b"S") == Some(expected)
                            && let Some(Obj::Ref(t)) = act.get(key).cloned()
                            && let Some(r) = map.get(&t)
                        {
                            act.set(key, Obj::Ref(*r));
                            action_changed = true;
                        }
                    }
                    if action_changed {
                        ad.set("A", Obj::Dict(act));
                        changed = true;
                    }
                }
                if changed {
                    doc.set(new_aref, Obj::Dict(ad));
                }
            }
        }
        let mut new_pd = doc.get_dict(cp.new_ref).unwrap_or_default();
        if let Some(vp) = old_pd.get(b"VP").cloned() {
            new_pd.set("VP", vp);
        }
        let mut list = doc.dget(&new_pd, b"Annots").and_then(|a| a.as_array().cloned()).unwrap_or_default();
        list.extend(order.iter().map(|&r| Obj::Ref(r)));
        if !list.is_empty() {
            new_pd.set("Annots", Obj::Array(list));
        }
        doc.set(cp.new_ref, Obj::Dict(new_pd));
        for &r in &order {
            refreshed.push((cp.base_idx, r));
        }
    }
    let mut appended: Vec<usize> = Vec::new();
    if append_unmatched {
        for r in 0..rev_count {
            if !used_rev.contains(&r) {
                new_picks.push(Pick { source, page: r, rotate: 0 });
                appended.push(r);
            }
        }
    }
    super::pages::widgets_to_first(doc, &new_picks);
    if !appended.is_empty() {
        // Keep the base pages' numbering and give each appended revised page its own label from
        // the revised source's tree (decimal from its index when the source had no label).
        let mut entries: Vec<(i64, Obj)> = Vec::new();
        for r in label_ranges(doc) {
            if r.start < 0 || r.start >= base_count as i64 {
                continue;
            }
            let mut sd = Dict::new();
            if let Some(s) = &r.style {
                sd.set("S", Obj::name(s.as_bytes()));
            }
            if !r.prefix.is_empty() {
                sd.set("P", Obj::Str(crate::util::encode_text(&r.prefix)));
            }
            if r.start_num != 1 {
                sd.set("St", Obj::Int(r.start_num));
            }
            entries.push((r.start, Obj::Dict(sd)));
        }
        let rev_ranges = {
            let cat = doc.get_dict(doc.source(source).root()).unwrap_or_default();
            label_ranges_in(doc, &cat)
        };
        for (k, &rev_idx) in appended.iter().enumerate() {
            let mut sd = Dict::new();
            let named = rev_ranges
                .iter()
                .rev()
                .find(|r| r.start <= rev_idx as i64)
                .filter(|r| r.style.is_some() || !r.prefix.trim().is_empty());
            if let Some(r) = named {
                if let Some(s) = &r.style {
                    sd.set("S", Obj::name(s.as_bytes()));
                }
                if !r.prefix.is_empty() {
                    sd.set("P", Obj::Str(crate::util::encode_text(&r.prefix)));
                }
                let n = r.start_num.saturating_add((rev_idx as i64).saturating_sub(r.start));
                if n != 1 {
                    sd.set("St", Obj::Int(n));
                }
            } else {
                sd.set("S", Obj::name(b"D"));
                let n = rev_idx as i64 + 1;
                if n != 1 {
                    sd.set("St", Obj::Int(n));
                }
            }
            entries.push(((base_count + k) as i64, Obj::Dict(sd)));
        }
        if let Some((first, _)) = entries.first()
            && *first > 0
        {
            let mut sd = Dict::new();
            sd.set("S", Obj::name(b"D"));
            entries.insert(0, (0, Obj::Dict(sd)));
        }
        if !entries.is_empty()
            && let Some(root) = doc.root()
        {
            let tree = crate::pdf::trees::write_number_tree(doc, entries);
            let mut cat = doc.get_dict(root).unwrap_or_default();
            cat.set("PageLabels", Obj::Ref(tree));
            doc.set(root, Obj::Dict(cat));
        }
    }
    doc.st.pages = Some(new_picks);
    doc.st.labels_set = true;
    let mut by_page: BTreeMap<usize, BTreeSet<Ref>> = BTreeMap::new();
    for (page, r) in refreshed {
        by_page.entry(page).or_default().insert(r);
    }
    for (page, want) in by_page {
        let listed = super::annots::list(doc, page)?;
        for pa in listed {
            if !want.contains(&pa.annot) {
                continue;
            }
            if let Some(markup) = pa.markup {
                super::annots::edit(doc, page, pa.annot, &markup, date)?;
            }
        }
    }
    Ok(copied.len())
}
