//! EPUB package document (OPF) parsing: metadata, manifest, spine, cover, and TOC extraction.

use rustc_hash::{FxHashMap, FxHashSet};
use unicode_normalization::UnicodeNormalization;

use crate::budget::{CancelFn, Limits};
use crate::container::{Container, is_external_uri, is_safe_external_uri, resolve_href};
use crate::error::{Error, Result};
use crate::sanitize::{parse_xml, sanitize_xhtml, sanitize_xml};
use crate::types::{Metadata, PageProgression, PageSpread, TocEntry};

const CONTAINER_XML: &str = "META-INF/container.xml";
const LEGACY_DISPLAY_OPTIONS: [&str; 2] = [
    "META-INF/com.apple.ibooks.display-options.xml",
    "META-INF/com.kobobooks.display-options.xml",
];
const MAX_TOC_DEPTH: usize = 32;

/// One item from the OPF `manifest`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestItem {
    pub id: String,
    pub path: String,
    pub media_type: String,
    pub properties: Vec<String>,
    pub fallback: Option<String>,
}

impl ManifestItem {
    pub fn has_property(&self, prop: &str) -> bool {
        self.properties.iter().any(|p| p.eq_ignore_ascii_case(prop))
    }

    pub fn is_font(&self) -> bool {
        let mt = self.media_type.trim().to_ascii_lowercase();
        if mt.starts_with("font/")
            || mt.starts_with("application/font-")
            || mt.starts_with("application/x-font-")
            || mt == "application/vnd.ms-opentype"
        {
            return true;
        }
        matches!(
            path_extension(&self.path).as_str(),
            "ttf" | "otf" | "ttc" | "woff" | "woff2"
        )
    }

    pub fn is_svg(&self) -> bool {
        self.media_type.trim().eq_ignore_ascii_case("image/svg+xml")
            || path_extension(&self.path) == "svg"
    }

    pub fn is_raster_image(&self) -> bool {
        let mt = self.media_type.trim().to_ascii_lowercase();
        if matches!(
            mt.as_str(),
            "image/png" | "image/jpeg" | "image/jpg" | "image/webp" | "image/gif"
        ) {
            return true;
        }
        matches!(
            path_extension(&self.path).as_str(),
            "png" | "jpg" | "jpeg" | "webp" | "gif"
        )
    }
}

/// One resolved reading-order item from the OPF `spine`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpineItem {
    pub idref: String,
    pub path: String,
    pub media_type: String,
    pub linear: bool,
    pub fixed_layout: bool,
    pub spread: PageSpread,
    pub is_cover: bool,
    pub uncompressed_size: u64,
}

/// Parsed OPF package document.
#[derive(Clone, Debug)]
pub struct Package {
    #[allow(dead_code)]
    pub opf_path: String,
    pub opf_dir: String,
    pub metadata: Metadata,
    pub manifest: FxHashMap<String, ManifestItem>,
    #[allow(dead_code)]
    pub manifest_by_path: FxHashMap<String, String>,
    pub spine: Vec<SpineItem>,
    pub spine_by_path: FxHashMap<String, u32>,
    pub toc: Vec<TocEntry>,
    pub toc_targets: FxHashSet<(u32, String)>,
    pub has_reflowable_spine: bool,
}

impl Package {
    /// Resolve a container-relative path to its spine index, falling back to a
    /// case-insensitive match.
    pub fn spine_index_for_path(&self, path: &str) -> Option<u32> {
        let normalized = normalize_path(path);
        if let Some(&idx) = self.spine_by_path.get(normalized.as_str()) {
            return Some(idx);
        }
        self.spine_by_path
            .get(normalized.to_lowercase().as_str())
            .copied()
    }
}

struct GuideRef {
    kind: String,
    title: String,
    path: String,
    fragment: Option<String>,
}

fn check_cancel(cancel: Option<CancelFn<'_>>) -> Result<()> {
    if let Some(is_cancelled) = cancel
        && is_cancelled()
    {
        return Err(Error::Cancelled);
    }
    Ok(())
}

fn normalize_path(path: &str) -> String {
    path.trim().trim_start_matches('/').nfc().collect()
}

fn attr<'a, 'input>(node: roxmltree::Node<'a, 'input>, name: &str) -> Option<&'a str> {
    if let Some(value) = node.attribute(name) {
        return Some(value);
    }
    node.attributes()
        .find(|a| a.name().eq_ignore_ascii_case(name))
        .map(|a| a.value())
}

fn local_eq(node: roxmltree::Node<'_, '_>, name: &str) -> bool {
    node.is_element() && node.tag_name().name().eq_ignore_ascii_case(name)
}

fn element_child<'a, 'input>(
    parent: roxmltree::Node<'a, 'input>,
    name: &str,
) -> Option<roxmltree::Node<'a, 'input>> {
    parent
        .children()
        .find(|c| c.is_element() && local_eq(*c, name))
}

fn find_section<'a, 'input>(
    parent: roxmltree::Node<'a, 'input>,
    name: &str,
) -> Option<roxmltree::Node<'a, 'input>> {
    element_child(parent, name)
        .or_else(|| parent.descendants().skip(1).find(|n| local_eq(*n, name)))
}

fn has_attr_token(node: roxmltree::Node<'_, '_>, local: &str, token: &str) -> bool {
    node.attributes().any(|a| {
        a.name().eq_ignore_ascii_case(local)
            && a.value()
                .split_whitespace()
                .any(|t| t.eq_ignore_ascii_case(token))
    })
}

fn collapse_ws(input: &str) -> String {
    let mut out = String::new();
    for word in input.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

fn raw_text(node: roxmltree::Node<'_, '_>) -> String {
    let mut out = String::new();
    for descendant in node.descendants() {
        if descendant.is_text()
            && let Some(text) = descendant.text()
        {
            out.push_str(text);
        }
    }
    out
}

fn is_truthy(value: &str) -> bool {
    let v = value.trim();
    v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes") || v == "1"
}

fn path_extension(path: &str) -> String {
    let file = path.rsplit('/').next().unwrap_or(path);
    match file.rsplit_once('.') {
        Some((_, ext)) => ext.to_ascii_lowercase(),
        None => String::new(),
    }
}

fn has_image_ext(path: &str) -> bool {
    matches!(
        path_extension(path).as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "svg" | "bmp" | "avif"
    )
}

fn has_xhtml_ext(path: &str) -> bool {
    matches!(path_extension(path).as_str(), "xhtml" | "html" | "htm")
}

fn parse_legacy_fixed_layout(container: &Container, cancel: Option<CancelFn<'_>>) -> Result<bool> {
    let limits: &Limits = container.limits();
    for path in LEGACY_DISPLAY_OPTIONS {
        if !container.contains(path) {
            continue;
        }
        let bytes = match container.read_entry(path, limits.max_xhtml_bytes, cancel) {
            Ok(bytes) => bytes,
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(_) => continue,
        };
        let xml = match sanitize_xml(&bytes, limits, cancel) {
            Ok(xml) => xml,
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(_) => continue,
        };
        let doc = match parse_xml(&xml, limits) {
            Ok(doc) => doc,
            Err(_) => continue,
        };
        for node in doc
            .descendants()
            .filter(|n| n.is_element() && local_eq(*n, "option"))
        {
            let name = attr(node, "name").unwrap_or("").trim();
            if !name.eq_ignore_ascii_case("fixed-layout") {
                continue;
            }
            let text = collapse_ws(&raw_text(node));
            let value = if !text.is_empty() {
                text.as_str()
            } else {
                attr(node, "content")
                    .or_else(|| attr(node, "value"))
                    .unwrap_or("")
                    .trim()
            };
            if is_truthy(value) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn locate_opf(container: &Container, cancel: Option<CancelFn<'_>>) -> Result<String> {
    let limits: &Limits = container.limits();
    if container.contains(CONTAINER_XML) {
        match container.read_entry(CONTAINER_XML, limits.max_xhtml_bytes, cancel) {
            Ok(bytes) => {
                let result = sanitize_xml(&bytes, limits, cancel).and_then(|xml| {
                    let doc = parse_xml(&xml, limits)?;
                    let mut preferred: Option<String> = None;
                    let mut any: Option<String> = None;
                    for node in doc
                        .descendants()
                        .filter(|n| n.is_element() && local_eq(*n, "rootfile"))
                    {
                        let Some(full_path) = attr(node, "full-path") else {
                            continue;
                        };
                        let trimmed = full_path.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let normalized = normalize_path(trimmed);
                        let candidate = container
                            .find(&normalized)
                            .map_or(normalized, |entry| entry.name.clone());
                        let media_type = attr(node, "media-type").unwrap_or("").trim();
                        if media_type.eq_ignore_ascii_case("application/oebps-package+xml") {
                            if preferred.is_none() {
                                preferred = Some(candidate);
                            }
                        } else if any.is_none() {
                            any = Some(candidate);
                        }
                    }
                    let chosen = preferred
                        .filter(|p| container.contains(p))
                        .or_else(|| any.filter(|p| container.contains(p)));
                    Ok(chosen)
                });
                match result {
                    Ok(Some(path)) => return Ok(path),
                    Err(Error::Cancelled) => return Err(Error::Cancelled),
                    Ok(None) | Err(_) => {}
                }
            }
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(_) => {}
        }
    }

    let mut best: Option<&str> = None;
    let mut best_depth = usize::MAX;
    for entry in container.entries() {
        if !entry.name.to_ascii_lowercase().ends_with(".opf") {
            continue;
        }
        let depth = entry.name.matches('/').count();
        if depth < best_depth
            || (depth == best_depth && best.is_some_and(|b| entry.name.as_str() < b))
        {
            best = Some(entry.name.as_str());
            best_depth = depth;
        }
    }
    match best {
        Some(path) => Ok(path.to_string()),
        None => Err(Error::invalid("no package document found in container")),
    }
}

fn find_manifest_by_id<'a>(
    manifest: &'a FxHashMap<String, ManifestItem>,
    manifest_order: &[String],
    id: &str,
) -> Option<&'a ManifestItem> {
    if let Some(item) = manifest.get(id) {
        return Some(item);
    }
    manifest_order
        .iter()
        .filter_map(|key| manifest.get(key))
        .find(|item| item.id.eq_ignore_ascii_case(id))
}

fn manifest_item_for_path<'a>(
    manifest: &'a FxHashMap<String, ManifestItem>,
    manifest_by_path: &FxHashMap<String, String>,
    manifest_order: &[String],
    path: &str,
) -> Option<&'a ManifestItem> {
    if let Some(id) = manifest_by_path.get(path)
        && let Some(item) = manifest.get(id)
    {
        return Some(item);
    }
    for (candidate, id) in manifest_by_path {
        if candidate.eq_ignore_ascii_case(path)
            && let Some(item) = manifest.get(id)
        {
            return Some(item);
        }
    }
    manifest_order
        .iter()
        .filter_map(|key| manifest.get(key))
        .find(|item| item.path.eq_ignore_ascii_case(path))
}

fn looks_like_image_item(
    path: &str,
    manifest: &FxHashMap<String, ManifestItem>,
    manifest_by_path: &FxHashMap<String, String>,
    manifest_order: &[String],
) -> bool {
    if let Some(item) = manifest_item_for_path(manifest, manifest_by_path, manifest_order, path)
        && (item.is_raster_image() || item.is_svg() || item.media_type.starts_with("image/"))
    {
        return true;
    }
    has_image_ext(path)
}

fn looks_like_xhtml_item(
    path: &str,
    manifest: &FxHashMap<String, ManifestItem>,
    manifest_by_path: &FxHashMap<String, String>,
    manifest_order: &[String],
) -> bool {
    if let Some(item) = manifest_item_for_path(manifest, manifest_by_path, manifest_order, path)
        && (item
            .media_type
            .trim()
            .eq_ignore_ascii_case("application/xhtml+xml")
            || item.media_type.trim().eq_ignore_ascii_case("text/html"))
    {
        return true;
    }
    has_xhtml_ext(path)
}

fn lookup_spine(spine_by_path: &FxHashMap<String, u32>, path: &str) -> Option<u32> {
    let normalized = normalize_path(path);
    if let Some(&idx) = spine_by_path.get(normalized.as_str()) {
        return Some(idx);
    }
    spine_by_path
        .get(normalized.to_lowercase().as_str())
        .copied()
}

fn resolve_toc_target(
    href: &str,
    base_path: &str,
    spine_by_path: &FxHashMap<String, u32>,
) -> (Option<u32>, Option<String>, Option<String>) {
    let href = href.trim();
    if href.is_empty() {
        return (None, None, None);
    }
    if is_external_uri(href) {
        if is_safe_external_uri(href) {
            return (None, None, Some(href.to_string()));
        }
        return (None, None, None);
    }
    let Some((path, fragment)) = resolve_href(base_path, href) else {
        return (None, None, None);
    };
    match lookup_spine(spine_by_path, &path) {
        Some(spine) => (Some(spine), fragment, None),
        None => (None, None, None),
    }
}

fn collect_nav_title(node: roxmltree::Node<'_, '_>) -> String {
    fn walk(node: roxmltree::Node<'_, '_>, out: &mut String) {
        for child in node.children() {
            if child.is_text() {
                if let Some(text) = child.text() {
                    out.push_str(text);
                    out.push(' ');
                }
            } else if child.is_element() {
                if local_eq(child, "img") {
                    if let Some(alt) = attr(child, "alt") {
                        out.push_str(alt);
                        out.push(' ');
                    }
                } else if local_eq(child, "ol") || local_eq(child, "ul") {
                    continue;
                } else {
                    walk(child, out);
                }
            }
        }
    }
    let mut raw = String::new();
    walk(node, &mut raw);
    collapse_ws(&raw)
}

fn under_nested_list(mut node: roxmltree::Node<'_, '_>, stop: roxmltree::Node<'_, '_>) -> bool {
    while let Some(parent) = node.parent() {
        if parent == stop {
            return false;
        }
        if local_eq(parent, "ol") || local_eq(parent, "ul") {
            return true;
        }
        node = parent;
    }
    false
}

fn find_nav_heading<'a, 'input>(
    li: roxmltree::Node<'a, 'input>,
) -> Option<(roxmltree::Node<'a, 'input>, bool)> {
    for child in li.children().filter(|c| c.is_element()) {
        if local_eq(child, "a") {
            let linked = attr(child, "href").is_some_and(|h| !h.trim().is_empty());
            return Some((child, linked));
        }
        if local_eq(child, "span") {
            return Some((child, false));
        }
    }
    let found = li.descendants().skip(1).find(|d| {
        d.is_element() && (local_eq(*d, "a") || local_eq(*d, "span")) && !under_nested_list(*d, li)
    });
    found.map(|node| {
        let linked =
            local_eq(node, "a") && attr(node, "href").is_some_and(|h| !h.trim().is_empty());
        (node, linked)
    })
}

fn parse_nav_list<'a, 'input>(
    ol: roxmltree::Node<'a, 'input>,
    nav_path: &str,
    spine_by_path: &FxHashMap<String, u32>,
    depth: usize,
    cancel: Option<CancelFn<'_>>,
    out: &mut Vec<TocEntry>,
) -> Result<()> {
    if depth > MAX_TOC_DEPTH {
        return Ok(());
    }
    for li in ol
        .children()
        .filter(|c| c.is_element() && local_eq(*c, "li"))
    {
        check_cancel(cancel)?;
        let (title, href) = match find_nav_heading(li) {
            Some((node, linked)) => {
                let title = collect_nav_title(node);
                let href = if linked { attr(node, "href") } else { None };
                (title, href)
            }
            None => (String::new(), None),
        };
        let (spine, anchor, external_uri) = match href {
            Some(href) => resolve_toc_target(href, nav_path, spine_by_path),
            None => (None, None, None),
        };
        let mut children = Vec::new();
        if depth < MAX_TOC_DEPTH {
            for sub in li
                .children()
                .filter(|c| c.is_element() && (local_eq(*c, "ol") || local_eq(*c, "ul")))
            {
                parse_nav_list(
                    sub,
                    nav_path,
                    spine_by_path,
                    depth + 1,
                    cancel,
                    &mut children,
                )?;
            }
        }
        if title.is_empty() && children.is_empty() && spine.is_none() && external_uri.is_none() {
            continue;
        }
        out.push(TocEntry {
            title,
            spine,
            anchor,
            external_uri,
            children,
        });
    }
    Ok(())
}

fn parse_nav_toc(
    container: &Container,
    nav_item: &ManifestItem,
    spine_by_path: &FxHashMap<String, u32>,
    cancel: Option<CancelFn<'_>>,
) -> Result<Vec<TocEntry>> {
    let limits: &Limits = container.limits();
    let bytes = match container.read_entry(&nav_item.path, limits.max_xhtml_bytes, cancel) {
        Ok(bytes) => bytes,
        Err(Error::Cancelled) => return Err(Error::Cancelled),
        Err(_) => return Ok(Vec::new()),
    };
    let xml = match sanitize_xhtml(&bytes, limits, cancel) {
        Ok(xml) => xml,
        Err(Error::Cancelled) => return Err(Error::Cancelled),
        Err(_) => return Ok(Vec::new()),
    };
    let doc = match parse_xml(&xml, limits) {
        Ok(doc) => doc,
        Err(_) => return Ok(Vec::new()),
    };
    for nav in doc.descendants().filter(|n| {
        n.is_element()
            && local_eq(*n, "nav")
            && (has_attr_token(*n, "type", "toc") || has_attr_token(*n, "role", "doc-toc"))
    }) {
        let Some(ol) = element_child(nav, "ol")
            .or_else(|| nav.descendants().skip(1).find(|n| local_eq(*n, "ol")))
        else {
            continue;
        };
        let mut entries = Vec::new();
        parse_nav_list(ol, &nav_item.path, spine_by_path, 0, cancel, &mut entries)?;
        if !entries.is_empty() {
            return Ok(entries);
        }
    }
    Ok(Vec::new())
}

fn parse_ncx_points(
    parent: roxmltree::Node<'_, '_>,
    ncx_path: &str,
    spine_by_path: &FxHashMap<String, u32>,
    depth: usize,
    cancel: Option<CancelFn<'_>>,
    out: &mut Vec<TocEntry>,
) -> Result<()> {
    if depth > MAX_TOC_DEPTH {
        return Ok(());
    }
    for nav_point in parent
        .children()
        .filter(|c| c.is_element() && local_eq(*c, "navpoint"))
    {
        check_cancel(cancel)?;
        let title = nav_point
            .children()
            .filter(|c| c.is_element() && local_eq(*c, "navlabel"))
            .find_map(|label| {
                label
                    .children()
                    .find(|c| c.is_element() && local_eq(*c, "text"))
                    .map(|text| collapse_ws(&raw_text(text)))
            })
            .unwrap_or_default();
        let href = nav_point
            .children()
            .find(|c| c.is_element() && local_eq(*c, "content"))
            .and_then(|content| attr(content, "src"));
        let (spine, anchor, external_uri) = match href {
            Some(src) => resolve_toc_target(src, ncx_path, spine_by_path),
            None => (None, None, None),
        };
        let mut children = Vec::new();
        if depth < MAX_TOC_DEPTH {
            parse_ncx_points(
                nav_point,
                ncx_path,
                spine_by_path,
                depth + 1,
                cancel,
                &mut children,
            )?;
        }
        if title.is_empty() && children.is_empty() && spine.is_none() && external_uri.is_none() {
            continue;
        }
        out.push(TocEntry {
            title,
            spine,
            anchor,
            external_uri,
            children,
        });
    }
    Ok(())
}

fn parse_ncx_toc(
    container: &Container,
    ncx_path: &str,
    spine_by_path: &FxHashMap<String, u32>,
    cancel: Option<CancelFn<'_>>,
) -> Result<Vec<TocEntry>> {
    let limits: &Limits = container.limits();
    let bytes = match container.read_entry(ncx_path, limits.max_xhtml_bytes, cancel) {
        Ok(bytes) => bytes,
        Err(Error::Cancelled) => return Err(Error::Cancelled),
        Err(_) => return Ok(Vec::new()),
    };
    let xml = match sanitize_xml(&bytes, limits, cancel) {
        Ok(xml) => xml,
        Err(Error::Cancelled) => return Err(Error::Cancelled),
        Err(_) => return Ok(Vec::new()),
    };
    let doc = match parse_xml(&xml, limits) {
        Ok(doc) => doc,
        Err(_) => return Ok(Vec::new()),
    };
    let Some(nav_map) = doc.descendants().find(|n| local_eq(*n, "navmap")) else {
        return Ok(Vec::new());
    };
    let mut entries = Vec::new();
    parse_ncx_points(nav_map, ncx_path, spine_by_path, 0, cancel, &mut entries)?;
    Ok(entries)
}

fn find_ncx_path(
    container: &Container,
    manifest: &FxHashMap<String, ManifestItem>,
    manifest_order: &[String],
    spine_toc_id: Option<&str>,
) -> Option<String> {
    if let Some(id) = spine_toc_id
        && let Some(item) = find_manifest_by_id(manifest, manifest_order, id)
        && container.contains(&item.path)
    {
        return Some(item.path.clone());
    }
    if let Some(item) = manifest_order
        .iter()
        .filter_map(|key| manifest.get(key))
        .find(|item| {
            item.media_type
                .eq_ignore_ascii_case("application/x-dtbncx+xml")
                && container.contains(&item.path)
        })
    {
        return Some(item.path.clone());
    }
    if let Some(item) = manifest_order
        .iter()
        .filter_map(|key| manifest.get(key))
        .find(|item| path_extension(&item.path) == "ncx" && container.contains(&item.path))
    {
        return Some(item.path.clone());
    }
    container
        .entries()
        .iter()
        .find(|entry| entry.name.to_ascii_lowercase().ends_with(".ncx"))
        .map(|entry| entry.name.clone())
}

fn title_from_path(path: &str) -> Option<String> {
    let file = path.rsplit('/').next().unwrap_or(path);
    let stem = match file.rsplit_once('.') {
        Some((stem, _)) => stem,
        None => file,
    };
    let cleaned: String = stem
        .chars()
        .map(|c| if c == '_' || c == '-' { ' ' } else { c })
        .collect();
    let title = collapse_ws(&cleaned);
    if title.is_empty() { None } else { Some(title) }
}

fn collect_targets(entries: &[TocEntry], out: &mut FxHashSet<(u32, String)>) {
    for entry in entries {
        if let (Some(spine), Some(anchor)) = (entry.spine, entry.anchor.as_ref())
            && !anchor.is_empty()
        {
            out.insert((spine, anchor.clone()));
        }
        collect_targets(&entry.children, out);
    }
}

/// Parse the OPF package document inside a container.
pub fn parse_package(container: &Container, cancel: Option<CancelFn<'_>>) -> Result<Package> {
    check_cancel(cancel)?;
    let limits: &Limits = container.limits();

    let opf_path = locate_opf(container, cancel)?;
    let legacy_fixed_layout = parse_legacy_fixed_layout(container, cancel)?;

    let bytes = container.read_entry(&opf_path, limits.max_xhtml_bytes, cancel)?;
    let xml = sanitize_xml(&bytes, limits, cancel)?;
    let doc = parse_xml(&xml, limits)?;

    let pkg_node = doc
        .descendants()
        .find(|n| local_eq(*n, "package"))
        .ok_or_else(|| Error::invalid("package document has no package element"))?;

    let version = attr(pkg_node, "version")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("2.0")
        .to_string();
    let unique_attr = attr(pkg_node, "unique-identifier")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let mut metadata = Metadata {
        version,
        ..Metadata::default()
    };
    let mut meta_cover: Option<String> = None;
    let mut meta_fixed_layout = false;
    let mut matched_unique: Option<String> = None;

    if let Some(meta_node) = find_section(pkg_node, "metadata") {
        for node in meta_node.children().filter(|c| c.is_element()) {
            check_cancel(cancel)?;
            let tag = node.tag_name().name().to_ascii_lowercase();
            match tag.as_str() {
                "title" => {
                    if metadata.title.is_none() {
                        let text = collapse_ws(&raw_text(node));
                        if !text.is_empty() {
                            metadata.title = Some(text);
                        }
                    }
                }
                "creator" => {
                    let text = collapse_ws(&raw_text(node));
                    if !text.is_empty() {
                        metadata.creators.push(text);
                    }
                }
                "subject" => {
                    let text = collapse_ws(&raw_text(node));
                    if !text.is_empty() {
                        metadata.subjects.push(text);
                    }
                }
                "description" => {
                    if metadata.description.is_none() {
                        let text = collapse_ws(&raw_text(node));
                        if !text.is_empty() {
                            metadata.description = Some(text);
                        }
                    }
                }
                "publisher" => {
                    if metadata.publisher.is_none() {
                        let text = collapse_ws(&raw_text(node));
                        if !text.is_empty() {
                            metadata.publisher = Some(text);
                        }
                    }
                }
                "date" => {
                    if metadata.date.is_none() {
                        let text = collapse_ws(&raw_text(node));
                        if !text.is_empty() {
                            metadata.date = Some(text);
                        }
                    }
                }
                "language" => {
                    let text = collapse_ws(&raw_text(node));
                    if !text.is_empty() {
                        metadata.languages.push(text);
                    }
                }
                "identifier" => {
                    let value = collapse_ws(&raw_text(node));
                    if !value.is_empty() {
                        let id_match = unique_attr.as_deref().is_some_and(|wanted| {
                            attr(node, "id").is_some_and(|id| id.trim() == wanted)
                        });
                        if id_match && matched_unique.is_none() {
                            matched_unique = Some(value.clone());
                        }
                        metadata.identifiers.push(value);
                    }
                }
                "meta" => {
                    let property = attr(node, "property").unwrap_or("").trim();
                    let name = attr(node, "name").unwrap_or("").trim();
                    let content = attr(node, "content").map(str::trim);
                    let text = collapse_ws(&raw_text(node));
                    if property.eq_ignore_ascii_case("dcterms:modified")
                        && metadata.modified.is_none()
                    {
                        let value = if !text.is_empty() {
                            text.as_str()
                        } else {
                            content.unwrap_or("")
                        };
                        if !value.is_empty() {
                            metadata.modified = Some(value.to_string());
                        }
                    }
                    if property.eq_ignore_ascii_case("rendition:layout")
                        || name.eq_ignore_ascii_case("rendition:layout")
                    {
                        let value = if !text.is_empty() {
                            text.as_str()
                        } else {
                            content.unwrap_or("")
                        };
                        if value.eq_ignore_ascii_case("pre-paginated") {
                            meta_fixed_layout = true;
                        }
                    }
                    if name.eq_ignore_ascii_case("fixed-layout") {
                        let value = if !text.is_empty() {
                            text.as_str()
                        } else {
                            content.unwrap_or("")
                        };
                        if is_truthy(value) {
                            meta_fixed_layout = true;
                        }
                    }
                    if name.eq_ignore_ascii_case("cover") && meta_cover.is_none()
                        && let Some(content) = content
                            && !content.is_empty()
                        {
                            meta_cover = Some(content.to_string());
                        }
                }
                _ => {}
            }
        }
    }
    metadata.unique_identifier = matched_unique.or_else(|| metadata.identifiers.first().cloned());

    let mut manifest: FxHashMap<String, ManifestItem> = FxHashMap::default();
    let mut manifest_by_path: FxHashMap<String, String> = FxHashMap::default();
    let mut manifest_order: Vec<String> = Vec::new();

    if let Some(manifest_node) = find_section(pkg_node, "manifest") {
        for node in manifest_node
            .children()
            .filter(|c| c.is_element() && local_eq(*c, "item"))
        {
            check_cancel(cancel)?;
            let Some(id) = attr(node, "id").map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            if manifest.contains_key(id) {
                continue;
            }
            let Some(href) = attr(node, "href").map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            let Some((path, _)) = resolve_href(&opf_path, href) else {
                continue;
            };
            let media_type = attr(node, "media-type")
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let properties = attr(node, "properties")
                .map(|props| {
                    props
                        .split_whitespace()
                        .map(str::to_string)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let fallback = attr(node, "fallback")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let item = ManifestItem {
                id: id.to_string(),
                path: path.clone(),
                media_type,
                properties,
                fallback,
            };
            manifest_by_path
                .entry(path)
                .or_insert_with(|| id.to_string());
            manifest.insert(id.to_string(), item);
            manifest_order.push(id.to_string());
        }
    }

    let spine_node = find_section(pkg_node, "spine")
        .ok_or_else(|| Error::invalid("package document has no spine"))?;
    let spine_toc_id = attr(spine_node, "toc")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let progression = match attr(spine_node, "page-progression-direction")
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "ltr" => PageProgression::Ltr,
        "rtl" => PageProgression::Rtl,
        _ => PageProgression::Default,
    };
    metadata.progression = progression;

    let pub_fixed_layout = legacy_fixed_layout || meta_fixed_layout;
    let mut spine: Vec<SpineItem> = Vec::new();
    let mut spine_by_path: FxHashMap<String, u32> = FxHashMap::default();

    for node in spine_node
        .children()
        .filter(|c| c.is_element() && local_eq(*c, "itemref"))
    {
        check_cancel(cancel)?;
        let Some(idref) = attr(node, "idref").map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(item) = find_manifest_by_id(&manifest, &manifest_order, idref) else {
            continue;
        };
        if spine.len() >= limits.max_spine_items {
            return Err(Error::limit(format!(
                "spine item count exceeds limit {}",
                limits.max_spine_items
            )));
        }
        let linear = !attr(node, "linear").map(str::trim).is_some_and(|v| {
            v.eq_ignore_ascii_case("no") || v.eq_ignore_ascii_case("false") || v == "0"
        });
        let props = attr(node, "properties").unwrap_or("");
        let mut fixed_layout = pub_fixed_layout;
        let mut spread = PageSpread::Auto;
        for token in props.split_whitespace() {
            if token.eq_ignore_ascii_case("rendition:layout-pre-paginated") {
                fixed_layout = true;
            } else if token.eq_ignore_ascii_case("rendition:layout-reflowable") {
                fixed_layout = false;
            } else if token.eq_ignore_ascii_case("page-spread-left")
                || token.eq_ignore_ascii_case("rendition:page-spread-left")
            {
                spread = PageSpread::Left;
            } else if token.eq_ignore_ascii_case("page-spread-right")
                || token.eq_ignore_ascii_case("rendition:page-spread-right")
            {
                spread = PageSpread::Right;
            } else if token.eq_ignore_ascii_case("page-spread-center")
                || token.eq_ignore_ascii_case("rendition:page-spread-center")
                || token.eq_ignore_ascii_case("rendition:spread-none")
            {
                spread = PageSpread::Center;
            }
        }
        let path = item.path.clone();
        let uncompressed_size = container.uncompressed_size(&path).unwrap_or(0);
        let idx = u32::try_from(spine.len()).map_err(|_| Error::limit("spine index overflow"))?;
        spine_by_path.insert(path.clone(), idx);
        let lower = path.to_lowercase();
        if lower != path && !spine_by_path.contains_key(&lower) {
            spine_by_path.insert(lower, idx);
        }
        spine.push(SpineItem {
            idref: idref.to_string(),
            path,
            media_type: item.media_type.clone(),
            linear,
            fixed_layout,
            spread,
            is_cover: false,
            uncompressed_size,
        });
    }

    if spine.is_empty() {
        return Err(Error::invalid("package spine is empty"));
    }
    if spine.len() > limits.max_spine_items {
        return Err(Error::limit(format!(
            "spine item count exceeds limit {}",
            limits.max_spine_items
        )));
    }
    let has_reflowable_spine = spine.iter().any(|item| !item.fixed_layout);
    metadata.fixed_layout = !has_reflowable_spine;

    let mut guide_refs: Vec<GuideRef> = Vec::new();
    if let Some(guide_node) = find_section(pkg_node, "guide") {
        for reference in guide_node
            .children()
            .filter(|c| c.is_element() && local_eq(*c, "reference"))
        {
            check_cancel(cancel)?;
            let href = attr(reference, "href").unwrap_or("").trim();
            if href.is_empty() || is_external_uri(href) {
                continue;
            }
            let Some((path, fragment)) = resolve_href(&opf_path, href) else {
                continue;
            };
            let kind = attr(reference, "type")
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let title = attr(reference, "title")
                .map(collapse_ws)
                .unwrap_or_default();
            guide_refs.push(GuideRef {
                kind,
                title,
                path,
                fragment,
            });
        }
    }

    let mut cover_path: Option<String> = None;

    // Precedence 1: manifest property `cover-image`.
    for key in &manifest_order {
        if let Some(item) = manifest.get(key)
            && item.has_property("cover-image")
        {
            cover_path = Some(item.path.clone());
            break;
        }
    }

    // Precedence 2: EPUB 2 cover meta (manifest id, then path).
    if cover_path.is_none()
        && let Some(content) = meta_cover.as_deref()
    {
        let content = content.trim();
        if !content.is_empty() {
            if let Some(item) = find_manifest_by_id(&manifest, &manifest_order, content) {
                cover_path = Some(item.path.clone());
            }
            let normalized = normalize_path(content);
            if cover_path.is_none()
                && let Some(item) = manifest_item_for_path(
                    &manifest,
                    &manifest_by_path,
                    &manifest_order,
                    &normalized,
                )
            {
                cover_path = Some(item.path.clone());
            }
            if cover_path.is_none()
                && let Some((path, _)) = resolve_href(&opf_path, content)
            {
                cover_path = Some(path);
            }
        }
    }

    // Precedence 3: guide reference of type cover.
    let mut guide_cover_path: Option<String> = None;
    if let Some(guide_cover) = guide_refs
        .iter()
        .find(|g| g.kind == "cover" || g.kind == "cover-image")
    {
        guide_cover_path = Some(guide_cover.path.clone());
        if cover_path.is_none()
            && looks_like_image_item(
                &guide_cover.path,
                &manifest,
                &manifest_by_path,
                &manifest_order,
            )
        {
            cover_path = Some(guide_cover.path.clone());
        }
        if looks_like_xhtml_item(
            &guide_cover.path,
            &manifest,
            &manifest_by_path,
            &manifest_order,
        ) && let Some(idx) = lookup_spine(&spine_by_path, &guide_cover.path)
            && let Some(item) = spine.get_mut(idx as usize)
        {
            item.is_cover = true;
        }
    }

    // Precedence 4: image manifest item whose id or path mentions cover.
    if cover_path.is_none() {
        for key in &manifest_order {
            if let Some(item) = manifest.get(key)
                && (item.id.to_ascii_lowercase().contains("cover")
                    || item.path.to_ascii_lowercase().contains("cover"))
                && (item.is_raster_image() || item.is_svg())
            {
                cover_path = Some(item.path.clone());
                break;
            }
        }
    }

    if let Some(first) = spine.first_mut() {
        let mut is_cover = first.is_cover
            || first.idref.to_ascii_lowercase().contains("cover")
            || first.path.to_ascii_lowercase().contains("cover");
        if let Some(path) = &cover_path
            && first.path.eq_ignore_ascii_case(path)
        {
            is_cover = true;
        }
        if let Some(path) = &guide_cover_path
            && (first.path.eq_ignore_ascii_case(path) || first.idref.eq_ignore_ascii_case(path))
        {
            is_cover = true;
        }
        if let Some(content) = &meta_cover
            && first.idref.eq_ignore_ascii_case(content.trim())
        {
            is_cover = true;
        }
        first.is_cover = is_cover;
    }
    metadata.cover_path = cover_path;

    let mut toc: Vec<TocEntry> = Vec::new();
    if let Some(nav_item) = manifest_order
        .iter()
        .filter_map(|key| manifest.get(key))
        .find(|item| item.has_property("nav"))
    {
        toc = parse_nav_toc(container, nav_item, &spine_by_path, cancel)?;
    }
    if toc.is_empty()
        && let Some(ncx_path) = find_ncx_path(
            container,
            &manifest,
            &manifest_order,
            spine_toc_id.as_deref(),
        )
    {
        toc = parse_ncx_toc(container, &ncx_path, &spine_by_path, cancel)?;
    }
    if toc.is_empty() {
        for guide in &guide_refs {
            if let Some(idx) = lookup_spine(&spine_by_path, &guide.path) {
                let title = if !guide.title.is_empty() {
                    guide.title.clone()
                } else if !guide.kind.is_empty() {
                    guide.kind.clone()
                } else {
                    continue;
                };
                toc.push(TocEntry {
                    title,
                    spine: Some(idx),
                    anchor: guide.fragment.clone(),
                    external_uri: None,
                    children: Vec::new(),
                });
            }
        }
    }
    if toc.is_empty() && spine.len() > 1 {
        for (i, item) in spine.iter().enumerate() {
            let idx = u32::try_from(i).map_err(|_| Error::limit("spine index overflow"))?;
            let title = title_from_path(&item.path).unwrap_or_else(|| format!("Chapter {}", i + 1));
            toc.push(TocEntry {
                title,
                spine: Some(idx),
                anchor: None,
                external_uri: None,
                children: Vec::new(),
            });
        }
    }
    let mut toc_targets: FxHashSet<(u32, String)> = FxHashSet::default();
    collect_targets(&toc, &mut toc_targets);

    let opf_dir = opf_path
        .rsplit_once('/')
        .map_or_else(String::new, |(dir, _)| dir.to_string());

    Ok(Package {
        opf_path,
        opf_dir,
        metadata,
        manifest,
        manifest_by_path,
        spine,
        spine_by_path,
        toc,
        toc_targets,
        has_reflowable_spine,
    })
}
