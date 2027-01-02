use crate::FontLoader;
use crate::GlyphId;
use crate::generated::{glyph_names, mac_os_roman, mac_roman, standard};
use crate::program::{CmapPlatform, CmapSubtable, FontProgram, ProgramKind};
use crate::standard_font::{StandardFont, StandardKind, select_standard_font};
use crate::{
    Encoding, FallbackFontQuery, FontFlags, FontQuery, gbk_char, gbk_name, glyph_fit,
    glyph_name_to_unicode, LazyToUnicode, read_to_unicode_lazy, strip_subset_prefix,
    to_unicode_lookup, unicode_from_name,
};
use hayro_cmap::BfString;
use hayro_syntax::object::Array;
use hayro_syntax::object::Dict;
use hayro_syntax::object::Name;
use hayro_syntax::object::Object;
use hayro_syntax::object::Stream;
use hayro_syntax::object::dict::keys::*;
use rustc_hash::FxHashMap;
use std::cell::OnceCell;
use std::ops::Deref;

#[derive(Debug)]
pub(crate) struct TrueTypeFont {
    kind: Kind,
    to_unicode: Option<LazyToUnicode>,
    /// Patched: a non-embedded GBK-named simple font whose text uses GBK double-byte codes
    /// under `/WinAnsiEncoding` and has no `/ToUnicode`.
    gbk: bool,
}

impl TrueTypeFont {
    pub(crate) fn new(dict: &Dict<'_>, loader: &FontLoader<'_>) -> Option<Self> {
        let to_unicode = read_to_unicode_lazy(dict, loader.cmap_resolver);
        let (encoding, _) = read_encoding(dict);
        let gbk = !dict.contains_key(TO_UNICODE)
            && matches!(encoding, Encoding::WinAnsi)
            && gbk_name(dict);

        if let Some(embedded) = EmbeddedKind::new(dict, loader) {
            return Some(Self {
                kind: Kind::Embedded(embedded),
                to_unicode,
                gbk,
            });
        }

        let fallback = || {
            let fallback_query = FallbackFontQuery::new(dict);
            let standard_font = fallback_query.pick_standard_font();

            Some(Self {
                kind: Kind::Standard(StandardKind::new_with_standard(
                    dict,
                    standard_font,
                    true,
                    &loader.programs,
                )?),
                to_unicode: to_unicode.clone(),
                gbk,
            })
        };

        let descriptor = dict.get::<Dict<'_>>(FONT_DESC).unwrap_or_default();
        let exact_standard =
            select_standard_font(dict, &descriptor).is_some_and(|(_, exact)| exact);

        if exact_standard && let Some(standard) = StandardKind::new(dict, &loader.programs) {
            return Some(Self {
                kind: Kind::Standard(standard),
                to_unicode,
                gbk,
            });
        }

        if let Some(substitute) = EmbeddedKind::substitute(dict, loader) {
            return Some(Self {
                kind: Kind::Embedded(substitute),
                to_unicode,
                gbk,
            });
        }

        if let Some(standard) = StandardKind::new(dict, &loader.programs) {
            Some(Self {
                kind: Kind::Standard(standard),
                to_unicode,
                gbk,
            })
        } else {
            fallback()
        }
    }

    /// Patched: read a GBK pair as one code, and skip the producer's trailing separator space.
    pub(crate) fn read_code(&self, bytes: &[u8], offset: usize) -> (u32, usize) {
        if self.gbk {
            if let Some([b0, b1]) = bytes.get(offset..offset + 2)
                && (0x81..=0xFE).contains(b0)
                && (0x40..=0xFE).contains(b1)
                && *b1 != 0x7F
                && gbk_char(&[*b0, *b1]).is_some()
            {
                return (u32::from(*b0) << 8 | u32::from(*b1), 2);
            }
            if bytes.get(offset) == Some(&b' ')
                && offset >= 2
                && (0x81..=0xFE).contains(&bytes[offset - 2])
                && gbk_char(&bytes[offset - 2..offset]).is_some()
                && bytes.get(offset + 1).is_none_or(|b| (0x81..=0xFE).contains(b))
            {
                return (0, 1);
            }
        }
        (bytes[offset] as u32, 1)
    }

    pub(crate) fn program(&self, code: u32) -> FontProgram {
        match &self.kind {
            Kind::Embedded(e) => e.base_font.clone(),
            Kind::Standard(s) => s.program(code as u8).clone(),
        }
    }

    /// Patched: a substitute's `.notdef` (a box, in most) is hidden as a standard font's is.
    pub(crate) fn hides_notdef(&self) -> bool {
        match &self.kind {
            Kind::Embedded(e) => e.substitute,
            Kind::Standard(_) => true,
        }
    }

    pub(crate) fn glyph_fit(&self, glyph: GlyphId, code: u32) -> kurbo::Affine {
        match &self.kind {
            Kind::Embedded(e) => e.glyph_fit(glyph, code),
            Kind::Standard(s) => s.glyph_fit(glyph, code as u8),
        }
    }

    pub(crate) fn font_data(&self) -> Option<crate::FontData> {
        match &self.kind {
            Kind::Embedded(e) => Some(e.base_font.data().clone()),
            Kind::Standard(_) => None,
        }
    }

    pub(crate) fn postscript_name(&self) -> Option<&str> {
        match &self.kind {
            Kind::Embedded(e) => e.postscript_name.as_deref(),
            Kind::Standard(_) => None,
        }
    }

    pub(crate) fn weight(&self) -> Option<u32> {
        match &self.kind {
            Kind::Embedded(e) => e.base_font.weight(),
            Kind::Standard(s) => Some(if s.is_bold() { 700 } else { 400 }),
        }
    }

    pub(crate) fn is_italic(&self) -> bool {
        match &self.kind {
            Kind::Embedded(e) => {
                // Check PDF font flags first
                if let Some(flags) = &e.font_flags
                    && flags.contains(FontFlags::ITALIC)
                {
                    return true;
                }
                e.base_font.is_italic()
            }
            Kind::Standard(s) => s.is_italic(),
        }
    }

    pub(crate) fn is_serif(&self) -> bool {
        match &self.kind {
            Kind::Embedded(e) => e
                .font_flags
                .as_ref()
                .is_some_and(|f| f.contains(FontFlags::SERIF)),
            Kind::Standard(s) => s.is_serif(),
        }
    }

    pub(crate) fn is_monospace(&self) -> bool {
        match &self.kind {
            Kind::Embedded(e) => {
                // Check PDF font flags first
                if let Some(flags) = &e.font_flags
                    && flags.contains(FontFlags::FIXED_PITCH)
                {
                    return true;
                }
                e.base_font.is_monospace()
            }
            Kind::Standard(s) => s.is_monospace(),
        }
    }

    pub(crate) fn map_code(&self, code: u32) -> GlyphId {
        match &self.kind {
            Kind::Embedded(e) => e.map_code(code),
            Kind::Standard(s) => s.map_code(code as u8),
        }
    }

    pub(crate) fn glyph_width(&self, code: u32) -> f32 {
        match &self.kind {
            Kind::Embedded(e) => e.glyph_width(code),
            Kind::Standard(s) => s.glyph_width(code as u8).unwrap_or(0.0),
        }
    }

    pub(crate) fn char_code_to_unicode(&self, code: u32) -> Option<BfString> {
        if let Some(to_unicode) = self.to_unicode.as_ref().and_then(LazyToUnicode::get)
            && let Some(c) = to_unicode_lookup(to_unicode, code)
        {
            return Some(c);
        }

        if self.gbk && code > u8::MAX as u32 {
            return gbk_char(&(code as u16).to_be_bytes()).map(BfString::Char);
        }

        match &self.kind {
            Kind::Embedded(e) => e.char_code_to_unicode(code as u8),
            Kind::Standard(s) => s.char_code_to_unicode(code as u8),
        }
    }
}

#[derive(Debug)]
enum Kind {
    Embedded(EmbeddedKind),
    Standard(StandardKind),
}

#[derive(Debug)]
struct EmbeddedKind {
    base_font: FontProgram,
    widths: Vec<Width>,
    missing_width: f32,
    font_flags: Option<FontFlags>,
    encoding: Encoding,
    differences: FxHashMap<u8, String>,
    code_to_glyph: Box<[GlyphId; 256]>,
    /// PostScript name from the PDF.
    postscript_name: Option<String>,
    is_zapf_dingbats: bool,
    /// Patched: the program isn't the PDF's but the system's font of that name.
    substitute: bool,
    /// Patched: reverse map from embedded font glyph IDs to Unicode (genuine Unicode `cmap` +
    /// `post` v2.0 / CFF glyph names), populated lazily when a code misses `/ToUnicode`.
    glyph_unicodes: OnceCell<FxHashMap<GlyphId, BfString>>,
}

impl EmbeddedKind {
    fn new(dict: &Dict<'_>, loader: &FontLoader<'_>) -> Option<Self> {
        let descriptor = dict.get::<Dict<'_>>(FONT_DESC).unwrap_or_default();
        let base_font = descriptor
            .get::<Stream<'_>>(FONT_FILE2)
            .and_then(|stream| loader.programs.load(&stream))
            .filter(|program| program.kind() == ProgramKind::Sfnt)?;
        Self::with_program(dict, base_font, false)
    }

    /// Patched: a font the PDF names but doesn't embed, nor is one of the standard 14 (Verdana,
    /// Tahoma), drawn with the font of that name the resolver finds (the system's, in reader-core)
    /// as Poppler and PDFium do, rather than with Helvetica fitted to its widths. A resolver
    /// without one answers with a standard font's Type 1 program, which isn't taken here.
    fn substitute(dict: &Dict<'_>, loader: &FontLoader<'_>) -> Option<Self> {
        let query = FontQuery::Fallback(FallbackFontQuery::new(dict));
        let base_font = loader
            .programs
            .resolve(&query)
            .filter(|program| program.kind() == ProgramKind::Sfnt)?;
        Self::with_program(dict, base_font, true)
    }

    fn with_program(dict: &Dict<'_>, base_font: FontProgram, substitute: bool) -> Option<Self> {
        let descriptor = dict.get::<Dict<'_>>(FONT_DESC).unwrap_or_default();

        let font_flags = descriptor.get::<u32>(FLAGS).and_then(FontFlags::from_bits);

        let (widths, missing_width) = read_widths(dict, &descriptor)?;
        let (encoding, differences) = read_encoding(dict);

        let postscript_name = dict
            .get::<Name<'_>>(BASE_FONT)
            .map(|n| strip_subset_prefix(n.as_str()).to_string());
        let is_zapf_dingbats = matches!(
            select_standard_font(dict, &descriptor),
            Some((StandardFont::ZapfDingBats, _))
        );

        let mut kind = Self {
            base_font,
            differences,
            widths,
            missing_width,
            font_flags,
            encoding,
            code_to_glyph: Box::new([GlyphId::NOTDEF; 256]),
            postscript_name,
            is_zapf_dingbats,
            substitute,
            glyph_unicodes: OnceCell::new(),
        };
        let base_font = kind.base_font.clone();
        let subtables = base_font.cmap_subtables();
        kind.code_to_glyph = Box::new(std::array::from_fn(|code| {
            if kind.substitute {
                kind.lookup_substitute_glyph(code as u8, &subtables)
            } else {
                kind.lookup_glyph(code as u8, &subtables)
            }
        }));

        Some(kind)
    }

    fn is_non_symbolic(&self) -> bool {
        self.font_flags
            .as_ref()
            .map(|f| f.contains(FontFlags::NON_SYMBOLIC))
            .unwrap_or(false)
    }

    fn code_to_name(&self, code: u8) -> Option<&str> {
        self.differences
            .get(&code)
            .map(|s| s.as_str())
            .or_else(|| self.encoding.map_code(code))
            // See PDFJS-6410 - PDF has no base encoding, so let's fallback to
            // standard here.
            .or_else(|| standard::get(code))
    }

    fn map_code(&self, code: u32) -> GlyphId {
        if code == 0 {
            return GlyphId::NOTDEF;
        }
        if code > u8::MAX as u32 {
            return gbk_char(&(code as u16).to_be_bytes())
                .and_then(|c| self.base_font.cmap_glyph(c))
                .filter(|g| *g != GlyphId::NOTDEF)
                .unwrap_or(GlyphId::NOTDEF);
        }
        self.code_to_glyph[code as usize]
    }

    fn glyph_unicode(&self, glyph: GlyphId) -> Option<BfString> {
        if glyph == GlyphId::NOTDEF {
            return None;
        }
        let map = self
            .glyph_unicodes
            .get_or_init(|| self.base_font.build_glyph_unicode_map(self.is_zapf_dingbats));
        map.get(&glyph).cloned()
    }

    fn char_code_to_unicode(&self, code: u8) -> Option<BfString> {
        let code32 = u32::from(code);
        if !self.substitute && !self.is_non_symbolic() && !self.base_font.has_cff_outlines() {
            // Patched: symbolic embedded TrueType fonts select glyphs directly via the font's
            // own `cmap` (ISO 32000-1 §9.6.6.4), never StandardEncoding. Recover Unicode from
            // the embedded font's genuine Unicode `cmap` or `post` v2.0 glyph names (or an
            // explicit PDF `/Differences` entry), and never leak raw ASCII/StandardEncoding
            // bytes (e.g. `0x4B` -> `'K'`) when a subset glyph is omitted from `/ToUnicode`.
            return self.glyph_unicode(self.map_code(code32)).or_else(|| {
                self.differences
                    .get(&code)
                    .map(String::as_str)
                    .or_else(|| self.encoding.map_code(code))
                    .and_then(|name| glyph_name_to_unicode(name, self.is_zapf_dingbats))
            });
        }

        if self.differences.contains_key(&code) || !matches!(self.encoding, Encoding::BuiltIn) {
            return self
                .code_to_name(code)
                .and_then(|name| glyph_name_to_unicode(name, self.is_zapf_dingbats))
                .or_else(|| {
                    (!self.substitute)
                        .then(|| self.glyph_unicode(self.map_code(code32)))
                        .flatten()
                });
        }

        if !self.substitute {
            if let Some(u) = self.glyph_unicode(self.map_code(code32)) {
                return Some(u);
            }
            if self.map_code(code32) == GlyphId::NOTDEF {
                return None;
            }
        }

        self.code_to_name(code)
            .and_then(|name| glyph_name_to_unicode(name, self.is_zapf_dingbats))
    }

    fn lookup_glyph(&self, code: u8, subtables: &[CmapSubtable<'_>]) -> GlyphId {
        // Some PDFs mistakenly embed an OpenType font with CFF outlines.
        if self.base_font.has_cff_outlines() {
            return self
                .code_to_name(code)
                .and_then(|name| self.base_font.glyph_by_name(name))
                .unwrap_or(GlyphId::NOTDEF);
        }

        let mut glyph = None;

        if self.is_non_symbolic() {
            let Some(lookup) = self.code_to_name(code) else {
                return GlyphId::NOTDEF;
            };

            for subtable in subtables {
                if subtable.platform() == CmapPlatform::Windows && subtable.encoding_id() == 1 {
                    glyph = glyph.or_else(|| {
                        glyph_names::get(lookup)
                            .and_then(|n| n.chars().next())
                            .or_else(|| unicode_from_name(lookup))
                            .and_then(|c| subtable.map(u32::from(c)))
                            .filter(|g| *g != GlyphId::NOTDEF)
                    });
                }
            }

            for subtable in subtables {
                if subtable.platform() == CmapPlatform::Macintosh && subtable.encoding_id() == 0 {
                    glyph = glyph.or_else(|| {
                        mac_os_roman::get_inverse(lookup)
                            .or_else(|| mac_roman::get_inverse(lookup))
                            .and_then(|c| subtable.map(u32::from(c)))
                            .filter(|g| *g != GlyphId::NOTDEF)
                    });
                }
            }

            if glyph.is_none() {
                if let Some(gid) = self.base_font.glyph_by_name(lookup) {
                    glyph = Some(gid);
                } else if let Some(gid) = glyph_num_string(lookup)
                    // Patched: a glyph number (`g42`) is the PDF's font's, not a substitute's.
                    && !self.substitute
                {
                    glyph = Some(GlyphId::new(gid));
                }
            }
        } else {
            for subtable in subtables {
                if subtable.platform() == CmapPlatform::Windows
                    && matches!(subtable.encoding_id(), 0 | 1)
                {
                    for offset in [0x0000_u32, 0xF000, 0xF100, 0xF200] {
                        glyph = glyph
                            .or_else(|| subtable.map(u32::from(code) + offset))
                            .filter(|g| *g != GlyphId::NOTDEF);
                    }
                } else if matches!(
                    subtable.platform(),
                    CmapPlatform::Macintosh | CmapPlatform::Unicode
                ) && subtable.encoding_id() == 0
                {
                    glyph = glyph
                        .or_else(|| subtable.map(u32::from(code)))
                        .filter(|g| *g != GlyphId::NOTDEF);
                }
            }
        }

        glyph.unwrap_or(GlyphId::NOTDEF)
    }

    /// Patched: a substitute's glyph is found by the character its code's name stands for, as
    /// the PDF's encoding names it whatever flags it sets (a non-embedded font's are often
    /// wrong), then as an embedded font's would be (by name, or by code for a symbolic font).
    /// A symbolic font's codes (Wingdings') are its program's own (PDF 9.6.6.4): found by code
    /// first, as the font embedded draws them.
    fn lookup_substitute_glyph(&self, code: u8, subtables: &[CmapSubtable<'_>]) -> GlyphId {
        let symbolic = !self.is_non_symbolic()
            && self
                .font_flags
                .as_ref()
                .is_some_and(|f| f.contains(FontFlags::SYMBOLIC));
        if symbolic {
            let glyph = self.lookup_glyph(code, subtables);
            if glyph != GlyphId::NOTDEF {
                return glyph;
            }
        }
        self.code_to_name(code)
            .and_then(|name| {
                glyph_names::get(name)
                    .map(|n| n.to_string())
                    .or_else(|| unicode_from_name(name).map(|n| n.to_string()))
            })
            .and_then(|n| n.chars().next())
            .and_then(|c| self.base_font.cmap_glyph(c))
            .filter(|g| *g != GlyphId::NOTDEF)
            .unwrap_or_else(|| self.lookup_glyph(code, subtables))
    }

    /// Patched: a substitute's glyph is fitted to the width the PDF gives it (`glyph_fit`): the
    /// family's own metrics, in another version than the PDF was made with, may differ a little.
    fn glyph_fit(&self, glyph: GlyphId, code: u32) -> kurbo::Affine {
        if self.substitute
            && let Some(expected) = self.expected_width(code)
            && let Some(actual) = self.base_font.advance_width(glyph)
        {
            return glyph_fit(expected, actual);
        }
        kurbo::Affine::IDENTITY
    }

    /// Patched: a GBK pair occupies its two bytes' widths in the PDF.
    fn expected_width(&self, code: u32) -> Option<f32> {
        let value = |b: u8| match self.widths.get(b as usize).copied() {
            Some(Width::Value(w)) => Some(w),
            _ => None,
        };
        if code > u8::MAX as u32 {
            let [b0, b1] = (code as u16).to_be_bytes();
            return Some(value(b0)? + value(b1)?);
        }
        value(code as u8)
    }

    fn glyph_width(&self, code: u32) -> f32 {
        if code > u8::MAX as u32 {
            let [b0, b1] = (code as u16).to_be_bytes();
            let width = |b: u8| match self.widths.get(b as usize).copied() {
                Some(Width::Value(w)) => w,
                _ => self.missing_width,
            };
            return width(b0) + width(b1);
        }
        match self.widths.get(code as usize).copied() {
            Some(Width::Value(w)) => w,
            Some(Width::Missing) => self.missing_width,
            _ => self
                .base_font
                .advance_width(self.map_code(code))
                .unwrap_or(0.0),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Width {
    Value(f32),
    Missing,
}

pub(crate) fn read_widths(dict: &Dict<'_>, descriptor: &Dict<'_>) -> Option<(Vec<Width>, f32)> {
    let mut widths = Vec::new();

    let first_char = dict.get::<usize>(FIRST_CHAR);
    let last_char = dict.get::<usize>(LAST_CHAR);
    let widths_arr = dict.get::<Array<'_>>(WIDTHS);
    let missing_width = descriptor.get::<f32>(MISSING_WIDTH).unwrap_or(0.0);

    if let (Some(fc), Some(lc), Some(w)) = (first_char, last_char, widths_arr) {
        let iter = w.iter::<f32>().take(lc.checked_sub(fc)?.checked_add(1)?);

        for _ in 0..fc {
            widths.push(Width::Missing);
        }

        for w in iter {
            widths.push(Width::Value(w));
        }

        while widths.len() <= (u8::MAX as usize) + 1 {
            widths.push(Width::Missing);
        }
    }

    Some((widths, missing_width))
}

pub(crate) fn read_encoding(dict: &Dict<'_>) -> (Encoding, FxHashMap<u8, String>) {
    fn get_encoding_base(dict: &Dict<'_>, name: Name<'_>) -> Encoding {
        match dict.get::<Name<'_>>(name.as_ref()) {
            Some(n) => match n.deref() {
                WIN_ANSI_ENCODING => Encoding::WinAnsi,
                MAC_ROMAN_ENCODING => Encoding::MacRoman,
                MAC_EXPERT_ENCODING => Encoding::MacExpert,
                STANDARD_ENCODING => Encoding::Standard,
                _ => Encoding::BuiltIn,
            },
            None => Encoding::BuiltIn,
        }
    }

    let mut map = FxHashMap::default();

    if let Some(encoding_dict) = dict.get::<Dict<'_>>(ENCODING) {
        if let Some(differences) = encoding_dict.get::<Array<'_>>(DIFFERENCES) {
            let entries = differences.iter::<Object<'_>>();

            let mut code = 0_i64;

            for obj in entries {
                match obj {
                    Object::Number(num) => {
                        code = num.as_i64();
                    }
                    Object::Name(name) => {
                        if let Ok(code) = code.try_into() {
                            map.insert(code, name.as_str().to_string());
                        }
                        // Patched: counting on from `i64::MAX` overflowed.
                        code = code.saturating_add(1);
                    }
                    _ => {}
                }
            }
        }

        (
            get_encoding_base(&encoding_dict, Name::new_unescaped(BASE_ENCODING)),
            map,
        )
    } else {
        (
            get_encoding_base(dict, Name::new_unescaped(ENCODING)),
            FxHashMap::default(),
        )
    }
}

fn glyph_num_string(s: &str) -> Option<u32> {
    if !s.starts_with('g') || s.len() < 2 {
        return None;
    }

    s[1..].parse::<u32>().ok()
}

#[cfg(test)]
mod differences_tests {
    use super::read_encoding;
    use hayro_syntax::object::{Dict, FromBytes};

    // Each name after a code takes the next one: counting on from `i64::MAX` overflowed (found by
    // fuzzing).
    #[test]
    fn differences_from_the_largest_code() {
        let dict = Dict::from_bytes(
            b"<< /Encoding << /Differences [9223372036854775807 /A /B 65 /C] >> >>",
        )
        .unwrap();
        let (_, map) = read_encoding(&dict);
        assert_eq!(map.get(&65).map(String::as_str), Some("C"));
        assert_eq!(map.len(), 1);
    }
}
