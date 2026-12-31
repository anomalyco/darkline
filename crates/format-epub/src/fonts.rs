//! Font loading, metric normalization, fallback resolution, and outline caching.

use crate::budget::Limits;
use crate::ir::FontFaceRule;
use crate::types::{FontFace, FontMeta, FontProvider, GenericFamily, SharedBytes};
use crate::woff::unpack_font;
use kurbo::BezPath;
use read_fonts::TableProvider as _;
use rustc_hash::{FxHashMap, FxHashSet};
use skrifa::attribute::Style;
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::string::StringId;
use skrifa::{GlyphId, MetadataProvider};
use std::collections::hash_map::DefaultHasher;
use std::collections::VecDeque;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

const GLYPH_CACHE_MAX: usize = 8_192;
const CHAR_CACHE_MAX: usize = 65_536;
const FALLBACK_CHAR_CACHE_MAX: usize = 65_536;
const FALLBACK_MISSING_MAX: usize = 65_536;
const FALLBACK_SCRIPT_MAX: usize = 1_024;
const RESOLVE_CACHE_MAX: usize = 1_024;
const EMBEDDED_RULES_MAX: usize = 512;
const EMBEDDED_RULES_MAX_SRC_BYTES: usize = 4 * 1024 * 1024;
const EMBEDDED_FAILED_MAX: usize = 1_024;
const EMBEDDED_KEY_MAX_LEN: usize = 256;
const COVERAGE_MAX_CP: u32 = 4_096;
const COVERAGE_WORDS: usize = (COVERAGE_MAX_CP as usize) / 64;

type GlyphKey = (u32, u32);
type ScriptKey = ([u8; 4], Option<String>);
type FallbackCharKey = (char, [u8; 4], Option<String>);
type ResolveKey = (String, GenericFamily, bool, bool);

/// Global font metrics normalized to a 1.0 em square.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FontMetrics {
    pub units_per_em: u16,
    pub ascent: f32,
    pub descent: f32,
    pub leading: f32,
    pub cap_height: f32,
    pub x_height: f32,
    pub underline_pos: f32,
    pub underline_thickness: f32,
    pub strikeout_pos: f32,
    pub strikeout_thickness: f32,
}

/// A loaded font face with its parsed metadata and normalized metrics.
pub struct LoadedFont {
    #[allow(dead_code)]
    pub id: u32,
    pub data: SharedBytes,
    pub index: u32,
    pub meta: FontMeta,
    pub metrics: FontMetrics,
    coverage: [u64; COVERAGE_WORDS],
    has_smcp: bool,
    shaper_data: OnceLock<Arc<harfrust::ShaperData>>,
}

impl LoadedFont {
    /// Lock-free coverage check for the low Unicode range, parsed charmap otherwise.
    pub fn has_char(&self, ch: char) -> bool {
        let cp = ch as u32;
        if cp < COVERAGE_MAX_CP {
            return self.coverage[(cp / 64) as usize] & (1u64 << (cp % 64)) != 0;
        }
        skrifa::FontRef::from_index(bytes_of(&self.data), self.index)
            .ok()
            .and_then(|font| font.charmap().map(ch))
            .is_some_and(|gid| gid.to_u32() != 0)
    }

    /// True when the face exposes the OpenType smcp feature.
    pub fn has_smcp(&self) -> bool {
        self.has_smcp
    }

    /// Shared, lazily built HarfRust shaping data for this face.
    pub fn shaper_data(&self) -> Option<Arc<harfrust::ShaperData>> {
        if let Some(data) = self.shaper_data.get() {
            return Some(Arc::clone(data));
        }
        let font = harfrust::FontRef::from_index(bytes_of(&self.data), self.index).ok()?;
        let data = self.shaper_data.get_or_init(|| Arc::new(harfrust::ShaperData::new(&font)));
        Some(Arc::clone(data))
    }
}

#[derive(Clone)]
struct EmbeddedRule {
    family_lower: String,
    family_name: String,
    src: Arc<str>,
    src_key: String,
    weight: u16,
    italic: bool,
}

#[derive(Default)]
struct FontStoreInner {
    fonts: Vec<Arc<LoadedFont>>,
    provider_ids: FxHashMap<(usize, u32), u32>,
    resolve_cache: FxHashMap<ResolveKey, Option<(u32, bool, bool)>>,
    embedded_ids: FxHashMap<String, u32>,
    embedded_rules: Vec<EmbeddedRule>,
    embedded_rules_src_bytes: usize,
    embedded_rule_keys: FxHashSet<(String, u16, bool, String)>,
    embedded_failed: FxHashSet<String>,
    loaded_embedded_bytes: u64,
    char_cache: FxHashMap<(u32, char), bool>,
    glyph_cache: FxHashMap<GlyphKey, Option<Arc<BezPath>>>,
    glyph_order: VecDeque<GlyphKey>,
    fallback_script: FxHashMap<ScriptKey, u32>,
    fallback_chars: FxHashMap<FallbackCharKey, u32>,
    fallback_missing: FxHashSet<FallbackCharKey>,
}

struct FontInfo {
    name: String,
    bold: bool,
    italic: bool,
    mono: bool,
    metrics: FontMetrics,
    coverage: [u64; COVERAGE_WORDS],
    has_smcp: bool,
}

/// Thread-safe store of loaded font faces for one publication.
pub struct FontStore {
    provider: Arc<dyn FontProvider>,
    limits: Limits,
    inner: Mutex<FontStoreInner>,
}

impl FontStore {
    pub fn new(provider: Arc<dyn FontProvider>, limits: Limits) -> Self {
        Self { provider, limits, inner: Mutex::new(FontStoreInner::default()) }
    }

    fn lock_inner(&self) -> MutexGuard<'_, FontStoreInner> {
        self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Register embedded font face declarations without reading their bytes yet.
    pub fn register_embedded(&self, rules: &[FontFaceRule]) {
        let mut inner = self.lock_inner();
        let mut added = false;
        for rule in rules {
            if inner.embedded_rules.len() >= EMBEDDED_RULES_MAX {
                break;
            }
            let family_lower = normalize_family(&rule.family);
            let src = rule.src.trim();
            if family_lower.is_empty() || src.is_empty() {
                continue;
            }
            let weight = if rule.weight == 0 { 400 } else { rule.weight };
            let src_key = embedded_src_key(src);
            let key = (family_lower.clone(), weight, rule.italic, src_key.clone());
            if inner.embedded_rule_keys.contains(&key) {
                continue;
            }
            if inner.embedded_rules_src_bytes.saturating_add(src.len()) > EMBEDDED_RULES_MAX_SRC_BYTES {
                continue;
            }
            inner.embedded_rule_keys.insert(key);
            inner.embedded_rules_src_bytes += src.len();
            inner.embedded_rules.push(EmbeddedRule {
                family_lower,
                family_name: rule.family.trim().to_string(),
                src: Arc::from(src),
                src_key,
                weight,
                italic: rule.italic,
            });
            added = true;
        }
        if added {
            inner.resolve_cache.clear();
        }
    }

    /// Resolve a family stack to a loaded face id and synthetic style flags.
    pub fn resolve(
        &self,
        families: &[String],
        generic: GenericFamily,
        bold: bool,
        italic: bool,
        load_embedded: &dyn Fn(&str) -> Option<Vec<u8>>,
    ) -> Option<(u32, bool, bool)> {
        let key: ResolveKey = (families.join("\u{1f}"), generic, bold, italic);
        {
            let inner = self.lock_inner();
            if let Some(&cached) = inner.resolve_cache.get(&key) {
                return cached;
            }
        }
        let result = self.resolve_uncached(families, generic, bold, italic, load_embedded);
        let mut inner = self.lock_inner();
        if inner.resolve_cache.len() >= RESOLVE_CACHE_MAX {
            inner.resolve_cache.clear();
        }
        inner.resolve_cache.insert(key, result);
        result
    }

    fn resolve_uncached(
        &self,
        families: &[String],
        generic: GenericFamily,
        bold: bool,
        italic: bool,
        load_embedded: &dyn Fn(&str) -> Option<Vec<u8>>,
    ) -> Option<(u32, bool, bool)> {
        for family in families {
            let name = family.trim();
            if name.is_empty() {
                continue;
            }
            if let Some(mapped) = css_generic(name) {
                if let Some(result) = self.resolve_generic(mapped, bold, italic) {
                    return Some(result);
                }
                continue;
            }
            let family_lower = normalize_family(name);
            if let Some(result) = self.resolve_embedded(&family_lower, bold, italic, load_embedded) {
                return Some(result);
            }
            if let Some(face) = self.provider.family(name, bold, italic)
                && let Some(result) = self.resolve_face(face, name, bold, italic)
            {
                return Some(result);
            }
        }
        if let Some(result) = self.resolve_generic(generic, bold, italic) {
            return Some(result);
        }
        for candidate in [GenericFamily::Serif, GenericFamily::Sans, GenericFamily::Mono] {
            if candidate == generic {
                continue;
            }
            if let Some(result) = self.resolve_generic(candidate, bold, italic) {
                return Some(result);
            }
        }
        None
    }

    /// Resolve a fallback face covering a character, with script and negative caches.
    pub fn resolve_fallback(&self, ch: char, script: [u8; 4], lang: Option<&str>) -> Option<u32> {
        let lang_key = lang.map(str::to_string);
        let script_key: ScriptKey = (script, lang_key.clone());
        let char_key: FallbackCharKey = (ch, script, lang_key);
        let script_candidate = {
            let inner = self.lock_inner();
            if inner.fallback_missing.contains(&char_key) {
                return None;
            }
            if let Some(&id) = inner.fallback_chars.get(&char_key) {
                return Some(id);
            }
            inner.fallback_script.get(&script_key).copied()
        };
        if let Some(id) = script_candidate
            && self.has_char(id, ch)
        {
            let mut inner = self.lock_inner();
            insert_fallback_char(&mut inner, char_key, id);
            return Some(id);
        }
        let face = self.provider.covering(ch, script, lang);
        let resolved = face.and_then(|face| {
            let hint = String::from_utf8_lossy(&script).into_owned();
            self.resolve_face(face, &hint, false, false).map(|(id, _, _)| id)
        });
        let Some(id) = resolved else {
            let mut inner = self.lock_inner();
            insert_fallback_missing(&mut inner, char_key);
            return None;
        };
        if !self.has_char(id, ch) {
            let mut inner = self.lock_inner();
            insert_fallback_missing(&mut inner, char_key);
            return None;
        }
        let mut inner = self.lock_inner();
        if inner.fallback_script.len() >= FALLBACK_SCRIPT_MAX {
            inner.fallback_script.clear();
        }
        inner.fallback_script.insert(script_key, id);
        insert_fallback_char(&mut inner, char_key, id);
        Some(id)
    }

    /// Return true when the loaded face has a non-.notdef glyph for a character.
    pub fn has_char(&self, font_id: u32, ch: char) -> bool {
        let Some(loaded) = self.get(font_id) else {
            return false;
        };
        if (ch as u32) < COVERAGE_MAX_CP {
            return loaded.has_char(ch);
        }
        {
            let inner = self.lock_inner();
            if let Some(&covered) = inner.char_cache.get(&(font_id, ch)) {
                return covered;
            }
        }
        let covered = loaded.has_char(ch);
        let mut inner = self.lock_inner();
        if inner.char_cache.len() >= CHAR_CACHE_MAX {
            inner.char_cache.clear();
        }
        inner.char_cache.insert((font_id, ch), covered);
        covered
    }

    /// Cached HarfRust shaping data for a loaded face.
    pub fn shaper_data(&self, font_id: u32) -> Option<Arc<harfrust::ShaperData>> {
        self.get(font_id).and_then(|loaded| loaded.shaper_data())
    }

    /// True when the loaded face exposes the OpenType smcp feature.
    pub fn has_smcp(&self, font_id: u32) -> bool {
        self.get(font_id).is_some_and(|loaded| loaded.has_smcp())
    }

    pub fn get(&self, font_id: u32) -> Option<Arc<LoadedFont>> {
        let inner = self.lock_inner();
        inner.fonts.get(font_id as usize).map(Arc::clone)
    }

    pub fn meta(&self, font_id: u32) -> Option<FontMeta> {
        let inner = self.lock_inner();
        inner.fonts.get(font_id as usize).map(|font| font.meta.clone())
    }

    pub fn all_meta(&self) -> Vec<FontMeta> {
        let inner = self.lock_inner();
        inner.fonts.iter().map(|font| font.meta.clone()).collect()
    }

    /// Extract a glyph outline in 1 pt Y-down coordinates (baseline at y = 0).
    pub fn glyph_outline(&self, font_id: u32, gid: u32) -> Option<Arc<BezPath>> {
        let key: GlyphKey = (font_id, gid);
        let loaded = {
            let inner = self.lock_inner();
            if let Some(entry) = inner.glyph_cache.get(&key) {
                return entry.as_ref().cloned();
            }
            {
                let font = inner.fonts.get(font_id as usize)?;
                Arc::clone(font)
            }
        };
        let path = extract_glyph_outline(&loaded, gid);
        let mut inner = self.lock_inner();
        if !inner.glyph_cache.contains_key(&key) {
            if inner.glyph_cache.len() >= GLYPH_CACHE_MAX {
                let remove = GLYPH_CACHE_MAX / 2;
                for _ in 0..remove {
                    if let Some(old) = inner.glyph_order.pop_front() {
                        inner.glyph_cache.remove(&old);
                    } else {
                        break;
                    }
                }
            }
            inner.glyph_cache.insert(key, path.clone());
            inner.glyph_order.push_back(key);
        }
        path
    }

    fn resolve_generic(&self, generic: GenericFamily, bold: bool, italic: bool) -> Option<(u32, bool, bool)> {
        let label = generic_name(generic);
        if let Some(face) = self.provider.generic(generic, bold, italic)
            && let Some(result) = self.resolve_face(face, label, bold, italic)
        {
            return Some(result);
        }
        if (bold || italic)
            && let Some(face) = self.provider.generic(generic, false, false)
            && let Some(result) = self.resolve_face(face, label, bold, italic)
        {
            return Some(result);
        }
        None
    }

    fn resolve_face(
        &self,
        face: FontFace,
        name_hint: &str,
        bold: bool,
        italic: bool,
    ) -> Option<(u32, bool, bool)> {
        let (data, index) = face;
        let key = (Arc::as_ptr(&data).addr(), index);
        {
            let inner = self.lock_inner();
            if let Some(&id) = inner.provider_ids.get(&key)
                && let Some(font) = inner.fonts.get(id as usize)
            {
                return Some((id, bold && !font.meta.bold, italic && !font.meta.italic));
            }
        }
        let info = analyze_font(bytes_of(&data), index, name_hint)?;
        let mut inner = self.lock_inner();
        if let Some(&id) = inner.provider_ids.get(&key)
            && let Some(font) = inner.fonts.get(id as usize)
        {
            return Some((id, bold && !font.meta.bold, italic && !font.meta.italic));
        }
        let id = u32::try_from(inner.fonts.len()).ok()?;
        let meta = FontMeta {
            id,
            name: info.name,
            bold: info.bold,
            italic: info.italic,
            mono: info.mono,
        };
        let result = (id, bold && !meta.bold, italic && !meta.italic);
        let loaded = Arc::new(LoadedFont {
            id,
            data,
            index,
            meta,
            metrics: info.metrics,
            coverage: info.coverage,
            has_smcp: info.has_smcp,
            shaper_data: OnceLock::new(),
        });
        inner.fonts.push(loaded);
        inner.provider_ids.insert(key, id);
        Some(result)
    }

    fn resolve_embedded(
        &self,
        family_lower: &str,
        bold: bool,
        italic: bool,
        load_embedded: &dyn Fn(&str) -> Option<Vec<u8>>,
    ) -> Option<(u32, bool, bool)> {
        let candidates = {
            let inner = self.lock_inner();
            if inner.embedded_rules.is_empty() {
                return None;
            }
            let target_weight = if bold { 700i32 } else { 400i32 };
            let mut ranked: Vec<(i32, usize)> = Vec::new();
            for (index, rule) in inner.embedded_rules.iter().enumerate() {
                if rule.family_lower != family_lower {
                    continue;
                }
                let style_penalty = if rule.italic == italic { 0 } else if italic { 1_000 } else { 500 };
                let weight_penalty = (i32::from(rule.weight) - target_weight).abs();
                ranked.push((style_penalty + weight_penalty, index));
            }
            if ranked.is_empty() {
                return None;
            }
            ranked.sort_by_key(|&(score, index)| (score, index));
            let mut rules = Vec::new();
            for (_, index) in ranked {
                if let Some(rule) = inner.embedded_rules.get(index) {
                    rules.push(rule.clone());
                }
            }
            rules
        };
        for rule in candidates {
            if let Some(id) =
                self.try_embedded_src(&rule.src, &rule.src_key, &rule.family_name, load_embedded)
            {
                let meta = {
                    let inner = self.lock_inner();
                    inner.fonts.get(id as usize).map(|font| (font.meta.bold, font.meta.italic))?
                };
                return Some((id, bold && !meta.0, italic && !meta.1));
            }
        }
        None
    }

    fn try_embedded_src(
        &self,
        src: &str,
        src_key: &str,
        family_hint: &str,
        load_embedded: &dyn Fn(&str) -> Option<Vec<u8>>,
    ) -> Option<u32> {
        {
            let inner = self.lock_inner();
            if inner.embedded_failed.contains(src_key) {
                return None;
            }
            if let Some(&id) = inner.embedded_ids.get(src_key) {
                return Some(id);
            }
        }
        let raw = match load_embedded(src) {
            Some(bytes) => bytes,
            None => {
                self.mark_embedded_failed(src_key);
                return None;
            }
        };
        let unpacked = match unpack_font(&raw, &self.limits, None) {
            Ok(bytes) => bytes,
            Err(_) => {
                self.mark_embedded_failed(src_key);
                return None;
            }
        };
        let info = match analyze_font(&unpacked, 0, family_hint) {
            Some(info) => info,
            None => {
                self.mark_embedded_failed(src_key);
                return None;
            }
        };
        let shared: SharedBytes = Arc::new(unpacked);
        let mut inner = self.lock_inner();
        if let Some(&id) = inner.embedded_ids.get(src_key) {
            return Some(id);
        }
        let data_len = bytes_of(&shared).len() as u64;
        let Some(new_total) = inner.loaded_embedded_bytes.checked_add(data_len) else {
            insert_embedded_failed(&mut inner, src_key);
            return None;
        };
        if new_total > self.limits.max_total_font_bytes {
            insert_embedded_failed(&mut inner, src_key);
            return None;
        }
        let id = u32::try_from(inner.fonts.len()).ok()?;
        let meta = FontMeta {
            id,
            name: info.name,
            bold: info.bold,
            italic: info.italic,
            mono: info.mono,
        };
        let loaded = Arc::new(LoadedFont {
            id,
            data: shared,
            index: 0,
            meta,
            metrics: info.metrics,
            coverage: info.coverage,
            has_smcp: info.has_smcp,
            shaper_data: OnceLock::new(),
        });
        inner.fonts.push(loaded);
        inner.loaded_embedded_bytes = new_total;
        inner.embedded_ids.insert(src_key.to_string(), id);
        Some(id)
    }

    fn mark_embedded_failed(&self, src_key: &str) {
        let mut inner = self.lock_inner();
        insert_embedded_failed(&mut inner, src_key);
    }
}

fn bytes_of(data: &SharedBytes) -> &[u8] {
    let inner: &(dyn AsRef<[u8]> + Send + Sync) = &**data;
    inner.as_ref()
}

fn normalize_family(name: &str) -> String {
    name.trim().to_ascii_lowercase()
}

fn embedded_src_key(src: &str) -> String {
    if src.len() <= EMBEDDED_KEY_MAX_LEN {
        return src.to_string();
    }
    let mut hasher = DefaultHasher::new();
    src.hash(&mut hasher);
    format!("{}:{:016x}", src.len(), hasher.finish())
}

fn insert_embedded_failed(inner: &mut FontStoreInner, src_key: &str) {
    if inner.embedded_failed.len() >= EMBEDDED_FAILED_MAX {
        inner.embedded_failed.clear();
    }
    inner.embedded_failed.insert(src_key.to_string());
}

fn css_generic(name: &str) -> Option<GenericFamily> {
    match normalize_family(name).as_str() {
        "serif" | "cursive" | "fantasy" => Some(GenericFamily::Serif),
        "sans-serif" | "system-ui" | "ui-sans-serif" => Some(GenericFamily::Sans),
        "monospace" | "ui-monospace" => Some(GenericFamily::Mono),
        _ => None,
    }
}

fn generic_name(generic: GenericFamily) -> &'static str {
    match generic {
        GenericFamily::Serif => "serif",
        GenericFamily::Sans => "sans-serif",
        GenericFamily::Mono => "monospace",
    }
}

fn insert_fallback_char(inner: &mut FontStoreInner, key: FallbackCharKey, id: u32) {
    if inner.fallback_chars.len() >= FALLBACK_CHAR_CACHE_MAX {
        inner.fallback_chars.clear();
    }
    inner.fallback_chars.insert(key, id);
}

fn insert_fallback_missing(inner: &mut FontStoreInner, key: FallbackCharKey) {
    if inner.fallback_missing.len() >= FALLBACK_MISSING_MAX {
        inner.fallback_missing.clear();
    }
    inner.fallback_missing.insert(key);
}

fn analyze_font(bytes: &[u8], index: u32, name_hint: &str) -> Option<FontInfo> {
    let font = skrifa::FontRef::from_index(bytes, index).ok()?;
    let raw = font.metrics(Size::unscaled(), LocationRef::default());
    let attrs = font.attributes();
    let bold = attrs.weight.value() >= 600.0;
    let italic = !matches!(attrs.style, Style::Normal);
    let mono = raw.is_monospace;
    let name = font
        .localized_strings(StringId::TYPOGRAPHIC_FAMILY_NAME)
        .english_or_first()
        .or_else(|| font.localized_strings(StringId::FAMILY_NAME).english_or_first())
        .map(|value| value.to_string())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| name_hint.to_string());
    let metrics = normalize_metrics(&raw);
    let charmap = font.charmap();
    let mut coverage = [0u64; COVERAGE_WORDS];
    for cp in 0..COVERAGE_MAX_CP {
        if let Some(ch) = char::from_u32(cp)
            && charmap.map(ch).is_some_and(|gid| gid.to_u32() != 0)
        {
            coverage[(cp / 64) as usize] |= 1u64 << (cp % 64);
        }
    }
    let has_smcp = font
        .gsub()
        .ok()
        .and_then(|gsub| gsub.feature_list().ok())
        .is_some_and(|list| {
            list.feature_records()
                .iter()
                .any(|record| record.feature_tag() == harfrust::Tag::new(b"smcp"))
        });
    Some(FontInfo { name, bold, italic, mono, metrics, coverage, has_smcp })
}

fn normalize_metrics(raw: &skrifa::metrics::Metrics) -> FontMetrics {
    let units_per_em = if raw.units_per_em == 0 { 1_000 } else { raw.units_per_em };
    let upem = f32::from(units_per_em);
    let inv = 1.0 / upem;
    let mut ascent = (raw.ascent * inv).abs();
    if !ascent.is_finite() || ascent <= 0.0 {
        ascent = 0.8;
    }
    let mut descent = (raw.descent * inv).abs();
    if !descent.is_finite() {
        descent = 0.2;
    }
    let mut leading = raw.leading * inv;
    if !leading.is_finite() || leading < 0.0 {
        leading = 0.0;
    }
    let cap_height = raw
        .cap_height
        .map(|value| value * inv)
        .filter(|value| value.is_finite() && *value > 0.0)
        .unwrap_or(0.7);
    let x_height = raw
        .x_height
        .map(|value| value * inv)
        .filter(|value| value.is_finite() && *value > 0.0)
        .unwrap_or(0.5);
    let (underline_pos, underline_thickness) = match raw.underline {
        Some(dec) => {
            let pos = -dec.offset * inv;
            let thickness = (dec.thickness * inv).abs();
            (
                if pos.is_finite() && pos > 0.0 { pos } else { 0.1 },
                if thickness.is_finite() && thickness > 0.0 { thickness } else { 0.05 },
            )
        }
        None => (0.1, 0.05),
    };
    let (strikeout_pos, strikeout_thickness) = match raw.strikeout {
        Some(dec) => {
            let pos = dec.offset * inv;
            let thickness = (dec.thickness * inv).abs();
            (
                if pos.is_finite() && pos > 0.0 { pos } else { 0.3 },
                if thickness.is_finite() && thickness > 0.0 { thickness } else { 0.05 },
            )
        }
        None => (0.3, 0.05),
    };
    FontMetrics {
        units_per_em,
        ascent,
        descent,
        leading,
        cap_height,
        x_height,
        underline_pos,
        underline_thickness,
        strikeout_pos,
        strikeout_thickness,
    }
}

struct KurboPen {
    path: BezPath,
    scale: f64,
}

impl KurboPen {
    fn point(&self, x: f32, y: f32) -> (f64, f64) {
        (f64::from(x) * self.scale, -f64::from(y) * self.scale)
    }
}

impl OutlinePen for KurboPen {
    fn move_to(&mut self, x: f32, y: f32) {
        let p = self.point(x, y);
        self.path.move_to(p);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let p = self.point(x, y);
        self.path.line_to(p);
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        let c = self.point(cx0, cy0);
        let p = self.point(x, y);
        self.path.quad_to(c, p);
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        let c0 = self.point(cx0, cy0);
        let c1 = self.point(cx1, cy1);
        let p = self.point(x, y);
        self.path.curve_to(c0, c1, p);
    }

    fn close(&mut self) {
        self.path.close_path();
    }
}

fn extract_glyph_outline(loaded: &LoadedFont, gid: u32) -> Option<Arc<BezPath>> {
    let font = skrifa::FontRef::from_index(bytes_of(&loaded.data), loaded.index).ok()?;
    let outlines = font.outline_glyphs();
    let glyph = outlines.get(GlyphId::new(gid))?;
    let upem = f64::from(loaded.metrics.units_per_em.max(1));
    let mut pen = KurboPen { path: BezPath::new(), scale: 1.0 / upem };
    let settings = DrawSettings::unhinted(Size::unscaled(), LocationRef::default());
    glyph.draw(settings, &mut pen).ok()?;
    if pen.path.elements().is_empty() {
        None
    } else {
        Some(Arc::new(pen.path))
    }
}

/// Map a Unicode scalar to an ISO 15924 script tag used for fallback selection.
pub fn detect_script(ch: char) -> [u8; 4] {
    if is_combining_mark(ch) {
        return *b"Zinh";
    }
    let cp = ch as u32;
    match cp {
        0x0041..=0x005A | 0x0061..=0x007A | 0x00C0..=0x024F | 0x1E00..=0x1EFF | 0x2C60..=0x2C7F
        | 0xA720..=0xA7FF | 0xAB30..=0xAB6F => *b"Latn",
        0x0370..=0x03FF | 0x1F00..=0x1FFF => *b"Grek",
        0x0400..=0x052F | 0x1C80..=0x1C8F | 0x2DE0..=0x2DFF | 0xA640..=0xA69F => *b"Cyrl",
        0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF
        | 0x1EE00..=0x1EEFF => *b"Arab",
        0x0590..=0x05FF | 0xFB1D..=0xFB4F => *b"Hebr",
        0x0900..=0x097F | 0xA8E0..=0xA8FF => *b"Deva",
        0x0980..=0x09FF => *b"Beng",
        0x0B80..=0x0BFF => *b"Taml",
        0x0C00..=0x0C7F => *b"Telu",
        0x0E00..=0x0E7F => *b"Thai",
        0x10A0..=0x10FF | 0x1C90..=0x1CBF | 0x2D00..=0x2D2F => *b"Geor",
        0x0530..=0x058F | 0xFB13..=0xFB17 => *b"Armn",
        0x1200..=0x139F | 0x2D80..=0x2DDF | 0xAB00..=0xAB2F => *b"Ethi",
        0x3040..=0x309F | 0x1B001..=0x1B11F => *b"Hira",
        0x30A0..=0x30FF | 0x31F0..=0x31FF | 0xFF65..=0xFF9F | 0x1B000..=0x1B0FF => *b"Kana",
        0x1100..=0x11FF | 0x3130..=0x318F | 0xA960..=0xA97F | 0xAC00..=0xD7AF | 0xD7B0..=0xD7FF => *b"Hang",
        0x3000..=0x303F | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF
        | 0x20000..=0x2A6DF | 0x2A700..=0x2EBEF | 0x2F800..=0x2FA1F | 0x30000..=0x323AF
        | 0xFF00..=0xFFEF => *b"Hani",
        _ => *b"Zyyy",
    }
}

/// Return true for combining marks, variation selectors, and join controls.
pub fn is_combining_mark(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x0300..=0x036F
            | 0x0483..=0x0489
            | 0x0591..=0x05BD
            | 0x05BF
            | 0x05C1..=0x05C2
            | 0x05C4..=0x05C5
            | 0x05C7
            | 0x0610..=0x061A
            | 0x064B..=0x065F
            | 0x0670
            | 0x06D6..=0x06DC
            | 0x06DF..=0x06E4
            | 0x06E7..=0x06E8
            | 0x06EA..=0x06ED
            | 0x0711
            | 0x0730..=0x074A
            | 0x07A6..=0x07B0
            | 0x07EB..=0x07F3
            | 0x07FD
            | 0x0816..=0x0819
            | 0x081B..=0x0823
            | 0x0825..=0x0827
            | 0x0829..=0x082D
            | 0x0859..=0x085B
            | 0x08D3..=0x08FF
            | 0x093A..=0x093C
            | 0x0941..=0x0948
            | 0x094D
            | 0x0951..=0x0957
            | 0x0962..=0x0963
            | 0x0981
            | 0x09BC
            | 0x09C1..=0x09C4
            | 0x09CD
            | 0x09E2..=0x09E3
            | 0x0A3C
            | 0x0A41..=0x0A42
            | 0x0A47..=0x0A48
            | 0x0A4B..=0x0A4D
            | 0x0A51
            | 0x0A70..=0x0A71
            | 0x0A75
            | 0x0ABC
            | 0x0AC1..=0x0AC5
            | 0x0AC7..=0x0AC8
            | 0x0ACD
            | 0x0AE2..=0x0AE3
            | 0x0B3C
            | 0x0B3F
            | 0x0B41..=0x0B44
            | 0x0B4D
            | 0x0B56
            | 0x0B62..=0x0B63
            | 0x0BC0
            | 0x0BCD
            | 0x0C3E..=0x0C40
            | 0x0C46..=0x0C48
            | 0x0C4A..=0x0C4D
            | 0x0C55..=0x0C56
            | 0x0C62..=0x0C63
            | 0x0D41..=0x0D44
            | 0x0D4D
            | 0x0D62..=0x0D63
            | 0x0E31
            | 0x0E34..=0x0E3A
            | 0x0E47..=0x0E4E
            | 0x0EB1
            | 0x0EB4..=0x0EBC
            | 0x0EC8..=0x0ECD
            | 0x0F18..=0x0F19
            | 0x0F35
            | 0x0F37
            | 0x0F39
            | 0x0F71..=0x0F7E
            | 0x0F80..=0x0F84
            | 0x0F86..=0x0F87
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x200C..=0x200D
            | 0x20D0..=0x20FF
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
            | 0xE0100..=0xE01EF
    )
}