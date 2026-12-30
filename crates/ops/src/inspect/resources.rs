//! Walking page resources: fonts, image objects, optional content groups (layers).

use super::{Inspector, id_str, name, text};
use hayro_interpret::hayro_syntax::object::{Array, Dict, MaybeRef, Object, ObjectIdentifier, Stream};
use hayro_interpret::hayro_syntax::page::Resources;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashSet};

#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
pub struct FontInfo {
    /// Object id (`"12 0"`); fonts written inline in a resource dictionary have none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// `/BaseFont` without the subset tag.
    pub name: String,
    /// Only the glyphs the document uses are embedded (the name had an `ABCDEF+` tag).
    pub subset: bool,
    /// `Type1`, `TrueType`, `Type0`, `Type3`, `MMType1`.
    #[serde(rename = "type")]
    pub kind: String,
    /// For `Type0` fonts, the descendant: `CIDFontType0` (CFF) or `CIDFontType2` (TrueType).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cid_type: Option<String>,
    pub embedded: bool,
    /// Embedded font program: `Type1`, `TrueType`, `CFF`, `OpenType`, `Type3`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    /// One of the 14 standard fonts every reader has (needs no embedding).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub standard: bool,
    /// `WinAnsiEncoding`, `Identity-H`, `custom` (a differences array or embedded CMap)...
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encoding: Option<String>,
    /// Has a ToUnicode map (text extraction is reliable).
    pub to_unicode: bool,
    /// Whether this font maps to Unicode per ISO 14289-1 7.21.7 / ISO 14289-2 8.4.5.8 /
    /// ISO 32000-1 9.10.2: explicit /ToUnicode, simple font with WinAnsi/MacRoman/MacExpert
    /// or standard-glyph /Differences, or Type0 with a non-Identity predefined CMap or a
    /// predefined Adobe CJK character collection (GB1, CNS1, Japan1, Korea1).
    #[serde(skip)]
    pub(crate) unicode_mapped: bool,
    /// 1-based pages that use it.
    pub pages: Vec<usize>,
}

#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
pub struct Layer {
    pub id: String,
    pub name: String,
    /// Shown when the document opens (default configuration).
    pub visible: bool,
    /// The user can't toggle it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub locked: bool,
    /// `View`, `Design`, or both.
    pub intent: Vec<String>,
    /// 1-based pages that draw content in it.
    pub pages: Vec<usize>,
    /// Position in the default configuration's /Order, from 0 (absent when it isn't listed).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order: Option<usize>,
    /// Print and export overrides from `/Usage`, when present: `print` and `export` as `ON`/`OFF`.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub usage: BTreeMap<String, String>,
    /// Radio-button groups it belongs to, as indices into the configuration's `rb_groups`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rb_groups: Vec<usize>,
}

/// A document's default optional-content configuration (`/OCProperties /D`): what a group starts
/// as, which pages the panel lists, the radio-button groups, and the panel's order tree.
#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
pub struct LayerConfig {
    /// `on` (the default), `off`, or `unchanged`: what `/BaseState` makes a group start as.
    pub base_state: String,
    /// `visible_pages` when the panel lists only the pages that show content; absent means all.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub list_mode: Option<String>,
    /// Radio-button groups (object ids, `"12 0"`): turning one member on turns the others off.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rb_groups: Vec<Vec<String>>,
    /// `/Order` as a tree of groups and headings, as the panel shows it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub order_tree: Vec<LayerOrderNode>,
}

impl Default for LayerConfig {
    fn default() -> Self {
        Self { base_state: "on".into(), list_mode: None, rb_groups: vec![], order_tree: vec![] }
    }
}

/// One node of the panel's order tree: a toggleable group, or a heading that only groups.
#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LayerOrderNode {
    /// A group the panel can toggle, with the groups and headings under it.
    Group {
        /// Object id (`"12 0"`).
        id: String,
        children: Vec<LayerOrderNode>,
    },
    /// A heading from `/Order` that isn't a group of its own.
    Label {
        title: String,
        children: Vec<LayerOrderNode>,
    },
}

pub(crate) struct ResourceCounts {
    pub fonts: usize,
    pub images: usize,
}

/// One item found in a resource dictionary.
pub(crate) enum Res<'a> {
    Font(Option<ObjectIdentifier>, Dict<'a>),
    Image(ObjectIdentifier),
    Properties(Option<ObjectIdentifier>, Dict<'a>),
    /// An XObject or annotation with an `/OC` entry.
    Oc(Dict<'a>),
}

const STANDARD: [&str; 14] = [
    "Times-Roman", "Times-Bold", "Times-Italic", "Times-BoldItalic", "Helvetica", "Helvetica-Bold", "Helvetica-Oblique",
    "Helvetica-BoldOblique", "Courier", "Courier-Bold", "Courier-Oblique", "Courier-BoldOblique", "Symbol", "ZapfDingbats",
];

impl Inspector {
    /// Call `f` for every font, image, property list and `/OC` reference in a page's
    /// resources, its form XObjects (nested) and its annotations' appearance streams.
    pub(crate) fn walk_page<'a>(&'a self, page: usize, f: &mut dyn FnMut(Res<'a>)) {
        let Some(p) = self.pdf.pages().get(page) else { return };
        let mut seen = HashSet::new();
        self.walk_resources(p.resources(), 0, &mut seen, f);
        if let Some(annots) = p.raw().get::<Array<'_>>(b"Annots") {
            for m in annots.raw_iter() {
                let Some(Object::Dict(a)) = self.get(m) else { continue };
                if let Some(oc) = a.get::<Dict<'_>>(b"OC") {
                    f(Res::Oc(oc));
                }
                let Some(ap) = a.get::<Dict<'_>>(b"AP") else { continue };
                let streams: Vec<Stream<'_>> = match ap.get::<Object<'_>>(b"N") {
                    Some(Object::Stream(s)) => vec![s],
                    Some(Object::Dict(states)) => states.keys().filter_map(|k| states.get::<Stream<'_>>(&k)).collect(),
                    _ => vec![],
                };
                for s in streams {
                    if seen.insert(s.obj_id())
                        && let Some(r) = s.dict().get::<Dict<'_>>(b"Resources")
                    {
                        self.walk_resources(&Resources::new(r), 1, &mut seen, f);
                    }
                }
            }
        }
    }

    fn walk_resources<'a>(&'a self, res: &Resources<'a>, depth: usize, seen: &mut HashSet<ObjectIdentifier>, f: &mut dyn FnMut(Res<'a>)) {
        if depth > 16 {
            return;
        }
        for (k, v) in res.fonts.entries() {
            let id = v.as_obj_ref().map(ObjectIdentifier::from);
            if let Some(d) = res.fonts.get::<Dict<'_>>(&k) {
                f(Res::Font(id, d));
            }
        }
        for (k, v) in res.properties.entries() {
            let id = v.as_obj_ref().map(ObjectIdentifier::from);
            if let Some(d) = res.properties.get::<Dict<'_>>(&k) {
                f(Res::Properties(id, d));
            }
        }
        for (k, _) in res.x_objects.entries() {
            let Some(s) = res.x_objects.get::<Stream<'_>>(&k) else { continue };
            let d = s.dict();
            if let Some(oc) = d.get::<Dict<'_>>(b"OC") {
                f(Res::Oc(oc));
            }
            match name(d, b"Subtype").as_deref() {
                Some("Image") => f(Res::Image(s.obj_id())),
                Some("Form") => {
                    if seen.insert(s.obj_id())
                        && let Some(r) = d.get::<Dict<'_>>(b"Resources")
                    {
                        self.walk_resources(&Resources::new(r), depth + 1, seen, f);
                    }
                }
                _ => {}
            }
        }
    }

    pub(crate) fn resource_summary(&self) -> ResourceCounts {
        let per = super::par_pages(self.page_count(), |i| {
            self.relax(i);
            let (mut fonts, mut images, mut inline) = (Vec::new(), Vec::new(), 0usize);
            self.walk_page(i, &mut |r| match r {
                Res::Font(Some(id), _) => fonts.push(id),
                Res::Font(None, _) => inline += 1,
                Res::Image(id) => images.push(id),
                _ => {}
            });
            (fonts, images, inline)
        });
        let mut fonts = HashSet::new();
        let mut images = HashSet::new();
        let mut inline_fonts = 0;
        for (f, i, n) in per {
            fonts.extend(f);
            images.extend(i);
            inline_fonts += n;
        }
        ResourceCounts { fonts: fonts.len() + inline_fonts, images: images.len() }
    }

    /// Fonts used by `pages` (0-based), each once, in order of first use.
    pub fn fonts(&self, pages: &[usize]) -> Vec<FontInfo> {
        let mut order: Vec<FontInfo> = Vec::new();
        let mut by_id: std::collections::HashMap<ObjectIdentifier, usize> = Default::default();
        for (i, &pg) in pages.iter().enumerate() {
            self.relax(i);
            let mut found: Vec<(Option<ObjectIdentifier>, Dict<'_>)> = Vec::new();
            self.walk_page(pg, &mut |r| {
                if let Res::Font(id, d) = r {
                    found.push((id, d));
                }
            });
            for (id, d) in found {
                let slot = match id.and_then(|id| by_id.get(&id).copied()) {
                    Some(i) => i,
                    None => {
                        order.push(font_info(id, &d));
                        if let Some(id) = id {
                            by_id.insert(id, order.len() - 1);
                        }
                        order.len() - 1
                    }
                };
                let f = &mut order[slot];
                if f.pages.last() != Some(&(pg + 1)) && !f.pages.contains(&(pg + 1)) {
                    f.pages.push(pg + 1);
                }
            }
        }
        order
    }

    /// Optional content groups (layers), with default visibility and the pages that use them.
    pub fn layers(&self) -> Vec<Layer> {
        let Some(ocp) = self.catalog().and_then(|c| c.get::<Dict<'_>>(b"OCProperties")) else { return vec![] };
        let Some(ocgs) = ocp.get::<Array<'_>>(b"OCGs") else { return vec![] };
        let config = ocp.get::<Dict<'_>>(b"D");
        let ids_in = |key: &[u8]| -> HashSet<ObjectIdentifier> {
            config.as_ref().and_then(|c| c.get::<Array<'_>>(key)).map(|a| a.raw_iter().filter_map(|m| m.as_obj_ref().map(ObjectIdentifier::from)).collect()).unwrap_or_default()
        };
        let (on, off, locked) = (ids_in(b"ON"), ids_in(b"OFF"), ids_in(b"Locked"));
        let base_off = config.as_ref().and_then(|c| name(c, b"BaseState")).as_deref() == Some("OFF");
        let mut layers = Vec::new();
        let mut index = std::collections::HashMap::new();
        for m in ocgs.raw_iter() {
            let Some(id) = m.as_obj_ref().map(ObjectIdentifier::from) else { continue };
            let Some(Object::Dict(d)) = self.get(m) else { continue };
            let intent = match d.get::<Object<'_>>(b"Intent") {
                Some(Object::Name(n)) => vec![String::from_utf8_lossy(&n).into_owned()],
                Some(Object::Array(a)) => a.iter::<hayro_interpret::hayro_syntax::object::Name<'_>>().map(|n| String::from_utf8_lossy(&n).into_owned()).collect(),
                _ => vec!["View".into()],
            };
            let mut usage = BTreeMap::new();
            if let Some(u) = d.get::<Dict<'_>>(b"Usage") {
                if let Some(s) = u.get::<Dict<'_>>(b"Print").and_then(|p| name(&p, b"PrintState")) {
                    usage.insert("print".into(), s);
                }
                if let Some(s) = u.get::<Dict<'_>>(b"Export").and_then(|p| name(&p, b"ExportState")) {
                    usage.insert("export".into(), s);
                }
                if let Some(s) = u.get::<Dict<'_>>(b"View").and_then(|p| name(&p, b"ViewState")) {
                    usage.insert("view".into(), s);
                }
            }
            index.insert(id, layers.len());
            layers.push(Layer {
                id: id_str(id),
                name: text(&d, b"Name").unwrap_or_default(),
                visible: if base_off { on.contains(&id) } else { !off.contains(&id) },
                locked: locked.contains(&id),
                intent,
                pages: vec![],
                order: None,
                usage,
                rb_groups: vec![],
            });
        }
        for pg in 0..self.page_count() {
            let mut used = BTreeSet::new();
            self.walk_page(pg, &mut |r| {
                let d = match r {
                    Res::Properties(Some(id), d) => {
                        used.insert(id);
                        d
                    }
                    Res::Properties(None, d) | Res::Oc(d) => d,
                    _ => return,
                };
                if let Some(id) = d.obj_id() {
                    used.insert(id);
                }
                // A membership dictionary names its groups in /OCGs.
                match d.get_raw::<Object<'_>>(b"OCGs") {
                    Some(MaybeRef::Ref(r)) => {
                        used.insert(r.into());
                    }
                    Some(MaybeRef::NotRef(Object::Array(a))) => used.extend(a.raw_iter().filter_map(|m| m.as_obj_ref().map(ObjectIdentifier::from))),
                    _ => {}
                }
            });
            for id in used {
                if let Some(&i) = index.get(&id) {
                    layers[i].pages.push(pg + 1);
                }
            }
        }
        if let Some(arr) = config.as_ref().and_then(|c| c.get::<Array<'_>>(b"Order")) {
            let mut ids = Vec::new();
            order_ids(&arr, &mut ids, 0);
            for (pos, id) in ids.iter().enumerate() {
                if let Some(&i) = index.get(id) {
                    layers[i].order = Some(pos);
                }
            }
        }
        // Radio-button groups from the shared core catalog so indices match `layer_config()`.
        if let Some(catalog) = reader_core::Document::from_engine(self.pdf.clone()).ok().and_then(|d| d.layers()) {
            for (g, members) in catalog.rb_groups.iter().enumerate() {
                for id in members {
                    let oid = ObjectIdentifier::new(id.obj_num, i32::from(id.gen_num));
                    if let Some(&i) = index.get(&oid) {
                        layers[i].rb_groups.push(g);
                    }
                }
            }
        }
        layers
    }

    /// The document's default optional-content configuration (`/D`), or `None` without
    /// `/OCProperties`. Uses the core's ISO 32000-2 parser so inspection and rendering agree.
    pub fn layer_config(&self) -> Option<LayerConfig> {
        let catalog = reader_core::Document::from_engine(self.pdf.clone()).ok()?.layers()?;
        let base_state = match catalog.base_state {
            reader_core::layers::LayerBaseState::On => "on",
            reader_core::layers::LayerBaseState::Off => "off",
            reader_core::layers::LayerBaseState::Unchanged => "unchanged",
        };
        let list_mode = match catalog.list_mode {
            reader_core::layers::LayerListMode::AllPages => None,
            reader_core::layers::LayerListMode::VisiblePages => Some("visible_pages".to_string()),
        };
        let rb_groups = catalog.rb_groups.iter().map(|g| g.iter().map(|id| id.to_string()).collect()).collect();
        let order_tree = catalog.order.iter().map(order_node_from_core).collect();
        Some(LayerConfig { base_state: base_state.to_string(), list_mode, rb_groups, order_tree })
    }
}

fn order_node_from_core(node: &reader_core::layers::LayerTreeNode) -> LayerOrderNode {
    match node {
        reader_core::layers::LayerTreeNode::Group { id, children } => {
            LayerOrderNode::Group { id: id.to_string(), children: children.iter().map(order_node_from_core).collect() }
        }
        reader_core::layers::LayerTreeNode::Label { title, children } => {
            LayerOrderNode::Label { title: title.clone(), children: children.iter().map(order_node_from_core).collect() }
        }
    }
}

/// The groups an /Order array names, in order; it may nest arrays into groups.
fn order_ids(arr: &Array<'_>, out: &mut Vec<ObjectIdentifier>, depth: usize) {
    if depth > 16 {
        return;
    }
    for m in arr.raw_iter() {
        match m {
            MaybeRef::Ref(r) => out.push(ObjectIdentifier::from(r)),
            MaybeRef::NotRef(Object::Array(a)) => order_ids(&a, out, depth + 1),
            _ => {}
        }
    }
}

fn font_info(id: Option<ObjectIdentifier>, d: &Dict<'_>) -> FontInfo {
    let kind = name(d, b"Subtype").unwrap_or_else(|| "Unknown".into());
    let base = name(d, b"BaseFont").unwrap_or_default();
    let subset = base.len() > 7 && base.as_bytes()[6] == b'+' && base[..6].bytes().all(|c| c.is_ascii_uppercase());
    let clean = if subset { base[7..].to_string() } else { base.clone() };
    let descendant = (kind == "Type0").then(|| d.get::<Array<'_>>(b"DescendantFonts").and_then(|a| a.iter::<Dict<'_>>().next())).flatten();
    let desc_dict = descendant.as_ref().unwrap_or(d);
    let fd = desc_dict.get::<Dict<'_>>(b"FontDescriptor");
    let format = if kind == "Type3" {
        Some("Type3".to_string())
    } else {
        fd.as_ref().and_then(|fd| {
            if fd.contains_key(b"FontFile") {
                Some("Type1".to_string())
            } else if fd.contains_key(b"FontFile2") {
                Some("TrueType".to_string())
            } else {
                fd.get::<Stream<'_>>(b"FontFile3").map(|s| match name(s.dict(), b"Subtype").as_deref() {
                    Some("OpenType") => "OpenType".to_string(),
                    _ => "CFF".to_string(),
                })
            }
        })
    };
    let encoding = match d.get::<Object<'_>>(b"Encoding") {
        Some(Object::Name(n)) => Some(String::from_utf8_lossy(&n).into_owned()),
        Some(Object::Dict(e)) => Some(match name(&e, b"BaseEncoding") {
            Some(b) if e.contains_key(b"Differences") => format!("{b} with differences"),
            Some(b) => b,
            None => "custom".into(),
        }),
        Some(Object::Stream(_)) => Some("custom".into()),
        _ => None,
    };
    let embedded = format.is_some();
    let to_unicode = d.contains_key(b"ToUnicode");
    let is_standard_font = STANDARD.contains(&clean.as_str());
    let unicode_mapped = to_unicode
        || font_has_standard_unicode_map(&kind, d, descendant.as_ref(), fd.as_ref(), is_standard_font);
    FontInfo {
        id: id.map(id_str),
        standard: !embedded && STANDARD.contains(&clean.as_str()),
        name: clean,
        subset,
        cid_type: descendant.as_ref().and_then(|dd| name(dd, b"Subtype")),
        kind,
        embedded,
        format,
        encoding,
        to_unicode,
        unicode_mapped,
        pages: vec![],
    }
}

fn is_predefined_simple_encoding(enc: &str) -> bool {
    matches!(enc, "WinAnsiEncoding" | "MacRomanEncoding" | "MacExpertEncoding")
}

/// Whether a glyph name in an Encoding /Differences array is a standard Unicode-mappable glyph
/// name (Adobe Glyph List / Unicode naming conventions) rather than an unmapped private glyph id.
fn is_standard_glyph_name(glyph: &str) -> bool {
    if glyph.is_empty() || glyph == ".notdef" {
        return false;
    }
    // Strip standard suffix variants like ".sc", ".oldstyle", ".alt", ".swash".
    let base = glyph.split('.').next().unwrap_or(glyph);
    if base.is_empty() {
        return false;
    }
    // Unicode convention: uniXXXX (multiple of 4 hex digits) or uXXXX..uXXXXXX.
    if let Some(hex) = base.strip_prefix("uni")
        && hex.len() >= 4
        && hex.len().is_multiple_of(4)
        && hex.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return true;
    }
    if let Some(hex) = base.strip_prefix('u')
        && (4..=6).contains(&hex.len())
        && hex.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return true;
    }
    // Reject private glyph-index names (g123, G00, C12, cid00123, glyph12, index5, a12).
    if base.starts_with("cid")
        || base.starts_with("glyph")
        || base.starts_with("index")
        || (base.len() >= 2
            && matches!(base.as_bytes()[0], b'g' | b'G' | b'C' | b'a')
            && base.as_bytes()[1..].iter().all(|b| b.is_ascii_digit()))
    {
        return false;
    }
    // Single ASCII letter (A-Z, a-z) or standard AGL/Latin glyph name.
    if base.len() == 1 && base.as_bytes()[0].is_ascii_alphabetic() {
        return true;
    }
    // Standard alphabetic/alphanumeric AGL names (e.g. space, zero, one, Euro, fi, fl, endash,
    // emdash, quotedblleft, bullet, Aacute, egrave, germandbls, etc.).
    base.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && base.as_bytes()[0].is_ascii_alphabetic()
}

/// ISO 14289-1 7.21.7 / ISO 14289-2 8.4.5.8: descendant CIDFont uses one of the predefined
/// Adobe CJK character collections, which map directly to Unicode regardless of /Encoding.
fn is_predefined_adobe_cjk_cid_font(desc: &Dict<'_>) -> bool {
    let Some(csi) = desc.get::<Dict<'_>>(b"CIDSystemInfo") else {
        return false;
    };
    text(&csi, b"Registry").as_deref() == Some("Adobe")
        && matches!(
            text(&csi, b"Ordering").as_deref(),
            Some("GB1" | "CNS1" | "Japan1" | "Korea1")
        )
}

/// ISO 14289-1 7.21.7 / ISO 14289-2 8.4.5.8 / ISO 32000-1 9.10.2: when a font maps reliably to
/// Unicode without an explicit /ToUnicode CMap stream.
fn font_has_standard_unicode_map(
    kind: &str,
    d: &Dict<'_>,
    descendant: Option<&Dict<'_>>,
    fd: Option<&Dict<'_>>,
    is_standard_font: bool,
) -> bool {
    match kind {
        "Type0" => {
            let predefined_cmap = match d.get::<Object<'_>>(b"Encoding") {
                Some(Object::Name(n)) => {
                    let s = String::from_utf8_lossy(&n);
                    !s.is_empty() && s != "Identity-H" && s != "Identity-V"
                }
                _ => false,
            };
            predefined_cmap || descendant.is_some_and(is_predefined_adobe_cjk_cid_font)
        }
        "Type1" | "TrueType" | "MMType1" => match d.get::<Object<'_>>(b"Encoding") {
            Some(Object::Name(n)) => {
                let s = String::from_utf8_lossy(&n);
                is_predefined_simple_encoding(&s)
            }
            Some(Object::Dict(e)) => {
                let base_ok = match name(&e, b"BaseEncoding") {
                    Some(b) => is_predefined_simple_encoding(&b),
                    None => true,
                };
                if !base_ok {
                    return false;
                }
                match e.get::<Array<'_>>(b"Differences") {
                    Some(diffs) => diffs.iter::<Object<'_>>().all(|o| match o {
                        Object::Name(n) => is_standard_glyph_name(&String::from_utf8_lossy(&n)),
                        Object::Number(_) => true,
                        _ => false,
                    }),
                    None => true,
                }
            }
            // Omitted /Encoding: ISO 32000-1 Table 111 & 9.10.2 — standard 14 fonts and
            // nonsymbolic simple fonts (/Flags bit 6 = 32 set, bit 3 = 4 clear) use StandardEncoding
            // / Adobe Glyph List built-in mappings.
            None => {
                if is_standard_font {
                    return true;
                }
                fd.and_then(|f| f.get::<i32>(b"Flags"))
                    .is_some_and(|flags| (flags & 32) != 0 && (flags & 4) == 0)
            }
            _ => false,
        },
        _ => false,
    }
}
