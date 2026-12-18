//! Standards conformance claims and accessibility checks.
//!
//! One pass over the catalog, the structure tree, the fonts and each page's content stream.
//! Nothing is fixed here: the report says what was measured and what a person still has to
//! review.

use super::{Inspector, id_str, name, text};
use crate::util::{decode_text, r2};
use hayro_interpret::hayro_syntax::content::ops::TypedInstruction;
use hayro_interpret::hayro_syntax::object::{
    Array, Dict, MaybeRef, Name, Object, ObjectIdentifier,
};
use hayro_interpret::hayro_syntax::xref::XRef;
use hayro_interpret::hayro_syntax::{Pdf, PdfVersion};
use reader_core::CancelToken;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};

const MAX_ELEMENTS: usize = 1_000_000;
const MAX_DEPTH: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Pass,
    Fail,
    Warn,
    Info,
    NotApplicable,
    #[default]
    Review,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CheckSection {
    Claims,
    #[default]
    DocumentMetadata,
    FontsText,
    Structure,
    NeedsPerson,
}

#[derive(Clone, Debug, Default, Serialize, schemars::JsonSchema)]
pub struct CheckInstance {
    pub page: usize,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bbox: Option<[f32; 4]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elem_ref: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, schemars::JsonSchema)]
pub struct StandardCheck {
    pub id: String,
    pub section: CheckSection,
    pub title: String,
    pub rule: String,
    pub status: CheckStatus,
    pub value: String,
    pub auto_fixable: bool,
    pub guided_fixable: bool,
    pub instances: Vec<CheckInstance>,
}

#[derive(Clone, Debug, Default, Serialize, schemars::JsonSchema)]
pub struct FigureMissingAlt {
    pub page: usize,
    pub index: usize,
    pub bbox: Option<[f32; 4]>,
    pub elem_ref: Option<String>,
    pub label: String,
}

#[derive(Clone, Debug, Default, Serialize, schemars::JsonSchema)]
pub struct HeadingInfo {
    pub level: u8,
    pub page: usize,
    pub text: String,
    pub skipped_from: Option<u8>,
}

#[derive(Clone, Debug, Default, Serialize, schemars::JsonSchema)]
pub struct StandardsClaims {
    pub pdfa: Option<String>,
    pub pdfua: Option<String>,
    pub pdf_version: String,
    pub xmp_present: bool,
}

#[derive(Clone, Debug, Default, Serialize, schemars::JsonSchema)]
pub struct StandardsReport {
    pub schema: String,
    pub claims: StandardsClaims,
    pub checks: Vec<StandardCheck>,
    pub pass_count: usize,
    pub fail_count: usize,
    pub warn_count: usize,
    pub review_count: usize,
    pub tagged_marked: bool,
    pub has_struct_tree: bool,
    pub display_doc_title: bool,
    pub doc_title: Option<String>,
    pub catalog_lang: Option<String>,
    pub lang_coverage_pct: u8,
    pub output_intent: Option<String>,
    pub accessibility_permitted: bool,
    pub unembedded_fonts: usize,
    pub missing_tounicode_fonts: usize,
    pub pages_bad_tabs: Vec<usize>,
    pub untagged_content_pages: Vec<usize>,
    pub untagged_text_runs: usize,
    pub untagged_artifact_ops: usize,
    pub orphan_mcid_count: usize,
    pub role_counts: BTreeMap<String, usize>,
    pub headings: Vec<HeadingInfo>,
    pub skipped_heading_count: usize,
    pub figures_total: usize,
    pub figures_missing_alt: Vec<FigureMissingAlt>,
    pub tables_total: usize,
    pub tables_without_th: usize,
    pub lists_total: usize,
    pub links_total: usize,
    pub links_missing_desc: usize,
    pub links_unlinked: usize,
    pub forms_total: usize,
    pub forms_missing_tu: usize,
    pub forms_unlinked: usize,
    pub elapsed_ms: u64,
}

struct Mc {
    artifact: bool,
    mcid: Option<i32>,
}

#[derive(Default)]
struct Walked {
    role_counts: BTreeMap<String, usize>,
    headings: Vec<HeadingInfo>,
    skipped_heading_count: usize,
    figures_total: usize,
    figures_missing_alt: Vec<FigureMissingAlt>,
    tables_total: usize,
    tables_without_th: usize,
    table_bad_pages: Vec<usize>,
    lists_total: usize,
    mcid_refs: HashSet<(usize, i32)>,
    linked_objs: HashSet<ObjectIdentifier>,
    lang_elems: usize,
    lang_covered: usize,
    cancelled: bool,
}

struct Walker<'a, 'p> {
    xref: &'a XRef,
    pages: &'p HashMap<ObjectIdentifier, usize>,
    roles: Option<Dict<'a>>,
    out: Walked,
    seen: HashSet<ObjectIdentifier>,
    nodes: usize,
    prev_heading: Option<u8>,
    table_stack: Vec<(Option<usize>, bool)>,
}

impl<'a, 'p> Walker<'a, 'p> {
    fn walk_maybe(
        &mut self,
        m: MaybeRef<Object<'a>>,
        known_id: Option<ObjectIdentifier>,
        page: Option<usize>,
        lang: bool,
        depth: usize,
        cancel: &CancelToken,
    ) {
        if self.out.cancelled || depth > MAX_DEPTH {
            return;
        }
        match m {
            MaybeRef::Ref(r) => {
                let id = ObjectIdentifier::from(r);
                let xref = self.xref;
                if let Some(obj) = xref.get::<Object<'a>>(id) {
                    self.walk_k(obj, Some(id), page, lang, depth, cancel);
                }
            }
            MaybeRef::NotRef(obj) => self.walk_k(obj, known_id, page, lang, depth, cancel),
        }
    }

    fn walk_k(
        &mut self,
        k: Object<'a>,
        known_id: Option<ObjectIdentifier>,
        page: Option<usize>,
        lang: bool,
        depth: usize,
        cancel: &CancelToken,
    ) {
        if self.out.cancelled || depth > MAX_DEPTH {
            return;
        }
        self.nodes += 1;
        if self.nodes > MAX_ELEMENTS {
            return;
        }
        if self.nodes.is_multiple_of(1024) && cancel.is_cancelled() {
            self.out.cancelled = true;
            return;
        }
        match k {
            Object::Number(n) => {
                if let Some(pg) = page {
                    self.out.mcid_refs.insert((pg, n.as_i64() as i32));
                }
            }
            Object::Dict(d) => {
                let typ = d.get::<Name<'_>>(b"Type").map(|n| n.as_ref().to_vec());
                let is_mcr = typ.as_deref() == Some(b"MCR")
                    || (d.get::<Name<'_>>(b"S").is_none() && d.get::<i32>(b"MCID").is_some());
                let is_objr = typ.as_deref() == Some(b"OBJR")
                    || (d.get::<Name<'_>>(b"S").is_none() && d.get_ref(b"Obj").is_some());
                if is_mcr {
                    let pg = d
                        .get_ref(b"Pg")
                        .and_then(|r| self.pages.get(&ObjectIdentifier::from(r)).copied())
                        .or(page);
                    if let (Some(pg), Some(m)) = (pg, d.get::<i32>(b"MCID")) {
                        self.out.mcid_refs.insert((pg, m));
                    }
                    return;
                }
                if is_objr {
                    if let Some(r) = d.get_ref(b"Obj") {
                        self.out.linked_objs.insert(ObjectIdentifier::from(r));
                    } else if let Some(od) = d.get::<Dict<'_>>(b"Obj")
                        && let Some(id) = od.obj_id()
                    {
                        self.out.linked_objs.insert(id);
                    }
                    return;
                }
                if d.get::<Name<'_>>(b"S").is_some() {
                    self.walk_elem(d, known_id, page, lang, depth, cancel);
                } else if d.contains_key(b"K")
                    && let Some(child) = d.get_raw::<Object<'a>>(b"K")
                {
                    self.walk_maybe(child, None, page, lang, depth + 1, cancel);
                }
            }
            Object::Array(a) => {
                for m in a.raw_iter() {
                    if self.out.cancelled {
                        break;
                    }
                    self.walk_maybe(m, None, page, lang, depth, cancel);
                }
            }
            _ => {}
        }
    }

    fn walk_elem(
        &mut self,
        elem: Dict<'a>,
        known_id: Option<ObjectIdentifier>,
        inherited_page: Option<usize>,
        inherited_lang: bool,
        depth: usize,
        cancel: &CancelToken,
    ) {
        if self.out.cancelled || depth > MAX_DEPTH {
            return;
        }
        if let Some(id) = known_id
            && !self.seen.insert(id)
        {
            return;
        }
        self.nodes += 1;
        if self.nodes > MAX_ELEMENTS {
            return;
        }
        if self.nodes.is_multiple_of(1024) && cancel.is_cancelled() {
            self.out.cancelled = true;
            return;
        }

        let page = elem
            .get_ref(b"Pg")
            .and_then(|r| self.pages.get(&ObjectIdentifier::from(r)).copied())
            .or(inherited_page);
        let idiomatic_lang = text(&elem, b"Lang").is_some();
        let lang = inherited_lang || idiomatic_lang;
        self.out.lang_elems += 1;
        if lang {
            self.out.lang_covered += 1;
        }

        let role_bytes = elem
            .get::<Name<'_>>(b"S")
            .map(|n| standard_role(self.roles.as_ref(), n.as_ref()))
            .unwrap_or_default();
        let role = String::from_utf8_lossy(&role_bytes).into_owned();
        if !role.is_empty() {
            *self.out.role_counts.entry(role.clone()).or_insert(0) += 1;
        }
        let role_s = role.as_str();

        if let Some(level) = heading_level(role_s) {
            let text_value = heading_text(&elem).unwrap_or_default();
            let skipped_from = if let Some(prev) = self.prev_heading {
                if level > prev.saturating_add(1) {
                    self.out.skipped_heading_count += 1;
                    Some(prev)
                } else {
                    None
                }
            } else {
                None
            };
            self.prev_heading = Some(level);
            self.out.headings.push(HeadingInfo {
                level,
                page: page.map(|p| p + 1).unwrap_or(0),
                text: text_value,
                skipped_from,
            });
        }

        if role_s == "Figure" {
            self.out.figures_total += 1;
            let index = self.out.figures_total;
            let mut alt_ok = false;
            for key in [b"Alt".as_slice(), b"ActualText".as_slice()] {
                if let Some(t) = text(&elem, key)
                    && !t.trim().is_empty()
                {
                    alt_ok = true;
                    break;
                }
            }
            if !alt_ok {
                let pg = page.map(|p| p + 1).unwrap_or(0);
                self.out.figures_missing_alt.push(FigureMissingAlt {
                    page: pg,
                    index,
                    bbox: layout_bbox(&elem),
                    elem_ref: known_id.map(id_str),
                    label: format!("Page {pg}, figure {index}"),
                });
            }
        }

        if role_s == "Table" {
            self.out.tables_total += 1;
            self.table_stack.push((page, false));
        }
        if role_s == "TH" {
            for table in self.table_stack.iter_mut() {
                table.1 = true;
            }
        }
        if role_s == "L" || role_s == "LI" {
            self.out.lists_total += 1;
        }

        if let Some(child) = elem.get_raw::<Object<'a>>(b"K") {
            self.walk_maybe(child, None, page, lang, depth + 1, cancel);
        }

        if role_s == "Table"
            && let Some((table_page, has_th)) = self.table_stack.pop()
            && !has_th
        {
            self.out.tables_without_th += 1;
            self.out
                .table_bad_pages
                .push(table_page.map(|p| p + 1).unwrap_or(0));
        }
    }
}

fn scan_structure(
    pdf: &Pdf,
    page_ids: &HashMap<ObjectIdentifier, usize>,
    catalog_lang: bool,
    cancel: &CancelToken,
) -> Option<Walked> {
    let xref = pdf.xref();
    let Some(root) = xref.get::<Dict<'_>>(xref.root_id()) else {
        return Some(Walked::default());
    };
    let Some(tree) = root.get::<Dict<'_>>(b"StructTreeRoot") else {
        return Some(Walked::default());
    };
    let roles = tree.get::<Dict<'_>>(b"RoleMap");
    let root_lang = catalog_lang || text(&tree, b"Lang").is_some();
    let mut walker = Walker {
        xref,
        pages: page_ids,
        roles,
        out: Walked::default(),
        seen: HashSet::new(),
        nodes: 0,
        prev_heading: None,
        table_stack: Vec::new(),
    };
    if let Some(kids) = tree.get_raw::<Object<'_>>(b"K") {
        walker.walk_maybe(kids, None, None, root_lang, 0, cancel);
    }
    if walker.out.cancelled {
        None
    } else {
        Some(walker.out)
    }
}

fn standard_role(roles: Option<&Dict<'_>>, role: &[u8]) -> Vec<u8> {
    let mut current = role.to_vec();
    for _ in 0..8 {
        match roles.and_then(|r| r.get::<Name<'_>>(current.as_slice())) {
            Some(n) if n.as_ref() != current.as_slice() => current = n.as_ref().to_vec(),
            _ => break,
        }
    }
    current
}

fn heading_level(role: &str) -> Option<u8> {
    match role {
        "H" => Some(1),
        "H1" => Some(1),
        "H2" => Some(2),
        "H3" => Some(3),
        "H4" => Some(4),
        "H5" => Some(5),
        "H6" => Some(6),
        _ => None,
    }
}

fn heading_text(d: &Dict<'_>) -> Option<String> {
    let keys: [&[u8]; 3] = [b"ActualText", b"Alt", b"T"];
    keys.iter()
        .find_map(|k| text(d, k))
        .filter(|t| !t.trim().is_empty())
}

fn layout_bbox(elem: &Dict<'_>) -> Option<[f32; 4]> {
    fn from_attr(d: &Dict<'_>) -> Option<[f32; 4]> {
        let bbox = d.get::<Array<'_>>(b"BBox")?;
        let v: Vec<f64> = bbox.iter::<f64>().take(4).collect();
        if v.len() < 4 {
            return None;
        }
        let x0 = v[0].min(v[2]);
        let y0 = v[1].min(v[3]);
        let x1 = v[0].max(v[2]);
        let y1 = v[1].max(v[3]);
        Some([r2(x0), r2(y0), r2(x1), r2(y1)])
    }
    match elem.get::<Object<'_>>(b"A")? {
        Object::Dict(d) => from_attr(&d),
        Object::Array(a) => a.iter::<Object<'_>>().find_map(|o| match o {
            Object::Dict(d) => from_attr(&d),
            _ => None,
        }),
        _ => None,
    }
}

fn mcid_from_properties(props: &Dict<'_>, obj: &Object<'_>) -> Option<i32> {
    match obj {
        Object::Dict(d) => d.get::<i32>(b"MCID"),
        Object::Name(n) => {
            let key: &[u8] = n.as_ref();
            props
                .get::<Dict<'_>>(key)
                .and_then(|d| d.get::<i32>(b"MCID"))
        }
        _ => None,
    }
}

fn widget_has_tu(d: &Dict<'_>) -> bool {
    let mut cur = Some(d.clone());
    let mut seen = HashSet::new();
    for _ in 0..MAX_DEPTH {
        let Some(dict) = cur else { return false };
        if text(&dict, b"TU").is_some() {
            return true;
        }
        if let Some(id) = dict.obj_id()
            && !seen.insert(id)
        {
            return false;
        }
        cur = dict.get::<Dict<'_>>(b"Parent");
    }
    false
}

fn pdf_version_str(v: PdfVersion) -> &'static str {
    match v {
        PdfVersion::Pdf10 => "1.0",
        PdfVersion::Pdf11 => "1.1",
        PdfVersion::Pdf12 => "1.2",
        PdfVersion::Pdf13 => "1.3",
        PdfVersion::Pdf14 => "1.4",
        PdfVersion::Pdf15 => "1.5",
        PdfVersion::Pdf16 => "1.6",
        PdfVersion::Pdf17 => "1.7",
        PdfVersion::Pdf20 => "2.0",
    }
}

fn xmp_attr(s: &str, key: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let kbytes = key.as_bytes();
    let mut from = 0usize;
    while from < bytes.len() {
        let Some(rel) = s[from..].find(key) else {
            break;
        };
        let at = from + rel;
        let before_ok = at == 0 || matches!(bytes[at - 1], b'<' | b' ' | b'\t' | b'\r' | b'\n');
        let after = at + kbytes.len();
        let after_ok =
            after >= bytes.len() || bytes[after].is_ascii_whitespace() || bytes[after] == b'=';
        if before_ok && after_ok {
            let mut i = after;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b'=' {
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                    let quote = bytes[i];
                    i += 1;
                    let start = i;
                    while i < bytes.len() && bytes[i] != quote {
                        i += 1;
                    }
                    return Some(decode_xml_entities(&s[start..i]));
                }
            }
        }
        from = at + 1;
    }
    None
}

fn xmp_element_inner<'a>(s: &'a str, key: &str) -> Option<&'a str> {
    let open_tag = format!("<{key}");
    let mut from = 0usize;
    while from < s.len() {
        let rel = s[from..].find(&open_tag)?;
        let at = from + rel;
        let after_name = at + open_tag.len();
        let boundary = s.as_bytes().get(after_name).copied();
        if matches!(
            boundary,
            Some(b'>') | Some(b' ') | Some(b'\t') | Some(b'\r') | Some(b'\n') | Some(b'/')
        ) {
            let open_end = s[after_name..].find('>')? + after_name + 1;
            let close = format!("</{key}>");
            let close_at = s[open_end..].find(&close)? + open_end;
            return Some(&s[open_end..close_at]);
        }
        from = at + 1;
    }
    None
}

fn xmp_element_value(s: &str, key: &str) -> Option<String> {
    let inner = xmp_element_inner(s, key)?;
    let value = strip_xml_tags(inner);
    (!value.trim().is_empty()).then_some(value.trim().to_string())
}

fn xmp_value(s: &str, key: &str) -> Option<String> {
    xmp_attr(s, key)
        .and_then(|v| {
            let v = v.trim().to_string();
            (!v.is_empty()).then_some(v)
        })
        .or_else(|| xmp_element_value(s, key))
}

fn xmp_dc_title(s: &str) -> Option<String> {
    if let Some(v) = xmp_attr(s, "dc:title")
        && !v.trim().is_empty()
    {
        return Some(v.trim().to_string());
    }
    let inner = xmp_element_inner(s, "dc:title")?;
    let mut fallback = None;
    let mut pos = 0usize;
    while let Some(rel) = inner[pos..].find("<rdf:li") {
        let at = pos + rel;
        let Some(open_end_rel) = inner[at..].find('>') else {
            break;
        };
        let open_end = at + open_end_rel + 1;
        let open_tag = &inner[at..open_end];
        let Some(close_rel) = inner[open_end..].find("</rdf:li>") else {
            break;
        };
        let close = open_end + close_rel;
        let value = strip_xml_tags(&inner[open_end..close]);
        if !value.trim().is_empty() {
            if open_tag.contains("x-default") {
                return Some(value.trim().to_string());
            }
            if fallback.is_none() {
                fallback = Some(value.trim().to_string());
            }
        }
        pos = close + 8;
    }
    if let Some(v) = fallback {
        return Some(v);
    }
    let value = strip_xml_tags(inner);
    (!value.trim().is_empty()).then_some(value.trim().to_string())
}

fn strip_xml_tags(inner: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in inner.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    decode_xml_entities(out.trim())
}

fn decode_xml_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let Some(semi) = after.find(';').map(|i| i.min(16)) else {
            out.push('&');
            rest = after;
            continue;
        };
        if after.as_bytes().get(semi) != Some(&b';') {
            out.push('&');
            rest = after;
            continue;
        }
        let entity = &after[..semi];
        let replacement = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                u32::from_str_radix(&entity[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
            }
            _ if entity.starts_with('#') => {
                entity[1..].parse::<u32>().ok().and_then(char::from_u32)
            }
            _ => None,
        };
        if let Some(c) = replacement {
            out.push(c);
        } else {
            out.push('&');
            out.push_str(entity);
            out.push(';');
        }
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    out
}

fn xmp_pdfa(s: &str) -> Option<String> {
    let part = xmp_value(s, "pdfaid:part")?;
    let conformance = xmp_value(s, "pdfaid:conformance").unwrap_or_default();
    Some(format!("{part}{conformance}"))
}

fn xmp_pdfua(s: &str) -> Option<String> {
    let part = xmp_value(s, "pdfuaid:part")?;
    let part = part.trim();
    if part.is_empty() {
        return None;
    }
    Some(format!("PDF/UA-{part}"))
}

impl Inspector {
    pub fn standards(
        &self,
        cancel: &reader_core::CancelToken,
    ) -> reader_core::Result<Option<StandardsReport>> {
        #[cfg(not(target_arch = "wasm32"))]
        let started = std::time::Instant::now();

        if cancel.is_cancelled() {
            return Ok(None);
        }

        let pdf: &Pdf = &self.pdf;
        let page_count = self.page_count();
        let catalog = self.catalog();

        let xmp_bytes = catalog
            .as_ref()
            .and_then(|c| c.get::<hayro_interpret::hayro_syntax::object::Stream<'_>>(b"Metadata"))
            .and_then(|s| s.decoded().ok().map(|d| d.into_owned()));
        let xmp_present = xmp_bytes.is_some();
        let xmp_str = xmp_bytes
            .as_deref()
            .map(|b| String::from_utf8_lossy(b).into_owned());
        let pdfa = xmp_str
            .as_deref()
            .and_then(|s| xmp_pdfa(s).or_else(|| super::pdfa_claim(s.as_bytes())));
        let pdfua = xmp_str.as_deref().and_then(xmp_pdfua);
        let xmp_title = xmp_str.as_deref().and_then(xmp_dc_title);
        let pdf_version = pdf_version_str(pdf.version()).to_string();

        let tagged_marked = catalog
            .as_ref()
            .and_then(|c| c.get::<Dict<'_>>(b"MarkInfo"))
            .and_then(|m| m.get::<bool>(b"Marked"))
            .unwrap_or(false);
        let has_struct_tree = catalog
            .as_ref()
            .and_then(|c| c.get::<Dict<'_>>(b"StructTreeRoot"))
            .is_some();
        let display_doc_title = catalog
            .as_ref()
            .and_then(|c| c.get::<Dict<'_>>(b"ViewerPreferences"))
            .and_then(|v| v.get::<bool>(b"DisplayDocTitle"))
            .unwrap_or(false);
        let catalog_lang = catalog.as_ref().and_then(|c| text(c, b"Lang"));
        let info_title = pdf
            .metadata()
            .title
            .as_deref()
            .map(decode_text)
            .filter(|s| !s.trim().is_empty());
        let doc_title = xmp_title.clone().or(info_title);
        let output_intent = catalog
            .as_ref()
            .and_then(|c| c.get::<Array<'_>>(b"OutputIntents"))
            .and_then(|a| a.iter::<Dict<'_>>().next())
            .and_then(|d| {
                text(&d, b"OutputConditionIdentifier")
                    .or_else(|| name(&d, b"OutputConditionIdentifier"))
                    .or_else(|| text(&d, b"OutputCondition"))
                    .or_else(|| text(&d, b"Info"))
            });
        let accessibility_permitted = self
            .security()
            .is_none_or(|s| s.permissions.accessibility);

        let walked = match scan_structure(pdf, &self.page_ids, catalog_lang.is_some(), cancel) {
            Some(w) => w,
            None => return Ok(None),
        };
        if cancel.is_cancelled() {
            return Ok(None);
        }

        let lang_coverage_pct = if catalog_lang.is_some() {
            100
        } else if walked.lang_elems > 0 {
            (walked.lang_covered.min(walked.lang_elems) * 100).checked_div(walked.lang_elems).unwrap_or(0) as u8
        } else {
            0
        };

        let all_pages: Vec<usize> = (0..page_count).collect();
        let fonts = self.fonts(&all_pages);
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let strict_fonts = pdfa.is_some() || pdfua.is_some();
        let bad_fonts: Vec<_> = fonts
            .iter()
            .filter(|f| {
                if strict_fonts {
                    !f.embedded
                } else {
                    !f.embedded && !f.standard
                }
            })
            .collect();
        let bad_unicode: Vec<_> = fonts.iter().filter(|f| !f.to_unicode).collect();
        let unembedded_fonts = bad_fonts.len();
        let missing_tounicode_fonts = bad_unicode.len();

        let mut pages_bad_tabs = Vec::new();
        let mut untagged_content_pages = Vec::new();
        let mut untagged_page_counts: Vec<(usize, usize, usize)> = Vec::new();
        let mut untagged_text_runs = 0usize;
        let mut untagged_artifact_ops = 0usize;
        let mut orphan_mcid_count = 0usize;
        let mut orphans: Vec<(usize, i32)> = Vec::new();

        let mut links_total = 0usize;
        let mut links_missing_desc = 0usize;
        let mut links_unlinked = 0usize;
        let mut link_missing_desc_inst = Vec::new();
        let mut link_unlinked_inst = Vec::new();
        let mut forms_total = 0usize;
        let mut forms_missing_tu = 0usize;
        let mut forms_unlinked = 0usize;
        let mut form_missing_tu_inst = Vec::new();
        let mut form_unlinked_inst = Vec::new();

        for page_index in 0..page_count {
            if cancel.is_cancelled() {
                return Ok(None);
            }
            self.relax(page_index);
            let Some(page) = pdf.pages().get(page_index) else {
                continue;
            };
            let page_no = page_index + 1;

            let tabs = page.raw().get::<Name<'_>>(b"Tabs");
            if tabs.as_ref().map(|n| n.as_ref()) != Some(b"S".as_slice()) {
                pages_bad_tabs.push(page_no);
            }

            let resources = page.resources();
            let props = &resources.properties;
            let mut stack: Vec<Mc> = Vec::new();
            let mut artifact_depth = 0usize;
            let mut mcid_stack: Vec<i32> = Vec::new();
            let mut drawn_mcids: HashSet<i32> = HashSet::new();
            let mut page_untagged_text = 0usize;
            let mut page_untagged_art = 0usize;
            let mut ops = page.typed_operations();
            let mut op_count = 0usize;

            while let Some(ins) = ops.next() {
                op_count += 1;
                if op_count.is_multiple_of(8192) && cancel.is_cancelled() {
                    return Ok(None);
                }
                match ins {
                    TypedInstruction::BeginMarkedContent(b) => {
                        let artifact = b.0.as_ref() == b"Artifact".as_slice();
                        if artifact {
                            artifact_depth += 1;
                        }
                        stack.push(Mc {
                            artifact,
                            mcid: None,
                        });
                    }
                    TypedInstruction::BeginMarkedContentWithProperties(b) => {
                        let artifact = b.0.as_ref() == b"Artifact".as_slice();
                        let mcid = mcid_from_properties(props, b.1);
                        if artifact {
                            artifact_depth += 1;
                        }
                        if let Some(m) = mcid {
                            mcid_stack.push(m);
                        }
                        stack.push(Mc { artifact, mcid });
                    }
                    TypedInstruction::EndMarkedContent(_) => {
                        if let Some(mc) = stack.pop() {
                            if mc.artifact {
                                artifact_depth = artifact_depth.saturating_sub(1);
                            }
                            if mc.mcid.is_some() {
                                mcid_stack.pop();
                            }
                        }
                    }
                    TypedInstruction::ShowText(_)
                    | TypedInstruction::NextLineAndShowText(_)
                    | TypedInstruction::ShowTextWithParameters(_)
                    | TypedInstruction::ShowTexts(_) => {
                        let in_artifact = artifact_depth > 0;
                        let active_mcid = if in_artifact {
                            None
                        } else {
                            mcid_stack.last().copied()
                        };
                        if !in_artifact && active_mcid.is_none() {
                            untagged_text_runs += 1;
                            page_untagged_text += 1;
                        } else if let Some(m) = active_mcid {
                            drawn_mcids.insert(m);
                        }
                    }
                    TypedInstruction::StrokePath(_)
                    | TypedInstruction::CloseAndStrokePath(_)
                    | TypedInstruction::FillPathNonZero(_)
                    | TypedInstruction::FillPathNonZeroCompatibility(_)
                    | TypedInstruction::FillPathEvenOdd(_)
                    | TypedInstruction::FillAndStrokeNonZero(_)
                    | TypedInstruction::FillAndStrokeEvenOdd(_)
                    | TypedInstruction::CloseFillAndStrokeNonZero(_)
                    | TypedInstruction::CloseFillAndStrokeEvenOdd(_)
                    | TypedInstruction::Shading(_)
                    | TypedInstruction::XObject(_)
                    | TypedInstruction::InlineImage(_) => {
                        let in_artifact = artifact_depth > 0;
                        let active_mcid = if in_artifact {
                            None
                        } else {
                            mcid_stack.last().copied()
                        };
                        if !in_artifact && active_mcid.is_none() {
                            untagged_artifact_ops += 1;
                            page_untagged_art += 1;
                        } else if let Some(m) = active_mcid {
                            drawn_mcids.insert(m);
                        }
                    }
                    _ => {}
                }
            }

            if page_untagged_text > 0 || page_untagged_art > 0 {
                untagged_content_pages.push(page_no);
                untagged_page_counts.push((page_no, page_untagged_text, page_untagged_art));
            }
            for mcid in drawn_mcids {
                if !walked.mcid_refs.contains(&(page_index, mcid)) {
                    orphan_mcid_count += 1;
                    orphans.push((page_no, mcid));
                }
            }

            if let Some(annots) = page.raw().get::<Array<'_>>(b"Annots") {
                for m in annots.raw_iter() {
                    let id = m.as_obj_ref().map(ObjectIdentifier::from);
                    let Some(Object::Dict(d)) = self.get(m) else {
                        continue;
                    };
                    let subtype = name(&d, b"Subtype").unwrap_or_default();
                    match subtype.as_str() {
                        "Link" => {
                            links_total += 1;
                            if text(&d, b"Contents").is_none() {
                                links_missing_desc += 1;
                                link_missing_desc_inst.push(CheckInstance {
                                    page: page_no,
                                    label: id.map(id_str).unwrap_or_else(|| "Link".into()),
                                    detail: Some("Missing description".into()),
                                    bbox: None,
                                    elem_ref: id.map(id_str),
                                });
                            }
                            if id.is_none_or(|id| !walked.linked_objs.contains(&id)) {
                                links_unlinked += 1;
                                link_unlinked_inst.push(CheckInstance {
                                    page: page_no,
                                    label: id.map(id_str).unwrap_or_else(|| "Link".into()),
                                    detail: Some("Not in the structure tree".into()),
                                    bbox: None,
                                    elem_ref: id.map(id_str),
                                });
                            }
                        }
                        "Widget" => {
                            forms_total += 1;
                            if !widget_has_tu(&d) {
                                forms_missing_tu += 1;
                                form_missing_tu_inst.push(CheckInstance {
                                    page: page_no,
                                    label: id.map(id_str).unwrap_or_else(|| "Form field".into()),
                                    detail: Some("Missing /TU tooltip".into()),
                                    bbox: None,
                                    elem_ref: id.map(id_str),
                                });
                            }
                            if id.is_none_or(|id| !walked.linked_objs.contains(&id)) {
                                forms_unlinked += 1;
                                form_unlinked_inst.push(CheckInstance {
                                    page: page_no,
                                    label: id.map(id_str).unwrap_or_else(|| "Form field".into()),
                                    detail: Some("Not in the structure tree".into()),
                                    bbox: None,
                                    elem_ref: id.map(id_str),
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        let bad_tab_instances: Vec<CheckInstance> = pages_bad_tabs
            .iter()
            .map(|&p| CheckInstance {
                page: p,
                label: format!("Page {p}"),
                detail: Some("Tabs is not set to S".into()),
                bbox: None,
                elem_ref: None,
            })
            .collect();
        let untagged_text_instances: Vec<CheckInstance> = untagged_page_counts
            .iter()
            .filter(|(_, t, _)| *t > 0)
            .map(|&(p, t, _)| CheckInstance {
                page: p,
                label: format!("Page {p}"),
                detail: Some(format!("{t} untagged text runs")),
                bbox: None,
                elem_ref: None,
            })
            .collect();
        let untagged_art_instances: Vec<CheckInstance> = untagged_page_counts
            .iter()
            .filter(|(_, _, a)| *a > 0)
            .map(|&(p, _, a)| CheckInstance {
                page: p,
                label: format!("Page {p}"),
                detail: Some(format!("{a} untagged graphics")),
                bbox: None,
                elem_ref: None,
            })
            .collect();
        let orphan_instances: Vec<CheckInstance> = orphans
            .iter()
            .map(|&(p, m)| CheckInstance {
                page: p,
                label: format!("Page {p}"),
                detail: Some(format!("MCID {m} is not referenced by the structure tree")),
                bbox: None,
                elem_ref: None,
            })
            .collect();
        let heading_instances: Vec<CheckInstance> = walked
            .headings
            .iter()
            .filter(|h| h.skipped_from.is_some())
            .map(|h| CheckInstance {
                page: h.page,
                label: format!("H{}", h.level),
                detail: Some(format!("Skipped from H{}", h.skipped_from.unwrap_or(0))),
                bbox: None,
                elem_ref: None,
            })
            .collect();
        let figure_instances: Vec<CheckInstance> = walked
            .figures_missing_alt
            .iter()
            .map(|f| CheckInstance {
                page: f.page,
                label: f.label.clone(),
                detail: Some("Missing alternate text".into()),
                bbox: f.bbox,
                elem_ref: f.elem_ref.clone(),
            })
            .collect();
        let table_instances: Vec<CheckInstance> = walked
            .table_bad_pages
            .iter()
            .map(|&p| CheckInstance {
                page: p,
                label: format!("Page {p}"),
                detail: Some("Table has no header cell".into()),
                bbox: None,
                elem_ref: None,
            })
            .collect();
        let font_instance = |f: &super::FontInfo, detail: String| CheckInstance {
            page: f.pages.first().copied().unwrap_or(1),
            label: f.name.clone(),
            detail: Some(detail),
            bbox: None,
            elem_ref: f.id.clone(),
        };
        let bad_font_instances: Vec<CheckInstance> = bad_fonts
            .iter()
            .map(|f| {
                font_instance(
                    f,
                    if f.standard {
                        "Standard font is not embedded".into()
                    } else {
                        "Font is not embedded".into()
                    },
                )
            })
            .collect();
        let bad_unicode_instances: Vec<CheckInstance> = bad_unicode
            .iter()
            .map(|f| font_instance(f, "No ToUnicode map".into()))
            .collect();

        let mk = |id: &str,
                  section: CheckSection,
                  title: &str,
                  rule: &str,
                  status: CheckStatus,
                  value: String,
                  auto_fixable: bool,
                  guided_fixable: bool,
                  instances: Vec<CheckInstance>| StandardCheck {
            id: id.to_string(),
            section,
            title: title.to_string(),
            rule: rule.to_string(),
            status,
            value,
            auto_fixable,
            guided_fixable,
            instances,
        };

        let mut checks: Vec<StandardCheck> = Vec::new();

        // Claims: information only, never a pass.
        checks.push(mk(
            "pdfa-claim",
            CheckSection::Claims,
            "PDF/A conformance claim",
            "XMP pdfaid",
            if pdfa.is_some() { CheckStatus::Info } else { CheckStatus::NotApplicable },
            pdfa.clone().unwrap_or_else(|| "Not claimed".into()),
            false,
            false,
            Vec::new(),
        ));
        checks.push(mk(
            "pdfua-claim",
            CheckSection::Claims,
            "PDF/UA conformance claim",
            "XMP pdfuaid",
            if pdfua.is_some() {
                CheckStatus::Info
            } else {
                CheckStatus::NotApplicable
            },
            pdfua.clone().unwrap_or_else(|| "Not claimed".into()),
            false,
            false,
            Vec::new(),
        ));

        // Document and metadata.
        checks.push(mk(
            "tagged",
            CheckSection::DocumentMetadata,
            "Document is marked as tagged",
            "PDF/UA-1 7.1",
            if tagged_marked {
                CheckStatus::Pass
            } else {
                CheckStatus::Fail
            },
            if tagged_marked {
                "Marked".into()
            } else {
                "Not marked".into()
            },
            true,
            false,
            Vec::new(),
        ));
        checks.push(mk(
            "structure-tree",
            CheckSection::DocumentMetadata,
            "Structure tree is present",
            "PDF/UA-1 7.1",
            if has_struct_tree {
                CheckStatus::Pass
            } else {
                CheckStatus::Fail
            },
            if has_struct_tree {
                "Present".into()
            } else {
                "Missing".into()
            },
            true,
            false,
            Vec::new(),
        ));
        checks.push(mk(
            "display-title",
            CheckSection::DocumentMetadata,
            "Document title is shown in viewers",
            "PDF/UA-1 7.1",
            if display_doc_title {
                CheckStatus::Pass
            } else {
                CheckStatus::Fail
            },
            if display_doc_title {
                "Shown".into()
            } else {
                "File name is shown".into()
            },
            true,
            false,
            Vec::new(),
        ));
        checks.push(mk(
            "document-title",
            CheckSection::DocumentMetadata,
            "Document title is set",
            "PDF/UA-1 7.1",
            if doc_title.is_some() {
                CheckStatus::Pass
            } else {
                CheckStatus::Fail
            },
            doc_title.clone().unwrap_or_else(|| "Missing".into()),
            false,
            true,
            Vec::new(),
        ));
        let lang_ok = catalog_lang.is_some()
            || (walked.lang_elems > 0 && walked.lang_covered == walked.lang_elems);
        let lang_status = if lang_ok {
            CheckStatus::Pass
        } else if walked.lang_covered > 0 {
            CheckStatus::Warn
        } else {
            CheckStatus::Fail
        };
        checks.push(mk(
            "document-language",
            CheckSection::DocumentMetadata,
            "Document language is set",
            "PDF/UA-1 7.2",
            lang_status,
            catalog_lang
                .clone()
                .unwrap_or_else(|| format!("{lang_coverage_pct}% of structure elements")),
            false,
            true,
            Vec::new(),
        ));
        let oi_status = if output_intent.is_some() {
            CheckStatus::Pass
        } else if pdfa.is_some() {
            CheckStatus::Fail
        } else {
            CheckStatus::NotApplicable
        };
        checks.push(mk(
            "output-intent",
            CheckSection::DocumentMetadata,
            "Output intent is present",
            "PDF/A-2 6.2.3",
            oi_status,
            output_intent.clone().unwrap_or_else(|| "None".into()),
            false,
            false,
            Vec::new(),
        ));
        let xmp_ok = xmp_present && xmp_title.is_some();
        checks.push(mk(
            "xmp-metadata",
            CheckSection::DocumentMetadata,
            "XMP metadata carries the title",
            "PDF/UA-1 7.1",
            if xmp_ok {
                CheckStatus::Pass
            } else {
                CheckStatus::Fail
            },
            if xmp_ok {
                "Present".into()
            } else if xmp_present {
                "No title".into()
            } else {
                "Missing".into()
            },
            true,
            false,
            Vec::new(),
        ));
        checks.push(mk(
            "accessibility-permissions",
            CheckSection::DocumentMetadata,
            "Permissions allow accessibility",
            "PDF/UA-1 7.16",
            if accessibility_permitted {
                CheckStatus::Pass
            } else {
                CheckStatus::Fail
            },
            if accessibility_permitted {
                "Allowed".into()
            } else {
                "Blocked".into()
            },
            false,
            false,
            Vec::new(),
        ));

        // Fonts and text.
        checks.push(mk(
            "fonts-embedded",
            CheckSection::FontsText,
            "Fonts are embedded",
            "PDF/UA-1 7.21.4.1",
            if unembedded_fonts == 0 { CheckStatus::Pass } else { CheckStatus::Fail },
            if unembedded_fonts == 0 { "All embedded".into() } else { format!("{unembedded_fonts} not embedded") },
            false,
            false,
            bad_font_instances,
        ));
        checks.push(mk(
            "fonts-tounicode",
            CheckSection::FontsText,
            "Text has Unicode mappings",
            "PDF/UA-1 7.21.7",
            if missing_tounicode_fonts == 0 {
                CheckStatus::Pass
            } else {
                CheckStatus::Fail
            },
            if missing_tounicode_fonts == 0 {
                "All mapped".into()
            } else {
                format!("{missing_tounicode_fonts} without ToUnicode")
            },
            false,
            false,
            bad_unicode_instances,
        ));

        // Structure.
        checks.push(mk(
            "page-tab-order",
            CheckSection::Structure,
            "Pages use structure tab order",
            "PDF/UA-1 7.18.3",
            if pages_bad_tabs.is_empty() {
                CheckStatus::Pass
            } else {
                CheckStatus::Fail
            },
            if pages_bad_tabs.is_empty() {
                "All pages".into()
            } else {
                format!("{} pages", pages_bad_tabs.len())
            },
            true,
            false,
            bad_tab_instances,
        ));
        checks.push(mk(
            "content-tagged",
            CheckSection::Structure,
            "Text is tagged or marked as an artifact",
            "PDF/UA-1 7.1",
            if untagged_text_runs == 0 {
                CheckStatus::Pass
            } else {
                CheckStatus::Fail
            },
            format!("{untagged_text_runs} untagged text runs"),
            true,
            false,
            untagged_text_instances,
        ));
        checks.push(mk(
            "content-artifacts",
            CheckSection::Structure,
            "Graphics are tagged or marked as artifacts",
            "PDF/UA-1 7.1",
            if untagged_artifact_ops == 0 { CheckStatus::Pass } else { CheckStatus::Fail },
            format!("{untagged_artifact_ops} untagged graphics"),
            true,
            false,
            untagged_art_instances,
        ));
        let heading_status = if walked.skipped_heading_count > 0 {
            CheckStatus::Fail
        } else if walked.headings.is_empty() {
            CheckStatus::NotApplicable
        } else {
            CheckStatus::Pass
        };
        checks.push(mk(
            "headings",
            CheckSection::Structure,
            "Heading levels are not skipped",
            "PDF/UA-1 7.4.2",
            heading_status,
            if walked.skipped_heading_count > 0 {
                format!("{} skipped", walked.skipped_heading_count)
            } else {
                format!("{} headings", walked.headings.len())
            },
            true,
            false,
            heading_instances,
        ));
        let figure_status = if !walked.figures_missing_alt.is_empty() {
            CheckStatus::Fail
        } else if walked.figures_total == 0 {
            CheckStatus::NotApplicable
        } else {
            CheckStatus::Pass
        };
        checks.push(mk(
            "figures-alt",
            CheckSection::Structure,
            "Figures have alternate text",
            "PDF/UA-1 7.3",
            figure_status,
            if walked.figures_missing_alt.is_empty() {
                format!("{} figures", walked.figures_total)
            } else {
                format!(
                    "{} of {} figures missing alt",
                    walked.figures_missing_alt.len(),
                    walked.figures_total
                )
            },
            false,
            true,
            figure_instances,
        ));
        let table_status = if walked.tables_total == 0 {
            CheckStatus::NotApplicable
        } else if walked.tables_without_th > 0 {
            CheckStatus::Fail
        } else {
            CheckStatus::Pass
        };
        checks.push(mk(
            "tables-headers",
            CheckSection::Structure,
            "Tables have header cells",
            "PDF/UA-1 7.5",
            table_status,
            if walked.tables_total == 0 {
                "No tables".into()
            } else {
                format!(
                    "{} of {} tables without TH",
                    walked.tables_without_th, walked.tables_total
                )
            },
            false,
            false,
            table_instances,
        ));
        checks.push(mk(
            "lists",
            CheckSection::Structure,
            "Lists use list structure",
            "PDF/UA-1 7.6",
            if walked.lists_total == 0 {
                CheckStatus::NotApplicable
            } else {
                CheckStatus::Pass
            },
            format!("{} list nodes", walked.lists_total),
            false,
            false,
            Vec::new(),
        ));
        checks.push(mk(
            "parent-tree",
            CheckSection::Structure,
            "Marked content matches the structure tree",
            "PDF/UA-1 7.1",
            if orphan_mcid_count == 0 {
                CheckStatus::Pass
            } else {
                CheckStatus::Fail
            },
            if orphan_mcid_count == 0 {
                "No orphans".into()
            } else {
                format!("{orphan_mcid_count} orphan MCIDs")
            },
            true,
            false,
            orphan_instances,
        ));
        let link_desc_status = if links_total == 0 {
            CheckStatus::NotApplicable
        } else if links_missing_desc > 0 {
            CheckStatus::Fail
        } else {
            CheckStatus::Pass
        };
        checks.push(mk(
            "links-description",
            CheckSection::Structure,
            "Links have a description",
            "PDF/UA-1 7.18.5",
            link_desc_status,
            if links_total == 0 {
                "No links".into()
            } else {
                format!(
                    "{} of {} links missing descriptions",
                    links_missing_desc, links_total
                )
            },
            false,
            false,
            link_missing_desc_inst,
        ));
        let link_struct_status = if links_total == 0 {
            CheckStatus::NotApplicable
        } else if links_unlinked > 0 {
            CheckStatus::Fail
        } else {
            CheckStatus::Pass
        };
        checks.push(mk(
            "links-structure",
            CheckSection::Structure,
            "Links are in the structure tree",
            "PDF/UA-1 7.18.5",
            link_struct_status,
            if links_total == 0 {
                "No links".into()
            } else {
                format!(
                    "{} of {} links not in structure",
                    links_unlinked, links_total
                )
            },
            true,
            false,
            link_unlinked_inst,
        ));
        let form_tu_status = if forms_total == 0 {
            CheckStatus::NotApplicable
        } else if forms_missing_tu > 0 {
            CheckStatus::Fail
        } else {
            CheckStatus::Pass
        };
        checks.push(mk(
            "forms-tooltip",
            CheckSection::Structure,
            "Form fields have a tooltip",
            "PDF/UA-1 7.18.4",
            form_tu_status,
            if forms_total == 0 {
                "No form fields".into()
            } else {
                format!(
                    "{} of {} fields missing tooltips",
                    forms_missing_tu, forms_total
                )
            },
            false,
            false,
            form_missing_tu_inst,
        ));
        let form_struct_status = if forms_total == 0 {
            CheckStatus::NotApplicable
        } else if forms_unlinked > 0 {
            CheckStatus::Fail
        } else {
            CheckStatus::Pass
        };
        checks.push(mk(
            "forms-structure",
            CheckSection::Structure,
            "Form fields are in the structure tree",
            "PDF/UA-1 7.18.4",
            form_struct_status,
            if forms_total == 0 {
                "No form fields".into()
            } else {
                format!(
                    "{} of {} fields not in structure",
                    forms_unlinked, forms_total
                )
            },
            true,
            false,
            form_unlinked_inst,
        ));

        // Needs a person: always review, never a pass.
        checks.push(mk(
            "review-reading-order",
            CheckSection::NeedsPerson,
            "Reading order matches the visual order",
            "",
            CheckStatus::Review,
            "Review".into(),
            false,
            false,
            Vec::new(),
        ));
        checks.push(mk(
            "review-alt-text",
            CheckSection::NeedsPerson,
            "Alternate text describes the content",
            "",
            CheckStatus::Review,
            "Review".into(),
            false,
            false,
            Vec::new(),
        ));
        checks.push(mk(
            "review-headings",
            CheckSection::NeedsPerson,
            "Heading text and hierarchy make sense",
            "",
            CheckStatus::Review,
            "Review".into(),
            false,
            false,
            Vec::new(),
        ));
        checks.push(mk(
            "review-tables",
            CheckSection::NeedsPerson,
            "Tables read correctly",
            "",
            CheckStatus::Review,
            "Review".into(),
            false,
            false,
            Vec::new(),
        ));
        checks.push(mk(
            "review-links-forms",
            CheckSection::NeedsPerson,
            "Link text and form labels are meaningful",
            "",
            CheckStatus::Review,
            "Review".into(),
            false,
            false,
            Vec::new(),
        ));
        checks.push(mk(
            "review-language-title",
            CheckSection::NeedsPerson,
            "Language and title are accurate",
            "",
            CheckStatus::Review,
            "Review".into(),
            false,
            false,
            Vec::new(),
        ));

        let mut pass_count = 0usize;
        let mut fail_count = 0usize;
        let mut warn_count = 0usize;
        let mut review_count = 0usize;
        for c in &checks {
            match c.status {
                CheckStatus::Pass => pass_count += 1,
                CheckStatus::Fail => fail_count += 1,
                CheckStatus::Warn => warn_count += 1,
                CheckStatus::Review => review_count += 1,
                CheckStatus::Info | CheckStatus::NotApplicable => {}
            }
        }

        #[cfg(not(target_arch = "wasm32"))]
        let elapsed_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
        #[cfg(target_arch = "wasm32")]
        let elapsed_ms = 0u64;

        Ok(Some(StandardsReport {
            schema: "reader.standards/1".to_string(),
            claims: StandardsClaims {
                pdfa,
                pdfua,
                pdf_version,
                xmp_present,
            },
            checks,
            pass_count,
            fail_count,
            warn_count,
            review_count,
            tagged_marked,
            has_struct_tree,
            display_doc_title,
            doc_title,
            catalog_lang,
            lang_coverage_pct,
            output_intent,
            accessibility_permitted,
            unembedded_fonts,
            missing_tounicode_fonts,
            pages_bad_tabs,
            untagged_content_pages,
            untagged_text_runs,
            untagged_artifact_ops,
            orphan_mcid_count,
            role_counts: walked.role_counts,
            headings: walked.headings,
            skipped_heading_count: walked.skipped_heading_count,
            figures_total: walked.figures_total,
            figures_missing_alt: walked.figures_missing_alt,
            tables_total: walked.tables_total,
            tables_without_th: walked.tables_without_th,
            lists_total: walked.lists_total,
            links_total,
            links_missing_desc,
            links_unlinked,
            forms_total,
            forms_missing_tu,
            forms_unlinked,
            elapsed_ms,
        }))
    }
}
