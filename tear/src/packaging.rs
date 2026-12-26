//! Packaging metadata invariants for Linux and Flathub: the AppStream metainfo, the desktop
//! entry and its locale translations, Flatpak app-ID validation, and the pinned AppImage
//! runtime.
//!
//! \`--plant-bug\` (\`packaging-metadata-drift\`) rewrites the loaded metainfo or desktop entry,
//! breaks the AppImage runtime pin, or ignores the Flatpak app-ID override before the same
//! invariant checks run.

use reader_desktop::brand;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "packaging";
const BUG: &str = "packaging-metadata-drift";
const MAX_STEPS: u32 = 10;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Action {
    CheckMetainfo,
    CheckDesktop,
    CheckAppImageRuntime,
    ResolveFlatpak { flatpak_id: String },
}

fn read_to_string(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

// ---- Flatpak app IDs --------------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn range(&mut self, upper: u64) -> u64 {
        self.next() % upper
    }
}

fn seeded_valid_id(seed: u64, salt: u32) -> String {
    const FIRST: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ_";
    const REST: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_";
    let mut rng = Rng(seed ^ u64::from(salt));
    let count = 3 + rng.range(3) as usize;
    let mut out = String::new();
    for index in 0..count {
        if index > 0 {
            out.push('.');
        }
        let len = 1 + rng.range(8) as usize;
        out.push(FIRST[rng.range(FIRST.len() as u64) as usize] as char);
        for _ in 1..len {
            if index + 1 == count && rng.range(4) == 0 {
                out.push('-');
            } else {
                out.push(REST[rng.range(REST.len() as u64) as usize] as char);
            }
        }
    }
    out
}

fn seeded_invalid_id(seed: u64, salt: u32) -> String {
    let mut rng = Rng(seed ^ u64::from(salt));
    let base = seeded_valid_id(rng.next(), salt);
    match rng.range(6) {
        0 => format!("4{base}"),
        1 => base.replacen('.', "..", 1),
        2 => format!("{base}."),
        3 => format!(".{base}"),
        4 => base.replace('.', "-"),
        _ => format!("{base}/x"),
    }
}

fn flatpak_ids(seed: u64) -> Vec<String> {
    let mut ids = Vec::new();
    ids.push(format!("ly.anoma.{}", brand::NAME));
    ids.push("org.example.my-app".into());
    ids.push("org.example.app".into());
    ids.push("org._foo.Bar_2".into());
    ids.push(format!("org.example.{}", "a".repeat(243)));
    for salt in 0..4u64 {
        ids.push(seeded_valid_id(seed.wrapping_add(salt.wrapping_mul(0x9E37_79B9_7F4A_7C15)), salt as u32));
    }
    for salt in 0..2u64 {
        ids.push(seeded_invalid_id(seed.wrapping_add(salt.wrapping_mul(0xBF58_476D_1CE4_E5B9)), salt as u32));
    }
    ids.extend([
        String::new(),
        "   ".into(),
        "org.exa\0mple.App".into(),
        "org/example.App".into(),
        "org\\example.App".into(),
        "org..example".into(),
        "org".into(),
        "org.example".into(),
        "1org.example.App".into(),
        "org.2example.App".into(),
        "org.my-app.example".into(),
        "org.example.-app".into(),
        format!("org.example.{}", "a".repeat(244)),
        "org.exämple.App".into(),
        "org.例.App".into(),
        "org.example.".into(),
        ".org.example".into(),
        "org.exa\nmple.App".into(),
        "\u{1}org.example".into(),
    ]);
    ids
}

fn reference_valid_flatpak_id(id: &str) -> bool {
    if id.is_empty() || id.len() > 255 || !id.is_ascii() {
        return false;
    }
    let parts: Vec<&str> = id.split('.').collect();
    if parts.len() < 3 {
        return false;
    }
    let last = parts.len() - 1;
    parts.iter().enumerate().all(|(index, part)| {
        let Some((first, rest)) = part.as_bytes().split_first() else {
            return false;
        };
        (first.is_ascii_alphabetic() || *first == b'_')
            && rest.iter().all(|&b| b.is_ascii_alphanumeric() || b == b'_' || (index == last && b == b'-'))
    })
}

fn check_flatpak_id(id: &str, bug: bool) -> Result<(), String> {
    let expected_valid = reference_valid_flatpak_id(id);
    let observed_valid = brand::is_valid_flatpak_id(id);
    if observed_valid != expected_valid {
        return Err(format!(
            "is_valid_flatpak_id({id:?}) = {observed_valid}, expected {expected_valid}"
        ));
    }
    let resolved = if bug {
        // Planted regression: ignore FLATPAK_ID and always fall back to the bundle id.
        brand::resolve_app_id(None)
    } else {
        brand::resolve_app_id(Some(id))
    };
    let expected = if expected_valid { id } else { brand::BUNDLE_ID };
    if resolved != expected {
        return Err(format!(
            "resolve_app_id({id:?}, bug={bug}) = {resolved:?}, expected {expected:?}"
        ));
    }
    if brand::resolve_app_id(None) != brand::BUNDLE_ID {
        return Err("resolve_app_id(None) did not fall back to BUNDLE_ID".into());
    }
    Ok(())
}

// ---- Small strict XML parser ------------------------------------------------------------------

#[derive(Debug)]
enum Node {
    Element(Element),
    Text(String),
}

#[derive(Debug)]
struct Element {
    name: String,
    attrs: BTreeMap<String, String>,
    children: Vec<Node>,
}

impl Element {
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.get(name).map(String::as_str)
    }

    fn child(&self, name: &str) -> Option<&Element> {
        self.children.iter().find_map(|node| match node {
            Node::Element(element) if element.name == name => Some(element),
            _ => None,
        })
    }

    fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Element> + 'a {
        self.children.iter().filter_map(move |node| match node {
            Node::Element(element) if element.name == name => Some(element),
            _ => None,
        })
    }

    fn text(&self) -> String {
        let mut out = String::new();
        self.collect_text(&mut out);
        out
    }

    fn collect_text(&self, out: &mut String) {
        for node in &self.children {
            match node {
                Node::Text(text) => out.push_str(text),
                Node::Element(element) => element.collect_text(out),
            }
        }
    }
}

fn is_xml_char(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\r' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..='\u{10FFFF}'
    )
}

fn decode_entities(raw: &str) -> Result<String, String> {
    if let Some(bad) = raw.chars().find(|c| !is_xml_char(*c)) {
        return Err(format!("invalid XML character {bad:?}"));
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp + 1..];
        let end = rest.find(';').ok_or_else(|| "unescaped '&'".to_string())?;
        let entity = &rest[..end];
        rest = &rest[end + 1..];
        let decoded = match entity {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                let code = u32::from_str_radix(&entity[2..], 16)
                    .map_err(|_| format!("invalid numeric entity &{entity};"))?;
                char::from_u32(code)
                    .filter(|c| is_xml_char(*c))
                    .ok_or_else(|| format!("invalid XML character in &{entity};"))?
            }
            _ if entity.starts_with('#') => {
                let code: u32 = entity[1..]
                    .parse()
                    .map_err(|_| format!("invalid numeric entity &{entity};"))?;
                char::from_u32(code)
                    .filter(|c| is_xml_char(*c))
                    .ok_or_else(|| format!("invalid XML character in &{entity};"))?
            }
            _ => return Err(format!("unknown XML entity &{entity};")),
        };
        out.push(decoded);
    }
    out.push_str(rest);
    Ok(out)
}

struct XmlParser<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> XmlParser<'a> {
    fn new(src: &'a str) -> Self {
        Self { src, pos: 0 }
    }

    fn remaining(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn skip_ws(&mut self) -> bool {
        let start = self.pos;
        while let Some(b) = self.src.as_bytes().get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
        self.pos > start
    }

    fn parse_document(&mut self) -> Result<Element, String> {
        if self.src.starts_with('\u{feff}') {
            self.pos += "\u{feff}".len();
        }
        self.parse_declaration()?;
        let mut root = None;
        loop {
            self.skip_ws();
            if self.pos >= self.src.len() {
                break;
            }
            if self.remaining().starts_with("<!--") {
                self.skip_comment()?;
            } else if self.remaining().starts_with("<?") {
                self.skip_pi()?;
            } else if self.remaining().starts_with("</") || self.remaining().starts_with("<!") {
                return Err("unexpected markup outside the root element".into());
            } else if root.is_some() {
                return Err("multiple root elements".into());
            } else {
                root = Some(self.parse_element()?);
            }
        }
        root.ok_or_else(|| "missing root element".into())
    }

    fn parse_declaration(&mut self) -> Result<(), String> {
        if !self.remaining().starts_with("<?xml") {
            return Err("missing XML declaration".into());
        }
        self.pos += "<?xml".len();
        let mut attrs = BTreeMap::new();
        loop {
            let had_ws = self.skip_ws();
            if self.remaining().starts_with("?>") {
                self.pos += 2;
                break;
            }
            if !had_ws {
                return Err("XML declaration: expected whitespace".into());
            }
            let (name, value) = self.parse_attr()?;
            if attrs.insert(name.clone(), value).is_some() {
                return Err(format!("XML declaration: duplicate attribute {name:?}"));
            }
        }
        if attrs.get("version").map(String::as_str) != Some("1.0") {
            return Err("XML declaration: version must be 1.0".into());
        }
        if attrs.get("encoding").map(String::as_str) != Some("UTF-8") {
            return Err("XML declaration: encoding must be UTF-8".into());
        }
        if attrs.keys().any(|key| key != "version" && key != "encoding") {
            return Err("XML declaration: unexpected attribute".into());
        }
        Ok(())
    }

    fn skip_comment(&mut self) -> Result<(), String> {
        self.pos += "<!--".len();
        let end = self
            .remaining()
            .find("-->")
            .ok_or_else(|| "unterminated comment".to_string())?;
        let body = &self.remaining()[..end];
        if body.contains("--") || body.ends_with('-') {
            return Err("comment contains '--'".into());
        }
        self.pos += end + "-->".len();
        Ok(())
    }

    fn skip_pi(&mut self) -> Result<(), String> {
        let end = self
            .remaining()
            .find("?>")
            .ok_or_else(|| "unterminated processing instruction".to_string())?;
        self.pos += end + 2;
        Ok(())
    }

    fn parse_name(&mut self) -> Result<String, String> {
        let start = self.pos;
        let bytes = self.src.as_bytes();
        let Some(&first) = bytes.get(self.pos) else {
            return Err("expected XML name".into());
        };
        if !(first.is_ascii_alphabetic() || first == b'_' || first == b':') {
            return Err(format!("invalid XML name at byte {start}"));
        }
        self.pos += 1;
        while let Some(&b) = bytes.get(self.pos) {
            if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':') {
                self.pos += 1;
            } else {
                break;
            }
        }
        Ok(self.src[start..self.pos].to_owned())
    }

    fn parse_attr(&mut self) -> Result<(String, String), String> {
        let name = self.parse_name()?;
        self.skip_ws();
        if !self.remaining().starts_with('=') {
            return Err(format!("attribute {name:?}: expected '='"));
        }
        self.pos += 1;
        self.skip_ws();
        let quote = match self.remaining().chars().next() {
            Some('"') => '"',
            Some('\'') => '\'',
            _ => return Err(format!("attribute {name:?}: value must be quoted")),
        };
        self.pos += 1;
        let start = self.pos;
        let end = self.src[start..]
            .find(quote)
            .ok_or_else(|| format!("attribute {name:?}: unterminated value"))?;
        let raw = &self.src[start..start + end];
        if raw.contains('<') {
            return Err(format!("attribute {name:?}: value contains '<'"));
        }
        let value = decode_entities(raw)?;
        self.pos = start + end + 1;
        Ok((name, value))
    }

    fn parse_element(&mut self) -> Result<Element, String> {
        if !self.remaining().starts_with('<') {
            return Err("expected '<'".into());
        }
        self.pos += 1;
        let name = self.parse_name()?;
        let mut attrs = BTreeMap::new();
        loop {
            let had_ws = self.skip_ws();
            if self.remaining().starts_with("/>") {
                self.pos += 2;
                return Ok(Element { name, attrs, children: Vec::new() });
            }
            if self.remaining().starts_with('>') {
                self.pos += 1;
                break;
            }
            if !had_ws {
                return Err(format!("element <{name}>: expected whitespace before attribute"));
            }
            let (attr_name, value) = self.parse_attr()?;
            if attrs.insert(attr_name.clone(), value).is_some() {
                return Err(format!("element <{name}>: duplicate attribute {attr_name:?}"));
            }
        }
        let mut children = Vec::new();
        loop {
            if self.pos >= self.src.len() {
                return Err(format!("unclosed element <{name}>"));
            }
            if self.remaining().starts_with("</") {
                self.pos += 2;
                let close = self.parse_name()?;
                if close != name {
                    return Err(format!("mismatched closing tag </{close}> for <{name}>"));
                }
                self.skip_ws();
                if !self.remaining().starts_with('>') {
                    return Err(format!("expected '>' after </{close}>"));
                }
                self.pos += 1;
                break;
            }
            if self.remaining().starts_with("<!--") {
                self.skip_comment()?;
                continue;
            }
            if self.remaining().starts_with("<?") {
                self.skip_pi()?;
                continue;
            }
            if self.remaining().starts_with("<!") {
                return Err(format!("element <{name}>: unexpected markup declaration"));
            }
            if self.remaining().starts_with('<') {
                children.push(Node::Element(self.parse_element()?));
                continue;
            }
            let start = self.pos;
            let end = self.src[start..]
                .find('<')
                .map(|offset| start + offset)
                .unwrap_or(self.src.len());
            let raw = &self.src[start..end];
            let decoded = decode_entities(raw)?;
            self.pos = end;
            if !decoded.is_empty() {
                children.push(Node::Text(decoded));
            }
        }
        Ok(Element { name, attrs, children })
    }
}

fn parse_xml(source: &str) -> Result<Element, String> {
    XmlParser::new(source).parse_document()
}

fn descendants<'a>(element: &'a Element, out: &mut Vec<&'a Element>) {
    for node in &element.children {
        if let Node::Element(child) = node {
            out.push(child);
            descendants(child, out);
        }
    }
}

// ---- Cargo.toml and locale helpers ------------------------------------------------------------

fn parse_toml_string(value: &str) -> Option<String> {
    let value = value.trim();
    if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
        Some(value[1..value.len() - 1].to_owned())
    } else {
        None
    }
}

fn toml_value(source: &str, section: &str, key: &str) -> Result<String, String> {
    let mut current = String::new();
    for raw_line in source.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            current = line.to_owned();
            continue;
        }
        if current == section
            && let Some((name, value)) = line.split_once('=')
            && name.trim() == key
        {
            return parse_toml_string(value)
                .ok_or_else(|| format!("Cargo.toml: {section} {key} is not a quoted string"));
        }
    }
    Err(format!("Cargo.toml: missing {section} {key}"))
}

fn ftl_value(source: &str, key: &str) -> Result<String, String> {
    let prefix = format!("{key} = ");
    for raw_line in source.lines() {
        let line = raw_line.trim_end_matches('\r');
        if let Some(value) = line.strip_prefix(&prefix) {
            return Ok(value.to_owned());
        }
    }
    Err(format!("locale: missing {key}"))
}

fn normalize_space(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn valid_date(date: &str) -> bool {
    let bytes = date.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    if !bytes
        .iter()
        .enumerate()
        .all(|(index, b)| index == 4 || index == 7 || b.is_ascii_digit())
    {
        return false;
    }
    let year: u32 = date[0..4].parse().unwrap_or(0);
    let month: u32 = date[5..7].parse().unwrap_or(0);
    let day: u32 = date[8..10].parse().unwrap_or(0);
    if year == 0 || !(1..=12).contains(&month) || day == 0 {
        return false;
    }
    let leap = (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        _ => return false,
    };
    day <= days
}

// ---- Metainfo ---------------------------------------------------------------------------------

fn check_metainfo(root: &Path, bug: bool) -> Result<(), String> {
    let id = format!("ly.anoma.{}", brand::NAME);
    let path = root.join(format!("packaging/{id}.metainfo.xml"));
    let source = read_to_string(&path)?;
    let source = if bug {
        // Planted regression: the release version drifts from the shipped crate versions.
        mutate_release_version(&source)
    } else {
        source
    };
    validate_metainfo(&source, root, &id, brand::NAME)
}

fn mutate_release_version(source: &str) -> String {
    let marker = "<release version=\"";
    let Some(start) = source.find(marker) else {
        return source.to_owned();
    };
    let value_start = start + marker.len();
    let Some(end) = source[value_start..].find('"') else {
        return source.to_owned();
    };
    let value = &source[value_start..value_start + end];
    let broken = format!("0{value}");
    format!(
        "{}{broken}{}",
        &source[..value_start],
        &source[value_start + end..]
    )
}

fn child_text(parent: &Element, name: &str) -> Result<String, String> {
    let element = parent
        .child(name)
        .ok_or_else(|| format!("missing <{name}>"))?;
    Ok(element.text().trim().to_owned())
}

fn url_value(doc: &Element, kind: &str) -> Result<String, String> {
    doc.children_named("url")
        .find(|element| element.attr("type") == Some(kind))
        .map(|element| element.text().trim().to_owned())
        .ok_or_else(|| format!("missing <url type=\"{kind}\">"))
}

fn validate_metainfo(source: &str, root: &Path, id: &str, name: &str) -> Result<(), String> {
    let doc = parse_xml(source).map_err(|e| format!("XML: {e}"))?;
    if doc.name != "component" {
        return Err(format!("root element is <{}>, expected <component>", doc.name));
    }
    if doc.attr("type") != Some("desktop-application") {
        return Err("root <component> is not type=\"desktop-application\"".into());
    }
    let actual_id = child_text(&doc, "id")?;
    if actual_id != id {
        return Err(format!("<id> is {actual_id:?}, expected {id:?}"));
    }
    let launchable = doc
        .children_named("launchable")
        .find(|element| element.attr("type") == Some("desktop-id"))
        .ok_or_else(|| "missing <launchable type=\"desktop-id\">".to_string())?;
    let launchable_text = launchable.text();
    let launchable_id = launchable_text.trim();
    let expected_launchable = format!("{id}.desktop");
    if launchable_id != expected_launchable {
        return Err(format!(
            "<launchable> is {launchable_id:?}, expected {expected_launchable:?}"
        ));
    }
    let metadata_license = child_text(&doc, "metadata_license")?;
    if metadata_license != "CC0-1.0" {
        return Err(format!("<metadata_license> is {metadata_license:?}, expected \"CC0-1.0\""));
    }
    let workspace_license = toml_value(&read_to_string(&root.join("Cargo.toml"))?, "[workspace.package]", "license")?;
    let project_license = child_text(&doc, "project_license")?;
    if project_license != workspace_license {
        return Err(format!(
            "<project_license> {project_license:?} != workspace license {workspace_license:?}"
        ));
    }
    let actual_name = child_text(&doc, "name")?;
    if actual_name != name {
        return Err(format!("<name> is {actual_name:?}, expected {name:?}"));
    }
    let summary = child_text(&doc, "summary")?;
    if summary.is_empty() || summary.chars().count() > 35 || summary.ends_with('.') {
        return Err(format!(
            "<summary> {summary:?} must be 1-35 chars and have no trailing period"
        ));
    }
    let homepage = url_value(&doc, "homepage")?;
    if homepage != brand::WEBSITE {
        return Err(format!("homepage {homepage:?} != {:?}", brand::WEBSITE));
    }
    let vcs = url_value(&doc, "vcs-browser")?;
    if vcs != brand::SOURCE {
        return Err(format!("vcs-browser {vcs:?} != {:?}", brand::SOURCE));
    }
    if url_value(&doc, "bugtracker")?.is_empty() {
        return Err("empty bugtracker URL".into());
    }
    if !doc
        .children_named("content_rating")
        .any(|element| element.attr("type") == Some("oars-1.1"))
    {
        return Err("missing <content_rating type=\"oars-1.1\">".into());
    }
    let mut all = Vec::new();
    descendants(&doc, &mut all);
    let internet: Vec<String> = all
        .iter()
        .filter(|element| element.name == "internet")
        .map(|element| element.text().trim().to_owned())
        .collect();
    for value in &internet {
        match value.as_str() {
            "offline-only" => {}
            "always" => return Err("<internet>always</internet> is wrong for an offline-capable app".into()),
            other => return Err(format!("unexpected <internet>{other}</internet>")),
        }
    }
    let description = doc
        .child("description")
        .ok_or_else(|| "missing <description>".to_string())?;
    let description_text = normalize_space(&description.text());
    let locales_dir = root.join("crates/i18n/locales");
    let mut locale_files = 0usize;
    for entry in std::fs::read_dir(&locales_dir).map_err(|e| format!("{}: {e}", locales_dir.display()))? {
        let entry = entry.map_err(|e| format!("{}: {e}", locales_dir.display()))?;
        if entry.path().extension().is_some_and(|ext| ext == "ftl") {
            locale_files += 1;
        }
    }
    let count_phrase = format!("translated into {locale_files} languages");
    if !description_text.contains(&count_phrase) {
        return Err(format!(
            "<description> does not say {count_phrase:?} (locale files: {locale_files})"
        ));
    }
    let releases = doc
        .child("releases")
        .ok_or_else(|| "missing <releases>".to_string())?;
    let release = releases
        .children_named("release")
        .next()
        .ok_or_else(|| "<releases> has no <release>".to_string())?;
    let version = release
        .attr("version")
        .ok_or_else(|| "release is missing version".to_string())?;
    let date = release
        .attr("date")
        .ok_or_else(|| "release is missing date".to_string())?;
    let desktop_version = toml_value(&read_to_string(&root.join("apps/desktop/Cargo.toml"))?, "[package]", "version")?;
    let cli_version = toml_value(&read_to_string(&root.join("apps/cli/Cargo.toml"))?, "[package]", "version")?;
    if version != desktop_version || version != cli_version {
        return Err(format!(
            "first release {version:?} != desktop {desktop_version:?} / cli {cli_version:?}"
        ));
    }
    if !valid_date(date) {
        return Err(format!("release date {date:?} is not a valid YYYY-MM-DD date"));
    }
    let details = release
        .children_named("url")
        .find(|element| element.attr("type") == Some("details"))
        .ok_or_else(|| "release is missing <url type=\"details\">".to_string())?;
    let expected_details = format!("{}/releases/tag/v{version}", brand::SOURCE);
    if details.text().trim() != expected_details {
        return Err(format!(
            "release details URL {:?} != {expected_details:?}",
            details.text().trim()
        ));
    }
    let notes = root.join(format!("docs/releases/{version}.md"));
    if !notes.is_file() {
        return Err(format!("missing release notes {}", notes.display()));
    }
    Ok(())
}

// ---- Desktop entry ----------------------------------------------------------------------------

fn parse_desktop_entry(source: &str) -> Result<BTreeMap<String, String>, String> {
    let mut entries = BTreeMap::new();
    let mut in_desktop = false;
    let mut saw_desktop = false;
    for (line_index, raw_line) in source.lines().enumerate() {
        let line = raw_line.trim_end_matches('\r');
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            if !line.ends_with(']') {
                return Err(format!("line {}: malformed group header", line_index + 1));
            }
            let group = &line[1..line.len() - 1];
            if group == "Desktop Entry" {
                if saw_desktop {
                    return Err("duplicate [Desktop Entry] group".into());
                }
                saw_desktop = true;
                in_desktop = true;
            } else {
                in_desktop = false;
            }
            continue;
        }
        if !in_desktop {
            continue;
        }
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| format!("line {}: expected key=value", line_index + 1))?;
        if key.is_empty() || key.chars().any(char::is_whitespace) {
            return Err(format!("line {}: malformed key {key:?}", line_index + 1));
        }
        if entries.insert(key.to_owned(), value.to_owned()).is_some() {
            return Err(format!("duplicate key {key:?}"));
        }
    }
    if !saw_desktop {
        return Err("missing [Desktop Entry] group".into());
    }
    Ok(entries)
}

fn desktop_value<'a>(entries: &'a BTreeMap<String, String>, key: &str) -> Result<&'a str, String> {
    entries
        .get(key)
        .map(String::as_str)
        .ok_or_else(|| format!("missing {key}"))
}

fn desktop_list_set(value: &str) -> BTreeSet<&str> {
    value.split(';').filter(|item| !item.is_empty()).collect()
}

fn desktop_locale(tag: &str) -> String {
    match tag {
        "zh-Hans" => "zh_CN".into(),
        "zh-Hant" => "zh_TW".into(),
        other => other.replace('-', "_"),
    }
}

fn check_desktop(root: &Path, bug: bool) -> Result<(), String> {
    let path = root.join(format!("packaging/ly.anoma.{}.desktop", brand::NAME));
    let source = read_to_string(&path)?;
    let source = if bug {
        // Planted regression: the desktop entry stops advertising PDF support.
        source.replacen("application/pdf", "text/plain", 1)
    } else {
        source
    };
    validate_desktop(&source, root)
}

fn validate_desktop(source: &str, root: &Path) -> Result<(), String> {
    let entries = parse_desktop_entry(source)?;
    let name = brand::NAME;
    let expected_id = format!("ly.anoma.{name}");
    let expected_exec = format!("{}-desktop %F", name.to_ascii_lowercase());
    for (key, expected) in [
        ("Type", "Application".to_owned()),
        ("Name", name.to_owned()),
        ("Exec", expected_exec),
        ("Icon", expected_id.clone()),
        ("StartupWMClass", expected_id.clone()),
        ("Terminal", "false".to_owned()),
        ("StartupNotify", "true".to_owned()),
    ] {
        let actual = desktop_value(&entries, key)?;
        if actual != expected {
            return Err(format!("{key}={actual:?}, expected {expected:?}"));
        }
    }
    let template = parse_desktop_entry(&read_to_string(&root.join("packaging/linux/app.desktop"))?)?;
    let mime = desktop_value(&entries, "MimeType")?;
    if !mime.split(';').any(|item| item == "application/pdf") {
        return Err(format!("MimeType {mime:?} does not include application/pdf"));
    }
    let template_mime = desktop_value(&template, "MimeType")?;
    if desktop_list_set(mime) != desktop_list_set(template_mime) {
        return Err(format!(
            "MimeType {mime:?} != packaging/linux/app.desktop {template_mime:?}"
        ));
    }
    let categories = desktop_value(&entries, "Categories")?;
    let template_categories = desktop_value(&template, "Categories")?;
    if desktop_list_set(categories) != desktop_list_set(template_categories) {
        return Err(format!(
            "Categories {categories:?} != packaging/linux/app.desktop {template_categories:?}"
        ));
    }
    let locales_dir = root.join("crates/i18n/locales");
    let mut saw_english = false;
    let mut expected_locale_keys = BTreeSet::new();
    let mut locale_files = Vec::new();
    for entry in std::fs::read_dir(&locales_dir).map_err(|e| format!("{}: {e}", locales_dir.display()))? {
        let entry = entry.map_err(|e| format!("{}: {e}", locales_dir.display()))?;
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "ftl") {
            locale_files.push(path);
        }
    }
    locale_files.sort();
    for path in locale_files {
        let tag = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .ok_or_else(|| format!("{}: non-UTF-8 locale name", path.display()))?;
        let locale_source = read_to_string(&path)?;
        let generic = ftl_value(&locale_source, "desktop-generic-name")?;
        let comment = ftl_value(&locale_source, "setup-tagline")?;
        if tag == "en" {
            saw_english = true;
            if desktop_value(&entries, "GenericName")? != generic {
                return Err(format!("GenericName does not match en.ftl ({generic:?})"));
            }
            if desktop_value(&entries, "Comment")? != comment {
                return Err(format!("Comment does not match en.ftl ({comment:?})"));
            }
            continue;
        }
        let locale = desktop_locale(tag);
        let generic_key = format!("GenericName[{locale}]");
        let comment_key = format!("Comment[{locale}]");
        if desktop_value(&entries, &generic_key)? != generic {
            return Err(format!("{generic_key} does not match {tag}.ftl ({generic:?})"));
        }
        if desktop_value(&entries, &comment_key)? != comment {
            return Err(format!("{comment_key} does not match {tag}.ftl ({comment:?})"));
        }
        expected_locale_keys.insert(generic_key);
        expected_locale_keys.insert(comment_key);
    }
    if !saw_english {
        return Err("missing en.ftl locale".into());
    }
    for key in entries.keys() {
        if (key.starts_with("GenericName[") || key.starts_with("Comment["))
            && !expected_locale_keys.contains(key)
        {
            return Err(format!("stale localized desktop key {key:?}"));
        }
    }
    Ok(())
}

// ---- AppImage runtime -------------------------------------------------------------------------

fn check_appimage_runtime(root: &Path, bug: bool) -> Result<(), String> {
    let source = read_to_string(&root.join("scripts/package-linux.sh"))?;
    let source = if bug {
        // Planted regression: the runtime download is no longer pinned.
        source.replace(
            "VHSgunzo/uruntime/releases/download/v",
            "https://github.com/VHSgunzo/uruntime/releases/latest/download/",
        )
    } else {
        source
    };
    validate_appimage_runtime(&source)
}

fn validate_appimage_runtime(source: &str) -> Result<(), String> {
    if source.contains("/releases/latest/") {
        return Err("scripts/package-linux.sh uses /releases/latest/".into());
    }
    if !source.contains("VHSgunzo/uruntime/releases/download/v") {
        return Err("scripts/package-linux.sh: missing pinned uruntime release URL".into());
    }
    let mut digests = Vec::new();
    for (line_index, line) in source.lines().enumerate() {
        if line.trim_start().starts_with('#') {
            continue;
        }
        let mut rest = line;
        while let Some(at) = rest.find("runtime=") {
            rest = &rest[at + "runtime=".len()..];
            let end = rest
                .find(|c: char| c.is_whitespace() || matches!(c, ';' | '"' | '\'' | ')' | '('))
                .unwrap_or(rest.len());
            let digest = &rest[..end];
            if digest.len() != 64
                || !digest
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return Err(format!(
                    "scripts/package-linux.sh:{}: runtime digest {digest:?} is not 64 lowercase hex characters",
                    line_index + 1
                ));
            }
            digests.push(digest.to_owned());
            rest = &rest[end..];
        }
    }
    let unique: BTreeSet<&str> = digests.iter().map(String::as_str).collect();
    if digests.len() < 2 || unique.len() < 2 {
        return Err(format!(
            "scripts/package-linux.sh: expected two distinct runtime digests, found {} ({} distinct)",
            digests.len(),
            unique.len()
        ));
    }
    if !source.contains("x86_64") || !source.contains("aarch64") {
        return Err("scripts/package-linux.sh: missing x86_64 or aarch64 runtime architecture".into());
    }
    Ok(())
}

// ---- Tear suite -------------------------------------------------------------------------------

fn apply(root: &Path, action: &Action, bug: bool) -> Result<(), String> {
    match action {
        Action::CheckMetainfo => check_metainfo(root, bug),
        Action::CheckDesktop => check_desktop(root, bug),
        Action::CheckAppImageRuntime => check_appimage_runtime(root, bug),
        Action::ResolveFlatpak { flatpak_id } => check_flatpak_id(flatpak_id, bug),
    }
}

struct Repo {
    root: PathBuf,
}

struct PackagingHost;

impl Host for PackagingHost {
    type App = Repo;
    type Action = Action;
    type Reply = ();
    type Snap = ();

    fn open(&self, _ctx: &HostCtx) -> Result<Repo, Failure> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .ok_or_else(|| Failure::assert("packaging/root", "no workspace root above tear/"))?;
        Ok(Repo { root: root.to_path_buf() })
    }

    fn act(&self, app: &mut Repo, action: Action, ctx: &HostCtx) -> Result<(), Failure> {
        let bug = ctx.bug.as_deref() == Some(BUG);
        let name = match &action {
            Action::CheckMetainfo => "packaging/metainfo",
            Action::CheckDesktop => "packaging/desktop",
            Action::CheckAppImageRuntime => "packaging/appimage-runtime",
            Action::ResolveFlatpak { .. } => "packaging/flatpak-id",
        };
        apply(&app.root, &action, bug).map_err(|e| Failure::assert(name, e))
    }

    fn observe(&self, _app: &Repo, _ctx: &HostCtx) -> Option<()> {
        Some(())
    }
}

struct Suite;

impl Test for Suite {
    type State = ();
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some(
                "Flathub metainfo, desktop entry, locale translations, Flatpak app IDs and AppImage runtime pinning"
                    .into(),
            ),
            max_steps: Some(MAX_STEPS),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, PackagingHost)
    }

    fn state(&self) {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<Action>> {
        if w.step >= MAX_STEPS as usize {
            return Vec::new();
        }
        let mut choices = vec![
            Choice::exact(Action::CheckMetainfo).weight(4),
            Choice::exact(Action::CheckDesktop).weight(4),
            Choice::exact(Action::CheckAppImageRuntime).weight(2),
        ];
        choices.extend(
            flatpak_ids(w.seed)
                .into_iter()
                .map(|flatpak_id| Choice::exact(Action::ResolveFlatpak { flatpak_id })),
        );
        choices
    }

    fn act(&self, w: &mut World<'_, ()>, action: Action) -> Result<(), Failure> {
        w.send(HOST, action);
        Ok(())
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(Suite)]
}
