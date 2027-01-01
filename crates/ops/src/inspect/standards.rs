//! Standards conformance claims and accessibility checks.
//!
//! One pass over the catalog, the structure tree, the parent tree, the fonts and each page's
//! content stream (including Form XObjects). Nothing is fixed here: the report says what was
//! measured and what a person still has to review.

use super::{Inspector, id_str, name, text};
use crate::util::{decode_text, decode_text_raw, r2};
use hayro_interpret::hayro_syntax::content::TypedIter;
use hayro_interpret::hayro_syntax::content::ops::TypedInstruction;
use hayro_interpret::hayro_syntax::object::{
    Array, Dict, MaybeRef, Name, Object, ObjectIdentifier, Rect, Stream, String as PdfString,
};
use hayro_interpret::hayro_syntax::page::Resources;
use hayro_interpret::hayro_syntax::xref::XRef;
use hayro_interpret::hayro_syntax::{Pdf, PdfVersion};
use reader_core::CancelToken;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

const MAX_ELEMENTS: usize = 1_000_000;
const MAX_DEPTH: usize = 64;
const MAX_FORM_DEPTH: usize = 16;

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
    /// 1-based page number (0 when unknown).
    pub page: usize,
    /// 0-based ordinal among all figures on `page` (matching `FigureFix.index` and `collect_figures`).
    pub index: usize,
    /// 1-based ordinal among all figures on `page` (for display and CLI `--alt PAGE:INDEX`).
    pub display_index: usize,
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
    pub modify_permitted: bool,
    pub signed: bool,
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
    lang: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum ContentStream {
    Page(usize),
    Form(ObjectIdentifier),
}

/// One MCID can contain several text runs with different marked-content languages.
/// Graphics alone need no language. A Link can label several annotations with its text.
struct ContentItem {
    lang: bool,
    link: Option<ObjectIdentifier>,
    text_covered: Option<bool>,
}

enum ParentTreeEntry {
    Array(Vec<Option<ObjectIdentifier>>),
    Elem(ObjectIdentifier),
}

#[derive(Default)]
struct Walked {
    role_counts: BTreeMap<String, usize>,
    headings: Vec<HeadingInfo>,
    skipped_heading_count: usize,
    has_generic_h: bool,
    has_numbered_h: bool,
    figures_total: usize,
    figures_missing_alt: Vec<FigureMissingAlt>,
    tables_total: usize,
    tables_without_th: usize,
    table_bad_pages: Vec<usize>,
    lists_total: usize,
    list_issues: Vec<CheckInstance>,
    mcid_refs: HashMap<(ContentStream, i32), ContentItem>,
    mcid_owners: HashMap<(usize, i32), HashSet<ObjectIdentifier>>,
    stm_mcid_owners: HashMap<(ObjectIdentifier, i32), HashSet<ObjectIdentifier>>,
    heading_mcids: HashMap<(usize, i32), Vec<usize>>,
    linked_objs: HashSet<ObjectIdentifier>,
    objr_owners: HashMap<ObjectIdentifier, HashSet<ObjectIdentifier>>,
    link_alt_objs: HashSet<ObjectIdentifier>,
    link_owners: HashMap<ObjectIdentifier, ObjectIdentifier>,
    form_alt_objs: HashSet<ObjectIdentifier>,
    lang_elems: usize,
    lang_covered: usize,
    cancelled: bool,
}

struct ElemFrame {
    id: Option<ObjectIdentifier>,
    role: String,
    has_alt: bool,
    has_nonempty_alt: bool,
    own_lang: bool,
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
    elem_stack: Vec<ElemFrame>,
    heading_stack: Vec<usize>,
    page_figure_counts: HashMap<usize, usize>,
}

impl<'a, 'p> Walker<'a, 'p> {
    fn check_cancel_or_limit(&mut self, cancel: &CancelToken) -> bool {
        self.nodes += 1;
        if self.nodes.is_multiple_of(1024) && cancel.is_cancelled() {
            self.out.cancelled = true;
            return true;
        }
        self.out.cancelled || self.nodes > MAX_ELEMENTS
    }

    fn current_elem_id(&self) -> Option<ObjectIdentifier> {
        self.elem_stack.last().and_then(|f| f.id)
    }

    fn enclosing_link(&self) -> Option<ObjectIdentifier> {
        self.elem_stack.iter().rev().find(|f| f.role == "Link")
            .or_else(|| self.elem_stack.iter().rev().find(|f| f.role == "Reference"))?.id
    }

    fn record_mcid(&mut self, stream: ContentStream, m: i32, lang: bool) {
        let item = ContentItem { lang, link: self.enclosing_link(), text_covered: None };
        self.out.mcid_refs.insert((stream, m), item);
    }

    fn record_page_mcid(&mut self, pg: usize, m: i32, lang: bool) {
        self.record_mcid(ContentStream::Page(pg), m, lang);
        if let Some(eid) = self.current_elem_id() {
            self.out.mcid_owners.entry((pg, m)).or_default().insert(eid);
        }
        if !self.heading_stack.is_empty() {
            let list = self.out.heading_mcids.entry((pg, m)).or_default();
            for &h_idx in &self.heading_stack {
                if !list.contains(&h_idx) {
                    list.push(h_idx);
                }
            }
        }
    }

    fn walk_maybe(
        &mut self,
        m: MaybeRef<Object<'a>>,
        known_id: Option<ObjectIdentifier>,
        page: Option<usize>,
        lang: bool,
        depth: usize,
        cancel: &CancelToken,
    ) {
        if self.out.cancelled || depth > MAX_DEPTH || self.nodes > MAX_ELEMENTS {
            return;
        }
        match m {
            MaybeRef::Ref(r) => {
                let id = ObjectIdentifier::from(r);
                if !self.seen.insert(id) {
                    return;
                }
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
        if depth > MAX_DEPTH || self.check_cancel_or_limit(cancel) {
            return;
        }
        match k {
            Object::Number(n) => {
                if let Some(pg) = page {
                    self.record_page_mcid(pg, n.as_i64() as i32, lang);
                }
            }
            Object::Dict(d) => {
                let typ = d.get::<Name<'_>>(b"Type").map(|n| n.as_ref().to_vec());
                let is_mcr = typ.as_deref() == Some(b"MCR")
                    || (d.get::<Name<'_>>(b"S").is_none() && d.get::<i32>(b"MCID").is_some());
                let is_objr = typ.as_deref() == Some(b"OBJR")
                    || (d.get::<Name<'_>>(b"S").is_none() && d.get_ref(b"Obj").is_some());
                if is_mcr {
                    if let Some(m) = d.get::<i32>(b"MCID") {
                        if let Some(stm_ref) = d.get_ref(b"Stm") {
                            let stm_id = ObjectIdentifier::from(stm_ref);
                            self.record_mcid(ContentStream::Form(stm_id), m, lang);
                            if let Some(eid) = self.current_elem_id() {
                                self.out
                                    .stm_mcid_owners
                                    .entry((stm_id, m))
                                    .or_default()
                                    .insert(eid);
                            }
                        } else {
                            let pg = d
                                .get_ref(b"Pg")
                                .and_then(|r| self.pages.get(&ObjectIdentifier::from(r)).copied())
                                .or(page);
                            if let Some(pg) = pg {
                                self.record_page_mcid(pg, m, lang);
                            }
                        }
                    }
                    return;
                }
                if is_objr {
                    let obj_id = d
                        .get_ref(b"Obj")
                        .map(ObjectIdentifier::from)
                        .or_else(|| d.get::<Dict<'_>>(b"Obj").and_then(|od| od.obj_id()));
                    if let Some(oid) = obj_id {
                        self.out.linked_objs.insert(oid);
                        if let Some(link) = self.enclosing_link() {
                            self.out.link_owners.insert(oid, link);
                        }
                        // Annotation descriptions and form labels are text too (UA-1 7.2).
                        if let Some(obj) = d.get::<Dict<'_>>(b"Obj")
                            && (text(&obj, b"Contents").is_some() || text(&obj, b"TU").is_some())
                        {
                            self.out.lang_elems += 1;
                            self.out.lang_covered += usize::from(self.elem_stack.last().is_some_and(|f| f.own_lang));
                        }
                        if let Some(eid) = self.current_elem_id() {
                            self.out.objr_owners.entry(oid).or_default().insert(eid);
                        }
                        if self
                            .elem_stack
                            .iter()
                            .rev()
                            .any(|f| f.role == "Link" && f.has_alt)
                        {
                            self.out.link_alt_objs.insert(oid);
                        }
                        if self
                            .elem_stack
                            .iter()
                            .rev()
                            .find(|f| f.role == "Form")
                            .is_some_and(|f| f.has_nonempty_alt)
                        {
                            self.out.form_alt_objs.insert(oid);
                        }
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
                    if self.out.cancelled || self.nodes > MAX_ELEMENTS {
                        break;
                    }
                    self.walk_maybe(m, None, page, lang, depth + 1, cancel);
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
        if depth > MAX_DEPTH || self.check_cancel_or_limit(cancel) {
            return;
        }
        let elem_id = known_id.or_else(|| elem.obj_id());
        if known_id.is_none()
            && let Some(id) = elem_id
            && !self.seen.insert(id)
        {
            return;
        }

        let page = elem
            .get_ref(b"Pg")
            .and_then(|r| self.pages.get(&ObjectIdentifier::from(r)).copied())
            .or(inherited_page)
            .or_else(|| {
                elem.get_raw::<Object<'a>>(b"K").and_then(|k| {
                    let mut seen = HashSet::new();
                    first_descendant_page(self.xref, self.pages, k, &mut seen, 0)
                })
            });
        let pg_no = page.map(|p| p + 1).unwrap_or(0);
        let elem_lang_ok = lang_tag(&elem)
            .is_some_and(|l| validate_rfc3066(&l));
        let lang = inherited_lang || elem_lang_ok;

        let role_bytes = elem
            .get::<Name<'_>>(b"S")
            .map(|n| standard_role(self.roles.as_ref(), n.as_ref()))
            .unwrap_or_default();
        let role = String::from_utf8_lossy(&role_bytes).into_owned();
        if !role.is_empty() {
            *self.out.role_counts.entry(role.clone()).or_insert(0) += 1;
        }
        let role_s = role.as_str();

        let has_nonempty_alt = text(&elem, b"Alt").is_some_and(|t| !t.trim().is_empty());
        let has_alt = has_nonempty_alt
            || text(&elem, b"ActualText").is_some_and(|t| !t.trim().is_empty());
        if has_alt || text(&elem, b"E").is_some_and(|t| !t.trim().is_empty()) {
            self.out.lang_elems += 1;
            self.out.lang_covered += usize::from(lang);
        }

        let parent_role = self.elem_stack.last().map(|f| f.role.as_str());

        // List structure checks (PDF/UA-1 7.6 / ISO 32000-1 14.8.4.3).
        if role_s == "L" || role_s == "LI" {
            self.out.lists_total += 1;
        }
        if role_s == "LI" && parent_role != Some("L") {
            self.out.list_issues.push(CheckInstance {
                page: pg_no,
                label: "LI".into(),
                detail: Some("LI is not a direct child of L".into()),
                bbox: None,
                elem_ref: elem_id.map(id_str),
            });
        }
        if parent_role == Some("L") && !matches!(role_s, "LI" | "L" | "Caption") {
            self.out.list_issues.push(CheckInstance {
                page: pg_no,
                label: role.clone(),
                detail: Some(format!("<{role_s}> is not a valid direct child of <L>")),
                bbox: None,
                elem_ref: elem_id.map(id_str),
            });
        }
        if role_s == "LBody" && parent_role != Some("LI") {
            self.out.list_issues.push(CheckInstance {
                page: pg_no,
                label: role.clone(),
                detail: Some("<LBody> is not a direct child of <LI>".into()),
                bbox: None,
                elem_ref: elem_id.map(id_str),
            });
        }

        // Heading checks (PDF/UA-1 7.4.2 & 7.4.4).
        let mut pushed_heading = false;
        if role_s == "H" {
            self.out.has_generic_h = true;
            let text_value = heading_text(&elem).unwrap_or_default();
            let h_idx = self.out.headings.len();
            self.out.headings.push(HeadingInfo {
                level: 1,
                page: pg_no,
                text: text_value,
                skipped_from: None,
            });
            self.heading_stack.push(h_idx);
            pushed_heading = true;
        } else if let Some(level) = numbered_heading_level(role_s) {
            self.out.has_numbered_h = true;
            let text_value = heading_text(&elem).unwrap_or_default();
            let skipped_from = match self.prev_heading {
                Some(prev) if level > prev.saturating_add(1) => {
                    self.out.skipped_heading_count += 1;
                    Some(prev)
                }
                None if level > 1 => {
                    self.out.skipped_heading_count += 1;
                    Some(0)
                }
                _ => None,
            };
            self.prev_heading = Some(level);
            let h_idx = self.out.headings.len();
            self.out.headings.push(HeadingInfo {
                level,
                page: pg_no,
                text: text_value,
                skipped_from,
            });
            self.heading_stack.push(h_idx);
            pushed_heading = true;
        }

        if role_s == "Figure" {
            self.out.figures_total += 1;
            let count = self.page_figure_counts.entry(pg_no).or_insert(0);
            let ord = *count;
            *count += 1;
            let display_index = ord + 1;
            // PDF/UA-1 7.3 / PDF/UA-2 8.2.5.28.2: Figure requires non-empty /Alt or a present
            // /ActualText string (even empty, e.g. /ActualText ()).
            let figure_has_desc =
                has_nonempty_alt || elem.get::<PdfString<'_>>(b"ActualText").is_some();
            if !figure_has_desc {
                self.out.figures_missing_alt.push(FigureMissingAlt {
                    page: pg_no,
                    index: ord,
                    display_index,
                    bbox: layout_bbox(&elem),
                    elem_ref: elem_id.map(id_str),
                    label: format!("Page {pg_no}, figure {display_index}"),
                });
            }
        }

        if role_s == "Table" {
            self.out.tables_total += 1;
            self.table_stack.push((page, false));
        }
        if role_s == "TH"
            && let Some(table) = self.table_stack.last_mut()
        {
            table.1 = true;
        }

        self.elem_stack.push(ElemFrame {
            id: elem_id,
            role,
            has_alt,
            has_nonempty_alt,
            own_lang: elem_lang_ok,
        });

        if let Some(child) = elem.get_raw::<Object<'a>>(b"K") {
            self.walk_maybe(child, None, page, lang, depth + 1, cancel);
        }

        let popped = self.elem_stack.pop();
        if pushed_heading {
            self.heading_stack.pop();
        }

        if popped.as_ref().is_some_and(|f| f.role == "Table")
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
    catalog_lang_valid: bool,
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
    let root_lang = catalog_lang_valid
        || lang_tag(&tree).is_some_and(|l| validate_rfc3066(&l));
    let mut walker = Walker {
        xref,
        pages: page_ids,
        roles,
        out: Walked::default(),
        seen: HashSet::new(),
        nodes: 0,
        prev_heading: None,
        table_stack: Vec::new(),
        elem_stack: Vec::new(),
        heading_stack: Vec::new(),
        page_figure_counts: HashMap::new(),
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

fn first_descendant_page<'a>(
    xref: &'a XRef,
    pages: &HashMap<ObjectIdentifier, usize>,
    m: MaybeRef<Object<'a>>,
    seen: &mut HashSet<ObjectIdentifier>,
    depth: usize,
) -> Option<usize> {
    if depth > 16 {
        return None;
    }
    let obj = match m {
        MaybeRef::Ref(r) => {
            let id = ObjectIdentifier::from(r);
            if !seen.insert(id) {
                return None;
            }
            xref.get::<Object<'a>>(id)?
        }
        MaybeRef::NotRef(o) => o,
    };
    match obj {
        Object::Dict(d) => {
            if let Some(r) = d.get_ref(b"Pg")
                && let Some(&p) = pages.get(&ObjectIdentifier::from(r))
            {
                return Some(p);
            }
            if let Some(k) = d.get_raw::<Object<'a>>(b"K") {
                return first_descendant_page(xref, pages, k, seen, depth + 1);
            }
            None
        }
        Object::Array(a) => {
            for item in a.raw_iter().take(64) {
                if let Some(p) = first_descendant_page(xref, pages, item, seen, depth + 1) {
                    return Some(p);
                }
            }
            None
        }
        _ => None,
    }
}

struct ParentTreeWalk<'a> {
    xref: &'a XRef,
    seen: HashSet<ObjectIdentifier>,
    steps: usize,
    cancelled: bool,
    cancel: &'a CancelToken,
    out: HashMap<i64, ParentTreeEntry>,
}

/// Returns `Ok(None)` when `/ParentTree` is absent, `Ok(Some(map))` when parsed, and `Err(())`
/// when cancelled.
fn parse_parent_tree(
    xref: &XRef,
    tree: &Dict<'_>,
    cancel: &CancelToken,
) -> Result<Option<HashMap<i64, ParentTreeEntry>>, ()> {
    let Some(pt) = tree.get::<Dict<'_>>(b"ParentTree") else {
        return Ok(None);
    };
    let mut w = ParentTreeWalk {
        xref,
        seen: HashSet::new(),
        steps: 0,
        cancelled: false,
        cancel,
        out: HashMap::new(),
    };
    read_parent_tree_node(&mut w, &pt, 0);
    if w.cancelled {
        Err(())
    } else {
        Ok(Some(w.out))
    }
}

fn read_parent_tree_node(w: &mut ParentTreeWalk<'_>, node: &Dict<'_>, depth: usize) {
    if w.cancelled || depth > 32 || w.steps >= MAX_ELEMENTS {
        return;
    }
    w.steps += 1;
    if w.steps.is_multiple_of(1024) && w.cancel.is_cancelled() {
        w.cancelled = true;
        return;
    }
    if let Some(id) = node.obj_id()
        && !w.seen.insert(id)
    {
        return;
    }
    if let Some(nums) = node.get::<Array<'_>>(b"Nums") {
        let mut it = nums.raw_iter();
        while let Some(k) = it.next() {
            let Some(v) = it.next() else { break };
            if w.cancelled || w.steps >= MAX_ELEMENTS {
                break;
            }
            w.steps += 1;
            if w.steps.is_multiple_of(1024) && w.cancel.is_cancelled() {
                w.cancelled = true;
                return;
            }
            let key = match k {
                MaybeRef::NotRef(Object::Number(n)) => n.as_i64(),
                MaybeRef::Ref(r) => match w.xref.get::<Object<'_>>(r.into()) {
                    Some(Object::Number(n)) => n.as_i64(),
                    _ => continue,
                },
                _ => continue,
            };
            match v {
                MaybeRef::Ref(r) => {
                    let rid = ObjectIdentifier::from(r);
                    match w.xref.get::<Object<'_>>(rid) {
                        Some(Object::Array(arr)) => {
                            let parsed = parse_pt_array(&arr, &mut w.steps, &mut w.cancelled, w.cancel);
                            w.out.insert(key, ParentTreeEntry::Array(parsed));
                        }
                        Some(Object::Dict(_)) => {
                            w.out.insert(key, ParentTreeEntry::Elem(rid));
                        }
                        _ => {}
                    }
                }
                MaybeRef::NotRef(Object::Array(arr)) => {
                    let parsed = parse_pt_array(&arr, &mut w.steps, &mut w.cancelled, w.cancel);
                    w.out.insert(key, ParentTreeEntry::Array(parsed));
                }
                MaybeRef::NotRef(Object::Dict(d)) => {
                    if let Some(id) = d.obj_id() {
                        w.out.insert(key, ParentTreeEntry::Elem(id));
                    }
                }
                _ => {}
            }
        }
    }
    if let Some(kids) = node.get::<Array<'_>>(b"Kids") {
        for m in kids.raw_iter() {
            if w.cancelled || w.steps >= MAX_ELEMENTS {
                break;
            }
            match m {
                MaybeRef::Ref(r) => {
                    if let Some(d) = w.xref.get::<Dict<'_>>(r.into()) {
                        read_parent_tree_node(w, &d, depth + 1);
                    }
                }
                MaybeRef::NotRef(Object::Dict(d)) => {
                    read_parent_tree_node(w, &d, depth + 1);
                }
                _ => {}
            }
        }
    }
}

fn parse_pt_array(
    arr: &Array<'_>,
    steps: &mut usize,
    cancelled: &mut bool,
    cancel: &CancelToken,
) -> Vec<Option<ObjectIdentifier>> {
    let budget = MAX_ELEMENTS.saturating_sub(*steps);
    let mut out = Vec::new();
    for item in arr.raw_iter().take(budget) {
        *steps += 1;
        if (*steps).is_multiple_of(1024) && cancel.is_cancelled() {
            *cancelled = true;
            break;
        }
        out.push(match item {
            MaybeRef::Ref(r) => Some(ObjectIdentifier::from(r)),
            MaybeRef::NotRef(Object::Dict(d)) => d.obj_id(),
            _ => None,
        });
    }
    out
}

/// Whether the catalog carries a structurally signed `/Perms /DocMDP` certification dictionary.
fn has_structurally_signed_doc_mdp(cat: &Dict<'_>) -> bool {
    let Some(perms) = cat.get::<Dict<'_>>(b"Perms") else {
        return false;
    };
    let Some(sig) = perms.get::<Dict<'_>>(b"DocMDP") else {
        return false;
    };
    let Some(range) = sig.get::<Array<'_>>(b"ByteRange") else {
        return false;
    };
    let nums: Vec<i64> = range.iter::<i64>().collect();
    if nums.len() != 4 || nums.iter().any(|&v| v < 0) || nums[1] <= 0 || nums[3] <= 0 {
        return false;
    }
    if nums[0].saturating_add(nums[1]) > nums[2] {
        return false;
    }
    sig.get::<PdfString<'_>>(b"Contents")
        .is_some_and(|c| c.as_bytes().iter().any(|&b| b != 0))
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

fn numbered_heading_level(role: &str) -> Option<u8> {
    match role {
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

fn decode_content_string(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFE, 0xFF]) || bytes.starts_with(&[0xFF, 0xFE]) {
        return decode_text(bytes);
    }
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        if (0x20..=0x7E).contains(&b) || b >= 0xA0 {
            out.push(b as char);
        } else if matches!(b, b'\t' | b'\n' | b'\r') {
            out.push(' ');
        }
    }
    out
}

fn append_heading_text(buf: &mut String, piece: &str) {
    if piece.is_empty() {
        return;
    }
    if buf.len() >= 256 {
        return;
    }
    buf.push_str(piece);
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn layout_bbox(elem: &Dict<'_>) -> Option<[f32; 4]> {
    fn from_attr(d: &Dict<'_>) -> Option<[f32; 4]> {
        let bbox = d.get::<Array<'_>>(b"BBox")?;
        let v: Vec<f64> = bbox.iter::<f64>().take(4).collect();
        if v.len() < 4 || v.iter().any(|x| !x.is_finite()) {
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

fn marked_properties<'a>(props: &Dict<'a>, obj: &Object<'a>) -> Option<Dict<'a>> {
    match obj {
        Object::Dict(d) => Some(d.clone()),
        Object::Name(n) => props.get::<Dict<'_>>(n.as_ref()),
        _ => None,
    }
}

// PDF/UA-2 8.2.5.20: annotations for a single Link must agree on the target.
fn structure_target(d: &Dict<'_>) -> Option<ObjectIdentifier> {
    let action = d.get::<Dict<'_>>(b"A");
    let dest = d.get::<Array<'_>>(b"SD")
        .or_else(|| action.as_ref()?.get::<Array<'_>>(b"SD"))
        .or_else(|| d.get::<Array<'_>>(b"Dest"))
        .or_else(|| action.as_ref()?.get::<Array<'_>>(b"D"))?;
    match dest.raw_iter().next()? {
        MaybeRef::Ref(r) => Some(r.into()),
        _ => None,
    }
}

/// Decode a /Lang PDF string without stripping leading/trailing whitespace so malformed
/// padded tags fail RFC 3066 validation.
fn lang_tag(d: &Dict<'_>) -> Option<String> {
    d.get::<PdfString<'_>>(b"Lang")
        .map(|s| decode_text_raw(&s))
        .filter(|s| !s.is_empty())
}

/// ISO 32000-1 14.9.2.2 / PDF/UA-1 7.2 / PDF/UA-2 8.4.4: RFC 3066 language tag syntax
/// (`^[a-zA-Z]{1,8}(-[a-zA-Z0-9]{1,8})*$`). Accessibility repair still enforces stricter BCP 47
/// for user input.
fn validate_rfc3066(tag: &str) -> bool {
    if tag.is_empty() || !tag.is_ascii() {
        return false;
    }
    let mut parts = tag.split('-');
    let Some(primary) = parts.next() else {
        return false;
    };
    if !(1..=8).contains(&primary.len()) || !primary.bytes().all(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    for part in parts {
        if part.is_empty() || part.len() > 8 || !part.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return false;
        }
    }
    true
}

fn widget_has_tu(xref: &XRef, d: &Dict<'_>, id: Option<ObjectIdentifier>) -> bool {
    let mut cur = Some((d.clone(), id));
    let mut seen = HashSet::new();
    for _ in 0..MAX_DEPTH {
        let Some((dict, via)) = cur else { return false };
        if text(&dict, b"TU").is_some() {
            return true;
        }
        if let Some(id) = via
            && !seen.insert(id)
        {
            return false;
        }
        cur = super::xref_dict_entry(xref, &dict, b"Parent");
    }
    false
}

/// ISO 32000-1 Table 165: annotation /F bit 2 (0x02) is the Hidden flag.
fn widget_is_hidden(d: &Dict<'_>) -> bool {
    d.get::<i64>(b"F").is_some_and(|flags| (flags & 0x02) != 0)
}

/// Whether the widget's /Rect lies completely outside the page's /CropBox (falling back to
/// /MediaBox), with no interior overlap.
fn widget_outside_crop_box(d: &Dict<'_>, crop: Rect) -> bool {
    let Some(rect) = d.get::<Array<'_>>(b"Rect") else {
        return false;
    };
    let v: Vec<f64> = rect.iter::<f64>().take(5).collect();
    if v.len() != 4 || v.iter().any(|x| !x.is_finite()) {
        return false;
    }
    let cx0 = crop.x0.min(crop.x1);
    let cy0 = crop.y0.min(crop.y1);
    let cx1 = crop.x0.max(crop.x1);
    let cy1 = crop.y0.max(crop.y1);
    if !cx0.is_finite() || !cy0.is_finite() || !cx1.is_finite() || !cy1.is_finite() {
        return false;
    }
    let wx0 = v[0].min(v[2]);
    let wy0 = v[1].min(v[3]);
    let wx1 = v[0].max(v[2]);
    let wy1 = v[1].max(v[3]);
    cx0 >= cx1 || cy0 >= cy1 || wx1 <= cx0 || wx0 >= cx1 || wy1 <= cy0 || wy0 >= cy1
}

/// Whether the nearest enclosing Form structure element for `eid` (walking /P across non-Form
/// wrappers) carries non-empty /Alt.
fn form_elem_has_alt(xref: &XRef, roles: Option<&Dict<'_>>, eid: ObjectIdentifier) -> bool {
    let mut cur_id = Some(eid);
    let mut seen = HashSet::new();
    for _ in 0..MAX_DEPTH {
        let Some(id) = cur_id else { return false };
        if !seen.insert(id) {
            return false;
        }
        let Some(elem) = xref.get::<Dict<'_>>(id) else {
            return false;
        };
        let is_form = elem
            .get::<Name<'_>>(b"S")
            .is_some_and(|n| standard_role(roles, n.as_ref()).as_slice() == b"Form");
        if is_form {
            return text(&elem, b"Alt").is_some_and(|t| !t.trim().is_empty());
        }
        cur_id = elem.get_ref(b"P").map(ObjectIdentifier::from);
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
    let close = format!("</{key}>");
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
            let open_gt = s[after_name..].find('>')? + after_name;
            if s[after_name..open_gt].trim_end().ends_with('/') {
                from = open_gt + 1;
                continue;
            }
            let open_end = open_gt + 1;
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
        let open_gt = at + open_end_rel;
        if inner[at..open_gt].trim_end().ends_with('/') {
            pos = open_gt + 1;
            continue;
        }
        let open_end = open_gt + 1;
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

struct FormDrawnMcids {
    id: ObjectIdentifier,
    struct_parents: Option<i64>,
    mcids: BTreeSet<i32>,
}

struct StreamScanCtx<'a> {
    page_index: usize,
    items: &'a mut HashMap<(ContentStream, i32), ContentItem>,
    text_links: &'a mut HashSet<ObjectIdentifier>,
    page_untagged_text: usize,
    page_untagged_art: usize,
    drawn_mcids: BTreeSet<i32>,
    form_drawn_mcids: BTreeMap<(u32, i32), FormDrawnMcids>,
    heading_mcids: &'a HashMap<(usize, i32), Vec<usize>>,
    heading_text_bufs: &'a mut HashMap<usize, String>,
    visited_forms: HashSet<(ObjectIdentifier, Option<i32>, bool)>,
    op_count: usize,
    cancelled: bool,
    cancel: &'a CancelToken,
}

#[derive(Clone, Copy)]
struct StreamScope {
    stm_id: Option<ObjectIdentifier>,
    stm_struct_parents: Option<i64>,
    form_depth: usize,
}

fn scan_content_ops<'a>(
    mut ops: TypedIter<'a>,
    resources: &Resources<'a>,
    scope: StreamScope,
    ctx: &mut StreamScanCtx<'_>,
) {
    let props = &resources.properties;
    let mut stack: Vec<Mc> = Vec::new();
    let mut artifact_depth = 0usize;
    let mut mcid_stack: Vec<i32> = Vec::new();

    while let Some(ins) = ops.next() {
        ctx.op_count += 1;
        if ctx.op_count.is_multiple_of(8192) && ctx.cancel.is_cancelled() {
            ctx.cancelled = true;
            return;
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
                    lang: stack.last().is_some_and(|mc| mc.lang),
                });
            }
            TypedInstruction::BeginMarkedContentWithProperties(b) => {
                let artifact = b.0.as_ref() == b"Artifact".as_slice();
                let properties = marked_properties(props, b.1);
                let mcid = properties.as_ref().and_then(|d| d.get::<i32>(b"MCID"));
                let lang = stack.last().is_some_and(|mc| mc.lang)
                    || properties.as_ref().and_then(lang_tag).is_some_and(|l| validate_rfc3066(&l));
                if artifact {
                    artifact_depth += 1;
                }
                if let Some(m) = mcid {
                    mcid_stack.push(m);
                }
                stack.push(Mc { artifact, mcid, lang });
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
            TypedInstruction::ShowText(s) => {
                handle_text_show(
                    artifact_depth > 0,
                    mcid_stack.last().copied(),
                    scope,
                    stack.last().is_some_and(|mc| mc.lang),
                    ctx,
                    || has_glyphs(s.0.as_bytes()),
                    || decode_content_string(s.0.as_bytes()),
                );
            }
            TypedInstruction::NextLineAndShowText(s) => {
                handle_text_show(
                    artifact_depth > 0,
                    mcid_stack.last().copied(),
                    scope,
                    stack.last().is_some_and(|mc| mc.lang),
                    ctx,
                    || has_glyphs(s.0.as_bytes()),
                    || {
                        let mut piece = decode_content_string(s.0.as_bytes());
                        if !piece.is_empty() {
                            piece.insert(0, ' ');
                        }
                        piece
                    },
                );
            }
            TypedInstruction::ShowTextWithParameters(s) => {
                handle_text_show(
                    artifact_depth > 0,
                    mcid_stack.last().copied(),
                    scope,
                    stack.last().is_some_and(|mc| mc.lang),
                    ctx,
                    || has_glyphs(s.2.as_bytes()),
                    || decode_content_string(s.2.as_bytes()),
                );
            }
            TypedInstruction::ShowTexts(arr) => {
                handle_text_show(
                    artifact_depth > 0,
                    mcid_stack.last().copied(),
                    scope,
                    stack.last().is_some_and(|mc| mc.lang),
                    ctx,
                    || arr.0.iter::<Object<'_>>().any(|o| matches!(o, Object::String(s) if has_glyphs(s.as_bytes()))),
                    || {
                        let mut buf = String::new();
                        for item in arr.0.iter::<Object<'_>>() {
                            match item {
                                Object::String(st) => {
                                    buf.push_str(&decode_content_string(st.as_bytes()));
                                }
                                Object::Number(n)
                                    if n.as_f64() < -120.0
                                        && !buf.ends_with(' ')
                                        && !buf.is_empty() =>
                                {
                                    buf.push(' ');
                                }
                                _ => {}
                            }
                        }
                        buf
                    },
                );
            }
            TypedInstruction::XObject(x) => {
                let in_artifact = artifact_depth > 0;
                let active_mcid = if in_artifact {
                    None
                } else {
                    mcid_stack.last().copied()
                };
                if let Some(stream) = resources.get_x_object(x.0)
                    && stream
                        .dict()
                        .get::<Name<'_>>(b"Subtype")
                        .is_some_and(|s| s.as_ref() == b"Form")
                {
                    if in_artifact {
                        continue;
                    }
                    if let Some(m) = active_mcid {
                        record_drawn_mcid(scope.stm_id, scope.stm_struct_parents, m, ctx);
                        continue;
                    }
                    if scope.form_depth < MAX_FORM_DEPTH {
                        let fid = stream.dict().obj_id();
                        let allowed = match fid {
                            Some(id) => ctx.visited_forms.insert((id, active_mcid, in_artifact)),
                            None => true,
                        };
                        if allowed && let Ok(decoded) = stream.decoded() {
                            let child_res = stream
                                .dict()
                                .get::<Dict<'_>>(b"Resources")
                                .map(Resources::new);
                            let active_res = child_res.as_ref().unwrap_or(resources);
                            let form_sp = stream.dict().get::<i64>(b"StructParents");
                            let child_scope = StreamScope {
                                stm_id: if form_sp.is_some() { fid } else { scope.stm_id },
                                stm_struct_parents: form_sp.or(scope.stm_struct_parents),
                                form_depth: scope.form_depth + 1,
                            };
                            scan_content_ops(
                                TypedIter::new(&decoded),
                                active_res,
                                child_scope,
                                ctx,
                            );
                            if ctx.cancelled {
                                return;
                            }
                        }
                    }
                    continue;
                }
                if !in_artifact && active_mcid.is_none() {
                    ctx.page_untagged_art += 1;
                } else if let Some(m) = active_mcid {
                    record_drawn_mcid(scope.stm_id, scope.stm_struct_parents, m, ctx);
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
            | TypedInstruction::InlineImage(_) => {
                let in_artifact = artifact_depth > 0;
                let active_mcid = if in_artifact {
                    None
                } else {
                    mcid_stack.last().copied()
                };
                if !in_artifact && active_mcid.is_none() {
                    ctx.page_untagged_art += 1;
                } else if let Some(m) = active_mcid {
                    record_drawn_mcid(scope.stm_id, scope.stm_struct_parents, m, ctx);
                }
            }
            _ => {}
        }
    }
}

fn record_drawn_mcid(
    stm_id: Option<ObjectIdentifier>,
    stm_struct_parents: Option<i64>,
    m: i32,
    ctx: &mut StreamScanCtx<'_>,
) {
    if let Some(sid) = stm_id {
        let entry = ctx
            .form_drawn_mcids
            .entry((sid.obj_number, sid.gen_number))
            .or_insert_with(|| FormDrawnMcids {
                id: sid,
                struct_parents: stm_struct_parents,
                mcids: BTreeSet::new(),
            });
        entry.mcids.insert(m);
    } else {
        ctx.drawn_mcids.insert(m);
    }
}

// Text operands contain font codes, not necessarily PDF text strings. A CID
// such as <0001> can paint a glyph even when the heading decoder drops it.
fn has_glyphs(bytes: &[u8]) -> bool {
    bytes.iter().any(|b| !b.is_ascii_whitespace())
}

fn handle_text_show(
    in_artifact: bool,
    active_mcid: Option<i32>,
    scope: StreamScope,
    marked_lang: bool,
    ctx: &mut StreamScanCtx<'_>,
    has_text: impl FnOnce() -> bool,
    extract: impl FnOnce() -> String,
) {
    let active_mcid = if in_artifact { None } else { active_mcid };
    if !in_artifact && active_mcid.is_none() {
        ctx.page_untagged_text += 1;
    } else if let Some(m) = active_mcid {
        record_drawn_mcid(scope.stm_id, scope.stm_struct_parents, m, ctx);
        let stream = scope.stm_id.map_or(ContentStream::Page(ctx.page_index), ContentStream::Form);
        if let Some(item) = ctx.items.get_mut(&(stream, m)) && has_text() {
            *item.text_covered.get_or_insert(true) &= item.lang || marked_lang;
            if let Some(link) = item.link {
                ctx.text_links.insert(link);
            }
        }
        if scope.stm_id.is_none()
            && let Some(h_indices) = ctx.heading_mcids.get(&(ctx.page_index, m))
        {
            let piece = extract();
            if !piece.is_empty() {
                for &idx in h_indices {
                    let buf = ctx.heading_text_bufs.entry(idx).or_default();
                    if !buf.is_empty() && !buf.ends_with(' ') && !piece.starts_with(' ') {
                        buf.push(' ');
                    }
                    append_heading_text(buf, &piece);
                }
            }
        }
    }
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
            .and_then(|c| c.get::<Stream<'_>>(b"Metadata"))
            .and_then(|s| s.decoded().ok().map(|d| d.into_owned()));
        let xmp_present = xmp_bytes.is_some();
        let xmp_str = xmp_bytes
            .as_deref()
            .map(|b| strip_xml_comments(&String::from_utf8_lossy(b)));
        let pdfa = xmp_str
            .as_deref()
            .and_then(|s| xmp_pdfa(s).or_else(|| super::pdfa_claim(s.as_bytes())));
        let pdfua = xmp_str.as_deref().and_then(xmp_pdfua);
        let is_pdfua2 = pdfua.as_deref() == Some("PDF/UA-2");
        let xmp_title = xmp_str.as_deref().and_then(xmp_dc_title);
        let pdf_version = pdf_version_str(pdf.version()).to_string();

        let mark_info = catalog.as_ref().and_then(|c| c.get::<Dict<'_>>(b"MarkInfo"));
        let mark_marked = mark_info
            .as_ref()
            .and_then(|m| m.get::<bool>(b"Marked"))
            .unwrap_or(false);
        let mark_suspects = mark_info
            .as_ref()
            .and_then(|m| m.get::<bool>(b"Suspects"))
            .unwrap_or(false);
        let tagged_marked = mark_marked && !mark_suspects;

        let struct_tree_dict = catalog
            .as_ref()
            .and_then(|c| c.get::<Dict<'_>>(b"StructTreeRoot"));
        let has_struct_tree = struct_tree_dict.is_some();
        let parent_tree = match struct_tree_dict
            .as_ref()
            .map(|t| parse_parent_tree(pdf.xref(), t, cancel))
        {
            Some(Ok(pt)) => pt,
            Some(Err(())) => return Ok(None),
            None => None,
        };

        let display_doc_title = catalog
            .as_ref()
            .and_then(|c| c.get::<Dict<'_>>(b"ViewerPreferences"))
            .and_then(|v| v.get::<bool>(b"DisplayDocTitle"))
            .unwrap_or(false);
        let role_map = struct_tree_dict
            .as_ref()
            .and_then(|t| t.get::<Dict<'_>>(b"RoleMap"));
        let catalog_lang = catalog.as_ref().and_then(lang_tag);
        let catalog_lang_valid = catalog_lang
            .as_deref()
            .is_some_and(validate_rfc3066);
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
        let security = self.security();
        let accessibility_permitted = security.as_ref().is_none_or(|s| s.permissions.accessibility);
        let modify_permitted = security.as_ref().is_none_or(|s| s.permissions.modify);
        let signed = self.form_summary().2 > 0
            || catalog
                .as_ref()
                .is_some_and(has_structurally_signed_doc_mdp);

        let mut walked =
            match scan_structure(pdf, &self.page_ids, catalog_lang_valid, cancel) {
                Some(w) => w,
                None => return Ok(None),
            };
        if cancel.is_cancelled() {
            return Ok(None);
        }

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
        let bad_unicode: Vec<_> = fonts.iter().filter(|f| !f.unicode_mapped).collect();
        let unembedded_fonts = bad_fonts.len();
        let missing_tounicode_fonts = bad_unicode.len();

        let mut pages_with_annots = 0usize;
        let mut pages_bad_tabs = Vec::new();
        let mut untagged_content_pages = Vec::new();
        let mut untagged_page_counts: Vec<(usize, usize, usize)> = Vec::new();
        let mut untagged_text_runs = 0usize;
        let mut untagged_artifact_ops = 0usize;
        let mut orphan_mcid_count = 0usize;
        let mut orphans: Vec<(usize, i32)> = Vec::new();
        let mut parent_tree_issues: Vec<CheckInstance> = Vec::new();
        let mut any_drawn_mcids = false;
        let mut heading_text_bufs: HashMap<usize, String> = HashMap::new();

        let mut text_links = HashSet::new();
        let mut link_targets = HashMap::new();
        let mut link_candidates = Vec::new();
        let mut links_total = 0usize;
        let mut links_missing_desc = 0usize;
        let mut links_missing_desc_uri = 0usize;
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

            let annots_arr = page.raw().get::<Array<'_>>(b"Annots");
            let page_has_annots = annots_arr
                .as_ref()
                .is_some_and(|a| a.raw_iter().next().is_some());
            if page_has_annots {
                pages_with_annots += 1;
                let tabs = page.raw().get::<Name<'_>>(b"Tabs");
                if tabs.as_ref().map(|n| n.as_ref()) != Some(b"S".as_slice()) {
                    pages_bad_tabs.push(page_no);
                }
            }

            let resources = page.resources();
            let mut scan_ctx = StreamScanCtx {
                page_index,
                items: &mut walked.mcid_refs,
                text_links: &mut text_links,
                page_untagged_text: 0,
                page_untagged_art: 0,
                drawn_mcids: BTreeSet::new(),
                form_drawn_mcids: BTreeMap::new(),
                heading_mcids: &walked.heading_mcids,
                heading_text_bufs: &mut heading_text_bufs,
                visited_forms: HashSet::new(),
                op_count: 0,
                cancelled: false,
                cancel,
            };
            scan_content_ops(
                page.typed_operations(),
                resources,
                StreamScope {
                    stm_id: None,
                    stm_struct_parents: None,
                    form_depth: 0,
                },
                &mut scan_ctx,
            );
            if scan_ctx.cancelled {
                return Ok(None);
            }

            untagged_text_runs += scan_ctx.page_untagged_text;
            untagged_artifact_ops += scan_ctx.page_untagged_art;
            if scan_ctx.page_untagged_text > 0 || scan_ctx.page_untagged_art > 0 {
                untagged_content_pages.push(page_no);
                untagged_page_counts.push((
                    page_no,
                    scan_ctx.page_untagged_text,
                    scan_ctx.page_untagged_art,
                ));
            }

            if !scan_ctx.drawn_mcids.is_empty() {
                any_drawn_mcids = true;
                for &mcid in &scan_ctx.drawn_mcids {
                    if !scan_ctx.items.contains_key(&(ContentStream::Page(page_index), mcid)) {
                        orphan_mcid_count += 1;
                        orphans.push((page_no, mcid));
                    }
                }
                if let Some(pt) = parent_tree.as_ref() {
                    match page.raw().get::<i64>(b"StructParents") {
                        Some(sp) if sp >= 0 => match pt.get(&sp) {
                            Some(ParentTreeEntry::Array(slots)) => {
                                let mut sorted_mcids: Vec<i32> =
                                    scan_ctx.drawn_mcids.iter().copied().collect();
                                sorted_mcids.sort_unstable();
                                for mcid in sorted_mcids {
                                    let entry = if mcid >= 0 {
                                        slots.get(mcid as usize).copied().flatten()
                                    } else {
                                        None
                                    };
                                    let valid = entry.is_some_and(|eid| {
                                        walked
                                            .mcid_owners
                                            .get(&(page_index, mcid))
                                            .is_none_or(|owners| owners.contains(&eid))
                                    });
                                    if !valid {
                                        parent_tree_issues.push(CheckInstance {
                                            page: page_no,
                                            label: format!("Page {page_no}"),
                                            detail: Some(format!(
                                                "ParentTree slot for MCID {mcid} is missing or mismatched"
                                            )),
                                            bbox: None,
                                            elem_ref: None,
                                        });
                                    }
                                }
                            }
                            _ => {
                                parent_tree_issues.push(CheckInstance {
                                    page: page_no,
                                    label: format!("Page {page_no}"),
                                    detail: Some(format!(
                                        "ParentTree has no array for /StructParents {sp}"
                                    )),
                                    bbox: None,
                                    elem_ref: None,
                                });
                            }
                        },
                        _ => {
                            parent_tree_issues.push(CheckInstance {
                                page: page_no,
                                label: format!("Page {page_no}"),
                                detail: Some("Page has marked content but no /StructParents".into()),
                                bbox: None,
                                elem_ref: None,
                            });
                        }
                    }
                }
            }

            // Verify Form XObjects with their own /StructParents (in deterministic obj-id order).
            for FormDrawnMcids { id: stm_id, struct_parents: sp_opt, mcids } in scan_ctx.form_drawn_mcids.values() {
                if mcids.is_empty() {
                    continue;
                }
                any_drawn_mcids = true;
                for &mcid in mcids {
                    if !scan_ctx.items.contains_key(&(ContentStream::Form(*stm_id), mcid))
                        && !scan_ctx.items.contains_key(&(ContentStream::Page(page_index), mcid))
                    {
                        orphan_mcid_count += 1;
                        orphans.push((page_no, mcid));
                    }
                }
                if let (Some(pt), Some(sp)) = (parent_tree.as_ref(), *sp_opt) {
                    if sp < 0 {
                        parent_tree_issues.push(CheckInstance {
                            page: page_no,
                            label: format!("Page {page_no}"),
                            detail: Some("Form XObject has negative /StructParents".into()),
                            bbox: None,
                            elem_ref: Some(id_str(*stm_id)),
                        });
                    } else if let Some(ParentTreeEntry::Array(slots)) = pt.get(&sp) {
                        for &mcid in mcids {
                            let entry = if mcid >= 0 {
                                slots.get(mcid as usize).copied().flatten()
                            } else {
                                None
                            };
                            let valid = entry.is_some_and(|eid| {
                                walked
                                    .stm_mcid_owners
                                    .get(&(*stm_id, mcid))
                                    .is_none_or(|owners| owners.contains(&eid))
                            });
                            if !valid {
                                parent_tree_issues.push(CheckInstance {
                                    page: page_no,
                                    label: format!("Page {page_no}"),
                                    detail: Some(format!(
                                        "Form XObject ParentTree slot for MCID {mcid} is missing"
                                    )),
                                    bbox: None,
                                    elem_ref: Some(id_str(*stm_id)),
                                });
                            }
                        }
                    } else {
                        parent_tree_issues.push(CheckInstance {
                            page: page_no,
                            label: format!("Page {page_no}"),
                            detail: Some(format!(
                                "ParentTree has no array for Form XObject /StructParents {sp}"
                            )),
                            bbox: None,
                            elem_ref: Some(id_str(*stm_id)),
                        });
                    }
                }
            }

            if let Some(annots) = annots_arr {
                for m in annots.raw_iter() {
                    let id = m.as_obj_ref().map(ObjectIdentifier::from);
                    let Some(Object::Dict(d)) = self.get(m) else {
                        continue;
                    };
                    let subtype = name(&d, b"Subtype").unwrap_or_default();
                    let linked = id.is_some_and(|oid| walked.linked_objs.contains(&oid));
                    if linked
                        && let (Some(pt), Some(oid)) = (parent_tree.as_ref(), id)
                    {
                        match d.get::<i64>(b"StructParent") {
                            Some(sp) if sp >= 0 => match pt.get(&sp) {
                                Some(ParentTreeEntry::Elem(eid))
                                    if walked
                                        .objr_owners
                                        .get(&oid)
                                        .is_none_or(|owners| owners.contains(eid)) => {}
                                _ => {
                                    parent_tree_issues.push(CheckInstance {
                                        page: page_no,
                                        label: id_str(oid),
                                        detail: Some(format!(
                                            "Annotation /StructParent {sp} does not resolve in /ParentTree"
                                        )),
                                        bbox: None,
                                        elem_ref: Some(id_str(oid)),
                                    });
                                }
                            },
                            _ => {
                                parent_tree_issues.push(CheckInstance {
                                    page: page_no,
                                    label: id_str(oid),
                                    detail: Some(
                                        "Tagged annotation is missing /StructParent".into(),
                                    ),
                                    bbox: None,
                                    elem_ref: Some(id_str(oid)),
                                });
                            }
                        }
                    }
                    match subtype.as_str() {
                        "Link" => {
                            links_total += 1;
                            let has_contents = text(&d, b"Contents")
                                .is_some_and(|s| !s.trim().is_empty());
                            let has_struct_alt =
                                id.is_some_and(|oid| walked.link_alt_objs.contains(&oid));
                            let link = id.and_then(|oid| walked.link_owners.get(&oid).copied());
                            if is_pdfua2 && let Some(link) = link
                                && let Some(target) = structure_target(&d)
                                && *link_targets.entry(link).or_insert(target) != target
                            {
                                link_unlinked_inst.push(CheckInstance {
                                    page: page_no,
                                    label: id_str(link),
                                    detail: Some("Annotations in one Link have different destinations".into()),
                                    bbox: None,
                                    elem_ref: Some(id_str(link)),
                                });
                            }
                            if !has_contents && !has_struct_alt {
                                let has_uri = d
                                    .get::<Dict<'_>>(b"A")
                                    .is_some_and(|a| {
                                        name(&a, b"S").as_deref() == Some("URI")
                                            && text(&a, b"URI")
                                                .or_else(|| name(&a, b"URI"))
                                                .is_some_and(|u| !u.trim().is_empty())
                                    });
                                link_candidates.push((page_no, id, link, has_uri));
                            }
                            if !linked {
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
                            let has_form_alt = id
                                .is_some_and(|oid| walked.form_alt_objs.contains(&oid))
                                || parent_tree
                                    .as_ref()
                                    .zip(d.get::<i64>(b"StructParent").filter(|&sp| sp >= 0))
                                    .is_some_and(|(pt, sp)| {
                                        matches!(
                                            pt.get(&sp),
                                            Some(ParentTreeEntry::Elem(eid))
                                                if form_elem_has_alt(pdf.xref(), role_map.as_ref(), *eid)
                                        )
                                    });
                            let tooltip_ok = widget_has_tu(pdf.xref(), &d, id)
                                || has_form_alt
                                || widget_is_hidden(&d)
                                || widget_outside_crop_box(&d, page.intersected_crop_box());
                            if !tooltip_ok {
                                forms_missing_tu += 1;
                                form_missing_tu_inst.push(CheckInstance {
                                    page: page_no,
                                    label: id.map(id_str).unwrap_or_else(|| "Form field".into()),
                                    detail: Some("Missing /TU tooltip".into()),
                                    bbox: None,
                                    elem_ref: id.map(id_str),
                                });
                            }
                            if !linked {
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

        // A Link can span pages, so wait until all its text has been seen.
        for (page, id, link, has_uri) in link_candidates {
            if is_pdfua2 && link.is_some_and(|l| text_links.contains(&l)) {
                continue;
            }
            links_missing_desc += 1;
            links_missing_desc_uri += usize::from(has_uri);
            link_missing_desc_inst.push(CheckInstance {
                page,
                label: id.map(id_str).unwrap_or_else(|| "Link".into()),
                detail: Some("Missing description".into()),
                bbox: None,
                elem_ref: id.map(id_str),
            });
        }
        for covered in walked.mcid_refs.values().filter_map(|item| item.text_covered) {
            walked.lang_elems += 1;
            walked.lang_covered += usize::from(covered);
        }
        let lang_coverage_pct = if catalog_lang_valid {
            100
        } else if walked.lang_elems > 0 {
            (walked.lang_covered.min(walked.lang_elems) * 100)
                .checked_div(walked.lang_elems)
                .unwrap_or(0) as u8
        } else {
            0
        };

        // Fill heading text collected from MCIDs when the heading dict had no /ActualText /Alt /T.
        for (idx, buf) in heading_text_bufs {
            if let Some(h) = walked.headings.get_mut(idx)
                && h.text.is_empty()
            {
                let collapsed = collapse_ws(&buf);
                if !collapsed.is_empty() {
                    h.text = collapsed;
                }
            }
        }

        if has_struct_tree
            && parent_tree.is_none()
            && (any_drawn_mcids || !walked.linked_objs.is_empty())
        {
            parent_tree_issues.push(CheckInstance {
                page: 1,
                label: "StructTreeRoot".into(),
                detail: Some("Missing /ParentTree number tree".into()),
                bbox: None,
                elem_ref: None,
            });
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
        let mut parent_tree_all_instances: Vec<CheckInstance> = orphans
            .iter()
            .map(|&(p, m)| CheckInstance {
                page: p,
                label: format!("Page {p}"),
                detail: Some(format!("MCID {m} is not referenced by the structure tree")),
                bbox: None,
                elem_ref: None,
            })
            .collect();
        parent_tree_all_instances.extend(parent_tree_issues.iter().cloned());

        let mixed_headings = walked.has_generic_h && walked.has_numbered_h;
        let mut heading_instances: Vec<CheckInstance> = walked
            .headings
            .iter()
            .filter(|h| h.skipped_from.is_some())
            .map(|h| {
                let prev = h.skipped_from.unwrap_or(0);
                let detail = if prev == 0 {
                    format!("First heading is H{} (expected H1)", h.level)
                } else {
                    format!("Skipped from H{prev}")
                };
                CheckInstance {
                    page: h.page,
                    label: format!("H{}", h.level),
                    detail: Some(detail),
                    bbox: None,
                    elem_ref: None,
                }
            })
            .collect();
        if mixed_headings {
            heading_instances.push(CheckInstance {
                page: walked.headings.first().map(|h| h.page).unwrap_or(1),
                label: "H".into(),
                detail: Some("Mixed <H> and numbered headings (<H1>-<H6>)".into()),
                bbox: None,
                elem_ref: None,
            });
        }
        let heading_issue_count = walked.skipped_heading_count + usize::from(mixed_headings);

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
            .map(|f| font_instance(f, "No Unicode mapping".into()))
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
            if pdfa.is_some() {
                CheckStatus::Info
            } else {
                CheckStatus::NotApplicable
            },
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
            } else if mark_marked && mark_suspects {
                "Marked with Suspects".into()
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
        let lang_ok = catalog_lang_valid
            || (walked.lang_elems > 0 && walked.lang_covered == walked.lang_elems);
        let lang_status = if lang_ok {
            CheckStatus::Pass
        } else if catalog_lang.is_some() && !catalog_lang_valid {
            CheckStatus::Fail
        } else if walked.lang_covered > 0 {
            CheckStatus::Warn
        } else {
            CheckStatus::Fail
        };
        let lang_value = match catalog_lang.as_deref() {
            Some(l) if catalog_lang_valid => l.to_string(),
            Some(l) => format!("Invalid tag: {l}"),
            None => format!("{lang_coverage_pct}% of text items"),
        };
        checks.push(mk(
            "document-language",
            CheckSection::DocumentMetadata,
            "Document language is set",
            if is_pdfua2 { "PDF/UA-2 8.4.4" } else { "PDF/UA-1 7.2" },
            lang_status,
            lang_value,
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
        let pdfa_enc_status = if pdfa.is_none() {
            CheckStatus::NotApplicable
        } else if security.is_some() {
            CheckStatus::Fail
        } else {
            CheckStatus::Pass
        };
        checks.push(mk(
            "pdfa-no-encryption",
            CheckSection::DocumentMetadata,
            "PDF/A document is not encrypted",
            "PDF/A-2 6.1.3",
            pdfa_enc_status,
            if pdfa.is_none() {
                "Not applicable".into()
            } else if security.is_some() {
                "Encrypted".into()
            } else {
                "Not encrypted".into()
            },
            false,
            false,
            Vec::new(),
        ));
        let has_js = pdfa.is_some() && self.has_javascript();
        let pdfa_js_status = if pdfa.is_none() {
            CheckStatus::NotApplicable
        } else if has_js {
            CheckStatus::Fail
        } else {
            CheckStatus::Pass
        };
        checks.push(mk(
            "pdfa-no-javascript",
            CheckSection::DocumentMetadata,
            "PDF/A document has no JavaScript",
            "PDF/A-2 6.6.1",
            pdfa_js_status,
            if pdfa.is_none() {
                "Not applicable".into()
            } else if has_js {
                "JavaScript present".into()
            } else {
                "No JavaScript".into()
            },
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
            if unembedded_fonts == 0 {
                CheckStatus::Pass
            } else {
                CheckStatus::Fail
            },
            if unembedded_fonts == 0 {
                "All embedded".into()
            } else {
                format!("{unembedded_fonts} not embedded")
            },
            false,
            false,
            bad_font_instances,
        ));
        checks.push(mk(
            "fonts-tounicode",
            CheckSection::FontsText,
            "Text has Unicode mappings",
            if is_pdfua2 { "PDF/UA-2 8.4.5.8" } else { "PDF/UA-1 7.21.7" },
            if missing_tounicode_fonts == 0 {
                CheckStatus::Pass
            } else {
                CheckStatus::Fail
            },
            if missing_tounicode_fonts == 0 {
                "All mapped".into()
            } else {
                format!("{missing_tounicode_fonts} without Unicode map")
            },
            false,
            false,
            bad_unicode_instances,
        ));

        // Structure.
        let tab_status = if pages_with_annots == 0 {
            CheckStatus::NotApplicable
        } else if pages_bad_tabs.is_empty() {
            CheckStatus::Pass
        } else {
            CheckStatus::Fail
        };
        checks.push(mk(
            "page-tab-order",
            CheckSection::Structure,
            "Pages use structure tab order",
            "PDF/UA-1 7.18.3",
            tab_status,
            if pages_with_annots == 0 {
                "No annotations".into()
            } else if pages_bad_tabs.is_empty() {
                "All annotated pages".into()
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
            if untagged_artifact_ops == 0 {
                CheckStatus::Pass
            } else {
                CheckStatus::Fail
            },
            format!("{untagged_artifact_ops} untagged graphics"),
            true,
            false,
            untagged_art_instances,
        ));
        let heading_status = if heading_issue_count > 0 {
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
            if heading_issue_count > 0 {
                format!("{heading_issue_count} issues")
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
            if is_pdfua2 { "PDF/UA-2 8.2.5.28.2" } else { "PDF/UA-1 7.3" },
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
        let list_status = if walked.lists_total == 0 && walked.list_issues.is_empty() {
            CheckStatus::NotApplicable
        } else if !walked.list_issues.is_empty() {
            CheckStatus::Fail
        } else {
            CheckStatus::Pass
        };
        checks.push(mk(
            "lists",
            CheckSection::Structure,
            "Lists use list structure",
            "PDF/UA-1 7.6",
            list_status,
            if !walked.list_issues.is_empty() {
                format!("{} list structure issues", walked.list_issues.len())
            } else {
                format!("{} list nodes", walked.lists_total)
            },
            false,
            false,
            walked.list_issues,
        ));
        let parent_tree_ok = orphan_mcid_count == 0 && parent_tree_issues.is_empty();
        let parent_tree_value = if parent_tree_ok {
            "No orphans".into()
        } else if orphan_mcid_count > 0 && parent_tree_issues.is_empty() {
            format!("{orphan_mcid_count} orphan MCIDs")
        } else if orphan_mcid_count == 0 {
            format!("{} parent tree issues", parent_tree_issues.len())
        } else {
            format!(
                "{orphan_mcid_count} orphan MCIDs, {} parent tree issues",
                parent_tree_issues.len()
            )
        };
        checks.push(mk(
            "parent-tree",
            CheckSection::Structure,
            "Marked content matches the structure tree",
            "PDF/UA-1 7.1",
            if parent_tree_ok {
                CheckStatus::Pass
            } else {
                CheckStatus::Fail
            },
            parent_tree_value,
            true,
            false,
            parent_tree_all_instances,
        ));
        let link_desc_status = if links_total == 0 {
            CheckStatus::NotApplicable
        } else if links_missing_desc > 0 {
            // ISO 14289-1 7.18.5: /Contents on Link annotations is a "should" recommendation.
            CheckStatus::Warn
        } else {
            CheckStatus::Pass
        };
        checks.push(mk(
            "links-description",
            CheckSection::Structure,
            "Links have a description",
            if is_pdfua2 { "PDF/UA-2 8.2.5.20" } else { "PDF/UA-1 7.18.5" },
            link_desc_status,
            if links_total == 0 {
                "No links".into()
            } else {
                format!(
                    "{} of {} links missing descriptions",
                    links_missing_desc, links_total
                )
            },
            links_missing_desc_uri > 0,
            false,
            link_missing_desc_inst,
        ));
        let link_struct_status = if links_total == 0 {
            CheckStatus::NotApplicable
        } else if !link_unlinked_inst.is_empty() {
            CheckStatus::Fail
        } else {
            CheckStatus::Pass
        };
        checks.push(mk(
            "links-structure",
            CheckSection::Structure,
            if is_pdfua2 { "Links are tagged with consistent destinations" } else { "Links are in the structure tree" },
            if is_pdfua2 { "PDF/UA-2 8.2.5.20" } else { "PDF/UA-1 7.18.5" },
            link_struct_status,
            if links_total == 0 {
                "No links".into()
            } else if link_unlinked_inst.len() > links_unlinked {
                format!("{} link structure issues", link_unlinked_inst.len())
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
            modify_permitted,
            signed,
            unembedded_fonts,
            missing_tounicode_fonts,
            pages_bad_tabs,
            untagged_content_pages,
            untagged_text_runs,
            untagged_artifact_ops,
            orphan_mcid_count,
            role_counts: walked.role_counts,
            headings: walked.headings,
            skipped_heading_count: heading_issue_count,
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