use crate::FontData;
use crate::GlyphId;
use crate::{HintingCache, UNITS_PER_EM, glyph_name_to_unicode};
use hayro_cmap::BfString;
use kurbo::{Affine, BezPath};
use skrifa::font::Kind;
use skrifa::raw::model::attribute::Style;
use skrifa::raw::model::charmap::Encoding;
use skrifa::raw::ps::cff::CffFontRef;
use skrifa::raw::{FontRef, TableProvider};
use skrifa::{
    DrawMemory, Font, GlyphSource, GlyphSourceOrder, HintOptions, OutlineSource, RasterTarget,
    ScalerFont, Tag,
};
use std::fmt::{Debug, Formatter};
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::sync::Arc;

mod pen;

use pen::OutlinePath;
use rustc_hash::FxHashMap;
use skrifa::raw::tables::cmap::{CmapIterLimits, CmapSubtable as RawCmapSubtable, PlatformId};
use skrifa::raw::tables::gsub::{SingleSubst, SubstitutionSubtables};

#[derive(Clone)]
pub(crate) struct FontProgram(Arc<Inner>);

impl FontProgram {
    pub(crate) fn new(data: FontData, index: u32) -> Option<Self> {
        let data = with_valid_loca_format(data, index);
        let mut font = Font::new(data.clone(), index)?;

        // OpenType fonts embedded in PDFs sometimes only contain the tables needed for their
        // CFF outlines and lack `maxp`, which skrifa needs to know the number of glyphs.
        if matches!(font.kind(), Kind::Sfnt(..))
            && font.num_glyphs() == 0
            && let Some(cff) = cff_table_font(&data, index)
        {
            font = cff;
        }

        // Reject fonts with invalid post table version, fixes pdf.js issue 9462. Not sure
        // if there is a better fix, for some reason skrifa accepts the font which is
        // completely invalid.
        if matches!(font.kind(), Kind::Sfnt(..))
            && font.tables().post().is_ok_and(|p| {
                !matches!(
                    p.version().to_major_minor(),
                    (1, 0) | (2, 0) | (2, 5) | (3, 0)
                )
            })
        {
            return None;
        }

        let scaler = ScalerFont::unhinted(font.clone(), Some(UNITS_PER_EM));

        Some(Self(Arc::new(Inner {
            hash: content_hash(data.as_ref().as_ref(), index),
            data,
            font,
            scaler,
        })))
    }

    pub(crate) fn kind(&self) -> ProgramKind {
        match self.font().kind() {
            Kind::Sfnt(..) => ProgramKind::Sfnt,
            Kind::Cff(..) => ProgramKind::Cff,
            Kind::Type1(_) => ProgramKind::Type1,
        }
    }

    pub(crate) fn content_hash(&self) -> u128 {
        self.0.hash
    }

    pub(crate) fn data(&self) -> &FontData {
        &self.0.data
    }

    pub(crate) fn has_cff_outlines(&self) -> bool {
        self.cff().is_some()
    }

    pub(crate) fn is_cid_keyed(&self) -> bool {
        self.font().is_cid_keyed()
    }

    pub(crate) fn num_glyphs(&self) -> u32 {
        self.font().num_glyphs()
    }

    pub(crate) fn glyph_by_name(&self, name: &str) -> Option<GlyphId> {
        self.font().glyph_by_name(name).map(GlyphId::from_skrifa)
    }

    pub(crate) fn glyph_by_cid(&self, cid: u32) -> Option<GlyphId> {
        self.font().glyph_by_cid(cid).map(GlyphId::from_skrifa)
    }

    pub(crate) fn builtin_encoding_glyph(&self, code: u8) -> Option<GlyphId> {
        let font = self.font();
        let glyph = match font.kind() {
            Kind::Type1(t) => t.encoding()?.map(code),
            Kind::Cff(cff, _) => cff.encoding()?.map(code),
            Kind::Sfnt(..) => self.cff()?.encoding()?.map(code),
        };

        glyph.map(GlyphId::from_skrifa)
    }

    pub(crate) fn builtin_encoding_glyph_name(&self, code: u8) -> Option<&str> {
        let font = self.font();
        match font.kind() {
            Kind::Type1(t) => t.encoding()?.glyph_name(code),
            Kind::Cff(cff, _) => cff_glyph_name(&cff, cff.encoding()?.map(code)?),
            Kind::Sfnt(..) => {
                let cff = self.cff()?;
                cff_glyph_name(cff, cff.encoding()?.map(code)?)
            }
        }
    }

    pub(crate) fn cmap_glyph(&self, c: char) -> Option<GlyphId> {
        self.font()
            .charmap()
            .map_unicode(c)
            .map(GlyphId::from_skrifa)
    }

    /// Patched: reverse map from an embedded font's glyph IDs to Unicode text, for recovering
    /// characters omitted from `/ToUnicode`. Consults only genuine Unicode SFNT `cmap` subtables
    /// (platform 0 or Windows 3/1 and 3/10, never Windows Symbol 3/0 or Mac Roman 1/0 whose
    /// subset codes are arbitrary bytes like `0x4B` -> `'K'`), then falls back to explicit glyph
    /// names from SFNT `post` version 2.0 or non-CID CFF charsets.
    pub(crate) fn build_glyph_unicode_map(&self, is_zapf_dingbats: bool) -> FxHashMap<GlyphId, BfString> {
        let compatibility = |c: char| {
            matches!(c as u32, 0x2E80..=0x2FDF | 0xF900..=0xFAFF | 0x2F800..=0x2FA1F)
        };
        let is_usable = |bf: &BfString| {
            let ok = |c: char| !c.is_control() && !matches!(c as u32, 0xE000..=0xF8FF | 0xF0000..);
            match bf {
                BfString::Char(c) => ok(*c),
                BfString::String(s) => !s.is_empty() && s.chars().all(ok),
            }
        };

        let mut chars: FxHashMap<GlyphId, BfString> = FxHashMap::default();

        // 1. Genuine Unicode `cmap` subtable (SFNT only). Inspect the raw `cmap` table directly
        // so we skip Windows Symbol (3, 0), Mac Roman (1, 0), and Format 13 / (0, 6) LastResort
        // subtables, and bound iteration to `char::MAX` and `num_glyphs`.
        if let Some(font) = self.sfnt()
            && let Ok(cmap) = font.tables().cmap()
        {
            let best_unicode = cmap
                .encoding_records()
                .iter()
                .filter_map(|rec| {
                    let rank = match (rec.platform_id(), rec.encoding_id()) {
                        (PlatformId::Windows, 10) => 5,
                        (PlatformId::Unicode, 4) => 4,
                        (PlatformId::Windows, 1) => 3,
                        (PlatformId::Unicode, 3) => 2,
                        (PlatformId::Unicode, 0..=2) => 1,
                        _ => return None,
                    };
                    let subtable = rec.subtable(cmap.offset_data()).ok()?;
                    matches!(
                        subtable,
                        RawCmapSubtable::Format0(_)
                            | RawCmapSubtable::Format4(_)
                            | RawCmapSubtable::Format6(_)
                            | RawCmapSubtable::Format10(_)
                            | RawCmapSubtable::Format12(_)
                    )
                    .then_some((rank, subtable))
                })
                .max_by_key(|(rank, _)| *rank)
                .map(|(_, subtable)| subtable);

            if let Some(subtable) = best_unicode {
                let limits = CmapIterLimits {
                    max_char: char::MAX as u32,
                    glyph_count: font.num_glyphs(),
                };
                for (code, raw_gid) in subtable.iter_with_limits(limits) {
                    let Some(c) = char::from_u32(code) else {
                        continue;
                    };
                    if c.is_control() || matches!(code, 0xE000..=0xF8FF | 0xF0000..) {
                        continue;
                    }
                    let glyph = GlyphId::from_skrifa(raw_gid);
                    if glyph == GlyphId::NOTDEF {
                        continue;
                    }
                    chars
                        .entry(glyph)
                        .and_modify(|had| {
                            if let BfString::Char(prev) = *had
                                && compatibility(prev)
                                && !compatibility(c)
                            {
                                *had = BfString::Char(c);
                            }
                        })
                        .or_insert(BfString::Char(c));
                }
            }
        }

        // 2. Explicit glyph names from SFNT `post` format 2.0 (never format 1.0, whose implicit
        // Macintosh order does not apply to renumbered subset fonts) or non-CID CFF charsets.
        if let Some(font) = self.sfnt()
            && let Ok(post) = font.tables().post()
            && post.version().to_major_minor() == (2, 0)
        {
            for (raw_gid, name) in post.glyph_names() {
                let glyph = GlyphId::from_skrifa(raw_gid);
                if glyph == GlyphId::NOTDEF || name == ".notdef" || chars.contains_key(&glyph) {
                    continue;
                }
                if let Some(bf) = glyph_name_to_unicode(name, is_zapf_dingbats)
                    && is_usable(&bf)
                {
                    chars.insert(glyph, bf);
                }
            }
        }

        let cff_ref = match self.font().kind() {
            Kind::Cff(cff, _) => Some(cff),
            Kind::Sfnt(..) => self.cff().cloned(),
            Kind::Type1(_) => None,
        };
        if let Some(cff) = cff_ref
            && !cff.is_cid()
        {
            for i in 1..cff.num_glyphs() {
                let glyph = GlyphId::new(i);
                if chars.contains_key(&glyph) {
                    continue;
                }
                if let Some(name) = cff_glyph_name(&cff, skrifa::GlyphId::new(i))
                    && name != ".notdef"
                    && let Some(bf) = glyph_name_to_unicode(name, is_zapf_dingbats)
                    && is_usable(&bf)
                {
                    chars.insert(glyph, bf);
                }
            }
        }

        chars
    }

    /// Patched: the glyphs the font's GSUB `vert` and `vrt2` features put in place of others in
    /// vertical writing (their single substitutions: what a CJK font's vertical forms are), for
    /// a substitute set in a vertical CMap. At most 65536 of them.
    pub(crate) fn vertical_substitutes(&self) -> FxHashMap<GlyphId, GlyphId> {
        let mut out = FxHashMap::default();
        let Some(gsub) = self.sfnt().and_then(|font| font.tables().gsub().ok()) else {
            return out;
        };
        let (Ok(features), Ok(lookups)) = (gsub.feature_list(), gsub.lookup_list()) else {
            return out;
        };
        let lookups = lookups.lookups();
        for tag in [Tag::new(b"vert"), Tag::new(b"vrt2")] {
            for record in features.feature_records().iter().filter(|r| r.feature_tag() == tag) {
                let Ok(feature) = record.feature(features.offset_data()) else {
                    continue;
                };
                for index in feature.lookup_list_indices() {
                    let Ok(lookup) = lookups.get(usize::from(index.get())) else {
                        continue;
                    };
                    let Ok(SubstitutionSubtables::Single(subtables)) = lookup.subtables() else {
                        continue;
                    };
                    for subtable in subtables.iter().flatten() {
                        single_substitutes(&subtable, &mut out);
                    }
                }
            }
        }
        out
    }

    pub(crate) fn cmap_subtables(&self) -> Vec<CmapSubtable<'_>> {
        let charmap = self.font().charmap();
        charmap
            .encodings()
            .filter_map(|encoding| {
                let (platform, encoding_id) = encoding.sfnt_ids()?;
                Some(CmapSubtable {
                    font: self.font(),
                    platform: match platform {
                        0 => CmapPlatform::Unicode,
                        1 => CmapPlatform::Macintosh,
                        3 => CmapPlatform::Windows,
                        _ => CmapPlatform::Other,
                    },
                    encoding_id,
                    encoding,
                })
            })
            .collect()
    }

    pub(crate) fn advance_width(&self, glyph: GlyphId) -> Option<f32> {
        let font = self.sfnt()?;
        let advance = font.glyph_metrics().h_advance(glyph.to_skrifa());

        Some(advance * UNITS_PER_EM / f32::from(font.units_per_em()))
    }

    pub(crate) fn weight(&self) -> Option<u32> {
        let weight = self.sfnt()?.default_attributes().weight.value().round() as u32;
        (weight > 0).then_some(weight)
    }

    pub(crate) fn is_italic(&self) -> bool {
        self.sfnt()
            .is_some_and(|font| font.default_attributes().style != Style::Normal)
    }

    pub(crate) fn is_monospace(&self) -> bool {
        self.sfnt()
            .and_then(|font| font.style_metrics().is_fixed_pitch)
            .unwrap_or(false)
    }

    pub(crate) fn hinted_outline(
        &self,
        glyph: GlyphId,
        ppem: f32,
        cache: &HintingCache,
    ) -> Option<BezPath> {
        // Fonts that need their instructions are drawn by `outline`, which runs them.
        if self.font().is_hint_reliant() {
            return None;
        }

        let scaler = cache.get_or_insert_with(self.content_hash(), ppem, || {
            // Like FreeType's light hinting, TrueType outlines use the auto-hinter.
            let options = match self.font().outline_glyphs().source() {
                Some(OutlineSource::Glyf) => HintOptions::auto(),
                _ => HintOptions::interpreter(),
            };
            let scaler = ScalerFont::hinted(
                self.font().clone(),
                ppem,
                options.with_target(RasterTarget::Light),
            );

            scaler.is_hinted().then_some(scaler)
        })?;

        let mut path = OutlinePath::new();
        scaler
            .outline(glyph.to_skrifa())?
            .draw(DrawMemory::Scratch, &mut path)
            .ok()?;

        Some(Affine::scale(f64::from(UNITS_PER_EM / ppem)) * path.take())
    }

    pub(crate) fn outline(&self, glyph: GlyphId) -> BezPath {
        let mut path = OutlinePath::new();
        if let Some(outline) = self.0.scaler.outline(glyph.to_skrifa()) {
            let _ = outline.draw(DrawMemory::Scratch, &mut path);
        }

        path.take()
    }

    fn font(&self) -> &Font {
        &self.0.font
    }

    fn cff(&self) -> Option<&CffFontRef<'_>> {
        self.font()
            .outline_glyphs_with(GlyphSourceOrder::new(&[GlyphSource::Cff]))
            .cff_font()
    }

    fn sfnt(&self) -> Option<&Font> {
        matches!(self.font().kind(), Kind::Sfnt(..)).then(|| self.font())
    }
}

impl Debug for FontProgram {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(f, "FontProgram {{ .. }}")
    }
}

impl PartialEq for FontProgram {
    fn eq(&self, other: &Self) -> bool {
        self.content_hash() == other.content_hash()
    }
}

impl Eq for FontProgram {}

impl Hash for FontProgram {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u128(self.content_hash());
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProgramKind {
    Sfnt,
    Cff,
    Type1,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CmapPlatform {
    Unicode,
    Macintosh,
    Windows,
    Other,
}

pub(crate) struct CmapSubtable<'a> {
    font: &'a Font,
    platform: CmapPlatform,
    encoding_id: u16,
    encoding: Encoding,
}

impl CmapSubtable<'_> {
    pub(crate) fn platform(&self) -> CmapPlatform {
        self.platform
    }

    pub(crate) fn encoding_id(&self) -> u16 {
        self.encoding_id
    }

    pub(crate) fn map(&self, code: u32) -> Option<GlyphId> {
        self.font
            .charmap()
            .map_code(self.encoding, code)
            .map(GlyphId::from_skrifa)
    }
}

struct Inner {
    hash: u128,
    data: FontData,
    font: Font,
    scaler: ScalerFont,
}

/// Patched: a TrueType font whose `head` gives its `loca` offsets a format there isn't (pdf.js's
/// issue2537r.pdf says 256), copied with the format its `loca` table's length says, long when it
/// says neither, as FreeType reads anything but 0: read as short offsets, its glyphs were others'
/// or empty, `LINE UP` drawn as `.notdef` boxes. Non-monotonic `loca` offsets are then repacked
/// in GID order.
fn with_valid_loca_format(data: FontData, index: u32) -> FontData {
    let data = with_known_loca_format(data, index);
    repair_loca_order(data, index)
}

fn with_known_loca_format(data: FontData, index: u32) -> FontData {
    let bytes = data.as_ref().as_ref();
    let Ok(font) = FontRef::from_index(bytes, index) else {
        return data;
    };
    let Ok(head) = font.head() else {
        return data;
    };
    if matches!(head.index_to_loc_format(), 0 | 1) {
        return data;
    }
    let records = font.table_directory().table_records();
    let find = |tag: &[u8; 4]| records.iter().find(|r| r.tag() == Tag::new(tag));
    let (Some(head_record), Some(loca), Ok(maxp)) = (find(b"head"), find(b"loca"), font.maxp())
    else {
        return data;
    };
    let short = loca.length() as usize == (usize::from(maxp.num_glyphs()) + 1) * 2;
    let at = head_record.offset() as usize + head.index_to_loc_format_byte_range().start;
    let mut copy = bytes.to_vec();
    let Some(field) = copy.get_mut(at..at + 2) else {
        return data;
    };
    field.copy_from_slice(&i16::from(!short).to_be_bytes());
    Arc::new(copy)
}

const MAX_REPACKED_GLYF: usize = 64 * 1024 * 1024;
const MAX_REPAIRED_FONT: usize = 128 * 1024 * 1024;

#[derive(Clone, Copy)]
struct Record {
    at: usize,
    offset: usize,
    length: usize,
}

fn be_u16(bytes: &[u8], at: usize) -> Option<u16> {
    let b = bytes.get(at..at.checked_add(2)?)?;
    Some(u16::from_be_bytes([b[0], b[1]]))
}

fn be_u32(bytes: &[u8], at: usize) -> Option<u32> {
    let b = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

fn be_i16(bytes: &[u8], at: usize) -> Option<i16> {
    let b = bytes.get(at..at.checked_add(2)?)?;
    Some(i16::from_be_bytes([b[0], b[1]]))
}

fn patch_record(out: &mut [u8], record_at: usize, offset: u32, length: u32) -> Option<()> {
    let field_at = record_at.checked_add(8)?;
    let field = out.get_mut(field_at..field_at.checked_add(8)?)?;
    field[..4].copy_from_slice(&offset.to_be_bytes());
    field[4..8].copy_from_slice(&length.to_be_bytes());
    Some(())
}

/// Patched: some legacy PDF producers write `loca` offsets that descend between glyphs, which
/// makes those glyphs unreadable. Repack each glyph's record in GID order into a new `glyf` and
/// monotonic `loca`, appended to a copy of the font. Monotonic fonts are returned untouched.
fn repair_loca_order(data: FontData, index: u32) -> FontData {
    match repack_non_monotonic_loca(&data, index) {
        Some(repacked) => repacked,
        None => data,
    }
}

fn repack_non_monotonic_loca(data: &FontData, index: u32) -> Option<FontData> {
    let bytes = data.as_ref().as_ref();
    let magic = bytes.get(0..4)?;
    let face_offset = if magic == b"ttcf".as_slice() {
        let num_fonts = be_u32(bytes, 8)?;
        if index >= num_fonts {
            return None;
        }
        let at = 12usize.checked_add(usize::try_from(index).ok()?.checked_mul(4)?)?;
        be_u32(bytes, at)? as usize
    } else if magic == b"\x00\x01\x00\x00".as_slice()
        || magic == b"true".as_slice()
        || magic == b"OTTO".as_slice()
    {
        if index != 0 {
            return None;
        }
        0
    } else {
        return None;
    };

    let num_tables = be_u16(bytes, face_offset.checked_add(4)?)?;
    let records_at = face_offset.checked_add(12)?;
    let records_end =
        records_at.checked_add(usize::from(num_tables).checked_mul(16)?)?;
    bytes.get(records_at..records_end)?;

    let mut head = None;
    let mut maxp = None;
    let mut loca = None;
    let mut glyf = None;
    for i in 0..usize::from(num_tables) {
        let at = records_at.checked_add(i.checked_mul(16)?)?;
        let tag = bytes.get(at..at.checked_add(4)?)?;
        let offset = be_u32(bytes, at.checked_add(8)?)? as usize;
        let length = be_u32(bytes, at.checked_add(12)?)? as usize;
        if offset.checked_add(length)? > bytes.len() {
            return None;
        }
        let rec = Record { at, offset, length };
        if tag == b"head".as_slice() {
            head = Some(rec);
        } else if tag == b"maxp".as_slice() {
            maxp = Some(rec);
        } else if tag == b"loca".as_slice() {
            loca = Some(rec);
        } else if tag == b"glyf".as_slice() {
            glyf = Some(rec);
        }
    }
    let (Some(head), Some(maxp), Some(loca), Some(glyf)) = (head, maxp, loca, glyf) else {
        return None;
    };
    if head.length < 52 || maxp.length < 6 {
        return None;
    }

    let num_glyphs = be_u16(bytes, maxp.offset.checked_add(4)?)?;
    let count = usize::from(num_glyphs).checked_add(1)?;
    let format = be_i16(bytes, head.offset.checked_add(50)?)?;
    let entry_size = match format {
        0 => 2usize,
        1 => 4usize,
        _ => return None,
    };
    if loca.length < count.checked_mul(entry_size)? {
        return None;
    }

    let read_loca = |i: usize| -> Option<u32> {
        let at = loca.offset.checked_add(i.checked_mul(entry_size)?)?;
        match format {
            0 => Some(u32::from(be_u16(bytes, at)?) * 2),
            _ => be_u32(bytes, at),
        }
    };

    // Fast path: no allocation when offsets already ascend.
    let mut prev = read_loca(0)?;
    let mut monotonic = true;
    for i in 1..count {
        let cur = read_loca(i)?;
        if prev > cur {
            monotonic = false;
            break;
        }
        prev = cur;
    }
    if monotonic {
        return None;
    }

    let mut raw: Vec<u32> = Vec::new();
    raw.try_reserve(count).ok()?;
    for i in 0..count {
        raw.push(read_loca(i)?);
    }

    let glyf_bytes = bytes.get(glyf.offset..glyf.offset.checked_add(glyf.length)?)?;
    let glyf_len = u32::try_from(glyf_bytes.len()).ok()?;
    let max_glyf = glyf_bytes
        .len()
        .saturating_mul(2)
        .saturating_add(4096)
        .min(MAX_REPACKED_GLYF);

    let mut unique: Vec<u32> = Vec::new();
    unique.try_reserve(raw.len()).ok()?;
    for &v in &raw {
        unique.push(v.min(glyf_len));
    }
    unique.sort_unstable();
    unique.dedup();

    let mut new_glyf: Vec<u8> = Vec::new();
    let mut new_loca: Vec<u32> = Vec::new();
    new_loca.try_reserve(count).ok()?;
    new_loca.push(0);
    for pair in raw.windows(2) {
        let start = pair[0];
        let raw_end = pair[1];
        if start != raw_end && start < glyf_len {
            let end = match unique.binary_search(&start) {
                Ok(pos) => unique.get(pos + 1).copied().unwrap_or(glyf_len),
                Err(_) => glyf_len,
            };
            if end > start {
                let slice = glyf_bytes.get(start as usize..end as usize)?;
                let padded = slice.len().checked_add(slice.len() & 1)?;
                if new_glyf.len().checked_add(padded)? > max_glyf {
                    return None;
                }
                new_glyf.try_reserve(padded).ok()?;
                new_glyf.extend_from_slice(slice);
                if slice.len() & 1 != 0 {
                    new_glyf.push(0);
                }
            }
        }
        new_loca.push(u32::try_from(new_glyf.len()).ok()?);
    }

    let new_glyf_len = new_glyf.len();
    let short = format == 0 && new_glyf_len <= 0x1_FFFE;
    let loca_size = if short { 2usize } else { 4usize };
    let new_loca_len = count.checked_mul(loca_size)?;
    let total = bytes
        .len()
        .saturating_add(new_glyf_len)
        .saturating_add(new_loca_len)
        .saturating_add(16);
    if total > MAX_REPAIRED_FONT {
        return None;
    }

    let mut out: Vec<u8> = Vec::new();
    out.try_reserve(total).ok()?;
    out.extend_from_slice(bytes);
    while out.len() % 4 != 0 {
        out.push(0);
    }
    let glyf_off = out.len();
    out.extend_from_slice(&new_glyf);
    while out.len() % 4 != 0 {
        out.push(0);
    }
    let loca_off = out.len();
    if short {
        for &v in &new_loca {
            let v = u16::try_from(v / 2).ok()?;
            out.extend_from_slice(&v.to_be_bytes());
        }
    } else {
        for &v in &new_loca {
            out.extend_from_slice(&v.to_be_bytes());
        }
    }

    let glyf_off = u32::try_from(glyf_off).ok()?;
    let new_glyf_len = u32::try_from(new_glyf_len).ok()?;
    let loca_off = u32::try_from(loca_off).ok()?;
    let new_loca_len = u32::try_from(new_loca_len).ok()?;
    if !short {
        let at = head.offset.checked_add(50)?;
        let field = out.get_mut(at..at.checked_add(2)?)?;
        field.copy_from_slice(&1i16.to_be_bytes());
    }
    patch_record(&mut out, glyf.at, glyf_off, new_glyf_len)?;
    patch_record(&mut out, loca.at, loca_off, new_loca_len)?;
    Some(Arc::new(out))
}

fn cff_table_font(data: &FontData, index: u32) -> Option<Font> {
    let bytes = data.as_ref().as_ref();
    let record = *FontRef::from_index(bytes, index)
        .ok()?
        .table_directory()
        .table_records()
        .iter()
        .find(|record| record.tag() == Tag::new(b"CFF "))?;
    let start = record.offset() as usize;
    let range = start..start.checked_add(record.length() as usize)?;
    bytes.get(range.clone())?;

    let table: FontData = Arc::new(TableData {
        font: data.clone(),
        range,
    });
    Font::new(table, 0)
}

struct TableData {
    font: FontData,
    range: Range<usize>,
}

impl AsRef<[u8]> for TableData {
    fn as_ref(&self) -> &[u8] {
        &self.font.as_ref().as_ref()[self.range.clone()]
    }
}

/// A single substitution's pairs, the first a glyph is given kept (`vert` before `vrt2`).
/// Formats 1 and 2: the 24-bit ones are for fonts past 65535 glyphs, which no CJK font is.
fn single_substitutes(subtable: &SingleSubst<'_>, out: &mut FxHashMap<GlyphId, GlyphId>) {
    const MAX: usize = 1 << 16;
    let mut put = |from: u32, to: u32| {
        if out.len() < MAX {
            out.entry(GlyphId::new(from)).or_insert(GlyphId::new(to));
        }
    };
    match subtable {
        SingleSubst::Format1(t) => {
            let Ok(coverage) = t.coverage() else { return };
            let delta = i32::from(t.delta_glyph_id());
            for glyph in coverage.iter().take(MAX) {
                let glyph = glyph.to_u32();
                // The delta is added modulo 65536.
                put(glyph, (glyph as i32 + delta).rem_euclid(1 << 16) as u32);
            }
        }
        SingleSubst::Format2(t) => {
            let Ok(coverage) = t.coverage() else { return };
            for (glyph, to) in coverage.iter().zip(t.substitute_glyph_ids()).take(MAX) {
                put(glyph.to_u32(), to.get().to_u32());
            }
        }
        _ => {}
    }
}

fn cff_glyph_name<'a>(cff: &CffFontRef<'a>, glyph: skrifa::GlyphId) -> Option<&'a str> {
    if cff.is_cid() {
        return None;
    }

    let sid = cff.charset()?.string_id(glyph)?;
    std::str::from_utf8(cff.string(sid)?).ok()
}

#[inline(always)]
fn wymix(a: u64, b: u64) -> u64 {
    let r = u128::from(a).wrapping_mul(u128::from(b));
    (r as u64) ^ ((r >> 64) as u64)
}

/// Patched: fast 128-bit content hash for in-process font/glyph cache keys.
/// SipHasher13 over a multi-megabyte embedded CJK font took ~6 ms on open;
/// four independent 64x64->128 multiply-mix lanes hash all bytes in ~0.1 ms.
/// Not collision-resistant against crafted input: any cache shared across
/// documents must also scope entries by document id.
pub(crate) fn content_hash(data: &[u8], index: u32) -> u128 {
    const S0: u64 = 0xa076_1d64_78bd_642f;
    const S1: u64 = 0xe703_7ed1_a0b4_28db;
    const S2: u64 = 0x8ebc_6af0_9c88_c6e3;
    const S3: u64 = 0x5899_65cc_7537_4cc3;
    const S4: u64 = 0x1d8e_4e27_c47d_124f;
    const S5: u64 = 0xeb44_accb_455d_165b;

    let len = data.len() as u64;
    let mut h0 = S0 ^ len ^ u64::from(index).wrapping_mul(S4);
    let mut h1 = S1 ^ len.rotate_left(17) ^ u64::from(index).wrapping_mul(S5);
    let mut h2 = S2 ^ len.rotate_left(31);
    let mut h3 = S3 ^ len.rotate_left(47);

    let (blocks, rem) = data.as_chunks::<64>();
    for b in blocks {
        let (w, _) = b.as_chunks::<8>();
        h0 = wymix(u64::from_le_bytes(w[0]) ^ S0, u64::from_le_bytes(w[1]) ^ h0) ^ h0.rotate_left(29);
        h1 = wymix(u64::from_le_bytes(w[2]) ^ S1, u64::from_le_bytes(w[3]) ^ h1) ^ h1.rotate_left(29);
        h2 = wymix(u64::from_le_bytes(w[4]) ^ S2, u64::from_le_bytes(w[5]) ^ h2) ^ h2.rotate_left(29);
        h3 = wymix(u64::from_le_bytes(w[6]) ^ S3, u64::from_le_bytes(w[7]) ^ h3) ^ h3.rotate_left(29);
    }

    let (words, tail) = rem.as_chunks::<8>();
    for (i, w) in words.iter().enumerate() {
        let v = u64::from_le_bytes(*w);
        if i & 1 == 0 {
            h0 = wymix(v ^ S4, h0 ^ S1);
        } else {
            h1 = wymix(v ^ S5, h1 ^ S2);
        }
    }
    if !tail.is_empty() {
        let mut buf = [0u8; 8];
        buf[..tail.len()].copy_from_slice(tail);
        let v = u64::from_le_bytes(buf);
        h2 = wymix(v ^ S0, h2 ^ (tail.len() as u64));
        h3 = wymix(v ^ S3, h3 ^ S4);
    }

    let lo = wymix(h0 ^ h2 ^ S0, h1 ^ h3 ^ S1 ^ len);
    let hi = wymix(h0 ^ h3 ^ S2, h1 ^ h2 ^ S3 ^ u64::from(index));
    let lo = wymix(lo ^ S4, hi ^ S5);
    let hi = wymix(hi ^ S0, lo ^ S2);
    (u128::from(hi) << 64) | u128::from(lo)
}
