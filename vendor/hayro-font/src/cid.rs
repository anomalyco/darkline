use crate::CMapResolverFn;
use crate::FontLoader;
use crate::GlyphId;
use crate::generated::glyph_names;
use crate::program::{FontProgram, ProgramKind};
use crate::standard_font::select_standard_font;
use crate::{
    FallbackFontQuery, FontFlags, FontQuery, LazyToUnicode, glyph_fit, mac_glyph_char,
    read_to_unicode_lazy,
    strip_subset_prefix, to_unicode_lookup,
};
use hayro_cmap::{BfString, CMap, CharacterCollection, CidFamily, WritingMode};
use hayro_syntax::object;
use hayro_syntax::object::Dict;
use hayro_syntax::object::Name;
use hayro_syntax::object::Stream;
use hayro_syntax::object::dict::keys::*;
use hayro_syntax::object::{Array, Object};
use kurbo::{Affine, Vec2};
use rustc_hash::FxHashMap;
use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::ops::Deref;
use std::sync::{Arc, Mutex};

/// Predefined collection UCS2 CMap parsed lazily on first lookup and shared
/// across fonts in the process. Embedded CID fonts never consult it during
/// rendering (only during text extraction), so deferring avoids parsing a
/// ~20,000-entry CMap on every CJK page render.
struct LazyUcs2 {
    name: hayro_cmap::CMapName<'static>,
    resolver: CMapResolverFn,
    parsed: OnceCell<Option<Arc<CMap>>>,
}

impl std::fmt::Debug for LazyUcs2 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LazyUcs2").field("name", &self.name).finish()
    }
}

impl LazyUcs2 {
    fn get(&self) -> Option<&CMap> {
        static CACHE: Mutex<Vec<(usize, usize, Arc<CMap>)>> = Mutex::new(Vec::new());
        self.parsed
            .get_or_init(|| {
                let data = (self.resolver)(self.name)?;
                let key = (data.as_ptr() as usize, data.len());
                if let Some((_, _, cached)) = CACHE
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .iter()
                    .find(|(p, l, _)| (*p, *l) == key)
                {
                    return Some(cached.clone());
                }
                let resolver = self.resolver.clone();
                let cmap = Arc::new(CMap::parse(data, move |n| (resolver)(n))?);
                let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
                if let Some((_, _, cached)) = cache.iter().find(|(p, l, _)| (*p, *l) == key) {
                    return Some(cached.clone());
                }
                // Only four predefined UCS2 CMaps exist (Japan1, GB1, CNS1, Korea1);
                // cap entries in case a caller supplies synthetic static slices.
                if cache.len() < 16 {
                    cache.push((key.0, key.1, cmap.clone()));
                }
                Some(cmap)
            })
            .as_deref()
    }
}

#[derive(Debug)]
pub(crate) struct Type0Font {
    program: FontProgram,
    horizontal: bool,
    dw: f32,
    dw2: (f32, f32),
    widths: CidValues<f32>,
    encoding: CMap,
    to_unicode: Option<LazyToUnicode>,
    lazy_ucs2: Option<LazyUcs2>,
    widths2: CidValues<[f32; 3]>,
    cid_to_gid_map: CidToGIdMap,
    /// PostScript name from the PDF.
    postscript_name: Option<String>,
    /// Font flags from the font descriptor.
    font_flags: Option<FontFlags>,
    /// Whether this font is using a fallback (non-embedded) font.
    fallback: bool,
    /// Whether the `to_unicode` map is a UCS2 `CMap` (CID-indexed) rather than
    /// a `ToUnicode` `CMap` (code-indexed).
    to_unicode_is_cid_indexed: bool,
    /// An embedded font's glyphs' characters, from its own Unicode `cmap`, read the first time
    /// one is asked for without a ToUnicode map.
    glyph_chars: OnceCell<FxHashMap<GlyphId, char>>,
    /// A substitute's vertical forms (`FontProgram::vertical_substitutes`), read the first time
    /// a vertical CMap's code asks for one.
    vertical_substitutes: OnceCell<FxHashMap<GlyphId, GlyphId>>,
    /// The encoding is a Unicode CMap (`UniJIS-UCS2-H`, `UniGB-UTF16-H`, ...): each code is its
    /// character, in UCS-2 or UTF-16.
    unicode_encoding: bool,
    /// Patched: a non-embedded CID TrueType font of no collection but Adobe-Identity, set in a
    /// CMap that isn't Unicode: a code its ToUnicode map doesn't explain is the original font's
    /// glyph ID, read in the standard Macintosh order (`mac_glyph_char`).
    mac_glyph_codes: bool,
}

impl Type0Font {
    pub(crate) fn new(dict: &Dict<'_>, loader: &FontLoader<'_>) -> Option<Self> {
        let cmap_resolver = loader.cmap_resolver;
        let cmap = read_encoding(&dict.get::<Object<'_>>(ENCODING)?, cmap_resolver)?;

        let horizontal = cmap.metadata().writing_mode != Some(WritingMode::Vertical);
        let unicode_encoding = cmap.metadata().name.as_deref().is_some_and(|n| {
            n.starts_with(b"Uni") && (n.windows(4).any(|w| w == b"UCS2") || n.windows(5).any(|w| w == b"UTF16"))
        });

        let descendant_font = dict
            .get::<Array<'_>>(DESCENDANT_FONTS)?
            .iter::<Dict<'_>>()
            .next()?;
        let font_descriptor = descendant_font
            .get::<Dict<'_>>(FONT_DESC)
            .unwrap_or_default();

        let character_collection = cmap
            .metadata()
            .character_collection
            .clone()
            .filter(|cc| cc.family != CidFamily::AdobeIdentity)
            .or_else(|| read_cid_system_info(&descendant_font));
        let is_cjk_collection = character_collection
            .as_ref()
            .is_some_and(|cc| cc.family.ucs2_cmap().is_some());

        let to_unicode = read_to_unicode_lazy(dict, cmap_resolver);

        let (program, fallback, is_standard_fallback, standard_exact) =
            match load_program(&font_descriptor, loader) {
                Some(program) => (program, false, false, false),
                None => {
                    // Patched: a CID font of a CJK character collection (Adobe-GB1, CNS1,
                    // Japan1, Korea1) must ask the resolver for a collection fallback rather
                    // than matching a Latin standard-14 font by substring (`Sans`, `Serif`,
                    // `Mono`, `Arial`, `Times` in names such as `QBDroidSansFallBack` or
                    // `NotoSansCJKsc`): the standard 14 have no CJK glyphs. Build the query
                    // from `descendant_font` so its `/FontDescriptor` flags and weight are
                    // preserved, degrading to standard only if the resolver declines Fallback.
                    let standard_match = select_standard_font(dict, &font_descriptor);
                    let standard = standard_match.map(|(s, _)| s);
                    let exact = standard_match.is_some_and(|(_, exact)| exact);
                    if !is_cjk_collection
                        && let Some(standard) = standard
                    {
                        (
                            loader.programs.resolve(&FontQuery::Standard(standard))?,
                            true,
                            true,
                            exact,
                        )
                    } else {
                        let query =
                            fallback_query(dict, &descendant_font, character_collection.clone());
                        if let Some(program) =
                            loader.programs.resolve(&FontQuery::Fallback(query.clone()))
                        {
                            (program, true, false, false)
                        } else {
                            let standard = standard.unwrap_or_else(|| query.pick_standard_font());
                            (
                                loader.programs.resolve(&FontQuery::Standard(standard))?,
                                true,
                                true,
                                exact,
                            )
                        }
                    }
                }
            };
        let default_width = descendant_font.get::<f32>(DW).unwrap_or(1000.0);
        let dw2 = descendant_font
            .get::<[f32; 2]>(DW2)
            .map(|v| (v[0], v[1]))
            .unwrap_or((880.0, -1000.0));

        let widths = descendant_font
            .get::<Array<'_>>(W)
            .and_then(|a| read_widths(&a))
            .unwrap_or_default();
        let widths2 = descendant_font
            .get::<Array<'_>>(W2)
            .and_then(|a| read_widths2(&a))
            .unwrap_or_default();
        let program = match to_unicode.as_ref().filter(|_| fallback && !is_cjk_collection).and_then(LazyToUnicode::get) {
            Some(to_unicode) => {
                // The codes it maps, and in an Identity encoding (whose codes are its CIDs)
                // the ones /W gives widths: a `/ToUnicode /Identity-H` maps no range of its own.
                let identity = cmap
                    .metadata()
                    .name
                    .as_deref()
                    .is_some_and(|n| n == b"Identity-H" || n == b"Identity-V");
                let codes = to_unicode
                    .bf_codes()
                    .flat_map(|(first, last)| first..=last)
                    .chain(widths.cids().filter(|_| identity));
                let query = fallback_query(dict, &descendant_font, character_collection.clone());
                covering_substitute(
                    program,
                    is_standard_fallback,
                    to_unicode,
                    codes,
                    &query,
                    loader,
                )
            }
            None if fallback
                && is_standard_fallback
                && !is_cjk_collection
                && !unicode_encoding
                && descendant_font.get::<Name<'_>>(SUBTYPE).as_deref() == Some(CID_FONT_TYPE2)
                && character_collection
                    .as_ref()
                    .is_none_or(|cc| cc.family == CidFamily::AdobeIdentity)
                && (!standard_exact
                    || widths
                        .max_cid()
                        .is_some_and(|max| max >= program.num_glyphs())) =>
            {
                // Patched: a non-embedded Adobe-Identity CIDFontType2 without /ToUnicode
                // addresses glyphs by the original TrueType font's GIDs (ISO 32000-1 §9.7.4.2;
                // only 0..258 map through the standard Macintosh glyph order). A keyword-matched
                // standard-14 substitute carries only Latin glyphs in its own order, so glyphs
                // past its count vanish. Ask the resolver for the named family and prefer a
                // wider SFNT face when one is available.
                let query = fallback_query(dict, &descendant_font, character_collection.clone());
                match loader.programs.resolve(&FontQuery::Fallback(query)) {
                    Some(other)
                        if other.kind() == ProgramKind::Sfnt
                            && other.num_glyphs() > program.num_glyphs() =>
                    {
                        other
                    }
                    _ => program,
                }
            }
            _ => program,
        };
        let needs_inverse = program.kind() == ProgramKind::Cff && program.is_cid_keyed();
        let cid_to_gid_map = CidToGIdMap::new(&descendant_font, needs_inverse).unwrap_or_default();
        let mut to_unicode_is_cid_indexed = false;
        let mac_glyph_codes = fallback
            && !unicode_encoding
            && descendant_font.get::<Name<'_>>(SUBTYPE).as_deref() == Some(CID_FONT_TYPE2)
            && character_collection
                .as_ref()
                .is_none_or(|cc| cc.family == CidFamily::AdobeIdentity);

        // If there is no ToUnicode map, try to get the UCS2 CMap.
        // Patched: for an embedded font too, whose text is otherwise lost (an Adobe-Japan1
        // TrueType subset without a `cmap` table, Identity-V: pdf.js's vertical.pdf); a
        // substitute's glyphs are still the only ones found through it (`map_code`).
        // Keep a fallback UCS2 handle whenever the collection defines one and
        // `/ToUnicode` is either absent or (for an embedded font, parsed lazily)
        // could turn out to be unparseable.
        let fallback_has_to_unicode = if fallback {
            to_unicode.as_ref().and_then(LazyToUnicode::get).is_some()
        } else {
            to_unicode.is_some()
        };
        let lazy_ucs2 = if (!fallback || !fallback_has_to_unicode)
            && let Some(cc) = character_collection.as_ref()
            && let Some(ucs2_name) = cc.family.ucs2_cmap()
            && (cmap_resolver)(ucs2_name).is_some()
        {
            if !fallback_has_to_unicode {
                to_unicode_is_cid_indexed = true;
            }
            Some(LazyUcs2 {
                name: ucs2_name,
                resolver: cmap_resolver.clone(),
                parsed: OnceCell::new(),
            })
        } else {
            None
        };

        let postscript_name = dict
            .get::<Name<'_>>(BASE_FONT)
            .map(|n| strip_subset_prefix(n.as_str()).to_string());

        // Extract font flags from descriptor
        let font_flags = font_descriptor
            .get::<u32>(FLAGS)
            .and_then(FontFlags::from_bits);

        Some(Self {
            horizontal,
            encoding: cmap,
            to_unicode,
            lazy_ucs2,
            program,
            dw: default_width,
            dw2,
            widths,
            widths2,
            cid_to_gid_map,
            postscript_name,
            font_flags,
            fallback,
            to_unicode_is_cid_indexed,
            unicode_encoding,
            mac_glyph_codes,
            glyph_chars: OnceCell::new(),
            vertical_substitutes: OnceCell::new(),
        })

    }

    pub(crate) fn map_code(&self, code: u32) -> GlyphId {
        // A Unicode encoding's code is its character: the substitute's glyph for it, even for a
        // character the collection has no CID for.
        if self.fallback
            && let Some(glyph) = self.code_char(code).and_then(|c| self.char_glyph(c))
        {
            return glyph;
        }

        let Some(cid) = self.code_to_cid(code) else {
            return GlyphId::NOTDEF;
        };

        // UCS2 maps are indexed by CIDs, while embededd `ToUnicode` maps are
        // indexed by character code.
        let to_unicode_key = if self.to_unicode_is_cid_indexed {
            cid
        } else {
            code
        };

        if self.fallback
            && let Some(glyph) = self.map_via_unicode(to_unicode_key)
        {
            // Yay, Unicode worked!
            return glyph;
        }

        // Patched: a character the ToUnicode map gives the code that the substitute lacks is
        // drawn as nothing, not as the substitute's glyph of that ID, which is another one
        // (pdf.js's issue9084.pdf drew its soft hyphens as `Ë`); a code it doesn't explain,
        // in a font whose codes are glyph IDs, through the standard Macintosh glyph order
        // (issue4722.pdf drew `DESCRIPTION` as `89G7 F=DHCB`).
        if self.fallback && !self.to_unicode_is_cid_indexed {
            let said = self
                .to_unicode
                .as_ref()
                .and_then(LazyToUnicode::get)
                .and_then(|to_unicode| to_unicode_lookup(to_unicode, code));
            if matches!(said, Some(BfString::Char(_))) {
                return GlyphId::NOTDEF;
            }
            if said.is_none()
                && let Some(glyph) = self.mac_glyph(cid).and_then(|c| self.char_glyph(c))
            {
                return glyph;
            }
        }

        // At this point, not much we can do anymore. Just hope that the
        // selected font has the right glyph order, and map via that.

        match self.program.kind() {
            ProgramKind::Sfnt => self.cid_to_gid_map.map(cid as u16),
            ProgramKind::Cff => {
                if self.program.is_cid_keyed() {
                    // Very confusing stuff going on here, see https://github.com/mozilla/pdf.js/pull/15563.
                    // The PDF spec makes it sounds like cid-to-gid map should only be used for TrueType fonts,
                    // but Acrobat also seems to support it for CFF fonts with some weird behavior.
                    if matches!(self.cid_to_gid_map, CidToGIdMap::Identity) {
                        self.program.glyph_by_cid(cid).unwrap_or(GlyphId::NOTDEF)
                    } else {
                        GlyphId::new(self.cid_to_gid_map.inverse_map(GlyphId::new(cid)) as u32)
                    }
                } else {
                    self.cid_to_gid_map.map(cid as u16)
                }
            }
            // Maybe we need similar processing to CFF fonts? But since
            // Type1 fonts are invalid anyway, let's just ignore for now.
            ProgramKind::Type1 => GlyphId::new(cid),
        }
    }

    /// Map a character code (or CID) to a glyph ID
    /// by first getting its Unicode and then looking up the codepoint in the
    /// font's cmap.
    fn to_unicode_map(&self) -> Option<&CMap> {
        if let Some(map) = self.to_unicode.as_ref().and_then(LazyToUnicode::get) {
            return Some(map);
        }
        self.lazy_ucs2.as_ref().and_then(LazyUcs2::get)
    }

    fn map_via_unicode(&self, key: u32) -> Option<GlyphId> {
        let to_unicode = self.to_unicode_map()?;

        // Patched: read as the text is (`to_unicode_lookup`), so the two agree.
        let character = match to_unicode_lookup(to_unicode, key)? {
            BfString::Char(c) => c,
            BfString::String(_) => return None,
        };

        self.char_glyph(character)
    }

    /// The glyph for a character: through the font's cmap, or its glyph names via the AGL.
    /// Patched: in a vertical CMap, its vertical form, as other readers set a substitute (a
    /// Japanese column's ー and 〜 were drawn across it): the font's `vert`/`vrt2` glyph, else
    /// its Unicode vertical presentation form's; else the character's own (`turn`).
    fn char_glyph(&self, character: char) -> Option<GlyphId> {
        let glyph = self.horizontal_glyph(character)?;
        if self.horizontal || !self.fallback {
            return Some(glyph);
        }
        let substitutes = self
            .vertical_substitutes
            .get_or_init(|| self.program.vertical_substitutes());
        if let Some(vertical) = substitutes.get(&glyph) {
            return Some(*vertical);
        }
        Some(
            vertical_form(character)
                .and_then(|form| self.horizontal_glyph(form))
                .unwrap_or(glyph),
        )
    }

    /// Patched: how to draw `glyph`, set for `code` in a vertical CMap, turned a quarter
    /// clockwise about the middle of its em box: a character vertical text turns (UAX #50's
    /// `Tr`: ー, 〜, brackets) drawn in its horizontal form, for want of a vertical one in the
    /// substitute, as Poppler and pdf.js do.
    pub(crate) fn turn(&self, glyph: GlyphId, code: u32) -> Option<Affine> {
        if self.horizontal || !self.fallback || glyph == GlyphId::NOTDEF {
            return None;
        }
        let Some(BfString::Char(c)) = self.char_code_to_unicode(code) else {
            return None;
        };
        if !turned(c) || self.horizontal_glyph(c) != Some(glyph) {
            return None;
        }
        // The em box vertical text sets the glyph in (`origin_displacement`): its width wide,
        // from DW2's origin (880 above the baseline) down its advance (1000).
        let cid = self.code_to_cid(code).unwrap_or(0);
        let width = f64::from(self.program.advance_width(glyph).unwrap_or(1000.0));
        let (top, advance) = match self.widths2.get(cid) {
            Some([w1, _, v]) => (f64::from(v), f64::from(w1)),
            None => (f64::from(self.dw2.0), f64::from(self.dw2.1)),
        };
        let centre = Vec2::new(width / 2.0, top + advance / 2.0);
        Some(
            Affine::translate(centre)
                * Affine::rotate(-std::f64::consts::FRAC_PI_2)
                * Affine::translate(-centre),
        )
    }

    /// A character's glyph through the font's cmap or glyph names, as set horizontally.
    fn horizontal_glyph(&self, character: char) -> Option<GlyphId> {
        program_glyph(&self.program, character)
    }

    /// Patched: the character of CID `cid` of a font whose codes are glyph IDs
    /// (`mac_glyph_codes`): its original glyph's, through its `/CIDToGIDMap`.
    fn mac_glyph(&self, cid: u32) -> Option<char> {
        if !self.mac_glyph_codes {
            return None;
        }
        mac_glyph_char(self.cid_to_gid_map.map(u16::try_from(cid).ok()?).to_u32())
    }

    /// The character an embedded font's own Unicode `cmap` maps to `glyph`: of a glyph
    /// several map to, the first not in a compatibility block (Kangxi radicals, compatibility
    /// ideographs, which a CJK font maps to its unified ideographs' glyphs); never a
    /// private-use one, which says nothing.
    fn glyph_char(&self, glyph: GlyphId) -> Option<char> {
        if glyph == GlyphId::NOTDEF {
            return None;
        }
        let chars = self.glyph_chars.get_or_init(|| {
            let compatibility = |c: char| {
                matches!(c as u32, 0x2E80..=0x2FDF | 0xF900..=0xFAFF | 0x2F800..=0x2FA1F)
            };
            let mut chars = FxHashMap::default();
            for (c, glyph) in self.program.unicode_mappings() {
                if matches!(c as u32, 0xE000..=0xF8FF | 0xF0000..) {
                    continue;
                }
                chars
                    .entry(glyph)
                    .and_modify(|had: &mut char| {
                        if compatibility(*had) && !compatibility(c) {
                            *had = c;
                        }
                    })
                    .or_insert(c);
            }
            chars
        });
        chars.get(&glyph).copied()
    }

    /// The character a code stands for in a Unicode encoding: UCS-2, or UTF-16 with a
    /// surrogate pair in a four-byte code.
    fn code_char(&self, code: u32) -> Option<char> {
        if !self.unicode_encoding {
            return None;
        }
        if code > 0xFFFF {
            let (high, low) = (code >> 16, code & 0xFFFF);
            if !(0xD800..0xDC00).contains(&high) || !(0xDC00..0xE000).contains(&low) {
                return None;
            }
            return char::from_u32(0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00));
        }
        char::from_u32(code)
    }

    fn code_to_cid(&self, code: u32) -> Option<u32> {
        for byte_len in 1..=4_u8 {
            if let Some(cid) = self.encoding.lookup_cid_code(code, byte_len) {
                return Some(cid);
            }
        }

        None
    }

    pub(crate) fn program(&self) -> FontProgram {
        self.program.clone()
    }

    pub(crate) fn glyph_fit(&self, glyph: GlyphId, code: u32) -> Affine {
        if self.fallback
            && let Some(cid) = self.code_to_cid(code)
            && let Some(actual_width) = self.program.advance_width(glyph)
            // Only use an expected width if there is an explicit /W array,
            // not the default width, as it leads to weird results from my testing.
            && let Some(expected_width) = self.widths.get(cid)
        {
            return glyph_fit(expected_width, actual_width);
        }

        Affine::IDENTITY
    }

    pub(crate) fn font_data(&self) -> Option<crate::FontData> {
        match self.program.kind() {
            ProgramKind::Sfnt | ProgramKind::Cff => Some(self.program.data().clone()),
            ProgramKind::Type1 => None,
        }
    }

    /// Get the PostScript name.
    pub(crate) fn postscript_name(&self) -> Option<&str> {
        self.postscript_name.as_deref()
    }

    /// Get the font weight (100-900, 400=normal, 700=bold).
    ///
    /// Returns `None` if weight cannot be determined (CFF fonts or invalid weight).
    pub(crate) fn weight(&self) -> Option<u32> {
        self.program.weight()
    }

    /// Check if font is italic based on font flags or font attributes.
    pub(crate) fn is_italic(&self) -> bool {
        if let Some(flags) = &self.font_flags
            && flags.contains(FontFlags::ITALIC)
        {
            return true;
        }
        self.program.is_italic()
    }

    /// Check if font is serif based on font flags.
    pub(crate) fn is_serif(&self) -> bool {
        self.font_flags
            .as_ref()
            .is_some_and(|f| f.contains(FontFlags::SERIF))
    }

    /// Check if font is monospace based on font flags or font metrics.
    pub(crate) fn is_monospace(&self) -> bool {
        if let Some(flags) = &self.font_flags
            && flags.contains(FontFlags::FIXED_PITCH)
        {
            return true;
        }
        self.program.is_monospace()
    }

    pub(crate) fn code_advance(&self, code: u32) -> Vec2 {
        let cid = self.code_to_cid(code).unwrap_or(0);
        if self.horizontal {
            Vec2::new(self.horizontal_width(cid) as f64, 0.0)
        } else if let Some([w, _, _]) = self.widths2.get(cid) {
            Vec2::new(0.0, w as f64)
        } else {
            Vec2::new(0.0, self.dw2.1 as f64)
        }
    }

    fn horizontal_width(&self, cid: u32) -> f32 {
        self.widths.get(cid).unwrap_or(self.dw)
    }

    pub(crate) fn is_horizontal(&self) -> bool {
        self.horizontal
    }

    pub(crate) fn read_code(&self, bytes: &[u8], offset: usize) -> (u32, usize) {
        let mut code = 0_u32;
        let remaining = bytes.len() - offset;

        for n in 0..4.min(remaining) {
            code = (code << 8) | bytes[offset + n] as u32;

            if self.encoding.lookup_cid_code(code, (n + 1) as u8).is_some() {
                return (code, n + 1);
            }
        }

        // No CID for any length: the code is as long as the codespace range it falls in (PDF
        // 9.7.6.2), so the codes after it stay in step.
        if let Some(n) = codespace_len(&self.encoding, &bytes[offset..]) {
            let code = bytes[offset..offset + n].iter().fold(0, |c, b| (c << 8) | u32::from(*b));
            return (code, n);
        }

        (0, 1)
    }

    pub(crate) fn origin_displacement(&self, code: u32) -> Vec2 {
        let cid = self.code_to_cid(code).unwrap_or(0);

        if self.is_horizontal() {
            Vec2::default()
        } else if let Some([_, v1, v2]) = self.widths2.get(cid) {
            Vec2::new(-v1 as f64, -v2 as f64)
        } else {
            Vec2::new(-self.horizontal_width(cid) as f64 / 2.0, -self.dw2.0 as f64)
        }
    }

    pub(crate) fn char_code_to_unicode(&self, code: u32) -> Option<BfString> {
        // The document's own ToUnicode map comes first; without it, a Unicode encoding's code
        // is its character. Patched: the map is an override, as Poppler and pdf.js read it: a
        // code it leaves out is read from the next source, not lost (pdf.js's issue2537r.pdf
        // maps none, its font's own `cmap` names every glyph).
        if !self.to_unicode_is_cid_indexed
            && let Some(found) = self
                .to_unicode
                .as_ref()
                .and_then(LazyToUnicode::get)
                .and_then(|to_unicode| to_unicode_lookup(to_unicode, code))
        {
            return Some(found);
        }
        if let Some(c) = self.code_char(code) {
            return Some(BfString::Char(c));
        }
        // Patched: an embedded font's glyph read back through its own `cmap`, which names the
        // glyph the code draws even where the font's CIDs aren't its collection's (Poppler and
        // pdf.js read it too); the collection's UCS2 CMap only for a glyph it doesn't map.
        if !self.fallback
            && self.program.kind() == ProgramKind::Sfnt
            && let Some(c) = self.glyph_char(self.map_code(code))
        {
            return Some(BfString::Char(c));
        }
        // Patched: a glyph ID's character, as it's drawn (`map_code`).
        if let Some(c) = self.code_to_cid(code).and_then(|cid| self.mac_glyph(cid)) {
            return Some(BfString::Char(c));
        }
        let use_ucs2 = self.to_unicode_is_cid_indexed
            || (self.lazy_ucs2.is_some()
                && self.to_unicode.as_ref().and_then(LazyToUnicode::get).is_none());
        if use_ucs2
            && let Some(to_unicode) = self.lazy_ucs2.as_ref().and_then(LazyUcs2::get)
        {
            let key = self.code_to_cid(code).unwrap_or(0);
            return to_unicode.lookup_bf_string(key);
        }

        None
    }
}

#[derive(Debug, Default)]
enum CidToGIdMap {
    #[default]
    Identity,
    Mapped {
        forward: Vec<u16>,
        inverse: FxHashMap<GlyphId, u16>,
    },
}

impl CidToGIdMap {
    fn new(dict: &Dict<'_>, with_inverse: bool) -> Option<Self> {
        if let Some(name) = dict.get::<Name<'_>>(CID_TO_GID_MAP) {
            if name.deref() == IDENTITY {
                Some(Self::Identity)
            } else {
                None
            }
        } else if let Some(stream) = dict.get::<Stream<'_>>(CID_TO_GID_MAP) {
            let decoded = stream.decoded_data().ok()?;
            let forward: Vec<u16> = decoded
                .as_chunks::<2>()
                .0
                .iter()
                .take(usize::from(u16::MAX) + 1)
                .map(|gid| u16::from_be_bytes(*gid))
                .collect();

            let mut inverse = FxHashMap::default();
            if with_inverse {
                inverse.reserve(forward.len());
                for (cid, gid) in forward.iter().enumerate() {
                    inverse.insert(GlyphId::new(u32::from(*gid)), cid as u16);
                }
            }

            Some(Self::Mapped { forward, inverse })
        } else {
            None
        }
    }

    fn map(&self, code: u16) -> GlyphId {
        match self {
            Self::Identity => GlyphId::new(code as u32),
            Self::Mapped { forward, .. } => forward
                .get(usize::from(code))
                .map_or(GlyphId::NOTDEF, |gid| GlyphId::new(u32::from(*gid))),
        }
    }

    fn inverse_map(&self, gid: GlyphId) -> u16 {
        match self {
            Self::Identity => gid.to_u32() as u16,
            Self::Mapped { inverse, .. } => {
                inverse.get(&gid).copied().unwrap_or(gid.to_u32() as u16)
            }
        }
    }
}

/// A character's glyph in `program` through its cmap or glyph names, as set horizontally.
/// Patched: a soft hyphen's or no-break space's, for want of its own, its plain one's, as
/// Poppler draws them (the standard fonts name only those).
fn program_glyph(program: &FontProgram, character: char) -> Option<GlyphId> {
    let find = |c: char| match program.kind() {
        ProgramKind::Sfnt => program.cmap_glyph(c),
        ProgramKind::Cff | ProgramKind::Type1 => {
            glyph_names::get_reverse(c).and_then(|name| program.glyph_by_name(name))
        }
    };
    find(character).or_else(|| match character {
        '\u{00AD}' => find('-'),
        '\u{00A0}' => find(' '),
        _ => None,
    })
}

/// Patched: build a `FallbackFontQuery` for a Type 0 font from its descendant CIDFont
/// (where `/FontDescriptor` lives), falling back to the Type 0 dict's `/BaseFont` if needed.
fn fallback_query(
    dict: &Dict<'_>,
    descendant_font: &Dict<'_>,
    character_collection: Option<CharacterCollection>,
) -> FallbackFontQuery {
    let mut query = FallbackFontQuery::new(descendant_font);
    if query.post_script_name.is_none()
        && let Some(name) = dict
            .get::<Name<'_>>(BASE_FONT)
            .map(|n| strip_subset_prefix(n.as_str()).to_string())
    {
        query.is_italic |= name.contains("Italic") || name.contains("Oblique");
        query.is_bold |= name.contains("Bold");
        query.post_script_name = Some(name);
    }
    query.character_collection = character_collection;
    query
}

/// Patched: return CJK character collections ordered best-first when a non-embedded
/// Identity/Custom CID font's `ToUnicode` map asks for CJK characters that its current
/// substitute lacks. Counts script frequencies (excluding shared punctuation like `・` and `ー`)
/// and honors normalized font-name hints so per-script fallback platforms (such as CoreText on
/// macOS) pick the collection that covers the most characters.
fn infer_cjk_families(missing: &[char], query: &FallbackFontQuery) -> Vec<CidFamily> {
    let mut kana = 0usize;
    let mut hangul = 0usize;
    let mut bopomofo = 0usize;
    let mut han = 0usize;
    for &c in missing {
        match c as u32 {
            // Shared CJK punctuation in Kana blocks (`゠`, `・`, `ー`, `･`) do not uniquely
            // identify Japanese.
            0x30A0 | 0x30FB | 0x30FC | 0xFF65 => {}
            // Hiragana, Katakana, Katakana Phonetic Extensions, Halfwidth Katakana.
            0x3040..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9F => kana += 1,
            // Hangul Jamo, Compatibility Jamo, Hangul Syllables.
            0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF => hangul += 1,
            // Bopomofo.
            0x3100..=0x312F | 0x31A0..=0x31BF => bopomofo += 1,
            // CJK Unified Ideographs (BMP + Ext A + Compatibility + Ext B..F).
            0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2FA1F => han += 1,
            _ => {}
        }
    }
    if kana == 0 && hangul == 0 && bopomofo == 0 && han == 0 {
        return Vec::new();
    }

    let mut name_hint = None;
    for name in [&query.post_script_name, &query.font_name, &query.font_family]
        .into_iter()
        .flatten()
    {
        let key: String = name
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .map(|c| c.to_ascii_lowercase())
            .collect();
        if [
            "cjkkr", "serifkr", "sanskr", "monokr", "korea", "malgun", "batang", "dotum",
            "gulim", "gungsuh", "myeong", "myungjo", "nanum", "applesdgothic",
        ]
        .iter()
        .any(|k| key.contains(k))
        {
            name_hint = Some(CidFamily::AdobeKorea1);
            break;
        }
        if [
            "cjktc", "cjkhk", "seriftc", "sanstc", "monotc", "serifhk", "sanshk", "monohk",
            "pingfangtc", "pingfanghk", "mingliu", "pmingliu", "jhenghei", "big5", "cns",
            "taipei", "biaukai", "dfkai",
        ]
        .iter()
        .any(|k| key.contains(k))
        {
            name_hint = Some(CidFamily::AdobeCNS1);
            break;
        }
        if [
            "cjkjp", "serifjp", "sansjp", "monojp", "jis", "japan", "mincho", "hiragino",
            "meiryo", "kozmin", "kozgoth", "ryumin", "heisei", "yumin", "yugoth", "msgothic",
            "mspgothic", "ipagothic", "vlgothic", "takao",
        ]
        .iter()
        .any(|k| key.contains(k))
        {
            name_hint = Some(CidFamily::AdobeJapan1);
            break;
        }
        if [
            "cjksc", "serifsc", "sanssc", "monosc", "cjkcn", "serifcn", "sanscn", "monocn",
            "pingfangsc", "simsun", "simhei", "yahei", "stsong", "stheiti", "stkaiti",
            "fangsong", "songtisc", "heitisc", "droidsansfallback",
        ]
        .iter()
        .any(|k| key.contains(k))
        {
            name_hint = Some(CidFamily::AdobeGB1);
            break;
        }
    }

    let mut out = Vec::with_capacity(4);
    let mut push = |f: CidFamily| {
        if !out.contains(&f) {
            out.push(f);
        }
    };

    // Order script-exclusive families by observed frequency first, then font-name hint, then
    // remaining CJK collections so per-script platforms can find the best covering face.
    let mut script_ranks = [
        (kana, CidFamily::AdobeJapan1),
        (hangul, CidFamily::AdobeKorea1),
        (bopomofo, CidFamily::AdobeCNS1),
    ];
    script_ranks.sort_by(|a, b| b.0.cmp(&a.0));
    for (count, family) in script_ranks {
        if count > 0 {
            push(family);
        }
    }
    if let Some(hint) = name_hint {
        push(hint);
    }
    for family in [
        CidFamily::AdobeGB1,
        CidFamily::AdobeCNS1,
        CidFamily::AdobeJapan1,
        CidFamily::AdobeKorea1,
    ] {
        push(family);
    }
    out
}

/// Patched: a standard font stands in for a non-embedded CID font named like one (Arial,
/// Times New Roman), and has the characters of the Latin encodings only: the Cyrillic and Polish
/// its ToUnicode map says it shows were drawn as nothing (pdf.js's issue2840.pdf, issue5244.pdf).
/// Likewise an Identity/Custom CID font whose family isn't installed locally (SimSun,
/// QBDroidSansFallBack) falls through to a standard font and drops CJK characters. Ask the
/// resolver for the named family first (when starting from standard) and then for inferred
/// CJK collections if CJK characters remain uncovered, comparing coverage symmetrically across
/// the full sampled window.
fn covering_substitute(
    initial: FontProgram,
    is_standard_fallback: bool,
    to_unicode: &CMap,
    codes: impl Iterator<Item = u32>,
    query: &FallbackFontQuery,
    loader: &FontLoader<'_>,
) -> FontProgram {
    let mut covered = Vec::new();
    let mut missing = Vec::new();
    for code in codes.take(4096) {
        let Some(BfString::Char(c)) = to_unicode_lookup(to_unicode, code) else {
            continue;
        };
        if c.is_whitespace() || c.is_control() {
            continue;
        }
        if program_glyph(&initial, c).is_some() {
            covered.push(c);
        } else {
            missing.push(c);
        }
    }
    if missing.is_empty() {
        return initial;
    }
    let total = covered.len() + missing.len();
    let has = |program: &FontProgram| {
        covered
            .iter()
            .chain(missing.iter())
            .filter(|&&c| program_glyph(program, c).is_some())
            .count()
    };
    let mut best = initial;
    let mut best_has = covered.len();

    if is_standard_fallback
        && let Some(other) = loader.programs.resolve(&FontQuery::Fallback(query.clone()))
    {
        let other_has = has(&other);
        if other_has > best_has {
            best = other;
            best_has = other_has;
            if best_has == total {
                return best;
            }
        }
    }

    let still_missing: Vec<char> = missing
        .iter()
        .copied()
        .filter(|&c| program_glyph(&best, c).is_none())
        .collect();
    for family in infer_cjk_families(&still_missing, query) {
        let mut cjk_query = query.clone();
        cjk_query.character_collection = Some(CharacterCollection {
            family,
            supplement: 0,
        });
        if let Some(other) = loader.programs.resolve(&FontQuery::Fallback(cjk_query)) {
            let other_has = has(&other);
            if other_has > best_has {
                best = other;
                best_has = other_has;
                if best_has == total {
                    return best;
                }
            }
        }
    }
    best
}

fn load_program(descriptor: &Dict<'_>, loader: &FontLoader<'_>) -> Option<FontProgram> {
    // PDF has a distinction between CIDFontType0 and CIDFontType 2, with
    // specific requirements what font type can appear where. However, some
    // PDFs use wrong metadata, so we simply bruteforce without even looking
    // at the metadata.
    let stream = descriptor
        .get::<Stream<'_>>(FONT_FILE2)
        .or_else(|| descriptor.get::<Stream<'_>>(FONT_FILE3))
        // See PDFBOX-2599. Apparently, Acrobat accepts this as well.
        .or_else(|| descriptor.get::<Stream<'_>>(FONT_FILE))?;

    loader.programs.load(&stream)
}

/// Patched: a CID font's widths (/W, /W2) by CID. Read as runs (each one value or a list of them,
/// a later run overriding an earlier one where they overlap, as inserting each CID into a map
/// did), then a map of the CIDs if they're at most 65536 (every real font's; a lookup a glyph, as
/// upstream), else left as runs: a range over 45 million CIDs (a damaged file, found by fuzzing)
/// was 896 MB and 1.5 s as a map.
#[derive(Debug)]
enum CidValues<T> {
    Map(FxHashMap<u32, T>),
    Runs(Runs<T>),
}

impl<T> Default for CidValues<T> {
    fn default() -> Self {
        Self::Map(FxHashMap::default())
    }
}

impl<T: Copy> CidValues<T> {
    fn get(&self, cid: u32) -> Option<T> {
        match self {
            Self::Map(map) => map.get(&cid).copied(),
            Self::Runs(runs) => runs.get(cid),
        }
    }

    /// Patched: the CIDs given a value.
    fn cids(&self) -> Box<dyn Iterator<Item = u32> + '_> {
        match self {
            Self::Map(map) => Box::new(map.keys().copied()),
            Self::Runs(runs) => Box::new(runs.runs.iter().flat_map(|(&first, &(last, _))| first..=last)),
        }
    }

    /// Patched: the largest CID given a value, without expanding runs.
    fn max_cid(&self) -> Option<u32> {
        match self {
            Self::Map(map) => map.keys().copied().max(),
            Self::Runs(runs) => runs.runs.values().next_back().map(|&(last, _)| last),
        }
    }
}

#[derive(Debug, Default)]
struct Runs<T> {
    /// Each run by its first CID: its last, and its values.
    runs: BTreeMap<u32, (u32, RunValues<T>)>,
}

#[derive(Debug, Clone)]
enum RunValues<T> {
    One(T),
    /// The values from the index on, the first the run's first CID's.
    List(Arc<[T]>, usize),
}

impl<T: Copy> Runs<T> {
    fn get(&self, cid: u32) -> Option<T> {
        let (&first, (last, values)) = self.runs.range(..=cid).next_back()?;
        if cid > *last {
            return None;
        }
        match values {
            RunValues::One(v) => Some(*v),
            RunValues::List(list, at) => list.get(at + (cid - first) as usize).copied(),
        }
    }

    /// `values` for `first` to `last`, cutting what overlaps it out of the runs there.
    fn set(&mut self, first: u32, last: u32, values: RunValues<T>) {
        let overlapping: Vec<u32> = self
            .runs
            .range(..=last)
            .rev()
            .take_while(|(_, (end, _))| *end >= first)
            .map(|(&start, _)| start)
            .collect();
        for start in overlapping {
            let (end, old) = self.runs.remove(&start).unwrap();
            if start < first {
                self.runs.insert(start, (first - 1, old.clone()));
            }
            if end > last {
                let rest = match old {
                    RunValues::One(v) => RunValues::One(v),
                    RunValues::List(list, at) => {
                        RunValues::List(list, at + (last + 1 - start) as usize)
                    }
                };
                self.runs.insert(last + 1, (end, rest));
            }
        }
        self.runs.insert(first, (last, values));
    }

    fn into_values(self) -> CidValues<T> {
        let cids: u64 = self
            .runs
            .iter()
            .map(|(&first, &(last, _))| u64::from(last - first) + 1)
            .sum();
        if cids > 1 << 16 {
            return CidValues::Runs(self);
        }
        let mut map = FxHashMap::default();
        for (first, (last, values)) in self.runs {
            for cid in first..=last {
                let value = match &values {
                    RunValues::One(v) => *v,
                    RunValues::List(list, at) => list[at + (cid - first) as usize],
                };
                map.insert(cid, value);
            }
        }
        CidValues::Map(map)
    }

    /// A list's values from `first` on. As inserting each CID did, a list past `u32::MAX`
    /// spoils the whole array (`None`).
    fn set_list(&mut self, first: u32, list: Vec<T>) -> Option<()> {
        first.checked_add(u32::try_from(list.len()).ok()?)?;
        if !list.is_empty() {
            let last = first + (list.len() - 1) as u32;
            self.set(first, last, RunValues::List(list.into(), 0));
        }
        Some(())
    }
}

fn read_widths(arr: &Array<'_>) -> Option<CidValues<f32>> {
    let mut runs = Runs::default();
    let mut iter = arr.flex_iter();

    loop {
        if let Some((first, range)) = iter.next::<(u32, Array<'_>)>() {
            runs.set_list(first, range.iter::<f32>().collect())?;
        } else if let Some((first, second, width)) = iter.next::<(u32, u32, f32)>() {
            if first <= second {
                runs.set(first, second, RunValues::One(width));
            }
        } else {
            break;
        }
    }

    Some(runs.into_values())
}

fn read_widths2(arr: &Array<'_>) -> Option<CidValues<[f32; 3]>> {
    let mut runs = Runs::default();
    let mut iter = arr.flex_iter();

    loop {
        if let Some((first, range)) = iter.next::<(u32, Array<'_>)>() {
            let mut iter = range.iter::<f32>();
            let mut list = Vec::new();

            while let Some(w) = iter.next() {
                let v1 = iter.next()?;
                let v2 = iter.next()?;
                list.push([w, v1, v2]);
            }
            runs.set_list(first, list)?;
        } else if let Some((first, second, w, v1, v2)) = iter.next::<(u32, u32, f32, f32, f32)>() {
            if first <= second {
                runs.set(first, second, RunValues::One([w, v1, v2]));
            }
        } else {
            break;
        }
    }

    Some(runs.into_values())
}

fn read_cid_system_info(descendant_font: &Dict<'_>) -> Option<CharacterCollection> {
    let info = descendant_font.get::<Dict<'_>>(CIDSYSTEMINFO)?;
    let registry = info.get::<object::String<'_>>(REGISTRY)?;
    let ordering = info.get::<object::String<'_>>(ORDERING)?;
    let supplement = info.get::<i32>(SUPPLEMENT).unwrap_or(0);
    let family = CidFamily::from_registry_ordering(registry.deref(), ordering.deref());

    Some(CharacterCollection { family, supplement })
}

fn read_encoding(object: &Object<'_>, cmap_resolver: &CMapResolverFn) -> Option<CMap> {
    // TODO: Support fetching CMaps referenced via `usecmap` in the PDF.
    match object {
        Object::Name(n) => {
            let cmap_type = hayro_cmap::CMapName::from_bytes(n.deref());
            match cmap_type {
                hayro_cmap::CMapName::IdentityH => Some(CMap::identity_h()),
                hayro_cmap::CMapName::IdentityV => Some(CMap::identity_v()),
                _ => {
                    let data = (cmap_resolver)(cmap_type)?;
                    let resolver = cmap_resolver.clone();
                    CMap::parse(data, move |n| (resolver)(n))
                }
            }
        }
        Object::Stream(s) => {
            let decoded = s.decoded_data().ok()?;
            let resolver = cmap_resolver.clone();
            CMap::parse(&decoded, move |n| (resolver)(n))
        }
        _ => None,
    }
}

/// The length of the code at the start of `bytes` by the CMap's codespace ranges (its own, else
/// those of the CMap it uses).
fn codespace_len(cmap: &CMap, bytes: &[u8]) -> Option<usize> {
    let mut cur = Some(cmap);
    while let Some(m) = cur {
        let ranges = m.codespace_ranges();
        if !ranges.is_empty() {
            let mut code = 0_u32;
            for (n, b) in bytes.iter().take(4).enumerate() {
                code = (code << 8) | u32::from(*b);
                if ranges.iter().any(|r| {
                    usize::from(r.byte_len()) == n + 1 && (r.low()..=r.high()).contains(&code)
                }) {
                    return Some(n + 1);
                }
            }
            return None;
        }
        cur = m.base();
    }
    None
}

/// Patched: the Unicode vertical presentation form of a CJK punctuation mark (their
/// compatibility decompositions read backwards, a fullwidth mark for its ASCII one), for a
/// substitute with no `vert` feature.
fn vertical_form(c: char) -> Option<char> {
    Some(match c {
        '\u{FF0C}' => '\u{FE10}',
        '\u{3001}' => '\u{FE11}',
        '\u{3002}' => '\u{FE12}',
        '\u{FF1A}' => '\u{FE13}',
        '\u{FF1B}' => '\u{FE14}',
        '\u{FF01}' => '\u{FE15}',
        '\u{FF1F}' => '\u{FE16}',
        '\u{3016}' => '\u{FE17}',
        '\u{3017}' => '\u{FE18}',
        '\u{2026}' => '\u{FE19}',
        '\u{2025}' => '\u{FE30}',
        '\u{2014}' => '\u{FE31}',
        '\u{2013}' => '\u{FE32}',
        '\u{FF3F}' => '\u{FE33}',
        '\u{FF08}' => '\u{FE35}',
        '\u{FF09}' => '\u{FE36}',
        '\u{FF5B}' => '\u{FE37}',
        '\u{FF5D}' => '\u{FE38}',
        '\u{3014}' => '\u{FE39}',
        '\u{3015}' => '\u{FE3A}',
        '\u{3010}' => '\u{FE3B}',
        '\u{3011}' => '\u{FE3C}',
        '\u{300A}' => '\u{FE3D}',
        '\u{300B}' => '\u{FE3E}',
        '\u{3008}' => '\u{FE3F}',
        '\u{3009}' => '\u{FE40}',
        '\u{300C}' => '\u{FE41}',
        '\u{300D}' => '\u{FE42}',
        '\u{300E}' => '\u{FE43}',
        '\u{300F}' => '\u{FE44}',
        '\u{FF3B}' => '\u{FE47}',
        '\u{FF3D}' => '\u{FE48}',
        _ => return None,
    })
}

/// Patched: CJK characters vertical text turns a quarter clockwise (UAX #50's `Tr`), when the
/// font has no vertical form of them: the long vowel mark, wave dashes, brackets.
fn turned(c: char) -> bool {
    matches!(
        c,
        '\u{3008}'..='\u{3011}'
            | '\u{3014}'..='\u{301C}'
            | '\u{30A0}'
            | '\u{30FC}'
            | '\u{FF08}'
            | '\u{FF09}'
            | '\u{FF3B}'
            | '\u{FF3D}'
            | '\u{FF5B}'..='\u{FF60}'
    )
}
