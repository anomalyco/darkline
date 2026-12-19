//! Accessibility auto-repair and guided fixes: document title, language, mark information,
//! viewer preferences, page tab order, metadata synchronization, tagged structure tree,
//! parent tree and annotation object references, plus explicit figure alt text or decorative
//! marking. Everything written is deterministic and uses only standard PDF structures; no
//! conformance claims are added.

use super::content::{self, Operation};
use super::stamp::new_stream;
use super::{EditDoc, catalog_of};
use crate::pdf::{Data, Dict, Obj, Ref, StreamObj};
use crate::util::{decode_text, encode_text, invalid, r2};
use kurbo::{Affine, Point};
use reader_core::{Error, ErrorKind, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

const K_NONEMPTY_MAX_DEPTH: usize = 64;
const K_NONEMPTY_MAX_STEPS: usize = 10_000;
const MAX_FORM_DEPTH: usize = 16;
/// Upper bound on dense per-stream MCID arrays written into `/ParentTree` to prevent hostile
/// single-object OOM allocations (e.g. `/MCID 1000000000`).
const MAX_STREAM_MCID: i64 = 100_000;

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

fn next_checked_id(cur: &mut i64, max_allowed: Option<i64>, what: &str) -> Result<i64> {
    let val = *cur;
    if val < 0 {
        return Err(Error::new(
            ErrorKind::Unsupported,
            format!("{what} key is negative ({val})"),
        ));
    }
    if let Some(limit) = max_allowed
        && val > limit
    {
        return Err(Error::new(
            ErrorKind::Unsupported,
            format!("{what} ({val}) exceeds safe limit ({limit})"),
        ));
    }
    *cur = val.checked_add(1).ok_or_else(|| {
        Error::new(
            ErrorKind::Unsupported,
            format!("{what} counter overflowed i64::MAX"),
        )
    })?;
    Ok(val)
}

fn checked_succ(v: i64, max_allowed: Option<i64>, what: &str) -> Result<i64> {
    let next = v.checked_add(1).ok_or_else(|| {
        Error::new(
            ErrorKind::Unsupported,
            format!("{what} counter overflowed i64::MAX"),
        )
    })?;
    if let Some(limit) = max_allowed
        && next > limit
    {
        return Err(Error::new(
            ErrorKind::Unsupported,
            format!("{what} ({next}) exceeds safe limit ({limit})"),
        ));
    }
    Ok(next)
}

/// Strip non-`/OC` marked-content operators (`BMC`/`BDC`/`EMC`) while preserving balanced
/// Optional Content (`/OC`) layer brackets intact.
fn strip_non_oc_mc(ops: Vec<Operation>) -> Vec<Operation> {
    let mut out = Vec::with_capacity(ops.len());
    let mut kept_stack: Vec<bool> = Vec::new();
    for op in ops {
        match op.operator.as_str() {
            "BMC" | "BDC" => {
                let is_oc = op.operands.first().and_then(|o| o.as_name()) == Some(b"OC");
                kept_stack.push(is_oc);
                if is_oc {
                    out.push(op);
                }
            }
            "EMC" => {
                if kept_stack.pop() == Some(true) {
                    out.push(op);
                }
            }
            _ => out.push(op),
        }
    }
    out
}

fn obj_i64(o: &Obj) -> Option<i64> {
    match o {
        Obj::Int(i) => Some(*i),
        Obj::Real(r) => Some(*r as i64),
        _ => None,
    }
}

fn obj_f64(o: &Obj) -> Option<f64> {
    match o {
        Obj::Int(i) => Some(*i as f64),
        Obj::Real(r) if r.is_finite() => Some(*r),
        _ => None,
    }
}

fn dict_int(d: &EditDoc, dict: &Dict, key: &[u8]) -> Option<i64> {
    dict.get(key).and_then(|v| obj_i64(&d.resolve(v)))
}

fn is_text_show_op(op: &str) -> bool {
    matches!(op, "Tj" | "TJ" | "'" | "\"")
}

fn is_text_inner_op(op: &str) -> bool {
    matches!(
        op,
        "Td" | "TD" | "Tm" | "T*" | "Tf" | "Tc" | "Tw" | "Tz" | "TL" | "Tr" | "Ts"
    )
}

fn is_path_construct_or_clip_op(op: &str) -> bool {
    matches!(op, "m" | "l" | "c" | "v" | "y" | "h" | "re" | "W" | "W*")
}

fn is_path_paint_op(op: &str) -> bool {
    matches!(op, "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*")
}

fn resolve_role(d: &EditDoc, roles: Option<&Dict>, role: &[u8]) -> Vec<u8> {
    let mut current = role.to_vec();
    let Some(roles) = roles else {
        return current;
    };
    let mut seen: HashSet<Vec<u8>> = HashSet::new();
    seen.insert(current.clone());
    for _ in 0..8 {
        let Some(next) = roles.get(current.as_slice()) else {
            break;
        };
        let Obj::Name(n) = d.resolve(next) else {
            break;
        };
        if !seen.insert(n.clone()) {
            break;
        }
        current = n;
    }
    current
}

fn struct_role_map(d: &EditDoc) -> Option<Dict> {
    let cat = d.catalog()?;
    let raw = cat.get(b"StructTreeRoot")?;
    let root = d.resolve(raw).as_dict().cloned()?;
    d.dget(&root, b"RoleMap").and_then(|o| o.as_dict().cloned())
}

fn resources_dict(d: &EditDoc, holder: &Dict) -> Dict {
    d.dget(holder, b"Resources")
        .and_then(|o| o.as_dict().cloned())
        .unwrap_or_default()
}

fn page_resources(d: &EditDoc, pid: Ref) -> Dict {
    d.inherited(pid, b"Resources")
        .map(|o| d.resolve(&o))
        .and_then(|o| o.as_dict().cloned())
        .unwrap_or_default()
}

fn properties_from_resources(d: &EditDoc, res: &Dict) -> Dict {
    d.dget(res, b"Properties")
        .and_then(|o| o.as_dict().cloned())
        .unwrap_or_default()
}

fn bdc_mcid(d: &EditDoc, props: &Dict, op: &Operation) -> Option<i64> {
    if op.operator != "BDC" || op.operands.len() < 2 {
        return None;
    }
    match &op.operands[1] {
        Obj::Dict(dict) => dict.get(b"MCID").and_then(|v| obj_i64(&d.resolve(v))),
        Obj::Name(name) => {
            let v = props.get(name.as_slice())?;
            let dict = d.resolve(v).as_dict().cloned()?;
            dict.get(b"MCID").and_then(|m| obj_i64(&d.resolve(m)))
        }
        _ => None,
    }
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

fn page_has_annots(d: &EditDoc, pd: &Dict) -> bool {
    match pd.get(b"Annots").map(|o| d.resolve(o)) {
        Some(Obj::Array(a)) => !a.is_empty(),
        _ => false,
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
    let (ops, complete) = content::parse_complete(&content);
    if !complete {
        return Err(Error::new(
            ErrorKind::Unsupported,
            format!(
                "page {}: content stream could not be parsed completely",
                page + 1
            ),
        ));
    }
    Ok(ops)
}

enum XObjectKind {
    Image,
    Form {
        obj_ref: Option<Ref>,
        stream: StreamObj,
    },
    Other,
}

fn lookup_xobject(d: &EditDoc, res: &Dict, name: &[u8]) -> Option<XObjectKind> {
    let xo = d.dget(res, b"XObject").and_then(|o| o.as_dict().cloned())?;
    let raw = xo.get(name)?;
    let obj_ref = raw.as_ref();
    let Obj::Stream(s) = d.resolve(raw) else {
        return None;
    };
    match s.dict.name(b"Subtype") {
        Some(b"Image") => Some(XObjectKind::Image),
        Some(b"Form") => Some(XObjectKind::Form {
            obj_ref,
            stream: *s,
        }),
        _ => Some(XObjectKind::Other),
    }
}

fn unit_square_bbox(ctm: Affine) -> Option<[f64; 4]> {
    rect_bbox_transformed(ctm, [0.0, 0.0, 1.0, 1.0])
}

fn rect_bbox_transformed(ctm: Affine, r: [f64; 4]) -> Option<[f64; 4]> {
    let pts = [
        ctm * Point::new(r[0], r[1]),
        ctm * Point::new(r[2], r[1]),
        ctm * Point::new(r[2], r[3]),
        ctm * Point::new(r[0], r[3]),
    ];
    let mut x0 = f64::INFINITY;
    let mut y0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    for p in pts {
        if !p.x.is_finite() || !p.y.is_finite() {
            return None;
        }
        x0 = x0.min(p.x);
        y0 = y0.min(p.y);
        x1 = x1.max(p.x);
        y1 = y1.max(p.y);
    }
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some([
        f64::from(r2(x0)),
        f64::from(r2(y0)),
        f64::from(r2(x1)),
        f64::from(r2(y1)),
    ])
}

fn dict_rect(d: &EditDoc, dict: &Dict, key: &[u8]) -> Option<[f64; 4]> {
    let Obj::Array(a) = dict.get(key).map(|o| d.resolve(o))? else {
        return None;
    };
    if a.len() < 4 {
        return None;
    }
    let x0 = obj_f64(&d.resolve(&a[0]))?;
    let y0 = obj_f64(&d.resolve(&a[1]))?;
    let x1 = obj_f64(&d.resolve(&a[2]))?;
    let y1 = obj_f64(&d.resolve(&a[3]))?;
    Some([x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)])
}

fn new_struct_elem(
    d: &mut EditDoc,
    tag: &[u8],
    parent: Ref,
    page: Ref,
    k: Obj,
    bbox: Option<[f64; 4]>,
) -> Ref {
    let mut e = Dict::new();
    e.set("Type", Obj::name(b"StructElem"));
    e.set("S", Obj::name(tag));
    e.set("P", Obj::Ref(parent));
    e.set("Pg", Obj::Ref(page));
    e.set("K", k);
    if let Some([x0, y0, x1, y1]) = bbox {
        let mut attr = Dict::new();
        attr.set("O", Obj::name(b"Layout"));
        attr.set(
            "BBox",
            Obj::Array(vec![
                Obj::Real(x0),
                Obj::Real(y0),
                Obj::Real(x1),
                Obj::Real(y1),
            ]),
        );
        e.set("A", Obj::Dict(attr));
    }
    d.add(Obj::Dict(e))
}

fn make_mcr(stm: Ref, mcid: i64, page: Ref) -> Dict {
    let mut mcr = Dict::new();
    mcr.set("Type", Obj::name(b"MCR"));
    mcr.set("Pg", Obj::Ref(page));
    mcr.set("Stm", Obj::Ref(stm));
    mcr.set("MCID", Obj::Int(mcid));
    mcr
}

fn make_objr(annot: Ref, page: Ref) -> Dict {
    let mut objr = Dict::new();
    objr.set("Type", Obj::name(b"OBJR"));
    objr.set("Obj", Obj::Ref(annot));
    objr.set("Pg", Obj::Ref(page));
    objr
}

fn ensure_link_contents(d: &EditDoc, ad: &mut Dict) -> bool {
    if let Some(v) = ad.get(b"Contents").map(|o| d.resolve(o))
        && let Obj::Str(s) = v
        && !decode_text(&s).trim().is_empty()
    {
        return false;
    }
    let Some(action) = d.dget(ad, b"A").and_then(|o| o.as_dict().cloned()) else {
        return false;
    };
    if action.name(b"S") != Some(b"URI") {
        return false;
    }
    let uri = match action.get(b"URI").map(|v| d.resolve(v)) {
        Some(Obj::Str(s)) => decode_text(&s),
        Some(Obj::Name(n)) => String::from_utf8_lossy(&n).into_owned(),
        _ => String::new(),
    };
    let uri = uri.trim();
    if !uri.is_empty() {
        ad.set("Contents", Obj::Str(encode_text(uri)));
        return true;
    }
    false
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

fn write_xmp_stream(d: &mut EditDoc, packet: &str) -> Result<()> {
    let existing_ref = d
        .catalog()
        .and_then(|c| c.get(b"Metadata").and_then(|o| o.as_ref()));
    let mut sd = Dict::new();
    sd.set("Type", Obj::name(b"Metadata"));
    sd.set("Subtype", Obj::name(b"XML"));
    let stream = Obj::Stream(Box::new(StreamObj {
        dict: sd,
        data: Data::Bytes(packet.as_bytes().to_vec().into()),
    }));
    if let Some(mr) = existing_ref {
        d.set(mr, stream);
    } else {
        let mr = d.add(stream);
        let (root, mut cat) = catalog_of(d)?;
        cat.set("Metadata", Obj::Ref(mr));
        d.set(root, Obj::Dict(cat));
    }
    Ok(())
}

fn catalog_valid_lang(d: &EditDoc) -> Option<String> {
    let cat = d.catalog()?;
    let Obj::Str(s) = cat.get(b"Lang").map(|o| d.resolve(o))? else {
        return None;
    };
    let l = decode_text(&s).trim().to_string();
    validate_bcp47(&l).then_some(l)
}

fn strip_xml_comments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 4..];
        if let Some(end) = after.find("-->") {
            rest = &after[end + 3..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn xmp_has_nonempty_tag(xml: &str, key: &str) -> bool {
    let cleaned = strip_xml_comments(xml);
    let xml = cleaned.as_str();
    let open = format!("<{key}");
    let close = format!("</{key}>");
    let mut from = 0usize;
    while let Some(rel) = xml[from..].find(&open) {
        let at = from + rel;
        let after = at + open.len();
        let b = xml.as_bytes().get(after).copied();
        if matches!(
            b,
            Some(b'>') | Some(b' ') | Some(b'\t') | Some(b'\r') | Some(b'\n') | Some(b'/')
        ) && let Some(gt_rel) = xml[after..].find('>')
        {
            let gt = after + gt_rel;
            if xml[after..gt].trim_end().ends_with('/') {
                from = gt + 1;
                continue;
            }
            if let Some(end_rel) = xml[gt + 1..].find(&close) {
                let inner = &xml[gt + 1..gt + 1 + end_rel];
                let mut text = String::new();
                let mut in_tag = false;
                for c in inner.chars() {
                    match c {
                        '<' => in_tag = true,
                        '>' => in_tag = false,
                        _ if !in_tag => text.push(c),
                        _ => {}
                    }
                }
                if !text.trim().is_empty() {
                    return true;
                }
            }
        }
        from = at + 1;
    }
    // Also check attribute form: ` key="value"`.
    for q in ['"', '\''] {
        let pat = format!("{key}={q}");
        if let Some(pos) = xml.find(&pat) {
            let rest = &xml[pos + pat.len()..];
            if let Some(end) = rest.find(q)
                && !rest[..end].trim().is_empty()
            {
                return true;
            }
        }
    }
    false
}

fn xmp_packet_for_info(d: &EditDoc) -> String {
    let base = "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n\
<rdf:Description rdf:about=\"\"/>\n\
</rdf:RDF>\n\
<?xpacket end=\"w\"?>";
    let m = super::pages::get_metadata(d, false);
    let lang = catalog_valid_lang(d);
    let refs: Vec<(&str, Option<&str>)> = vec![
        ("Title", m.title.as_deref()),
        ("Language", lang.as_deref()),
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
        let has_metadata = d
            .catalog()
            .and_then(|c| c.get(b"Metadata").cloned())
            .is_some_and(|o| matches!(d.resolve(&o), Obj::Stream(_)));
        if !has_metadata {
            let packet = xmp_packet_for_info(d);
            write_xmp_stream(d, &packet)?;
        }
        applied += 1;
    }
    if let Some(lang) = &spec.lang {
        let (root, mut cat) = catalog_of(d)?;
        cat.set("Lang", Obj::Str(lang.as_bytes().to_vec()));
        d.set(root, Obj::Dict(cat));
        // Keep existing XMP dc:language in sync when XMP already exists.
        if let Some(raw) = d.catalog().and_then(|c| c.get(b"Metadata").cloned())
            && let Obj::Stream(s) = d.resolve(&raw)
            && let Some(bytes) = d.stream_decoded(&s)
        {
            let existing = String::from_utf8_lossy(&bytes);
            if let Some(updated) = super::xmp::update(&existing, &[("Language", Some(lang))]) {
                write_xmp_stream(d, &updated)?;
            }
        }
        applied += 1;
    }

    if spec.auto_fix {
        // MarkInfo /Marked true and clear /Suspects (PDF/UA-1 7.1).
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
            let suspects = mi
                .get(b"Suspects")
                .map(|v| matches!(d.resolve(v), Obj::Bool(true)))
                .unwrap_or(false);
            if !marked || suspects {
                let (mi_ref, mut mi) = super::sub_dict(d, &cat, b"MarkInfo");
                mi.set("Marked", Obj::Bool(true));
                mi.remove(b"Suspects");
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

        // Page tab order /Tabs /S on pages with annotations (ISO 14289-1 7.18.3).
        {
            let mut fix_pages = Vec::new();
            for p in 0..d.page_count() {
                let pid = d.page(p)?;
                let pd = d
                    .get_dict(pid)
                    .ok_or_else(|| invalid("page object missing"))?;
                if !page_has_annots(d, &pd) {
                    continue;
                }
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

        // Metadata synchronization into an XMP packet, without conformance claims or clock drift.
        {
            let existing_stream = d
                .catalog()
                .and_then(|c| c.get(b"Metadata").cloned())
                .and_then(|o| match d.resolve(&o) {
                    Obj::Stream(s) => Some(s),
                    _ => None,
                });
            if let Some(stream) = existing_stream {
                if let Some(bytes) = d.stream_decoded(&stream) {
                    let existing_xml = String::from_utf8_lossy(&bytes);
                    let info = super::pages::get_metadata(d, false);
                    let info_title = info
                        .title
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .or_else(|| {
                            spec.title
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                        });
                    let lang = catalog_valid_lang(d);
                    let title_missing = !xmp_has_nonempty_tag(&existing_xml, "dc:title");
                    let mut updates: Vec<(&str, Option<&str>)> = Vec::new();
                    if title_missing && let Some(title) = info_title {
                        updates.push(("Title", Some(title)));
                        if let Some(ref l) = lang
                            && !xmp_has_nonempty_tag(&existing_xml, "dc:language")
                        {
                            updates.push(("Language", Some(l.as_str())));
                        }
                    }
                    if !updates.is_empty()
                        && let Some(updated) = super::xmp::update(&existing_xml, &updates)
                    {
                        write_xmp_stream(d, &updated)?;
                        applied += 1;
                    }
                }
            } else {
                let packet = xmp_packet_for_info(d);
                let mr = new_xmp_stream(d, &packet);
                let (root, mut cat) = catalog_of(d)?;
                cat.set("Metadata", Obj::Ref(mr));
                d.set(root, Obj::Dict(cat));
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
        let roles = struct_role_map(d);
        let figures = collect_figures(d, roles.as_ref());
        for fix in &spec.figures {
            let Some(fr) = select_figure(d, roles.as_ref(), &figures, fix) else {
                return Err(invalid(format!(
                    "figure on page {}, index {} not found",
                    fix.page + 1,
                    fix.index
                )));
            };
            match &fix.fix {
                FigureAltFix::Text(alt) => {
                    if alt.trim().is_empty() {
                        return Err(invalid(format!(
                            "figure on page {}, index {}: alternate text is empty",
                            fix.page + 1,
                            fix.index
                        )));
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
    let mut seen = HashSet::new();
    let mut steps = 0usize;
    k_nonempty_inner(d, k, &mut seen, &mut steps, 0)
}

fn k_nonempty_inner(
    d: &EditDoc,
    k: Option<&Obj>,
    seen: &mut HashSet<Ref>,
    steps: &mut usize,
    depth: usize,
) -> bool {
    let Some(k) = k else {
        return false;
    };
    if depth > K_NONEMPTY_MAX_DEPTH || *steps >= K_NONEMPTY_MAX_STEPS {
        return false;
    }
    *steps += 1;
    if let Obj::Ref(r) = k
        && !seen.insert(*r)
    {
        return false;
    }
    match d.resolve(k) {
        Obj::Null => false,
        Obj::Array(a) => a
            .iter()
            .any(|x| k_nonempty_inner(d, Some(x), seen, steps, depth + 1)),
        Obj::Int(_) | Obj::Dict(_) => true,
        _ => false,
    }
}

/// Summary of an XObject Form's content stream for deciding how to tag its invocation.
#[derive(Default)]
struct FormAnalysis {
    /// True if the Form XObject contains any covering marked content (`/Artifact` or `BDC` with `/MCID`).
    has_mc: bool,
    untagged_text: bool,
    untagged_image: bool,
    untagged_art: bool,
}

fn mc_op_is_covering(d: &EditDoc, props: &Dict, op: &Operation) -> bool {
    let is_artifact = op.operands.first().and_then(|o| o.as_name()) == Some(b"Artifact");
    if is_artifact {
        return true;
    }
    op.operator == "BDC" && bdc_mcid(d, props, op).is_some()
}

fn analyze_form_stream(
    d: &EditDoc,
    stream: &StreamObj,
    parent_res: &Dict,
    visited: &mut HashSet<Ref>,
    depth: usize,
) -> FormAnalysis {
    let mut out = FormAnalysis::default();
    if depth >= MAX_FORM_DEPTH {
        return out;
    }
    let Some(bytes) = d.stream_decoded(stream) else {
        return out;
    };
    let (ops, complete) = content::parse_complete(&bytes);
    if !complete {
        return out;
    }
    let form_res = if stream.dict.has(b"Resources") {
        resources_dict(d, &stream.dict)
    } else {
        parent_res.clone()
    };
    let form_props = properties_from_resources(d, &form_res);
    // Track only covering marked-content frames (`/Artifact` or `BDC` with `/MCID`), so non-MCID
    // containers like `/OC /Layer1 BDC` do not mask untagged content inside layers.
    let mut mc_stack: Vec<bool> = Vec::new();
    for op in &ops {
        let covered = mc_stack.iter().any(|&c| c);
        match op.operator.as_str() {
            "BMC" | "BDC" => {
                let cov = mc_op_is_covering(d, &form_props, op);
                if cov {
                    out.has_mc = true;
                }
                mc_stack.push(cov);
            }
            "EMC" => {
                mc_stack.pop();
            }
            opname if !covered && is_text_show_op(opname) => {
                out.untagged_text = true;
            }
            "BI" if !covered => {
                out.untagged_image = true;
            }
            opname if !covered && (is_path_paint_op(opname) || opname == "sh") => {
                out.untagged_art = true;
            }
            "Do" if !covered => {
                let Some(name) = op.operands.first().and_then(|o| o.as_name()) else {
                    continue;
                };
                match lookup_xobject(d, &form_res, name) {
                    Some(XObjectKind::Image) => out.untagged_image = true,
                    Some(XObjectKind::Form {
                        obj_ref,
                        stream: child,
                    }) => {
                        let ok = obj_ref.is_none_or(|r| visited.insert(r));
                        if ok {
                            let sub =
                                analyze_form_stream(d, &child, &form_res, visited, depth + 1);
                            out.has_mc |= sub.has_mc;
                            out.untagged_text |= sub.untagged_text;
                            out.untagged_image |= sub.untagged_image;
                            out.untagged_art |= sub.untagged_art;
                        }
                    }
                    Some(XObjectKind::Other) => out.untagged_art = true,
                    None => {}
                }
            }
            _ => {}
        }
    }
    out
}

/// Look ahead from `start` to decide if another unmarked text-showing op occurs before any
/// boundary (`q`, `Q`, `BMC`, `BDC`, `EMC`, `ET`, path, `Do`, `BI`, `sh`, or non-text op).
fn has_upcoming_text_show(ops: &[Operation], start: usize) -> bool {
    for op in &ops[start..] {
        let name = op.operator.as_str();
        if is_text_show_op(name) {
            return true;
        }
        if !is_text_inner_op(name) {
            return false;
        }
    }
    false
}

fn apply_cm(ctm: &mut Affine, op: &Operation) {
    if op.operands.len() < 6 {
        return;
    }
    if let (Some(a), Some(b), Some(c), Some(d), Some(e), Some(f)) = (
        obj_f64(&op.operands[0]),
        obj_f64(&op.operands[1]),
        obj_f64(&op.operands[2]),
        obj_f64(&op.operands[3]),
        obj_f64(&op.operands[4]),
        obj_f64(&op.operands[5]),
    ) {
        *ctm *= Affine::new([a, b, c, d, e, f]);
    }
}

struct StreamRewriteState<'a> {
    doc_ref: Ref,
    page_ref: Ref,
    stm_ref: Option<Ref>,
    res: &'a Dict,
    props: &'a Dict,
    mcid_map: &'a mut BTreeMap<i64, Ref>,
    next_mcid: &'a mut i64,
    new_elems: &'a mut Vec<Ref>,
    /// Form XObjects that have internal marked content and need in-place repair.
    repaired_forms: &'a mut HashSet<Ref>,
    form_parent_tree: &'a mut Vec<(i64, Obj)>,
    next_pt_key: &'a mut i64,
    existing_pt_map: &'a BTreeMap<i64, Obj>,
    form_mcids: &'a BTreeMap<Ref, BTreeMap<i64, Ref>>,
    reserved_pt_keys: &'a HashSet<i64>,
    building_fresh: bool,
    link_orphans: bool,
    content_changed: bool,
    orphan_added: bool,
}

fn rewrite_stream_ops(
    d: &mut EditDoc,
    ops: &[Operation],
    st: &mut StreamRewriteState<'_>,
    form_depth: usize,
) -> Result<Vec<Operation>> {
    let mut out: Vec<Operation> = Vec::with_capacity(ops.len() + 16);
    // Each entry is true iff the marked-content frame covers content (`/Artifact` or `BDC` with `/MCID`).
    // Non-covering frames (e.g. `/OC /Layer1 BDC`) still act as nesting boundaries so synthetic
    // BDC/EMC never crosses them, while untagged content inside them IS tagged.
    let mut mc_stack: Vec<bool> = Vec::new();
    let mut synthetic_text_mcid: Option<i64> = None;
    let mut path_buf: Vec<Operation> = Vec::new();
    let mut ctm = Affine::IDENTITY;
    let mut ctm_stack: Vec<Affine> = Vec::new();

    let close_text = |out: &mut Vec<Operation>, synthetic_text_mcid: &mut Option<i64>| {
        if synthetic_text_mcid.take().is_some() {
            out.push(emc());
        }
    };

    let flush_path = |out: &mut Vec<Operation>, path_buf: &mut Vec<Operation>| {
        if !path_buf.is_empty() {
            out.append(path_buf);
        }
    };

    for (i, op) in ops.iter().enumerate() {
        let name = op.operator.as_str();
        let covered = mc_stack.iter().any(|&c| c);

        if covered {
            match name {
                "q" => ctm_stack.push(ctm),
                "Q" => {
                    if let Some(prev) = ctm_stack.pop() {
                        ctm = prev;
                    }
                }
                "cm" => apply_cm(&mut ctm, op),
                "BMC" => {
                    mc_stack.push(mc_op_is_covering(d, st.props, op));
                }
                "BDC" => {
                    let cov = mc_op_is_covering(d, st.props, op);
                    if st.link_orphans
                        && let Some(mcid) = bdc_mcid(d, st.props, op)
                        && mcid >= 0
                        && !st.mcid_map.contains_key(&mcid)
                    {
                        if mcid > MAX_STREAM_MCID {
                            return Err(Error::new(
                                ErrorKind::Unsupported,
                                format!("MCID {mcid} exceeds safe limit ({MAX_STREAM_MCID})"),
                            ));
                        }
                        let tag = op
                            .operands
                            .first()
                            .and_then(|o| o.as_name())
                            .filter(|t| !t.is_empty())
                            .unwrap_or(b"P")
                            .to_vec();
                        let k = match st.stm_ref {
                            Some(sr) => Obj::Dict(make_mcr(sr, mcid, st.page_ref)),
                            None => Obj::Int(mcid),
                        };
                        let er = new_struct_elem(d, &tag, st.doc_ref, st.page_ref, k, None);
                        st.new_elems.push(er);
                        st.mcid_map.insert(mcid, er);
                        st.orphan_added = true;
                    }
                    mc_stack.push(cov);
                }
                "EMC" => {
                    mc_stack.pop();
                }
                _ => {}
            }
            out.push(op.clone());
            continue;
        }

        // Not inside a covering `/Artifact` or `/MCID` frame: track graphics state, path objects,
        // text runs, images, forms, and non-covering marked-content boundaries (such as `/OC`).
        if name == "q" {
            close_text(&mut out, &mut synthetic_text_mcid);
            flush_path(&mut out, &mut path_buf);
            ctm_stack.push(ctm);
            out.push(op.clone());
            continue;
        }
        if name == "Q" {
            close_text(&mut out, &mut synthetic_text_mcid);
            flush_path(&mut out, &mut path_buf);
            if let Some(prev) = ctm_stack.pop() {
                ctm = prev;
            }
            out.push(op.clone());
            continue;
        }
        if name == "cm" {
            close_text(&mut out, &mut synthetic_text_mcid);
            flush_path(&mut out, &mut path_buf);
            apply_cm(&mut ctm, op);
            out.push(op.clone());
            continue;
        }
        if name == "BT" {
            close_text(&mut out, &mut synthetic_text_mcid);
            flush_path(&mut out, &mut path_buf);
            out.push(op.clone());
            continue;
        }
        if name == "ET" {
            close_text(&mut out, &mut synthetic_text_mcid);
            flush_path(&mut out, &mut path_buf);
            out.push(op.clone());
            continue;
        }
        if is_text_show_op(name) {
            flush_path(&mut out, &mut path_buf);
            if synthetic_text_mcid.is_none() {
                let mcid = next_checked_id(st.next_mcid, Some(MAX_STREAM_MCID), "MCID")?;
                out.push(make_bdc(b"P", mcid));
                let k = match st.stm_ref {
                    Some(sr) => Obj::Dict(make_mcr(sr, mcid, st.page_ref)),
                    None => Obj::Int(mcid),
                };
                let er = new_struct_elem(d, b"P", st.doc_ref, st.page_ref, k, None);
                st.new_elems.push(er);
                st.mcid_map.insert(mcid, er);
                synthetic_text_mcid = Some(mcid);
                st.content_changed = true;
            }
            out.push(op.clone());
            continue;
        }
        if is_text_inner_op(name) {
            flush_path(&mut out, &mut path_buf);
            if synthetic_text_mcid.is_some() && !has_upcoming_text_show(ops, i + 1) {
                close_text(&mut out, &mut synthetic_text_mcid);
            }
            out.push(op.clone());
            continue;
        }
        if is_path_construct_or_clip_op(name) {
            close_text(&mut out, &mut synthetic_text_mcid);
            path_buf.push(op.clone());
            continue;
        }
        if is_path_paint_op(name) {
            close_text(&mut out, &mut synthetic_text_mcid);
            // ISO 32000-1 8.2 Figure 9 & 8.5.4: wrap the ENTIRE path object (construction +
            // clip + paint) in /Artifact BMC ... EMC.
            out.push(artifact_bmc());
            out.append(&mut path_buf);
            out.push(op.clone());
            out.push(emc());
            st.content_changed = true;
            continue;
        }
        if name == "n" {
            // Pure clip-only / no-paint path end: emit path construction + clip + n unwrapped.
            close_text(&mut out, &mut synthetic_text_mcid);
            flush_path(&mut out, &mut path_buf);
            out.push(op.clone());
            continue;
        }
        if name == "sh" {
            close_text(&mut out, &mut synthetic_text_mcid);
            flush_path(&mut out, &mut path_buf);
            out.push(artifact_bmc());
            out.push(op.clone());
            out.push(emc());
            st.content_changed = true;
            continue;
        }
        if name == "BI" {
            close_text(&mut out, &mut synthetic_text_mcid);
            flush_path(&mut out, &mut path_buf);
            let mcid = next_checked_id(st.next_mcid, Some(MAX_STREAM_MCID), "MCID")?;
            let bbox = unit_square_bbox(ctm);
            out.push(make_bdc(b"Figure", mcid));
            out.push(op.clone());
            out.push(emc());
            let k = match st.stm_ref {
                Some(sr) => Obj::Dict(make_mcr(sr, mcid, st.page_ref)),
                None => Obj::Int(mcid),
            };
            let er = new_struct_elem(d, b"Figure", st.doc_ref, st.page_ref, k, bbox);
            st.new_elems.push(er);
            st.mcid_map.insert(mcid, er);
            st.content_changed = true;
            continue;
        }
        if name == "Do" {
            close_text(&mut out, &mut synthetic_text_mcid);
            flush_path(&mut out, &mut path_buf);
            let xo_kind = op
                .operands
                .first()
                .and_then(|o| o.as_name())
                .and_then(|n| lookup_xobject(d, st.res, n));
            match xo_kind {
                Some(XObjectKind::Image) => {
                    let mcid = next_checked_id(st.next_mcid, Some(MAX_STREAM_MCID), "MCID")?;
                    let bbox = unit_square_bbox(ctm);
                    out.push(make_bdc(b"Figure", mcid));
                    out.push(op.clone());
                    out.push(emc());
                    let k = match st.stm_ref {
                        Some(sr) => Obj::Dict(make_mcr(sr, mcid, st.page_ref)),
                        None => Obj::Int(mcid),
                    };
                    let er = new_struct_elem(d, b"Figure", st.doc_ref, st.page_ref, k, bbox);
                    st.new_elems.push(er);
                    st.mcid_map.insert(mcid, er);
                    st.content_changed = true;
                }
                Some(XObjectKind::Form { obj_ref, stream }) => {
                    let mut visited = HashSet::new();
                    if let Some(fr) = obj_ref {
                        visited.insert(fr);
                    }
                    let analysis =
                        analyze_form_stream(d, &stream, st.res, &mut visited, form_depth);
                    let has_untagged =
                        analysis.untagged_text || analysis.untagged_image || analysis.untagged_art;
                    if !has_untagged && !st.building_fresh {
                        // Already 100% tagged internally or empty: keep untouched.
                        out.push(op.clone());
                    } else if !analysis.has_mc && has_untagged {
                        // Completely untagged Form XObject: wrap invocation cleanly.
                        if analysis.untagged_image && !analysis.untagged_text {
                            let mcid =
                                next_checked_id(st.next_mcid, Some(MAX_STREAM_MCID), "MCID")?;
                            let bbox = dict_rect(d, &stream.dict, b"BBox")
                                .and_then(|r| rect_bbox_transformed(ctm, r))
                                .or_else(|| unit_square_bbox(ctm));
                            out.push(make_bdc(b"Figure", mcid));
                            out.push(op.clone());
                            out.push(emc());
                            let k = match st.stm_ref {
                                Some(sr) => Obj::Dict(make_mcr(sr, mcid, st.page_ref)),
                                None => Obj::Int(mcid),
                            };
                            let er =
                                new_struct_elem(d, b"Figure", st.doc_ref, st.page_ref, k, bbox);
                            st.new_elems.push(er);
                            st.mcid_map.insert(mcid, er);
                            st.content_changed = true;
                        } else if analysis.untagged_text {
                            let mcid =
                                next_checked_id(st.next_mcid, Some(MAX_STREAM_MCID), "MCID")?;
                            out.push(make_bdc(b"P", mcid));
                            out.push(op.clone());
                            out.push(emc());
                            let k = match st.stm_ref {
                                Some(sr) => Obj::Dict(make_mcr(sr, mcid, st.page_ref)),
                                None => Obj::Int(mcid),
                            };
                            let er = new_struct_elem(d, b"P", st.doc_ref, st.page_ref, k, None);
                            st.new_elems.push(er);
                            st.mcid_map.insert(mcid, er);
                            st.content_changed = true;
                        } else {
                            out.push(artifact_bmc());
                            out.push(op.clone());
                            out.push(emc());
                            st.content_changed = true;
                        }
                    } else if let Some(fr) = obj_ref
                        && (has_untagged || st.building_fresh)
                        && form_depth < MAX_FORM_DEPTH
                    {
                        // Partially tagged Form XObject (or fresh tree build over a form with
                        // stale tags): repair its own stream in place while preserving existing
                        // ParentTree slots.
                        if st.repaired_forms.insert(fr) {
                            repair_form_xobject_stream(d, fr, stream, st, form_depth + 1)?;
                        }
                        out.push(op.clone());
                    } else {
                        out.push(op.clone());
                    }
                }
                Some(XObjectKind::Other) => {
                    out.push(artifact_bmc());
                    out.push(op.clone());
                    out.push(emc());
                    st.content_changed = true;
                }
                None => {
                    out.push(op.clone());
                }
            }
            continue;
        }
        if name == "BMC" {
            close_text(&mut out, &mut synthetic_text_mcid);
            flush_path(&mut out, &mut path_buf);
            mc_stack.push(mc_op_is_covering(d, st.props, op));
            out.push(op.clone());
            continue;
        }
        if name == "BDC" {
            close_text(&mut out, &mut synthetic_text_mcid);
            flush_path(&mut out, &mut path_buf);
            let cov = mc_op_is_covering(d, st.props, op);
            if st.link_orphans
                && let Some(mcid) = bdc_mcid(d, st.props, op)
                && mcid >= 0
                && !st.mcid_map.contains_key(&mcid)
            {
                if mcid > MAX_STREAM_MCID {
                    return Err(Error::new(
                        ErrorKind::Unsupported,
                        format!("MCID {mcid} exceeds safe limit ({MAX_STREAM_MCID})"),
                    ));
                }
                let tag = op
                    .operands
                    .first()
                    .and_then(|o| o.as_name())
                    .filter(|t| !t.is_empty())
                    .unwrap_or(b"P")
                    .to_vec();
                let k = match st.stm_ref {
                    Some(sr) => Obj::Dict(make_mcr(sr, mcid, st.page_ref)),
                    None => Obj::Int(mcid),
                };
                let er = new_struct_elem(d, &tag, st.doc_ref, st.page_ref, k, None);
                st.new_elems.push(er);
                st.mcid_map.insert(mcid, er);
                st.orphan_added = true;
            }
            mc_stack.push(cov);
            out.push(op.clone());
            continue;
        }
        if name == "EMC" {
            close_text(&mut out, &mut synthetic_text_mcid);
            flush_path(&mut out, &mut path_buf);
            mc_stack.pop();
            out.push(op.clone());
            continue;
        }

        // Any other operator (color, line width, dash, etc.). If inside an active path buffer
        // (e.g. `0 0 100 100 re 0.5 g f`), keep it buffered so `/Artifact BMC` never splits the
        // path object.
        close_text(&mut out, &mut synthetic_text_mcid);
        if !path_buf.is_empty() {
            path_buf.push(op.clone());
        } else {
            out.push(op.clone());
        }
    }

    close_text(&mut out, &mut synthetic_text_mcid);
    flush_path(&mut out, &mut path_buf);
    Ok(out)
}

fn repair_form_xobject_stream(
    d: &mut EditDoc,
    form_ref: Ref,
    mut stream: StreamObj,
    parent: &mut StreamRewriteState<'_>,
    form_depth: usize,
) -> Result<()> {
    let Some(bytes) = d.stream_decoded(&stream) else {
        return Ok(());
    };
    let (raw_ops, complete) = content::parse_complete(&bytes);
    if !complete {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "form XObject content stream could not be parsed completely",
        ));
    }
    let ops = if parent.building_fresh {
        strip_non_oc_mc(raw_ops)
    } else {
        raw_ops
    };
    let form_res = if stream.dict.has(b"Resources") {
        resources_dict(d, &stream.dict)
    } else {
        parent.res.clone()
    };
    let form_props = properties_from_resources(d, &form_res);

    let existing_sp = if parent.building_fresh {
        None
    } else {
        dict_int(d, &stream.dict, b"StructParents")
            .filter(|k| *k >= 0 && !parent.reserved_pt_keys.contains(k))
    };

    // Seed form_mcid_map from existing /ParentTree[sp] array entries and TreeScan /Stm MCRs
    // so pre-existing MCIDs are NEVER wiped to null when adding new MCIDs.
    let mut form_mcid_map: BTreeMap<i64, Ref> = BTreeMap::new();
    if !parent.building_fresh {
        if let Some(sp) = existing_sp
            && let Some(pt_val) = parent.existing_pt_map.get(&sp)
            && let Obj::Array(arr) = d.resolve(pt_val)
        {
            for (idx, item) in arr.iter().enumerate() {
                if let Some(er) = item.as_ref() {
                    form_mcid_map.insert(idx as i64, er);
                }
            }
        }
        if let Some(scanned) = parent.form_mcids.get(&form_ref) {
            for (&m, &er) in scanned {
                form_mcid_map.entry(m).or_insert(er);
            }
        }
    }

    let mut max_m: i64 = -1;
    for op in &ops {
        if let Some(m) = bdc_mcid(d, &form_props, op)
            && m > max_m
        {
            max_m = m;
        }
    }
    if let Some(&m) = form_mcid_map.keys().next_back()
        && m > max_m
    {
        max_m = m;
    }
    let mut form_next_mcid = checked_succ(max_m, Some(MAX_STREAM_MCID), "MCID")?;

    let mut child_st = StreamRewriteState {
        doc_ref: parent.doc_ref,
        page_ref: parent.page_ref,
        stm_ref: Some(form_ref),
        res: &form_res,
        props: &form_props,
        mcid_map: &mut form_mcid_map,
        next_mcid: &mut form_next_mcid,
        new_elems: parent.new_elems,
        repaired_forms: parent.repaired_forms,
        form_parent_tree: parent.form_parent_tree,
        next_pt_key: parent.next_pt_key,
        existing_pt_map: parent.existing_pt_map,
        form_mcids: parent.form_mcids,
        reserved_pt_keys: parent.reserved_pt_keys,
        building_fresh: parent.building_fresh,
        link_orphans: parent.link_orphans,
        content_changed: false,
        orphan_added: false,
    };
    let rewritten = rewrite_stream_ops(d, &ops, &mut child_st, form_depth)?;
    if child_st.content_changed || child_st.orphan_added || parent.building_fresh {
        let sp_key = match existing_sp {
            Some(k) => k,
            None => {
                let k = next_checked_id(parent.next_pt_key, None, "ParentTree")?;
                stream.dict.set("StructParents", Obj::Int(k));
                k
            }
        };
        let encoded = content::encode(&rewritten);
        stream.dict.remove(b"Filter");
        stream.dict.remove(b"DecodeParms");
        stream.data = Data::Bytes(encoded.into());
        d.set(form_ref, Obj::Stream(Box::new(stream)));
        if let Some(&max_k) = form_mcid_map.keys().next_back()
            && max_k >= 0
        {
            if max_k > MAX_STREAM_MCID {
                return Err(Error::new(
                    ErrorKind::Unsupported,
                    format!("Form XObject MCID {max_k} exceeds safe limit ({MAX_STREAM_MCID})"),
                ));
            }
            let mut arr = vec![Obj::Null; (max_k + 1) as usize];
            for (&m, &er) in &form_mcid_map {
                if m >= 0 && (m as usize) < arr.len() {
                    arr[m as usize] = Obj::Ref(er);
                }
            }
            parent.form_parent_tree.push((sp_key, Obj::Array(arr)));
        }
        parent.content_changed = true;
    }
    Ok(())
}

fn build_structure_tree(d: &mut EditDoc) -> Result<()> {
    let root_ref = d.add(Obj::Dict(Dict::new()));
    let doc_ref = d.add(Obj::Dict(Dict::new()));
    let mut doc_kids: Vec<Obj> = Vec::new();
    let mut parent_tree_entries: Vec<(i64, Obj)> = Vec::new();
    let page_count = d.page_count();
    let mut next_key = page_count as i64;
    let mut repaired_forms = HashSet::new();
    let empty_pt: BTreeMap<i64, Obj> = BTreeMap::new();
    let empty_form_mcids: BTreeMap<Ref, BTreeMap<i64, Ref>> = BTreeMap::new();
    let reserved_page_keys: HashSet<i64> = (0..page_count as i64).collect();

    for p in 0..page_count {
        let pid = d.page(p)?;
        let mut pd = d
            .get_dict(pid)
            .ok_or_else(|| invalid("page object missing"))?;
        let raw = get_page_content_ops(d, p)?;
        let ops = strip_non_oc_mc(raw);
        let res = page_resources(d, pid);
        let props = properties_from_resources(d, &res);
        let mut page_mcid_map: BTreeMap<i64, Ref> = BTreeMap::new();
        let mut next_mcid = 0i64;
        let mut new_elems: Vec<Ref> = Vec::new();
        let mut form_pt: Vec<(i64, Obj)> = Vec::new();

        let mut st = StreamRewriteState {
            doc_ref,
            page_ref: pid,
            stm_ref: None,
            res: &res,
            props: &props,
            mcid_map: &mut page_mcid_map,
            next_mcid: &mut next_mcid,
            new_elems: &mut new_elems,
            repaired_forms: &mut repaired_forms,
            form_parent_tree: &mut form_pt,
            next_pt_key: &mut next_key,
            existing_pt_map: &empty_pt,
            form_mcids: &empty_form_mcids,
            reserved_pt_keys: &reserved_page_keys,
            building_fresh: true,
            link_orphans: false,
            content_changed: false,
            orphan_added: false,
        };
        let out = rewrite_stream_ops(d, &ops, &mut st, 0)?;

        let max_m = page_mcid_map.keys().next_back().copied().unwrap_or(-1);
        if max_m > MAX_STREAM_MCID {
            return Err(Error::new(
                ErrorKind::Unsupported,
                format!("page {} MCID {max_m} exceeds safe limit ({MAX_STREAM_MCID})", p + 1),
            ));
        }
        let mut page_elems: Vec<Obj> = if max_m >= 0 {
            vec![Obj::Null; (max_m + 1) as usize]
        } else {
            Vec::new()
        };
        for (&m, &er) in &page_mcid_map {
            if m >= 0 && (m as usize) < page_elems.len() {
                page_elems[m as usize] = Obj::Ref(er);
            }
        }
        for er in new_elems {
            doc_kids.push(Obj::Ref(er));
        }
        parent_tree_entries.extend(form_pt);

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
            let er = new_struct_elem(d, tag, doc_ref, pid, Obj::Dict(objr), None);
            doc_kids.push(Obj::Ref(er));
            let key = next_checked_id(&mut next_key, None, "ParentTree")?;
            ad.set("StructParent", Obj::Int(key));
            if subtype.as_slice() == b"Link" {
                ensure_link_contents(d, &mut ad);
            }
            d.set(ar, Obj::Dict(ad));
            parent_tree_entries.push((key, Obj::Ref(er)));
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

struct TreeScan<'a> {
    page_map: &'a HashMap<Ref, usize>,
    roles: Option<&'a Dict>,
    doc_ref: Option<Ref>,
    /// `(elem_ref, level)` where `level == 0` represents generic `<H>` and `1..=6` represent `<H1>..<H6>`.
    headings: Vec<(Option<Ref>, u8)>,
    page_mcids: BTreeMap<usize, BTreeMap<i64, Ref>>,
    form_mcids: BTreeMap<Ref, BTreeMap<i64, Ref>>,
    annot_elems: BTreeMap<Ref, Ref>,
    seen: HashSet<Ref>,
}

fn heading_kind(s: &[u8]) -> Option<u8> {
    match s {
        b"H" => Some(0),
        b"H1" => Some(1),
        b"H2" => Some(2),
        b"H3" => Some(3),
        b"H4" => Some(4),
        b"H5" => Some(5),
        b"H6" => Some(6),
        _ => None,
    }
}

fn record_mcid(scan: &mut TreeScan<'_>, elem: Option<Ref>, pg: Option<Ref>, mcid: i64) {
    if mcid < 0 {
        return;
    }
    let (Some(elem), Some(pg)) = (elem, pg) else {
        return;
    };
    let Some(&p) = scan.page_map.get(&pg) else {
        return;
    };
    scan.page_mcids
        .entry(p)
        .or_default()
        .entry(mcid)
        .or_insert(elem);
}

fn record_form_mcid(scan: &mut TreeScan<'_>, elem: Option<Ref>, stm: Ref, mcid: i64) {
    if mcid < 0 {
        return;
    }
    let Some(elem) = elem else {
        return;
    };
    scan.form_mcids
        .entry(stm)
        .or_default()
        .entry(mcid)
        .or_insert(elem);
}

fn scan_k(
    d: &EditDoc,
    k: &Obj,
    current: Option<Ref>,
    pg: Option<Ref>,
    scan: &mut TreeScan<'_>,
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
                            if let Some(stm) = e.get(b"Stm").and_then(|o| o.as_ref()) {
                                record_form_mcid(scan, current, stm, m);
                            } else {
                                let pgr = e.get(b"Pg").and_then(|o| o.as_ref()).or(pg);
                                record_mcid(scan, current, pgr, m);
                            }
                        }
                        return;
                    }
                    visit_elem(d, Some(*r), &e, pg, scan, depth + 1);
                }
                Some(Obj::Array(a)) => {
                    for x in &a {
                        scan_k(d, x, current, pg, scan, depth + 1);
                    }
                }
                Some(Obj::Int(m)) => record_mcid(scan, current, pg, m),
                _ => {}
            }
        }
        Obj::Array(a) => {
            for x in a {
                scan_k(d, x, current, pg, scan, depth + 1);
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
                    if let Some(stm) = e.get(b"Stm").and_then(|o| o.as_ref()) {
                        record_form_mcid(scan, current, stm, m);
                    } else {
                        let pgr = e.get(b"Pg").and_then(|o| o.as_ref()).or(pg);
                        record_mcid(scan, current, pgr, m);
                    }
                }
                return;
            }
            if e.has(b"S") || e.name(b"Type") == Some(b"StructElem") {
                visit_elem(d, None, e, pg, scan, depth + 1);
            } else if let Some(inner) = e.get(b"K") {
                scan_k(d, inner, current, pg, scan, depth + 1);
            }
        }
        Obj::Int(m) => record_mcid(scan, current, pg, *m),
        _ => {}
    }
}

fn visit_elem(
    d: &EditDoc,
    elem_ref: Option<Ref>,
    e: &Dict,
    inherited_pg: Option<Ref>,
    scan: &mut TreeScan<'_>,
    depth: usize,
) {
    let pg = e.get(b"Pg").and_then(|o| o.as_ref()).or(inherited_pg);
    let resolved = e
        .name(b"S")
        .map(|n| resolve_role(d, scan.roles, n))
        .unwrap_or_default();
    if resolved.as_slice() == b"Document" && elem_ref.is_some() && scan.doc_ref.is_none() {
        scan.doc_ref = elem_ref;
    }
    if let Some(kind) = heading_kind(resolved.as_slice()) {
        scan.headings.push((elem_ref, kind));
    }
    if let Some(k) = e.get(b"K") {
        scan_k(d, k, elem_ref, pg, scan, depth + 1);
    }
}

/// Find the 0-based page index of a structure child (checking its `/Pg` or its descendants).
fn elem_first_page(
    d: &EditDoc,
    obj: &Obj,
    page_map: &HashMap<Ref, usize>,
    seen: &mut HashSet<Ref>,
    depth: usize,
) -> Option<usize> {
    if depth > 32 {
        return None;
    }
    if let Obj::Ref(r) = obj
        && !seen.insert(*r)
    {
        return None;
    }
    match d.resolve(obj) {
        Obj::Dict(e) => {
            if let Some(pr) = e.get(b"Pg").and_then(|o| o.as_ref())
                && let Some(&p) = page_map.get(&pr)
            {
                return Some(p);
            }
            if let Some(k) = e.get(b"K") {
                return elem_first_page(d, k, page_map, seen, depth + 1);
            }
            None
        }
        Obj::Array(a) => {
            for item in &a {
                if let Some(p) = elem_first_page(d, item, page_map, seen, depth + 1) {
                    return Some(p);
                }
            }
            None
        }
        _ => None,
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
    let roles = d
        .dget(&root_dict, b"RoleMap")
        .and_then(|o| o.as_dict().cloned());

    let mut scan = TreeScan {
        page_map: &page_map,
        roles: roles.as_ref(),
        doc_ref: None,
        headings: Vec::new(),
        page_mcids: BTreeMap::new(),
        form_mcids: BTreeMap::new(),
        annot_elems: BTreeMap::new(),
        seen: HashSet::new(),
    };
    if let Some(k) = root_dict.get(b"K") {
        scan_k(d, k, None, None, &mut scan, 0);
    }

    let TreeScan {
        doc_ref: scanned_doc,
        headings,
        mut page_mcids,
        form_mcids,
        mut annot_elems,
        ..
    } = scan;

    // Normalize skipped heading levels (including first heading > H1 and illegal <H> + <H1..H6> mix).
    let has_generic_h = headings.iter().any(|(_, l)| *l == 0);
    let has_numbered_h = headings.iter().any(|(_, l)| *l > 0);
    let mut prev: Option<u8> = None;
    let mut heading_updates: Vec<(Ref, u8)> = Vec::new();
    for (r, level) in &headings {
        if *level == 0 {
            if has_generic_h && has_numbered_h {
                let new_level = 1u8;
                if let Some(r) = r {
                    heading_updates.push((*r, new_level));
                }
                prev = Some(new_level);
            }
            continue;
        }
        let new_level = match prev {
            Some(p) if *level > p + 1 => p + 1,
            None if *level > 1 => 1,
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
    let mut used_page_keys: HashSet<i64> = HashSet::new();
    let mut max_key: i64 = -1;
    for (p, page_key) in page_keys.iter_mut().enumerate() {
        let pid = d.page(p)?;
        let Some(pd) = d.get_dict(pid) else {
            continue;
        };
        if let Some(k) = dict_int(d, &pd, b"StructParents") {
            if k >= 0 && used_page_keys.insert(k) {
                *page_key = Some(k);
            }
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
    let mut next_key = checked_succ(max_key, None, "ParentTree")?;
    if let Some(nk) = existing_next_key
        && nk > next_key
    {
        next_key = nk;
    }

    // Track `(page_index, elem_ref)` so new children are inserted in document page order.
    let mut pending_children: Vec<(usize, Ref)> = Vec::new();
    let mut repaired_forms: HashSet<Ref> = HashSet::new();
    let mut form_pt_updates: Vec<(i64, Obj)> = Vec::new();

    // Stray untagged content on pages.
    for (p, page_key) in page_keys.iter_mut().enumerate() {
        let pid = d.page(p)?;
        let mut pd = d
            .get_dict(pid)
            .ok_or_else(|| invalid("page object missing"))?;
        let raw_ops = get_page_content_ops(d, p)?;
        let res = page_resources(d, pid);
        let props = properties_from_resources(d, &res);

        let mut max_mcid: i64 = -1;
        for op in &raw_ops {
            if let Some(m) = bdc_mcid(d, &props, op)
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
        let mut next_mcid = checked_succ(max_mcid, Some(MAX_STREAM_MCID), "MCID")?;
        let mut new_elems: Vec<Ref> = Vec::new();
        let page_map_entry = page_mcids.entry(p).or_default();

        let mut st = StreamRewriteState {
            doc_ref,
            page_ref: pid,
            stm_ref: None,
            res: &res,
            props: &props,
            mcid_map: page_map_entry,
            next_mcid: &mut next_mcid,
            new_elems: &mut new_elems,
            repaired_forms: &mut repaired_forms,
            form_parent_tree: &mut form_pt_updates,
            next_pt_key: &mut next_key,
            existing_pt_map: &existing_pt_map,
            form_mcids: &form_mcids,
            reserved_pt_keys: &used_page_keys,
            building_fresh: false,
            link_orphans: true,
            content_changed: false,
            orphan_added: false,
        };
        let out = rewrite_stream_ops(d, &raw_ops, &mut st, 0)?;
        let content_changed = st.content_changed;
        let orphan_added = st.orphan_added;

        for er in new_elems {
            pending_children.push((p, er));
        }

        let mut page_dict_changed = false;
        let has_mcids = page_mcids.get(&p).is_some_and(|m| !m.is_empty());
        if has_mcids && page_key.is_none() {
            let k = next_checked_id(&mut next_key, None, "ParentTree")?;
            *page_key = Some(k);
            used_page_keys.insert(k);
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

    // Reserve all page keys and existing Form XObject array keys so annotation /StructParent keys
    // never collide with pages, forms, or each other.
    let mut used_keys: HashSet<i64> = used_page_keys.clone();
    for (k, v) in &existing_pt_map {
        if *k >= 0 && matches!(d.resolve(v), Obj::Array(_)) {
            used_keys.insert(*k);
        }
    }
    for (k, _) in &form_pt_updates {
        used_keys.insert(*k);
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
                let mut ad_dirty = false;
                let key = dict_int(d, &ad, b"StructParent")
                    .filter(|k| *k >= 0 && !used_keys.contains(k));
                let key = if let Some(k) = key {
                    k
                } else {
                    let k = next_checked_id(&mut next_key, None, "ParentTree")?;
                    ad.set("StructParent", Obj::Int(k));
                    ad_dirty = true;
                    k
                };
                used_keys.insert(key);
                if subtype.as_slice() == b"Link" && ensure_link_contents(d, &mut ad) {
                    ad_dirty = true;
                }
                if ad_dirty {
                    d.set(ar, Obj::Dict(ad));
                    applied += 1;
                }
                annot_entries.insert(key, elem_ref);
            } else {
                let tag: &[u8] = if subtype.as_slice() == b"Link" {
                    b"Link"
                } else {
                    b"Form"
                };
                let objr = make_objr(ar, pid);
                let er = new_struct_elem(d, tag, doc_ref, pid, Obj::Dict(objr), None);
                pending_children.push((p, er));
                let key = next_checked_id(&mut next_key, None, "ParentTree")?;
                used_keys.insert(key);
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
        let existing =
            dict_int(d, &ad, b"StructParent").filter(|k| *k >= 0 && !used_keys.contains(k));
        let key = if let Some(k) = existing {
            k
        } else {
            let k = next_checked_id(&mut next_key, None, "ParentTree")?;
            ad.set("StructParent", Obj::Int(k));
            d.set(ar, Obj::Dict(ad));
            applied += 1;
            k
        };
        used_keys.insert(key);
        annot_entries.insert(key, elem_ref);
    }

    // Insert new children in document page order (adjacent to existing elements of the same page).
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
        let mut kid_pages: Vec<Option<usize>> = kids
            .iter()
            .map(|k| elem_first_page(d, k, &page_map, &mut HashSet::new(), 0))
            .collect();
        for (p, r) in pending_children {
            let o = Obj::Ref(r);
            if kids.contains(&o) {
                continue;
            }
            // Place right after the last existing child with page <= p (or before the first > p).
            let insert_at = if let Some(last_le) =
                kid_pages.iter().rposition(|kp| kp.is_some_and(|kp| kp <= p))
            {
                last_le + 1
            } else if let Some(first_gt) =
                kid_pages.iter().position(|kp| kp.is_some_and(|kp| kp > p))
            {
                first_gt
            } else {
                kids.len()
            };
            kids.insert(insert_at, o);
            kid_pages.insert(insert_at, Some(p));
        }
        doc.set("K", Obj::Array(kids));
        d.set(doc_ref, Obj::Dict(doc));
    }

    // Seed /ParentTree from existing entries so non-page, non-Link/Widget keys (e.g. Form XObjects)
    // are preserved intact.
    let mut desired: BTreeMap<i64, Obj> = existing_pt_map.clone();
    for (p, &page_key) in page_keys.iter().enumerate() {
        if let Some(key) = page_key {
            let mcids = page_mcids.get(&p);
            let max_m = mcids
                .and_then(|m| m.keys().next_back().copied())
                .unwrap_or(-1);
            if max_m > MAX_STREAM_MCID {
                return Err(Error::new(
                    ErrorKind::Unsupported,
                    format!(
                        "page {} MCID {max_m} exceeds safe limit ({MAX_STREAM_MCID})",
                        p + 1
                    ),
                ));
            }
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
    for (k, v) in form_pt_updates {
        desired.insert(k, v);
    }
    for (key, er) in annot_entries {
        desired.insert(key, Obj::Ref(er));
    }

    let has_parent_tree = root_dict
        .get(b"ParentTree")
        .map(|o| !matches!(d.resolve(o), Obj::Null))
        .unwrap_or(false);
    let pt_equal = existing_pt_map.len() == desired.len()
        && existing_pt_map.iter().zip(desired.iter()).all(|((ka, va), (kb, vb))| {
            ka == kb && (va == vb || d.resolve(va) == d.resolve(vb))
        });
    let parent_tree_changed = !has_parent_tree || !pt_equal;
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

fn collect_figures(d: &EditDoc, roles: Option<&Dict>) -> Vec<(Ref, Option<usize>)> {
    struct FigWalk<'a> {
        page_map: HashMap<Ref, usize>,
        roles: Option<&'a Dict>,
        seen: HashSet<Ref>,
        out: Vec<(Ref, Option<usize>)>,
    }
    fn walk(d: &EditDoc, o: &Obj, parent_pg: Option<Ref>, w: &mut FigWalk<'_>, depth: usize) {
        if depth > 128 {
            return;
        }
        match o {
            Obj::Array(a) => {
                for x in a {
                    walk(d, x, parent_pg, w, depth + 1);
                }
            }
            Obj::Ref(r) => {
                if !w.seen.insert(*r) {
                    return;
                }
                match d.get(*r) {
                    Some(Obj::Dict(e)) => {
                        if e.name(b"Type") == Some(b"OBJR") || (e.has(b"Obj") && !e.has(b"S")) {
                            return;
                        }
                        if e.name(b"Type") == Some(b"MCR") {
                            return;
                        }
                        if e.has(b"S") || e.name(b"Type") == Some(b"StructElem") {
                            let pg = e.get(b"Pg").and_then(|o| o.as_ref()).or(parent_pg);
                            let page_idx = pg
                                .and_then(|x| w.page_map.get(&x).copied())
                                .or_else(|| {
                                    e.get(b"K").and_then(|k| {
                                        elem_first_page(d, k, &w.page_map, &mut HashSet::new(), 0)
                                    })
                                });
                            let is_figure = e
                                .name(b"S")
                                .is_some_and(|n| resolve_role(d, w.roles, n).as_slice() == b"Figure");
                            if is_figure {
                                w.out.push((*r, page_idx));
                            }
                            if let Some(k) = e.get(b"K") {
                                walk(d, k, pg, w, depth + 1);
                            }
                        }
                    }
                    Some(Obj::Array(a)) => {
                        for x in &a {
                            walk(d, x, parent_pg, w, depth + 1);
                        }
                    }
                    _ => {}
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
                    walk(d, k, pg, w, depth + 1);
                }
            }
            _ => {}
        }
    }
    let page_map: HashMap<Ref, usize> = d
        .pages()
        .into_iter()
        .enumerate()
        .map(|(p, r)| (r, p))
        .collect();
    let mut w = FigWalk {
        page_map,
        roles,
        seen: HashSet::new(),
        out: Vec::new(),
    };
    if let Some(root_dict) = d
        .catalog()
        .and_then(|c| c.get(b"StructTreeRoot").cloned())
        .and_then(|o| d.resolve(&o).as_dict().cloned())
        && let Some(k) = root_dict.get(b"K")
    {
        walk(d, k, None, &mut w, 0);
    }
    w.out
}

/// Parse an element reference strictly against source 0 (never guessing `Ref::NEW`, whose numbers
/// are remapped in live overlays).
fn parse_elem_ref(d: &EditDoc, roles: Option<&Dict>, s: &str) -> Option<Ref> {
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
    if d.source_count() == 0 {
        return None;
    }
    let r = Ref { src: 0, num, gn };
    let e = d.get_dict(r)?;
    let is_figure = e
        .name(b"S")
        .is_some_and(|n| resolve_role(d, roles, n).as_slice() == b"Figure");
    is_figure.then_some(r)
}

fn select_figure(
    d: &EditDoc,
    roles: Option<&Dict>,
    figures: &[(Ref, Option<usize>)],
    fix: &FigureFix,
) -> Option<Ref> {
    if let Some(s) = &fix.elem_ref
        && let Some(r) = parse_elem_ref(d, roles, s)
        && r.src == 0
        && figures
            .iter()
            .any(|(fr, pg)| *fr == r && (*pg == Some(fix.page) || pg.is_none()))
    {
        return Some(r);
    }
    figures
        .iter()
        .filter(|(_, pg)| *pg == Some(fix.page))
        .nth(fix.index)
        .map(|(r, _)| *r)
        .or_else(|| {
            figures
                .iter()
                .filter(|(_, pg)| pg.is_none())
                .nth(fix.index)
                .map(|(r, _)| *r)
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum McidTarget {
    Page(usize),
    Form(Ref),
}

struct McidCollect<'a> {
    page_map: &'a HashMap<Ref, usize>,
    fallback_page: Option<usize>,
    seen: HashSet<Ref>,
    out: Vec<(McidTarget, i64)>,
}

fn collect_elem_mcids(
    d: &EditDoc,
    k: &Obj,
    inherited_page: Option<usize>,
    c: &mut McidCollect<'_>,
    depth: usize,
) {
    if depth > 64 {
        return;
    }
    match k {
        Obj::Int(i) => {
            if let Some(p) = inherited_page.or(c.fallback_page) {
                c.out.push((McidTarget::Page(p), *i));
            }
        }
        Obj::Array(a) => {
            for x in a {
                collect_elem_mcids(d, x, inherited_page, c, depth + 1);
            }
        }
        Obj::Dict(e) => {
            if e.name(b"Type") == Some(b"MCR") || (e.get(b"MCID").is_some() && !e.has(b"S")) {
                if let Some(m) = e.get(b"MCID").and_then(|v| obj_i64(&d.resolve(v))) {
                    if let Some(stm) = e.get(b"Stm").and_then(|o| o.as_ref()) {
                        c.out.push((McidTarget::Form(stm), m));
                    } else {
                        let pg = e
                            .get(b"Pg")
                            .and_then(|o| o.as_ref())
                            .and_then(|pr| c.page_map.get(&pr).copied())
                            .or(inherited_page)
                            .or(c.fallback_page);
                        if let Some(p) = pg {
                            c.out.push((McidTarget::Page(p), m));
                        }
                    }
                }
            } else if let Some(inner) = e.get(b"K") {
                let pg = e
                    .get(b"Pg")
                    .and_then(|o| o.as_ref())
                    .and_then(|pr| c.page_map.get(&pr).copied())
                    .or(inherited_page);
                collect_elem_mcids(d, inner, pg, c, depth + 1);
            }
        }
        Obj::Ref(r) => {
            if !c.seen.insert(*r) {
                return;
            }
            if let Some(resolved) = d.get(*r) {
                collect_elem_mcids(d, &resolved, inherited_page, c, depth + 1);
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
        match d.resolve(&v) {
            Obj::Array(mut a) => {
                let mut arr_changed = false;
                for item in &mut a {
                    if *item == target_obj {
                        *item = Obj::Null;
                        arr_changed = true;
                        changed = true;
                    }
                }
                if arr_changed {
                    new_entries.push((k, Obj::Array(a)));
                } else {
                    new_entries.push((k, v));
                }
            }
            Obj::Ref(r) if r == target => {
                changed = true;
            }
            _ if v == target_obj => {
                changed = true;
            }
            _ => new_entries.push((k, v)),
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
        && let Some(k) = fd.get(b"K")
    {
        page_idx = elem_first_page(d, k, &page_map, &mut HashSet::new(), 0);
    }
    if page_idx.is_none() && fix.page < d.page_count() {
        page_idx = Some(fix.page);
    }

    let mut collector = McidCollect {
        page_map: &page_map,
        fallback_page: page_idx,
        seen: HashSet::new(),
        out: Vec::new(),
    };
    if let Some(k) = fd.get(b"K") {
        collect_elem_mcids(d, k, page_idx, &mut collector, 0);
    }

    let mut page_targets: BTreeMap<usize, HashSet<i64>> = BTreeMap::new();
    let mut form_targets: BTreeMap<Ref, HashSet<i64>> = BTreeMap::new();
    for (target, m) in collector.out {
        match target {
            McidTarget::Page(p) => {
                page_targets.entry(p).or_default().insert(m);
            }
            McidTarget::Form(stm) => {
                form_targets.entry(stm).or_default().insert(m);
            }
        }
    }

    let mut content_changed = false;
    for (p, mcids) in page_targets {
        if p >= d.page_count() || mcids.is_empty() {
            continue;
        }
        let pid = d.page(p)?;
        let res = page_resources(d, pid);
        let props = properties_from_resources(d, &res);
        let ops = get_page_content_ops(d, p)?;
        let mut page_changed = false;
        let mut new_ops: Vec<Operation> = Vec::with_capacity(ops.len());
        for mut op in ops {
            if op.operator == "BDC"
                && let Some(m) = bdc_mcid(d, &props, &op)
                && mcids.contains(&m)
            {
                op = Operation::new("BMC", vec![Obj::name(b"Artifact")]);
                page_changed = true;
            }
            new_ops.push(op);
        }
        if page_changed {
            let mut pd = d.get_dict(pid).unwrap_or_default();
            let sr = new_stream(d, &content::encode(&new_ops));
            pd.set("Contents", Obj::Ref(sr));
            d.set(pid, Obj::Dict(pd));
            content_changed = true;
        }
    }

    let fallback_page_props = page_idx
        .and_then(|p| d.page(p).ok())
        .map(|pid| {
            let res = page_resources(d, pid);
            properties_from_resources(d, &res)
        })
        .unwrap_or_default();
    for (stm_ref, mcids) in form_targets {
        if mcids.is_empty() {
            continue;
        }
        let Some(Obj::Stream(mut stream)) = d.get(stm_ref) else {
            continue;
        };
        let Some(bytes) = d.stream_decoded(&stream) else {
            continue;
        };
        let (ops, complete) = content::parse_complete(&bytes);
        if !complete {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "form XObject content stream could not be parsed completely",
            ));
        }
        let props = if stream.dict.has(b"Resources") {
            let res = resources_dict(d, &stream.dict);
            properties_from_resources(d, &res)
        } else {
            fallback_page_props.clone()
        };
        let mut form_changed = false;
        let mut new_ops: Vec<Operation> = Vec::with_capacity(ops.len());
        for mut op in ops {
            if op.operator == "BDC"
                && let Some(m) = bdc_mcid(d, &props, &op)
                && mcids.contains(&m)
            {
                op = Operation::new("BMC", vec![Obj::name(b"Artifact")]);
                form_changed = true;
            }
            new_ops.push(op);
        }
        if form_changed {
            let encoded = content::encode(&new_ops);
            stream.dict.remove(b"Filter");
            stream.dict.remove(b"DecodeParms");
            stream.data = Data::Bytes(encoded.into());
            d.set(stm_ref, Obj::Stream(stream));
            content_changed = true;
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