//! Accessibility auto-repair and guided fixes: document title, language, mark information,
//! viewer preferences, page tab order, metadata synchronization, tagged structure tree,
//! parent tree and annotation object references, plus explicit figure alt text or decorative
//! marking. Everything written is deterministic and uses only standard PDF structures; no
//! conformance claims are added.

use super::content::{self, Operation};
use super::stamp::new_stream;
use super::{EditDoc, catalog_of};
use crate::pdf::{Data, Dict, Obj, Ref, StreamObj};
use crate::util::{decode_text, encode_text, invalid};
use reader_core::{Error, ErrorKind, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

/// How a figure's missing alternate text is fixed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FigureAltFix {
    /// Explicit alternate text to put in /Alt.
    Text(String),
    /// Mark the figure as decorative.
    Decorative,
}

/// One guided figure fix.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FigureFix {
    pub page: usize,
    pub index: usize,
    #[serde(default)]
    pub elem_ref: Option<String>,
    pub fix: FigureAltFix,
}

/// What accessibility repair should do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessibilityRepairSpec {
    pub auto_fix: bool,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub figures: Vec<FigureFix>,
}

/// Whether a language tag is clean BCP 47 syntax: a 2 or 3 letter primary subtag, followed by
/// optional hyphen-separated 1..=8 character alphanumeric subtags.
pub fn validate_bcp47(tag: &str) -> bool {
    if tag.is_empty() || !tag.is_ascii() {
        return false;
    }
    let mut parts = tag.split('-');
    let Some(primary) = parts.next() else {
        return false;
    };
    if !(2..=3).contains(&primary.len()) || !primary.bytes().all(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    for part in parts {
        if part.is_empty() || part.len() > 8 || !part.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return false;
        }
    }
    true
}

/// Whether alternate text is too weak to be useful: shorter than three characters, merely a copy
/// of the image file name or its stem, or only a generic word.
pub fn is_weak_alt(text: &str, filename: &str) -> bool {
    let text = text.trim();
    if text.chars().count() < 3 {
        return true;
    }
    let lower = text.to_lowercase();
    let name = filename
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(filename)
        .trim();
    if !name.is_empty() {
        if lower == name.to_lowercase() {
            return true;
        }
        if let Some((stem, _)) = name.rsplit_once('.')
            && !stem.is_empty()
            && lower == stem.to_lowercase()
        {
            return true;
        }
    }
    matches!(
        lower.as_str(),
        "image" | "figure" | "picture" | "graphic" | "photo" | "img" | "chart" | "diagram"
    )
}

fn obj_i64(o: &Obj) -> Option<i64> {
    match o {
        Obj::Int(i) => Some(*i),
        Obj::Real(r) => Some(*r as i64),
        _ => None,
    }
}

fn dict_int(d: &EditDoc, dict: &Dict, key: &[u8]) -> Option<i64> {
    dict.get(key).and_then(|v| obj_i64(&d.resolve(v)))
}

fn is_paint_op(op: &str) -> bool {
    matches!(
        op,
        "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" | "sh" | "BI"
    )
}

fn bdc_mcid(op: &Operation) -> Option<i64> {
    if op.operator != "BDC" || op.operands.len() < 2 {
        return None;
    }
    let dict = op.operands[1].as_dict()?;
    dict.get(b"MCID").and_then(obj_i64)
}

fn make_bdc(tag: &[u8], mcid: i64) -> Operation {
    let mut props = Dict::new();
    props.set("MCID", Obj::Int(mcid));
    Operation::new("BDC", vec![Obj::name(tag), Obj::Dict(props)])
}

fn artifact_bmc() -> Operation {
    Operation::new("BMC", vec![Obj::name(b"Artifact")])
}

fn emc() -> Operation {
    Operation::new("EMC", vec![])
}

fn page_annot_refs(d: &EditDoc, pd: &Dict) -> Vec<Ref> {
    match pd.get(b"Annots").map(|o| d.resolve(o)) {
        Some(Obj::Array(a)) => a.iter().filter_map(|o| o.as_ref()).collect(),
        _ => Vec::new(),
    }
}

fn get_page_content_ops(d: &EditDoc, page: usize) -> Result<Vec<Operation>> {
    let pid = d.page(page)?;
    let pd = d
        .get_dict(pid)
        .ok_or_else(|| invalid("page object missing"))?;
    let parts: Vec<Obj> = match pd.get(b"Contents").map(|c| d.resolve(c)) {
        Some(Obj::Array(a)) => a,
        Some(s @ Obj::Stream(_)) => vec![s],
        _ => Vec::new(),
    };
    let mut content = Vec::new();
    for part in parts {
        if let Obj::Stream(s) = d.resolve(&part) {
            let data = d.stream_decoded(&s).ok_or_else(|| {
                Error::new(
                    ErrorKind::Unsupported,
                    format!("page {}: a content stream doesn't decode", page + 1),
                )
            })?;
            content.extend_from_slice(&data);
            content.push(b'\n');
        }
    }
    Ok(content::parse(&content))
}

fn resource_is_image(d: &EditDoc, pid: Ref, name: &[u8]) -> bool {
    let res = d
        .inherited(pid, b"Resources")
        .map(|o| d.resolve(&o))
        .and_then(|o| o.as_dict().cloned())
        .unwrap_or_default();
    let Some(xo) = d.dget(&res, b"XObject").and_then(|o| o.as_dict().cloned()) else {
        return false;
    };
    let Some(v) = xo.get(name) else {
        return false;
    };
    let Some(sd) = d.resolve(v).as_dict().cloned() else {
        return false;
    };
    sd.name(b"Subtype") == Some(b"Image")
}

fn new_struct_elem(d: &mut EditDoc, tag: &[u8], parent: Ref, page: Ref, k: Obj) -> Ref {
    let mut e = Dict::new();
    e.set("Type", Obj::name(b"StructElem"));
    e.set("S", Obj::name(tag));
    e.set("P", Obj::Ref(parent));
    e.set("Pg", Obj::Ref(page));
    e.set("K", k);
    d.add(Obj::Dict(e))
}

fn make_objr(annot: Ref, page: Ref) -> Dict {
    let mut objr = Dict::new();
    objr.set("Type", Obj::name(b"OBJR"));
    objr.set("Obj", Obj::Ref(annot));
    objr.set("Pg", Obj::Ref(page));
    objr
}

fn ensure_link_contents(d: &EditDoc, ad: &mut Dict) {
    if ad.has(b"Contents") {
        return;
    }
    let Some(action) = d.dget(ad, b"A").and_then(|o| o.as_dict().cloned()) else {
        return;
    };
    if action.name(b"S") != Some(b"URI") {
        return;
    }
    let uri = match action.get(b"URI").map(|v| d.resolve(v)) {
        Some(Obj::Str(s)) => decode_text(&s),
        Some(Obj::Name(n)) => String::from_utf8_lossy(&n).into_owned(),
        _ => String::new(),
    };
    let uri = uri.trim();
    if !uri.is_empty() {
        ad.set("Contents", Obj::Str(encode_text(uri)));
    }
}

fn new_xmp_stream(d: &mut EditDoc, packet: &str) -> Ref {
    let mut sd = Dict::new();
    sd.set("Type", Obj::name(b"Metadata"));
    sd.set("Subtype", Obj::name(b"XML"));
    d.add(Obj::Stream(Box::new(StreamObj {
        dict: sd,
        data: Data::Bytes(packet.as_bytes().to_vec().into()),
    })))
}

fn xmp_packet_for_info(d: &EditDoc) -> String {
    let base = "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n\
<rdf:Description rdf:about=\"\"/>\n\
</rdf:RDF>\n\
<?xpacket end=\"w\"?>";
    let m = super::pages::get_metadata(d, false);
    let refs: Vec<(&str, Option<&str>)> = vec![
        ("Title", m.title.as_deref()),
        ("Author", m.author.as_deref()),
        ("Subject", m.subject.as_deref()),
        ("Keywords", m.keywords.as_deref()),
        ("Creator", m.creator.as_deref()),
        ("Producer", m.producer.as_deref()),
        ("CreationDate", m.creation_date.as_deref()),
        ("ModDate", m.modification_date.as_deref()),
    ];
    super::xmp::update(base, &refs).unwrap_or_else(|| base.to_string())
}

/// Repair accessibility metadata and structure in place. Returns the number of applied changes.
pub fn repair_accessibility(d: &mut EditDoc, spec: &AccessibilityRepairSpec) -> Result<usize> {
    let mut applied = 0usize;

    if let Some(lang) = &spec.lang
        && !validate_bcp47(lang)
    {
        return Err(invalid(format!(
            "`{lang}` is not a valid BCP 47 language tag"
        )));
    }

    // Guided/explicit title and language.
    if let Some(t) = &spec.title
        && !t.trim().is_empty()
    {
        super::pages::set_metadata(d, &[("title".to_string(), Some(t.clone()))], false, false)?;
        applied += 1;
    }
    if let Some(lang) = &spec.lang {
        let (root, mut cat) = catalog_of(d)?;
        cat.set("Lang", Obj::Str(lang.as_bytes().to_vec()));
        d.set(root, Obj::Dict(cat));
        applied += 1;
    }

    if spec.auto_fix {
        // MarkInfo /Marked true.
        {
            let (root, mut cat) = catalog_of(d)?;
            let mi = d
                .dget(&cat, b"MarkInfo")
                .and_then(|o| o.as_dict().cloned())
                .unwrap_or_default();
            let marked = mi
                .get(b"Marked")
                .map(|v| matches!(d.resolve(v), Obj::Bool(true)))
                .unwrap_or(false);
            if !marked {
                let (mi_ref, mut mi) = super::sub_dict(d, &cat, b"MarkInfo");
                mi.set("Marked", Obj::Bool(true));
                super::put_sub(d, &mut cat, b"MarkInfo", mi_ref, mi);
                d.set(root, Obj::Dict(cat));
                applied += 1;
            }
        }

        // ViewerPreferences /DisplayDocTitle true, preserving every other preference.
        {
            let current = super::catalog::get_viewer_settings(d)?;
            if current.display_doc_title != Some(true) {
                let settings = super::catalog::ViewerSettings {
                    display_doc_title: Some(true),
                    ..Default::default()
                };
                super::catalog::set_viewer_settings(d, &settings)?;
                applied += 1;
            }
        }

        // Page tab order /Tabs /S.
        {
            let mut fix_pages = Vec::new();
            for p in 0..d.page_count() {
                let pid = d.page(p)?;
                let pd = d
                    .get_dict(pid)
                    .ok_or_else(|| invalid("page object missing"))?;
                let is_s = pd
                    .get(b"Tabs")
                    .map(|o| matches!(d.resolve(o), Obj::Name(ref n) if n.as_slice() == b"S"))
                    .unwrap_or(false);
                if !is_s {
                    fix_pages.push(p);
                }
            }
            if !fix_pages.is_empty() {
                super::form_author::set_tab_order(
                    d,
                    &fix_pages,
                    super::form_author::TabOrder::Structure,
                )?;
                applied += fix_pages.len();
            }
        }

        // Metadata synchronization into an XMP packet, without conformance claims.
        {
            let has_metadata = d
                .catalog()
                .and_then(|c| c.get(b"Metadata").cloned())
                .map(|o| matches!(d.resolve(&o), Obj::Stream(_)))
                .unwrap_or(false);
            if !has_metadata {
                let packet = xmp_packet_for_info(d);
                let mr = new_xmp_stream(d, &packet);
                let (root, mut cat) = catalog_of(d)?;
                cat.set("Metadata", Obj::Ref(mr));
                d.set(root, Obj::Dict(cat));
                super::pages::set_metadata(
                    d,
                    &[("modification_date".into(), Some("now".into()))],
                    false,
                    false,
                )?;
                applied += 1;
            }
        }

        // Structure tree and parent tree.
        let (root_cat_ref, mut cat) = catalog_of(d)?;
        let str_raw = cat.get(b"StructTreeRoot").cloned();
        let mut existing_root: Option<(Option<Ref>, Dict)> = None;
        if let Some(raw) = str_raw
            && let Obj::Dict(rd) = d.resolve(&raw)
            && k_nonempty(d, rd.get(b"K"))
        {
            existing_root = Some((raw.as_ref(), rd));
        }
        if let Some((root_ref_opt, root_dict)) = existing_root {
            applied += repair_existing_tree(d, &root_cat_ref, &mut cat, root_ref_opt, root_dict)?;
        } else {
            build_structure_tree(d)?;
            applied += 1;
        }
    }

    // Guided figure fixes.
    if !spec.figures.is_empty() {
        let figures = collect_figures(d);
        for fix in &spec.figures {
            let Some(fr) = select_figure(d, &figures, fix) else {
                continue;
            };
            match &fix.fix {
                FigureAltFix::Text(alt) => {
                    if alt.trim().is_empty() {
                        continue;
                    }
                    if let Some(mut fd) = d.get_dict(fr) {
                        fd.set("Alt", Obj::Str(encode_text(alt)));
                        d.set(fr, Obj::Dict(fd));
                        applied += 1;
                    }
                }
                FigureAltFix::Decorative => {
                    if apply_decorative(d, fr, fix)? {
                        applied += 1;
                    }
                }
            }
        }
    }

    Ok(applied)
}

fn k_nonempty(d: &EditDoc, k: Option<&Obj>) -> bool {
    let Some(k) = k else {
        return false;
    };
    match d.resolve(k) {
        Obj::Null => false,
        Obj::Array(a) => a.iter().any(|x| k_nonempty(d, Some(x))),
        Obj::Int(_) => true,
        Obj::Dict(_) => true,
        _ => false,
    }
}

fn build_structure_tree(d: &mut EditDoc) -> Result<()> {
    let root_ref = d.add(Obj::Dict(Dict::new()));
    let doc_ref = d.add(Obj::Dict(Dict::new()));
    let mut doc_kids: Vec<Obj> = Vec::new();
    let mut parent_tree_entries: Vec<(i64, Obj)> = Vec::new();
    let page_count = d.page_count();
    let mut next_key = page_count as i64;

    for p in 0..page_count {
        let pid = d.page(p)?;
        let mut pd = d
            .get_dict(pid)
            .ok_or_else(|| invalid("page object missing"))?;
        let raw = get_page_content_ops(d, p)?;
        let ops: Vec<Operation> = raw
            .into_iter()
            .filter(|o| !matches!(o.operator.as_str(), "BMC" | "BDC" | "EMC"))
            .collect();
        let mut out: Vec<Operation> = Vec::with_capacity(ops.len() + 8);
        let mut page_elems: Vec<Obj> = Vec::new();
        let mut i = 0usize;
        while i < ops.len() {
            let op = &ops[i];
            match op.operator.as_str() {
                "BT" => {
                    let start = i;
                    let mut j = i + 1;
                    while j < ops.len() && ops[j].operator != "ET" {
                        j += 1;
                    }
                    let end = if j < ops.len() { j + 1 } else { j };
                    let mcid = page_elems.len() as i64;
                    out.push(make_bdc(b"P", mcid));
                    out.extend(ops[start..end].iter().cloned());
                    out.push(emc());
                    let er = new_struct_elem(d, b"P", doc_ref, pid, Obj::Int(mcid));
                    page_elems.push(Obj::Ref(er));
                    doc_kids.push(Obj::Ref(er));
                    i = end;
                }
                "Do" => {
                    let is_img = op
                        .operands
                        .first()
                        .and_then(|o| o.as_name())
                        .is_some_and(|n| resource_is_image(d, pid, n));
                    if is_img {
                        let mcid = page_elems.len() as i64;
                        out.push(make_bdc(b"Figure", mcid));
                        out.push(op.clone());
                        out.push(emc());
                        let er = new_struct_elem(d, b"Figure", doc_ref, pid, Obj::Int(mcid));
                        page_elems.push(Obj::Ref(er));
                        doc_kids.push(Obj::Ref(er));
                    } else {
                        out.push(op.clone());
                    }
                    i += 1;
                }
                opname if is_paint_op(opname) => {
                    out.push(artifact_bmc());
                    out.push(op.clone());
                    out.push(emc());
                    i += 1;
                }
                _ => {
                    out.push(op.clone());
                    i += 1;
                }
            }
        }

        let stream_ref = new_stream(d, &content::encode(&out));
        pd.set("Contents", Obj::Ref(stream_ref));
        pd.set("StructParents", Obj::Int(p as i64));

        let annot_refs = page_annot_refs(d, &pd);
        d.set(pid, Obj::Dict(pd));

        for ar in annot_refs {
            let Some(mut ad) = d.get_dict(ar) else {
                continue;
            };
            let Some(subtype) = ad.name(b"Subtype").map(|s| s.to_vec()) else {
                continue;
            };
            let tag: &[u8] = match subtype.as_slice() {
                b"Link" => b"Link",
                b"Widget" => b"Form",
                _ => continue,
            };
            let objr = make_objr(ar, pid);
            let er = new_struct_elem(d, tag, doc_ref, pid, Obj::Dict(objr));
            doc_kids.push(Obj::Ref(er));
            ad.set("StructParent", Obj::Int(next_key));
            if subtype.as_slice() == b"Link" {
                ensure_link_contents(d, &mut ad);
            }
            d.set(ar, Obj::Dict(ad));
            parent_tree_entries.push((next_key, Obj::Ref(er)));
            next_key += 1;
        }

        parent_tree_entries.push((p as i64, Obj::Array(page_elems)));
    }

    let mut doc = Dict::new();
    doc.set("Type", Obj::name(b"StructElem"));
    doc.set("S", Obj::name(b"Document"));
    doc.set("P", Obj::Ref(root_ref));
    doc.set("K", Obj::Array(doc_kids));
    d.set(doc_ref, Obj::Dict(doc));

    let pt_ref = crate::pdf::trees::write_number_tree(d, parent_tree_entries);
    let mut root = Dict::new();
    root.set("Type", Obj::name(b"StructTreeRoot"));
    root.set("K", Obj::Array(vec![Obj::Ref(doc_ref)]));
    root.set("ParentTree", Obj::Ref(pt_ref));
    root.set("ParentTreeNextKey", Obj::Int(next_key));
    d.set(root_ref, Obj::Dict(root));

    let (cat_ref, mut cat) = catalog_of(d)?;
    cat.set("StructTreeRoot", Obj::Ref(root_ref));
    d.set(cat_ref, Obj::Dict(cat));
    Ok(())
}

struct TreeScan {
    doc_ref: Option<Ref>,
    headings: Vec<(Option<Ref>, u8)>,
    page_mcids: BTreeMap<usize, BTreeMap<i64, Ref>>,
    annot_elems: HashMap<Ref, Ref>,
    seen: HashSet<Ref>,
}

fn heading_level(s: Option<&[u8]>) -> Option<u8> {
    let s = s?;
    if s == b"H1" {
        Some(1)
    } else if s == b"H2" {
        Some(2)
    } else if s == b"H3" {
        Some(3)
    } else if s == b"H4" {
        Some(4)
    } else if s == b"H5" {
        Some(5)
    } else if s == b"H6" {
        Some(6)
    } else {
        None
    }
}

fn record_mcid(
    scan: &mut TreeScan,
    page_map: &HashMap<Ref, usize>,
    elem: Option<Ref>,
    pg: Option<Ref>,
    mcid: i64,
) {
    if mcid < 0 {
        return;
    }
    let (Some(elem), Some(pg)) = (elem, pg) else {
        return;
    };
    let Some(&p) = page_map.get(&pg) else {
        return;
    };
    scan.page_mcids
        .entry(p)
        .or_default()
        .entry(mcid)
        .or_insert(elem);
}

fn scan_k(
    d: &EditDoc,
    k: &Obj,
    current: Option<Ref>,
    pg: Option<Ref>,
    page_map: &HashMap<Ref, usize>,
    scan: &mut TreeScan,
    depth: usize,
) {
    if depth > 128 {
        return;
    }
    match k {
        Obj::Ref(r) => {
            if !scan.seen.insert(*r) {
                return;
            }
            match d.get(*r) {
                Some(Obj::Dict(e)) => {
                    if e.name(b"Type") == Some(b"OBJR") || (e.has(b"Obj") && !e.has(b"S")) {
                        if let Some(ar) = e.get(b"Obj").and_then(|o| o.as_ref())
                            && let Some(c) = current
                        {
                            scan.annot_elems.entry(ar).or_insert(c);
                        }
                        return;
                    }
                    if e.name(b"Type") == Some(b"MCR") || (e.get(b"MCID").is_some() && !e.has(b"S"))
                    {
                        if let Some(m) = e.get(b"MCID").and_then(|v| obj_i64(&d.resolve(v))) {
                            let pgr = e.get(b"Pg").and_then(|o| o.as_ref()).or(pg);
                            record_mcid(scan, page_map, current, pgr, m);
                        }
                        return;
                    }
                    visit_elem(d, Some(*r), &e, pg, page_map, scan, depth + 1);
                }
                Some(Obj::Array(a)) => {
                    for x in &a {
                        scan_k(d, x, current, pg, page_map, scan, depth + 1);
                    }
                }
                Some(Obj::Int(m)) => record_mcid(scan, page_map, current, pg, m),
                _ => {}
            }
        }
        Obj::Array(a) => {
            for x in a {
                scan_k(d, x, current, pg, page_map, scan, depth + 1);
            }
        }
        Obj::Dict(e) => {
            if e.name(b"Type") == Some(b"OBJR") || (e.has(b"Obj") && !e.has(b"S")) {
                if let Some(ar) = e.get(b"Obj").and_then(|o| o.as_ref())
                    && let Some(c) = current
                {
                    scan.annot_elems.entry(ar).or_insert(c);
                }
                return;
            }
            if e.name(b"Type") == Some(b"MCR") || (e.get(b"MCID").is_some() && !e.has(b"S")) {
                if let Some(m) = e.get(b"MCID").and_then(|v| obj_i64(&d.resolve(v))) {
                    let pgr = e.get(b"Pg").and_then(|o| o.as_ref()).or(pg);
                    record_mcid(scan, page_map, current, pgr, m);
                }
                return;
            }
            if e.has(b"S") || e.name(b"Type") == Some(b"StructElem") {
                visit_elem(d, None, e, pg, page_map, scan, depth + 1);
            } else if let Some(inner) = e.get(b"K") {
                scan_k(d, inner, current, pg, page_map, scan, depth + 1);
            }
        }
        Obj::Int(m) => record_mcid(scan, page_map, current, pg, *m),
        _ => {}
    }
}

fn visit_elem(
    d: &EditDoc,
    elem_ref: Option<Ref>,
    e: &Dict,
    inherited_pg: Option<Ref>,
    page_map: &HashMap<Ref, usize>,
    scan: &mut TreeScan,
    depth: usize,
) {
    let pg = e.get(b"Pg").and_then(|o| o.as_ref()).or(inherited_pg);
    let s = e.name(b"S").map(|n| n.to_vec());
    if s.as_deref() == Some(b"Document") && elem_ref.is_some() && scan.doc_ref.is_none() {
        scan.doc_ref = elem_ref;
    }
    if let Some(level) = heading_level(s.as_deref()) {
        scan.headings.push((elem_ref, level));
    }
    if let Some(k) = e.get(b"K") {
        scan_k(d, k, elem_ref, pg, page_map, scan, depth + 1);
    }
}

fn repair_existing_tree(
    d: &mut EditDoc,
    root_cat_ref: &Ref,
    cat: &mut Dict,
    root_ref_opt: Option<Ref>,
    mut root_dict: Dict,
) -> Result<usize> {
    let mut applied = 0usize;
    let mut root_dirty = false;
    let root_ref = match root_ref_opt {
        Some(r) => r,
        None => {
            let nr = d.add(Obj::Dict(root_dict.clone()));
            cat.set("StructTreeRoot", Obj::Ref(nr));
            d.set(*root_cat_ref, Obj::Dict(cat.clone()));
            root_dirty = true;
            nr
        }
    };

    let page_map: HashMap<Ref, usize> = d
        .pages()
        .into_iter()
        .enumerate()
        .map(|(p, r)| (r, p))
        .collect();

    let mut scan = TreeScan {
        doc_ref: None,
        headings: Vec::new(),
        page_mcids: BTreeMap::new(),
        annot_elems: HashMap::new(),
        seen: HashSet::new(),
    };
    if let Some(k) = root_dict.get(b"K") {
        scan_k(d, k, None, None, &page_map, &mut scan, 0);
    }

    let TreeScan {
        doc_ref: scanned_doc,
        headings,
        mut page_mcids,
        mut annot_elems,
        ..
    } = scan;

    // Normalize skipped heading levels in tree order.
    let mut prev: Option<u8> = None;
    let mut heading_updates: Vec<(Ref, u8)> = Vec::new();
    for (r, level) in &headings {
        let new_level = match prev {
            Some(p) if *level > p + 1 => p + 1,
            _ => *level,
        };
        if new_level != *level
            && let Some(r) = r
        {
            heading_updates.push((*r, new_level));
        }
        prev = Some(new_level);
    }
    if !heading_updates.is_empty() {
        for (r, level) in heading_updates {
            if let Some(mut e) = d.get_dict(r) {
                e.set("S", Obj::name(format!("H{level}").as_bytes()));
                d.set(r, Obj::Dict(e));
            }
        }
        applied += 1;
    }

    // The Document element that receives new children.
    let doc_ref = if let Some(r) = scanned_doc {
        r
    } else {
        let r = d.add(Obj::Dict(Dict::new()));
        let mut e = Dict::new();
        e.set("Type", Obj::name(b"StructElem"));
        e.set("S", Obj::name(b"Document"));
        e.set("P", Obj::Ref(root_ref));
        e.set("K", Obj::Array(Vec::new()));
        d.set(r, Obj::Dict(e));
        let mut kids = match root_dict.get(b"K").cloned() {
            None | Some(Obj::Null) => Vec::new(),
            Some(Obj::Array(a)) => a,
            Some(Obj::Ref(kr)) => match d.get(kr) {
                Some(Obj::Array(a)) => a,
                _ => vec![Obj::Ref(kr)],
            },
            Some(other) => vec![other],
        };
        kids.push(Obj::Ref(r));
        root_dict.set("K", Obj::Array(kids));
        root_dirty = true;
        r
    };

    // Existing parent tree and keys.
    let existing_pt_entries: Vec<(i64, Obj)> = root_dict
        .get(b"ParentTree")
        .map(|o| crate::pdf::trees::read_number_tree_obj(d, o))
        .unwrap_or_default();
    let existing_pt_map: BTreeMap<i64, Obj> = existing_pt_entries.into_iter().collect();
    let existing_next_key = dict_int(d, &root_dict, b"ParentTreeNextKey");

    let n_pages = d.page_count();
    let mut page_keys: Vec<Option<i64>> = vec![None; n_pages];
    let mut max_key: i64 = -1;
    for (p, page_key) in page_keys.iter_mut().enumerate() {
        let pid = d.page(p)?;
        let Some(pd) = d.get_dict(pid) else {
            continue;
        };
        if let Some(k) = dict_int(d, &pd, b"StructParents") {
            *page_key = Some(k);
            if k > max_key {
                max_key = k;
            }
        }
        for ar in page_annot_refs(d, &pd) {
            if let Some(ad) = d.get_dict(ar)
                && let Some(k) = dict_int(d, &ad, b"StructParent")
                && k > max_key
            {
                max_key = k;
            }
        }
    }
    for &k in existing_pt_map.keys() {
        if k > max_key {
            max_key = k;
        }
    }
    let mut next_key = max_key + 1;
    if let Some(nk) = existing_next_key
        && nk > next_key
    {
        next_key = nk;
    }

    let mut pending_children: Vec<Ref> = Vec::new();

    // Stray untagged content on pages.
    for (p, page_key) in page_keys.iter_mut().enumerate() {
        let pid = d.page(p)?;
        let mut pd = d
            .get_dict(pid)
            .ok_or_else(|| invalid("page object missing"))?;
        let raw_ops = get_page_content_ops(d, p)?;
        let mut max_mcid: i64 = -1;
        for op in &raw_ops {
            if let Some(m) = bdc_mcid(op)
                && m > max_mcid
            {
                max_mcid = m;
            }
        }
        if let Some(map) = page_mcids.get(&p) {
            for &m in map.keys() {
                if m > max_mcid {
                    max_mcid = m;
                }
            }
        }
        let mut next_mcid = max_mcid + 1;
        let mut out = Vec::with_capacity(raw_ops.len() + 8);
        let mut depth = 0usize;
        let mut i = 0usize;
        let mut content_changed = false;
        let mut orphan_added = false;

        while i < raw_ops.len() {
            let op = &raw_ops[i];
            if depth == 0 {
                match op.operator.as_str() {
                    "BT" => {
                        let start = i;
                        let mut j = i + 1;
                        while j < raw_ops.len() && raw_ops[j].operator != "ET" {
                            j += 1;
                        }
                        let end = if j < raw_ops.len() { j + 1 } else { j };
                        let mcid = next_mcid;
                        next_mcid += 1;
                        out.push(make_bdc(b"P", mcid));
                        out.extend(raw_ops[start..end].iter().cloned());
                        out.push(emc());
                        let er = new_struct_elem(d, b"P", doc_ref, pid, Obj::Int(mcid));
                        pending_children.push(er);
                        page_mcids.entry(p).or_default().insert(mcid, er);
                        content_changed = true;
                        i = end;
                    }
                    opname if is_paint_op(opname) => {
                        out.push(artifact_bmc());
                        out.push(op.clone());
                        out.push(emc());
                        content_changed = true;
                        i += 1;
                    }
                    "BMC" => {
                        out.push(op.clone());
                        depth += 1;
                        i += 1;
                    }
                    "BDC" => {
                        if let Some(mcid) = bdc_mcid(op) {
                            let mapped = page_mcids.get(&p).is_some_and(|m| m.contains_key(&mcid));
                            if !mapped {
                                let tag = op
                                    .operands
                                    .first()
                                    .and_then(|o| o.as_name())
                                    .unwrap_or(b"P")
                                    .to_vec();
                                let tag = if tag.is_empty() { b"P".to_vec() } else { tag };
                                let er = new_struct_elem(d, &tag, doc_ref, pid, Obj::Int(mcid));
                                pending_children.push(er);
                                page_mcids.entry(p).or_default().insert(mcid, er);
                                orphan_added = true;
                            }
                        }
                        out.push(op.clone());
                        depth += 1;
                        i += 1;
                    }
                    "EMC" => {
                        out.push(op.clone());
                        i += 1;
                    }
                    _ => {
                        out.push(op.clone());
                        i += 1;
                    }
                }
            } else {
                match op.operator.as_str() {
                    "BMC" | "BDC" => depth += 1,
                    "EMC" => depth = depth.saturating_sub(1),
                    _ => {}
                }
                out.push(op.clone());
                i += 1;
            }
        }

        let mut page_dict_changed = false;
        let has_mcids = page_mcids.get(&p).is_some_and(|m| !m.is_empty());
        if has_mcids && page_key.is_none() {
            let k = next_key;
            next_key += 1;
            *page_key = Some(k);
            pd.set("StructParents", Obj::Int(k));
            page_dict_changed = true;
        }
        if content_changed {
            let sr = new_stream(d, &content::encode(&out));
            pd.set("Contents", Obj::Ref(sr));
            page_dict_changed = true;
        }
        if page_dict_changed {
            d.set(pid, Obj::Dict(pd));
        }
        if content_changed || orphan_added {
            applied += 1;
        }
    }

    // Link annotations and widgets into the structure tree.
    let mut seen_annots: HashSet<Ref> = HashSet::new();
    let mut annot_entries: BTreeMap<i64, Ref> = BTreeMap::new();
    for p in 0..n_pages {
        let pid = d.page(p)?;
        let Some(pd) = d.get_dict(pid) else {
            continue;
        };
        for ar in page_annot_refs(d, &pd) {
            if !seen_annots.insert(ar) {
                continue;
            }
            let Some(mut ad) = d.get_dict(ar) else {
                continue;
            };
            let Some(subtype) = ad.name(b"Subtype").map(|s| s.to_vec()) else {
                continue;
            };
            if subtype.as_slice() != b"Link" && subtype.as_slice() != b"Widget" {
                continue;
            }
            if let Some(elem_ref) = annot_elems.get(&ar).copied() {
                let key = dict_int(d, &ad, b"StructParent")
                    .filter(|k| !page_keys.contains(&Some(*k)));
                let key = if let Some(k) = key {
                    k
                } else {
                    let k = next_key;
                    next_key += 1;
                    ad.set("StructParent", Obj::Int(k));
                    d.set(ar, Obj::Dict(ad));
                    applied += 1;
                    k
                };
                annot_entries.insert(key, elem_ref);
            } else {
                let tag: &[u8] = if subtype.as_slice() == b"Link" {
                    b"Link"
                } else {
                    b"Form"
                };
                let objr = make_objr(ar, pid);
                let er = new_struct_elem(d, tag, doc_ref, pid, Obj::Dict(objr));
                pending_children.push(er);
                let key = next_key;
                next_key += 1;
                ad.set("StructParent", Obj::Int(key));
                if subtype.as_slice() == b"Link" {
                    ensure_link_contents(d, &mut ad);
                }
                d.set(ar, Obj::Dict(ad));
                annot_elems.insert(ar, er);
                annot_entries.insert(key, er);
                applied += 1;
            }
        }
    }
    let extra: Vec<(Ref, Ref)> = annot_elems.iter().map(|(a, e)| (*a, *e)).collect();
    for (ar, elem_ref) in extra {
        if seen_annots.contains(&ar) {
            continue;
        }
        let Some(mut ad) = d.get_dict(ar) else {
            continue;
        };
        let existing = dict_int(d, &ad, b"StructParent")
            .filter(|k| !page_keys.contains(&Some(*k)));
        let key = if let Some(k) = existing {
            k
        } else {
            let k = next_key;
            next_key += 1;
            ad.set("StructParent", Obj::Int(k));
            d.set(ar, Obj::Dict(ad));
            applied += 1;
            k
        };
        annot_entries.insert(key, elem_ref);
    }

    if !pending_children.is_empty() {
        let mut doc = d.get_dict(doc_ref).unwrap_or_default();
        let mut kids = match doc.get(b"K").cloned() {
            None | Some(Obj::Null) => Vec::new(),
            Some(Obj::Array(a)) => a,
            Some(Obj::Ref(kr)) => match d.get(kr) {
                Some(Obj::Array(a)) => a,
                _ => vec![Obj::Ref(kr)],
            },
            Some(other) => vec![other],
        };
        for r in pending_children {
            let o = Obj::Ref(r);
            if !kids.contains(&o) {
                kids.push(o);
            }
        }
        doc.set("K", Obj::Array(kids));
        d.set(doc_ref, Obj::Dict(doc));
    }

    // Rebuild /ParentTree from the actual tree and page keys.
    let mut desired: BTreeMap<i64, Obj> = BTreeMap::new();
    for (p, &page_key) in page_keys.iter().enumerate() {
        if let Some(key) = page_key {
            let mcids = page_mcids.get(&p);
            let max_m = mcids
                .and_then(|m| m.keys().next_back().copied())
                .unwrap_or(-1);
            let mut arr = Vec::new();
            if max_m >= 0 {
                arr.resize((max_m + 1) as usize, Obj::Null);
            }
            if let Some(m) = mcids {
                for (&mcid, &er) in m {
                    if mcid >= 0 && mcid < arr.len() as i64 {
                        arr[mcid as usize] = Obj::Ref(er);
                    }
                }
            }
            desired.insert(key, Obj::Array(arr));
        }
    }
    for (key, er) in annot_entries {
        desired.entry(key).or_insert(Obj::Ref(er));
    }

    let has_parent_tree = root_dict
        .get(b"ParentTree")
        .map(|o| !matches!(d.resolve(o), Obj::Null))
        .unwrap_or(false);
    let parent_tree_changed = !has_parent_tree || existing_pt_map != desired;
    if parent_tree_changed {
        let entries: Vec<(i64, Obj)> = desired.iter().map(|(k, v)| (*k, v.clone())).collect();
        let pt_ref = crate::pdf::trees::write_number_tree(d, entries);
        root_dict.set("ParentTree", Obj::Ref(pt_ref));
        root_dirty = true;
        applied += 1;
    }
    if dict_int(d, &root_dict, b"ParentTreeNextKey") != Some(next_key) {
        root_dict.set("ParentTreeNextKey", Obj::Int(next_key));
        root_dirty = true;
    }
    if root_dirty {
        d.set(root_ref, Obj::Dict(root_dict));
    }

    Ok(applied)
}

fn collect_figures(d: &EditDoc) -> Vec<(Ref, Option<usize>)> {
    let page_map: HashMap<Ref, usize> = d
        .pages()
        .into_iter()
        .enumerate()
        .map(|(p, r)| (r, p))
        .collect();
    fn walk(
        d: &EditDoc,
        o: &Obj,
        parent_pg: Option<Ref>,
        page_map: &HashMap<Ref, usize>,
        seen: &mut HashSet<Ref>,
        out: &mut Vec<(Ref, Option<usize>)>,
        depth: usize,
    ) {
        if depth > 128 {
            return;
        }
        match o {
            Obj::Array(a) => {
                for x in a {
                    walk(d, x, parent_pg, page_map, seen, out, depth + 1);
                }
            }
            Obj::Ref(r) => {
                if !seen.insert(*r) {
                    return;
                }
                let Some(Obj::Dict(e)) = d.get(*r) else {
                    return;
                };
                if e.name(b"Type") == Some(b"OBJR") || (e.has(b"Obj") && !e.has(b"S")) {
                    return;
                }
                if e.name(b"Type") == Some(b"MCR") {
                    return;
                }
                if e.has(b"S") || e.name(b"Type") == Some(b"StructElem") {
                    let pg = e.get(b"Pg").and_then(|o| o.as_ref()).or(parent_pg);
                    if e.name(b"S") == Some(b"Figure") {
                        out.push((*r, pg.and_then(|x| page_map.get(&x).copied())));
                    }
                    if let Some(k) = e.get(b"K") {
                        walk(d, k, pg, page_map, seen, out, depth + 1);
                    }
                }
            }
            Obj::Dict(e) => {
                if e.name(b"Type") == Some(b"OBJR")
                    || (e.has(b"Obj") && !e.has(b"S"))
                    || e.name(b"Type") == Some(b"MCR")
                {
                    return;
                }
                let pg = e.get(b"Pg").and_then(|o| o.as_ref()).or(parent_pg);
                if let Some(k) = e.get(b"K") {
                    walk(d, k, pg, page_map, seen, out, depth + 1);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    if let Some(root_dict) = d
        .catalog()
        .and_then(|c| c.get(b"StructTreeRoot").cloned())
        .and_then(|o| d.resolve(&o).as_dict().cloned())
        && let Some(k) = root_dict.get(b"K")
    {
        let mut seen = HashSet::new();
        walk(d, k, None, &page_map, &mut seen, &mut out, 0);
    }
    out
}

fn parse_elem_ref(d: &EditDoc, s: &str) -> Option<Ref> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    let num: u32;
    let mut gn: u16 = 0;
    if t.contains(':') {
        let parts: Vec<&str> = t.split(':').filter(|x| !x.trim().is_empty()).collect();
        if parts.len() == 3 {
            num = parts[1].trim().parse().ok()?;
            gn = parts[2].trim().parse().ok()?;
        } else if parts.len() == 2 {
            num = parts[0].trim().parse().ok()?;
            gn = parts[1].trim().parse().ok()?;
        } else {
            return None;
        }
    } else {
        let parts: Vec<&str> = t
            .split_whitespace()
            .filter(|x| !x.eq_ignore_ascii_case("R"))
            .collect();
        match parts.as_slice() {
            [a, b] => {
                num = a.parse().ok()?;
                gn = b.parse().ok()?;
            }
            [a] => {
                num = a.parse().ok()?;
            }
            _ => return None,
        }
    }
    let mut candidates: Vec<Ref> = Vec::new();
    for src in 0..d.source_count() {
        candidates.push(Ref {
            src: src as u16,
            num,
            gn,
        });
    }
    candidates.push(Ref {
        src: Ref::NEW,
        num,
        gn,
    });
    for r in &candidates {
        if let Some(e) = d.get_dict(*r)
            && e.name(b"S") == Some(b"Figure")
        {
            return Some(*r);
        }
    }
    candidates.into_iter().find(|&r| d.get(r).is_some())
}

fn select_figure(d: &EditDoc, figures: &[(Ref, Option<usize>)], fix: &FigureFix) -> Option<Ref> {
    if let Some(s) = &fix.elem_ref {
        let r = parse_elem_ref(d, s)?;
        return d
            .get_dict(r)
            .is_some_and(|e| e.name(b"S") == Some(b"Figure"))
            .then_some(r);
    }
    figures
        .iter()
        .filter(|(_, pg)| *pg == Some(fix.page))
        .nth(fix.index)
        .map(|(r, _)| *r)
}

fn collect_elem_mcids(d: &EditDoc, k: &Obj, out: &mut Vec<i64>, depth: usize) {
    if depth > 64 {
        return;
    }
    match k {
        Obj::Int(i) => out.push(*i),
        Obj::Array(a) => {
            for x in a {
                collect_elem_mcids(d, x, out, depth + 1);
            }
        }
        Obj::Dict(e) => {
            if e.name(b"Type") == Some(b"MCR") || (e.get(b"MCID").is_some() && !e.has(b"S")) {
                if let Some(m) = e.get(b"MCID").and_then(|v| obj_i64(&d.resolve(v))) {
                    out.push(m);
                }
            } else if let Some(inner) = e.get(b"K") {
                collect_elem_mcids(d, inner, out, depth + 1);
            }
        }
        Obj::Ref(r) => {
            if let Some(Obj::Dict(e)) = d.get(*r)
                && e.get(b"MCID").is_some()
                && !e.has(b"S")
                && let Some(m) = e.get(b"MCID").and_then(|v| obj_i64(&d.resolve(v)))
            {
                out.push(m);
            }
        }
        _ => {}
    }
}

fn find_parent_ref(
    d: &EditDoc,
    k: &Obj,
    target: Ref,
    current: Option<Ref>,
    seen: &mut HashSet<Ref>,
    depth: usize,
) -> Option<Ref> {
    if depth > 128 {
        return None;
    }
    match k {
        Obj::Array(a) => {
            for x in a {
                if let Some(r) = find_parent_ref(d, x, target, current, seen, depth + 1) {
                    return Some(r);
                }
            }
            None
        }
        Obj::Ref(r) => {
            if *r == target {
                return current;
            }
            if !seen.insert(*r) {
                return None;
            }
            match d.get(*r) {
                Some(Obj::Dict(e)) => {
                    if e.name(b"Type") == Some(b"OBJR")
                        || (e.has(b"Obj") && !e.has(b"S"))
                        || e.name(b"Type") == Some(b"MCR")
                    {
                        return None;
                    }
                    if let Some(k) = e.get(b"K") {
                        find_parent_ref(d, k, target, Some(*r), seen, depth + 1)
                    } else {
                        None
                    }
                }
                Some(Obj::Array(a)) => {
                    for x in &a {
                        if let Some(r) = find_parent_ref(d, x, target, current, seen, depth + 1) {
                            return Some(r);
                        }
                    }
                    None
                }
                _ => None,
            }
        }
        Obj::Dict(e) => {
            if e.name(b"Type") == Some(b"OBJR")
                || (e.has(b"Obj") && !e.has(b"S"))
                || e.name(b"Type") == Some(b"MCR")
            {
                return None;
            }
            if let Some(k) = e.get(b"K") {
                find_parent_ref(d, k, target, current, seen, depth + 1)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn remove_child_from_parent(d: &mut EditDoc, parent: Ref, target: Ref) -> bool {
    let Some(mut pd) = d.get_dict(parent) else {
        return false;
    };
    let Some(raw) = pd.get(b"K").cloned() else {
        return false;
    };
    let target_obj = Obj::Ref(target);
    let new_k: Option<Obj> = match raw {
        Obj::Ref(r) if r == target => None,
        Obj::Ref(r) => match d.get(r) {
            Some(Obj::Array(a)) => {
                let len = a.len();
                let kept: Vec<Obj> = a.into_iter().filter(|x| *x != target_obj).collect();
                if kept.len() == len {
                    return false;
                }
                Some(Obj::Array(kept))
            }
            _ => return false,
        },
        Obj::Array(a) => {
            let len = a.len();
            let kept: Vec<Obj> = a.into_iter().filter(|x| *x != target_obj).collect();
            if kept.len() == len {
                return false;
            }
            if kept.is_empty() {
                None
            } else {
                Some(Obj::Array(kept))
            }
        }
        _ => return false,
    };
    match new_k {
        Some(k) => pd.set("K", k),
        None => {
            pd.remove(b"K");
        }
    }
    d.set(parent, Obj::Dict(pd));
    true
}

fn scrub_parent_tree_ref(d: &mut EditDoc, target: Ref) -> Result<()> {
    let (cat_ref, mut cat) = catalog_of(d)?;
    let Some(raw) = cat.get(b"StructTreeRoot").cloned() else {
        return Ok(());
    };
    let Obj::Dict(mut root_dict) = d.resolve(&raw) else {
        return Ok(());
    };
    let root_ref_opt = raw.as_ref();
    let Some(pt_obj) = root_dict.get(b"ParentTree").cloned() else {
        return Ok(());
    };
    let entries = crate::pdf::trees::read_number_tree_obj(d, &pt_obj);
    let target_obj = Obj::Ref(target);
    let mut changed = false;
    let mut new_entries: Vec<(i64, Obj)> = Vec::new();
    for (k, v) in entries {
        match v {
            Obj::Array(mut a) => {
                for item in &mut a {
                    if *item == target_obj {
                        *item = Obj::Null;
                        changed = true;
                    }
                }
                new_entries.push((k, Obj::Array(a)));
            }
            Obj::Ref(r) if r == target => {
                changed = true;
            }
            other => new_entries.push((k, other)),
        }
    }
    if changed {
        let nr = crate::pdf::trees::write_number_tree(d, new_entries);
        let root_ref = match root_ref_opt {
            Some(r) => r,
            None => {
                let r = d.add(Obj::Dict(root_dict.clone()));
                cat.set("StructTreeRoot", Obj::Ref(r));
                d.set(cat_ref, Obj::Dict(cat));
                r
            }
        };
        root_dict.set("ParentTree", Obj::Ref(nr));
        d.set(root_ref, Obj::Dict(root_dict));
    }
    Ok(())
}

fn apply_decorative(d: &mut EditDoc, fr: Ref, fix: &FigureFix) -> Result<bool> {
    let Some(fd) = d.get_dict(fr) else {
        return Ok(false);
    };
    let mut mcids: Vec<i64> = Vec::new();
    if let Some(k) = fd.get(b"K") {
        collect_elem_mcids(d, k, &mut mcids, 0);
    }
    let mcids: HashSet<i64> = mcids.into_iter().collect();

    let page_map: HashMap<Ref, usize> = d
        .pages()
        .into_iter()
        .enumerate()
        .map(|(p, r)| (r, p))
        .collect();
    let mut page_idx = fd
        .get(b"Pg")
        .and_then(|o| o.as_ref())
        .and_then(|pr| page_map.get(&pr).copied());
    if page_idx.is_none()
        && let Some(pr) = fd
            .get(b"K")
            .and_then(|k| k.as_dict().and_then(|kd| kd.get(b"Pg")))
            .and_then(|o| o.as_ref())
    {
        page_idx = page_map.get(&pr).copied();
    }
    if page_idx.is_none() && fix.page < d.page_count() {
        page_idx = Some(fix.page);
    }

    let mut content_changed = false;
    if let Some(p) = page_idx
        && !mcids.is_empty()
    {
        let pid = d.page(p)?;
        let ops = get_page_content_ops(d, p)?;
        let mut new_ops: Vec<Operation> = Vec::with_capacity(ops.len());
        for mut op in ops {
            if op.operator == "BDC"
                && let Some(m) = bdc_mcid(&op)
                && mcids.contains(&m)
            {
                let tag = op.operands.first().and_then(|o| o.as_name()).unwrap_or(b"");
                if tag == b"Figure" {
                    op = Operation::new("BMC", vec![Obj::name(b"Artifact")]);
                    content_changed = true;
                }
            }
            new_ops.push(op);
        }
        if content_changed {
            let mut pd = d.get_dict(pid).unwrap_or_default();
            let sr = new_stream(d, &content::encode(&new_ops));
            pd.set("Contents", Obj::Ref(sr));
            d.set(pid, Obj::Dict(pd));
        }
    }

    // Find and remove the figure from its parent's /K.
    let mut parent = fd
        .get(b"P")
        .and_then(|o| o.as_ref())
        .filter(|p| *p != fr && d.get_dict(*p).is_some());
    if parent.is_none() {
        let root_k = d.catalog().and_then(|c| {
            let raw = c.get(b"StructTreeRoot").cloned()?;
            let rd = d.resolve(&raw);
            rd.as_dict().and_then(|x| x.get(b"K").cloned())
        });
        if let Some(k) = root_k {
            let mut seen = HashSet::new();
            parent = find_parent_ref(d, &k, fr, None, &mut seen, 0);
        }
    }
    let mut detached = false;
    if let Some(pr) = parent {
        detached = remove_child_from_parent(d, pr, fr);
    }
    if detached
        && let Some(mut new_fd) = d.get_dict(fr)
    {
        new_fd.remove(b"P");
        d.set(fr, Obj::Dict(new_fd));
    }
    if content_changed || detached {
        scrub_parent_tree_ref(d, fr)?;
        Ok(true)
    } else {
        Ok(false)
    }
}
