//! Glyph and image collection: a hayro `Device` that records instead of drawing.

use super::HayroBackend;
use crate::backend::{Backend, FontInfo, HiddenBy, PageContent, RawGlyph};
use crate::geom::{Point, Quad, Rect};
use hayro_interpret::font::{Glyph, GlyphRun};
use hayro_interpret::hayro_cmap::{BfString, WritingMode};
use hayro_interpret::util::TransformExt;
use hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, FillRule, Image, ImageDrawProps, OcgVisibility, Paint, SoftMask,
    interpret_page,
};
use hayro_interpret::hayro_syntax::object::{Array, Dict, Name, Object, String as PdfString};
use kurbo::{Affine, BezPath, PathEl, Rect as KRect};
use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::Arc;
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::{compose, is_combining_mark};

/// Glyph-space box of an em, in the 1000-units-per-em space glyph transforms map from.
const ASCENT: f64 = 880.0;
const DESCENT: f64 = -220.0;

/// The cells glyphs are filed in by place, for the fills that may paint over them (points).
const COVER_CELL: f64 = 24.0;

/// `path` as a fill paints it: every subpath closed, whether the file closes it or not. Left open,
/// a cell's border drawn as an L winds round the text beside it.
fn closed(path: &BezPath) -> BezPath {
    let mut out = BezPath::new();
    let mut open = false;
    for &el in path.elements() {
        if open && matches!(el, PathEl::MoveTo(_)) {
            out.close_path();
        }
        open = !matches!(el, PathEl::MoveTo(_) | PathEl::ClosePath);
        out.push(el);
    }
    if open {
        out.close_path();
    }
    out
}

struct Marked {
    mcid: Option<i32>,
    actual: Option<ActualText>,
}

struct ActualText {
    text: String,
    start: usize,
}

/// Invisible format characters that carry no visible ink of their own (joiners, BiDi controls,
/// word joiner, combining grapheme joiner). Never allowed to be the sole content of `/ActualText`
/// or injected into ordinary Latin text to evade search/redaction.
fn is_invisible_format(c: char) -> bool {
    matches!(
        c,
        '\u{034F}'
            | '\u{061C}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

/// Decode a PDF `/ActualText` string (UTF-16BE/LE, UTF-8 BOM, or PDFDocEncoding), rejecting
/// truncated UTF-16, empty, whitespace-only, format-only (e.g. lone ZWNJ/ZWJ/ALM), or malformed
/// strings so `/ActualText` can never erase drawn glyphs.
fn decode_actual_text(bytes: &[u8]) -> Option<String> {
    if (bytes.starts_with(&[0xFE, 0xFF]) || bytes.starts_with(&[0xFF, 0xFE])) && !(bytes.len() - 2).is_multiple_of(2) {
        return None;
    }
    let raw = super::strings::decode_text_raw(bytes);
    let mut cleaned = String::with_capacity(raw.len());
    for c in raw.chars() {
        if c == '\u{FEFF}' {
            continue;
        }
        if c == '\t' || c == '\n' || c == '\r' {
            cleaned.push(' ');
        } else if !c.is_control() {
            cleaned.push(c);
        }
    }
    if cleaned.is_empty() || cleaned.contains('\u{FFFD}') {
        return None;
    }
    if cleaned != "\u{00AD}" && cleaned.chars().all(|c| c.is_whitespace() || is_invisible_format(c)) {
        return None;
    }
    Some(cleaned)
}

/// Combining marks (Mn/Mc/Me, excluding U+034F CGJ), RTL letters (excluding U+061C ALM), and
/// Indic/SE-Asian complex scripts whose glyph shaping reorders or reuses glyphs across clusters
/// so ToUnicode cannot spell them 1:1.
fn is_complex_char(c: char) -> bool {
    if is_invisible_format(c) {
        return false;
    }
    if is_combining_mark(c) || crate::text::is_rtl(c) {
        return true;
    }
    matches!(
        c as u32,
        0x0660..=0x0669
            | 0x06F0..=0x06F9
            | 0x0900..=0x109F
            | 0x1780..=0x18AF
            | 0x19E0..=0x19FF
            | 0x1A20..=0x1AAF
            | 0x1B00..=0x1B7F
            | 0xA8E0..=0xA8FF
            | 0xA980..=0xA9DF
            | 0xAA00..=0xAA7F
            | 0xABC0..=0xABFF
            | 0x11B00..=0x11B5F
    )
}

fn is_pua_or_replacement(c: char) -> bool {
    c == '\u{FFFD}' || matches!(c as u32, 0xE000..=0xF8FF | 0xF0000..=0xFFFFD | 0x100000..=0x10FFFD)
}

fn is_hyphen_char(c: char) -> bool {
    matches!(c, '-' | '\u{00AD}' | '\u{2010}' | '\u{2011}' | '\u{2212}')
}

fn is_unmapped_glyph(g: &RawGlyph) -> bool {
    g.text.is_empty() || g.text.chars().all(|c| is_pua_or_replacement(c) || c.is_control())
}

fn adds_formula_markup(drawn: &str, actual: &str) -> bool {
    const MARKUP: [char; 6] = ['$', '\\', '{', '}', '^', '_'];
    MARKUP.iter().any(|&ch| actual.contains(ch) && !drawn.contains(ch))
}

/// Check that every contiguous run of mapped glyphs appears verbatim (after NFKC, preserving case
/// and punctuation) in `actual_nfkc` in order, so an unmapped glyph in a span can only supply
/// characters at its own position and cannot split or hide mapped words.
fn preserves_mapped_runs(glyphs: &[RawGlyph], actual_nfkc: &str) -> bool {
    let mut rest = actual_nfkc;
    let mut run = String::new();
    let flush = |run: &mut String, rest: &mut &str| -> bool {
        if run.is_empty() {
            return true;
        }
        let nfkc: String = run.nfkc().collect();
        run.clear();
        if let Some(pos) = rest.find(&nfkc) {
            *rest = &rest[pos + nfkc.len()..];
            true
        } else {
            false
        }
    };
    for g in glyphs {
        if is_unmapped_glyph(g) {
            if !flush(&mut run, &mut rest) {
                return false;
            }
        } else {
            run.push_str(&g.text);
        }
    }
    flush(&mut run, &mut rest)
}

/// Whether `actual` may replace the `drawn` text of `glyphs`.
///
/// Complex scripts (Devanagari/Indic, Arabic/Hebrew/RTL, combining marks) and unmapped/PUA glyphs
/// rely on `/ActualText` because glyph-to-character mapping is many-to-many or reordered. For
/// ordinary Latin/numeric text, `/ActualText` is only accepted when it preserves exact NFKC
/// equivalence (when all glyphs are mapped) or keeps every contiguous mapped substring verbatim
/// (when an unmapped glyph sits beside mapped glyphs), without injecting whitespace, invisible
/// format characters, combining marks, or formula markup, so a PDF cannot hide drawn text from
/// search or redaction.
fn should_use_actual(drawn: &str, actual: &str, glyphs: &[RawGlyph]) -> bool {
    // 1. Soft hyphen (ISO 32000-1 §14.9.4): allow U+00AD only over drawn hyphen glyphs.
    if actual == "\u{00AD}" {
        return !drawn.is_empty() && drawn.chars().all(is_hyphen_char);
    }

    // 2. Unmapped / PUA / replacement-only drawn glyphs: nothing readable can be hidden.
    if glyphs.iter().all(is_unmapped_glyph) {
        return true;
    }

    // 3. Complex scripts / RTL / combining marks: require complex-script content on both sides
    //    and no plain non-complex alphanumeric letters in `drawn` (prevents hiding Latin words
    //    or ASCII punctuation like `@` behind fake RTL/combining-mark `/ActualText`), and keep
    //    ToUnicode when a single mark-free ligature glyph expands strictly further than `/ActualText`
    //    (InDesign Arabic ligatures where `/ActualText` truncates a 2-letter ligature to 1 letter).
    let has_plain_drawn = drawn.chars().any(|c| c.is_alphanumeric() && !is_complex_char(c) && !is_pua_or_replacement(c));
    if actual.chars().any(is_complex_char) && drawn.chars().any(is_complex_char) && !has_plain_drawn {
        if glyphs.len() == 1
            && !actual.chars().any(is_combining_mark)
            && !drawn.chars().any(is_combining_mark)
            && drawn.len() > actual.len()
            && drawn.starts_with(actual)
        {
            return false;
        }
        return true;
    }

    // 4. Ordinary text: reject mixed-size icon+label spans (e.g. 13pt icon + 6.7pt text).
    let (mut min_size, mut max_size) = (f32::INFINITY, 0.0f32);
    for g in glyphs {
        if g.size.is_finite() && g.size > 0.0 {
            min_size = min_size.min(g.size);
            max_size = max_size.max(g.size);
        }
    }
    if max_size > 0.0 && min_size.is_finite() && min_size * 1.5 < max_size {
        return false;
    }

    // Pure mapped punctuation/whitespace (e.g. InDesign space-to-dot leaders or Cairo mirrored
    // RTL brackets that `text::mirror_brackets` already handles): keep the drawn glyph.
    if !drawn.chars().any(|c| c.is_alphanumeric() && !is_pua_or_replacement(c)) {
        return false;
    }
    if adds_formula_markup(drawn, actual) || actual.chars().any(|c| is_invisible_format(c) && !drawn.contains(c)) {
        return false;
    }

    let has_unmapped = glyphs.iter().any(is_unmapped_glyph);
    if !has_unmapped {
        // Every glyph already has a Unicode mapping: only accept compatibility-equivalent text
        // (e.g. ligature `ﬁ` -> `fi`), preserving case, whitespace, punctuation, and marks.
        actual.nfkc().eq(drawn.nfkc())
    } else {
        if actual.chars().any(char::is_whitespace) {
            return false;
        }
        let actual_nfkc: String = actual.nfkc().collect();
        preserves_mapped_runs(glyphs, &actual_nfkc)
    }
}

fn dot(a: Point, b: Point) -> f32 {
    a.x * b.x + a.y * b.y
}

/// Joint quad over `glyphs` (preferring positive-advance glyphs so zero-advance combining marks'
/// fallback width never overhangs neighbours), projected into the run's text direction.
/// Returns `None` if the glyphs do not lie on a single line in one direction.
fn joint_quad(glyphs: &[RawGlyph], zero_advs: &[bool]) -> Option<Quad> {
    if glyphs.len() == 1 {
        return Some(glyphs[0].quad);
    }
    let d0 = glyphs[0].quad.direction();
    let raw_n = Point::new(-d0.y, d0.x);
    let bl_tl = Point::new(glyphs[0].quad.points[3].x - glyphs[0].quad.points[0].x, glyphs[0].quad.points[3].y - glyphs[0].quad.points[0].y);
    let n = if dot(bl_tl, raw_n) >= 0.0 { raw_n } else { Point::new(-raw_n.x, -raw_n.y) };

    let mut max_size = 0.0f32;
    let mut across_min = f32::INFINITY;
    let mut across_max = f32::NEG_INFINITY;
    for g in glyphs {
        if dot(g.quad.direction(), d0) < 0.98 {
            return None;
        }
        max_size = max_size.max(g.size);
        let bl = g.quad.points[3];
        let a = dot(bl, n);
        across_min = across_min.min(a);
        across_max = across_max.max(a);
    }
    let size = max_size.max(1.0);
    if across_max - across_min > 0.85 * size {
        return None;
    }

    let has_pos = zero_advs.iter().any(|&z| !z);
    let mut intervals: Vec<(f32, f32)> = Vec::with_capacity(glyphs.len());
    let (mut u_min, mut u_max) = (f32::INFINITY, f32::NEG_INFINITY);
    let (mut v_min, mut v_max) = (f32::INFINITY, f32::NEG_INFINITY);
    for (g, &z) in glyphs.iter().zip(zero_advs) {
        if has_pos && z {
            continue;
        }
        let (mut gu0, mut gu1) = (f32::INFINITY, f32::NEG_INFINITY);
        for p in g.quad.points {
            let u = dot(p, d0);
            let v = dot(p, n);
            gu0 = gu0.min(u);
            gu1 = gu1.max(u);
            u_min = u_min.min(u);
            u_max = u_max.max(u);
            v_min = v_min.min(v);
            v_max = v_max.max(v);
        }
        intervals.push((gu0, gu1));
    }
    if intervals.len() > 1 {
        intervals.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut cur_end = intervals[0].1;
        for &(a, b) in &intervals[1..] {
            if a - cur_end > 4.0 * size {
                return None;
            }
            cur_end = cur_end.max(b);
        }
    }
    if !u_min.is_finite() || !v_min.is_finite() {
        return Some(glyphs[0].quad);
    }
    let pt = |u: f32, v: f32| Point::new(d0.x * u + n.x * v, d0.y * u + n.y * v);
    Some(Quad { points: [pt(u_min, v_min), pt(u_max, v_min), pt(u_max, v_max), pt(u_min, v_max)] })
}

/// Whether two glyphs belong to the same visual cluster (same text direction and nearby origins;
/// tighter when comparing two zero-advance glyphs so distinct consecutive clusters in a
/// zero-advance font are never collapsed).
fn same_cluster_place(a: &RawGlyph, b: &RawGlyph, both_zero: bool) -> bool {
    let d = a.quad.direction();
    if dot(d, b.quad.direction()) < 0.98 {
        return false;
    }
    let n = Point::new(-d.y, d.x);
    let size = a.size.max(b.size).max(1.0);
    let diff = Point::new(a.quad.points[3].x - b.quad.points[3].x, a.quad.points[3].y - b.quad.points[3].y);
    let (max_u, max_v) = if both_zero { (0.25 * size, 0.5 * size) } else { (1.2 * size, 0.85 * size) };
    dot(diff, d).abs() <= max_u && dot(diff, n).abs() <= max_v
}

fn single_char(s: &str) -> Option<char> {
    s.chars().next().filter(|c| c.len_utf8() == s.len())
}

/// The combining mark of an accent TeX's fonts draw apart from its letter. Not ASCII's `^` and `~`,
/// which code sets as themselves.
fn combining(accent: char) -> Option<char> {
    Some(match accent {
        '`' => '\u{300}',
        '´' => '\u{301}',
        'ˆ' => '\u{302}',
        '˜' => '\u{303}',
        '¯' => '\u{304}',
        '˘' => '\u{306}',
        '˙' => '\u{307}',
        '¨' => '\u{308}',
        '˚' => '\u{30A}',
        '˝' => '\u{30B}',
        'ˇ' => '\u{30C}',
        '¸' => '\u{327}',
        '˛' => '\u{328}',
        _ => return None,
    })
}

fn quad_finite(q: &Quad) -> bool {
    q.points.iter().all(|p| p.x.is_finite() && p.y.is_finite())
}

/// Whether `b` is an overstrike / fake-bold twin of `a`: same text, visibility, direction and size,
/// placed within 0.1 em on both axes.
fn same_glyph_twin(a: &RawGlyph, b: &RawGlyph) -> bool {
    if a.text != b.text
        || a.invisible != b.invisible
        || a.covered != b.covered
        || !a.size.is_finite()
        || !b.size.is_finite()
        || a.size <= 0.0
        || (a.size - b.size).abs() >= 0.01 * a.size
        || !quad_finite(&a.quad)
        || !quad_finite(&b.quad)
    {
        return false;
    }
    let along = a.quad.direction();
    if dot(along, b.quad.direction()) < 0.98 {
        return false;
    }
    let across = Point::new(-along.y, along.x);
    let diff = Point::new(b.quad.points[3].x - a.quad.points[3].x, b.quad.points[3].y - a.quad.points[3].y);
    dot(diff, along).abs() < 0.1 * a.size && dot(diff, across).abs() < 0.1 * a.size
}

/// `letter` with `accent` drawn on it, as the one character they make ("¨" on "u" is "ü"), if they do.
/// TeX centres an accent on its letter (within 0.04 em in real files), 0.25 em up on a capital. One
/// standing alone is 0.36 em or more from the letters beside it, and one on two letters is half a
/// letter from each.
fn accented(accent: &RawGlyph, accent_zero: bool, letter: &RawGlyph, letter_zero: bool) -> Option<RawGlyph> {
    if letter_zero
        || accent.invisible != letter.invisible
        || accent.covered != letter.covered
        || !letter.size.is_finite()
        || !accent.size.is_finite()
        || letter.size <= 0.0
        || accent.size <= 0.0
        || letter.size.min(accent.size) < 0.85 * letter.size.max(accent.size)
        || !quad_finite(&letter.quad)
        || !quad_finite(&accent.quad)
    {
        return None;
    }
    let mark = combining(single_char(&accent.text)?)?;
    let raw_base = single_char(&letter.text)?;
    if combining(raw_base).is_some() {
        return None;
    }
    let base = match raw_base {
        'ı' => 'i',
        // The second is where the standard glyph list puts `dotlessj`.
        'ȷ' | '\u{F6BE}' => 'j',
        c => c,
    };
    let c = compose(base, mark)?;
    let [mut tl, mut tr, mut br, mut bl] = letter.quad.points;
    let [atl, _, end, start] = accent.quad.points;
    let along = letter.quad.direction();
    if dot(along, accent.quad.direction()) < 0.98 {
        return None;
    }
    let across = Point::new(-along.y, along.x);
    let letter_up = Point::new(tl.x - bl.x, tl.y - bl.y);
    // Unit ascent direction perpendicular to `along`, invariant to rotation, reflection and skew.
    let up = if dot(across, letter_up) >= 0.0 { across } else { Point::new(-across.x, -across.y) };
    if dot(up, letter_up) <= 0.0 || dot(up, Point::new(atl.x - start.x, atl.y - start.y)) <= 0.0 {
        return None;
    }
    // A zero-advance accent's fallback quad is 0.5 em wide while redaction locates it at `start`.
    let ac = if accent_zero { start } else { Point::new((start.x + end.x) / 2.0, (start.y + end.y) / 2.0) };
    let lm = Point::new((bl.x + br.x) / 2.0, (bl.y + br.y) / 2.0);
    let off = Point::new(ac.x - lm.x, ac.y - lm.y);
    let letter_width = (br.x - bl.x).hypot(br.y - bl.y);
    // Keep the accent's centre inside `[bl, br]` so redacting the merged quad always removes it.
    let max_along = (0.1 * letter.size).min(0.5 * letter_width);
    let rise = dot(off, up);
    // Cap downward extension below `TextPage`'s 0.45 em line-break tolerance so a lowered cedilla
    // or ogonek never splits its word onto a separate line.
    let top_ext = dot(atl, up) - dot(tl, up);
    let bot_ext = dot(bl, up) - dot(start, up);
    let on_it = dot(off, along).abs() < max_along
        && rise < 0.5 * letter.size
        && rise > -0.4 * letter.size
        && top_ext < 0.5 * letter.size
        && bot_ext < 0.4 * letter.size;
    if !on_it {
        return None;
    }
    // Expand vertically over a raised or lowered accent, but no wider than the letter: "´" is wider
    // than "ı", and its box would close the space after "así".
    if top_ext > 0.0 {
        for p in [&mut tl, &mut tr] {
            *p = Point::new(p.x + up.x * top_ext, p.y + up.y * top_ext);
        }
    }
    if bot_ext > 0.0 {
        for p in [&mut bl, &mut br] {
            *p = Point::new(p.x - up.x * bot_ext, p.y - up.y * bot_ext);
        }
    }
    Some(RawGlyph { text: c.to_string(), quad: Quad { points: [tl, tr, br, bl] }, ..letter.clone() })
}

/// Pair spacing accents drawn on adjacent base letters in a single O(N) pass, collapsing
/// overstrike / fake-bold twins on the paired glyphs so they do not survive beside the result.
fn join_accents(glyphs: &mut Vec<RawGlyph>, zero_advance: &[bool]) {
    let mut out: Vec<(RawGlyph, bool)> = Vec::with_capacity(glyphs.len());
    let mut merged_second: Option<RawGlyph> = None;
    for (idx, g) in std::mem::take(glyphs).into_iter().enumerate() {
        let gz = zero_advance.get(idx).copied().unwrap_or(false);
        if merged_second.as_ref().is_some_and(|m| same_glyph_twin(m, &g)) {
            continue;
        }
        merged_second = None;
        if let Some((last, _)) = out.last()
            && single_char(&last.text).and_then(combining).is_some()
            && same_glyph_twin(last, &g)
        {
            continue;
        }
        if let Some((last, last_z)) = out.last_mut() {
            if let Some(joined) = accented(&g, gz, last, *last_z) {
                let orig_last = last.clone();
                out.pop();
                while out.last().is_some_and(|(p, _)| same_glyph_twin(p, &orig_last)) {
                    out.pop();
                }
                out.push((joined, false));
                merged_second = Some(g);
                continue;
            }
            if let Some(joined) = accented(last, *last_z, &g, gz) {
                *last = joined;
                *last_z = false;
                merged_second = Some(g);
                while out.len() >= 2 {
                    let len = out.len();
                    let (prev, prev_z) = &out[len - 2];
                    let (cur, cur_z) = &out[len - 1];
                    let Some(double) = accented(prev, *prev_z, cur, *cur_z) else { break };
                    out.pop();
                    *out.last_mut().unwrap() = (double, false);
                }
                continue;
            }
        }
        out.push((g, gz));
    }
    *glyphs = out.into_iter().map(|(g, _)| g).collect();
}

fn has_combining_mark(s: &str) -> bool {
    s.nfd().any(|c| is_combining_mark(c) && !is_invisible_format(c))
}
struct Collect {
    /// Styled: glyphs' inked areas, the thread's (`RenderCache::glyph_areas`) while a page is read.
    areas: FxHashMap<u128, f64>,
    /// Styled: glyphs by the cells their boxes touch, and how much of each fills have painted over.
    cells: std::collections::HashMap<(i32, i32), Vec<usize>>,
    painted: Vec<f32>,
    /// Clips' boxes, each within the one before; transparency groups, whether each shows through.
    clips: Vec<KRect>,
    groups: Vec<bool>,
    /// The fill each glyph was last weighed against (fills counted), so once a fill.
    stamp: Vec<u32>,
    fills: u32,
    out: PageContent,
    /// Glyphs outside the clip, when they're asked for ([`hidden_glyphs`]).
    clipped: Option<Vec<RawGlyph>>,
    /// Whether each clipped glyph had a non-positive advance in the font (before fallback).
    clipped_zero_advance: Vec<bool>,
    /// Whether an accent was collected in `clipped`.
    clipped_accents: bool,
    calls: u64,
    /// Measure fonts and ink (`Backend::content_styled`).
    styled: bool,
    /// Active marked-content frames, innermost last (tracks `/MCID` and `/ActualText`).
    marked: Vec<Marked>,
    /// Whether each collected glyph had a non-positive advance in the font (before fallback).
    zero_advance: Vec<bool>,
    /// Whether each collected glyph came from an accepted `/ActualText` sequence.
    from_actual: Vec<bool>,
    /// Whether an accent was collected ([`combining`]); most pages have none to join to a letter.
    accents: bool,
    /// Start indices `(glyphs, clipped)` of the immediately preceding `DrawMode::Fill` run so the
    /// companion `DrawMode::Stroke` call emitted for `2 Tr` / `6 Tr` can be deduplicated in place.
    last_fill: Option<(usize, usize)>,
    /// Fonts read so far (styled): the font dictionary's identity, its `RawGlyph::font` key and
    /// weight. A page uses a handful, so a list.
    fonts: Vec<(u64, u32, u16)>,
    /// Font dictionaries' identities by where their bytes are (address, length): each hashed
    /// once, not for every run set in it.
    seen: Vec<((usize, usize), u64)>,
    /// Type 3 fonts' ems (`type3_em`), by where their dictionaries' bytes are.
    type3: Vec<((usize, usize), f64)>,
}

/// Rules kept per page at most (a map draws hundreds of thousands of strokes).
const MAX_RULES: usize = 20_000;

/// Words in font names that say how a font is set.
const BOLD_NAMES: [&str; 5] = ["bold", "black", "heavy", "semibold", "demi"];
const ITALIC_NAMES: [&str; 4] = ["italic", "oblique", "cmti", "cmsl"];
const MONO_NAMES: [&str; 9] = ["mono", "courier", "consol", "menlo", "code", "cmtt", "typewriter", "inconsolata", "lucidaconsole"];

/// `/BaseFont` without a subset prefix (six capitals and `+`).
fn base_name(dict: &Dict<'_>) -> String {
    let name = dict.get::<Name<'_>>(b"BaseFont").map(|n| n.as_str().to_string()).unwrap_or_default();
    match name.split_once('+') {
        Some((tag, rest)) if tag.len() == 6 && tag.chars().all(|c| c.is_ascii_uppercase()) => rest.to_string(),
        _ => name,
    }
}

/// The font's descriptor: its own, or its descendant's for a composite font.
fn descriptor<'a>(dict: &Dict<'a>) -> Option<Dict<'a>> {
    dict.get::<Dict<'_>>(b"FontDescriptor").or_else(|| dict.get::<Array<'_>>(b"DescendantFonts")?.iter::<Object<'_>>().next()?.into_dict()?.get::<Dict<'_>>(b"FontDescriptor"))
}

impl Collect {
    /// The run's font key and weight, reading its dictionary the first time the page uses it.
    fn font_of(&mut self, run: &GlyphRun<'_, '_>) -> (u32, u16) {
        let data = || {
            run.glyphs().iter().find_map(|g| match &**g {
                Glyph::Outline(o) => Some(o.font_data()),
                _ => None,
            })
            .flatten()
        };
        let Some(dict) = run.font_dict() else {
            // The fallback font: what its program says.
            return data()
                .map(|f| {
                    let name = f.postscript_name.unwrap_or_default().to_ascii_lowercase();
                    let bold = BOLD_NAMES.iter().any(|w| name.contains(w));
                    ((f.cache_key as u32).max(1), f.weight.unwrap_or(if bold { 700 } else { 400 }).max(if bold { 700 } else { 0 }).min(1000) as u16)
                })
                .unwrap_or((0, 0));
        };
        // Its object and its own bytes: a dictionary written inline in the page's resources has
        // the page's object number, as every other font written there does.
        let bytes = dict.data();
        let at = (bytes.as_ptr() as usize, bytes.len());
        let id = match self.seen.iter().find(|s| s.0 == at) {
            Some(&(_, id)) => id,
            None => {
                use std::hash::{Hash, Hasher};
                let mut h = rustc_hash::FxHasher::default();
                dict.obj_id().hash(&mut h);
                bytes.hash(&mut h);
                let id = h.finish();
                self.seen.push((at, id));
                id
            }
        };
        if let Some(&(_, key, weight)) = self.fonts.iter().find(|f| f.0 == id) {
            return (key, weight);
        }
        let name = base_name(dict);
        let lower = name.to_ascii_lowercase();
        let desc = descriptor(dict);
        let flags = desc.as_ref().and_then(|d| d.get::<u32>(b"Flags")).unwrap_or(0);
        let angle = desc.as_ref().and_then(|d| d.get::<f32>(b"ItalicAngle")).unwrap_or(0.0);
        let program = data();
        let bold = BOLD_NAMES.iter().any(|w| lower.contains(w) || program.as_ref().and_then(|f| f.postscript_name.as_ref()).is_some_and(|p| p.to_ascii_lowercase().contains(w)));
        // Fonts whose program says: its weight (400 when it doesn't, 700 when the name says
        // bold). A Type 1 font says nothing: 0, which leaves bold to the ink (the name's word is
        // in `FontInfo::bold`).
        let weight = match &program {
            Some(f) => f.weight.unwrap_or(if bold { 700 } else { 400 }).max(if bold { 700 } else { 0 }),
            None => 0,
        }
        .min(1000) as u16;
        let italic = flags & 64 != 0 || angle.abs() > 0.5 || program.as_ref().is_some_and(|f| f.is_italic) || ITALIC_NAMES.iter().any(|w| lower.contains(w)) || lower.ends_with("-it");
        let mono = flags & 1 != 0 || program.as_ref().is_some_and(|f| f.is_monospace) || MONO_NAMES.iter().any(|w| lower.contains(w));
        let key = ((id ^ (id >> 32)) as u32).max(1);
        self.fonts.push((id, key, weight));
        self.out.fonts.push(FontInfo { key, name, bold, italic, mono });
        (key, weight)
    }
}

/// A Type 3 font's em against the one glyph boxes are set in (1000 units of its glyph
/// transform): 1 for a font whose widths are an em's. A font whose glyph units are its text
/// space's (FontMatrix [1 0 0 -1] set at 0.12 points: pdf.js's issue14999_reduced.pdf) has
/// letters a hundred ems wide, and its characters' boxes were slivers, each word a line of its
/// own; its widths say how big its em is, a letter being about half of one, as Poppler guesses.
fn type3_em(dict: &Dict<'_>) -> f64 {
    // A glyph unit's length along the text: the matrix's first column, turned or not.
    let scale = dict.get::<[f64; 6]>(b"FontMatrix").map_or(0.001, |m| m[0].hypot(m[1]));
    let mut widths: Vec<f64> = dict.get::<Array<'_>>(b"Widths").map(|w| w.iter::<f64>().take(256).map(|w| w * scale).filter(|w| w.is_finite() && *w > 0.0).collect()).unwrap_or_default();
    if widths.is_empty() {
        return 1.0;
    }
    let mid = widths.len() / 2;
    let typical = *widths.select_nth_unstable_by(mid, f64::total_cmp).1;
    if (0.1..=3.0).contains(&typical) { 1.0 } else { (typical / 0.5).clamp(1e-3, 1e3) }
}

/// Straight horizontal and vertical strokes, and thin filled bars, of `path` drawn with `t`.
fn rules(path: &BezPath, t: Affine, mode: &DrawMode, out: &mut Vec<Rect>) {
    let els = path.elements();
    if out.len() >= MAX_RULES || els.len() > 4096 {
        return;
    }
    let [a, b, c, d, ..] = t.as_coeffs();
    let scale = (a * d - b * c).abs().sqrt();
    let stroke = match mode {
        DrawMode::Stroke(s) | DrawMode::FillAndStroke(_, s) => Some((s.line_width as f64 * scale).max(0.1)),
        _ => None,
    };
    let fill = matches!(mode, DrawMode::Fill(_) | DrawMode::FillAndStroke(..));
    let mut sub: Vec<kurbo::Point> = Vec::new();
    let flush = |sub: &mut Vec<kurbo::Point>, out: &mut Vec<Rect>| {
        let pts: Vec<kurbo::Point> = sub.drain(..).map(|p| t * p).collect();
        if pts.len() < 2 {
            return;
        }
        let axis = |p: kurbo::Point, q: kurbo::Point| (p.y - q.y).abs() < 0.3 || (p.x - q.x).abs() < 0.3;
        if let Some(w) = stroke {
            for s in pts.windows(2) {
                let (p, q) = (s[0], s[1]);
                if axis(p, q) && (p - q).hypot() >= 4.0 && out.len() < MAX_RULES {
                    let r = KRect::from_points(p, q).inflate(w / 2.0, w / 2.0);
                    out.push(Rect::new(r.x0 as f32, r.y0 as f32, r.x1 as f32, r.y1 as f32));
                }
            }
        }
        if fill && (4..=5).contains(&pts.len()) && pts.windows(2).all(|s| axis(s[0], s[1])) {
            let r = pts.iter().fold(KRect::from_points(pts[0], pts[0]), |r, p| r.union_pt(*p));
            let (thin, long) = (r.width().min(r.height()), r.width().max(r.height()));
            if thin <= 3.0 && long >= 4.0 && out.len() < MAX_RULES {
                out.push(Rect::new(r.x0 as f32, r.y0 as f32, r.x1 as f32, r.y1 as f32));
            }
        }
    };
    for el in els {
        match *el {
            PathEl::MoveTo(p) => {
                flush(&mut sub, out);
                sub.push(p);
            }
            PathEl::LineTo(p) => sub.push(p),
            PathEl::ClosePath => {
                if let (Some(f), Some(l)) = (sub.first().copied(), sub.last().copied())
                    && f != l
                {
                    sub.push(f);
                }
                flush(&mut sub, out);
            }
            // A curve: not a rule; what came before it still can be.
            PathEl::QuadTo(..) | PathEl::CurveTo(..) => {
                flush(&mut sub, out);
            }
        }
    }
    flush(&mut sub, out);
}

/// Device calls one page's text extraction may take (the heaviest real page makes ~41 k).
/// Past it, interpretation stops, as rendering does (`Guard`).
const MAX_TEXT_CALLS: u64 = 500_000;

impl Collect {
    /// The glyphs drawn so far that opaque fills after them paint over, four fifths of each at
    /// least: PLOS ONE's "Check for updates" badge (a gradient in hundreds of strips) over the
    /// placeholder text under it. Not a strike through text, a highlight's edge.
    fn cover(&mut self, path: &BezPath, props: &DrawProps<'_>, mode: &DrawMode) {
        if !matches!(mode, DrawMode::Fill(_)) || props.soft_mask.is_some() || !matches!(props.blend_mode, BlendMode::Normal) || self.out.glyphs.is_empty() || self.groups.iter().any(|&g| g) {
            return;
        }
        // A solid colour or a shading (the badge's grey gradient), opaque.
        let opaque = match &props.paint {
            Paint::Color(c) => c.to_rgba().components()[3] >= 1.0,
            Paint::Pattern(p) => matches!(&**p, hayro_interpret::pattern::Pattern::Shading(s) if s.opacity >= 1.0),
        };
        if !opaque {
            return;
        }
        let shape = props.transform * path.clone();
        // What the clip leaves of it: a page-sized fill clipped to a figure's box covers the box.
        let b = kurbo::Shape::bounding_box(&shape);
        let b = self.clips.last().map_or(b, |c| c.intersect(b));
        if b.width() <= 0.0 || b.height() <= 0.0 {
            return;
        }
        // A rectangle covers what its box does; another shape only glyphs wholly inside it.
        // Match a single-subpath axis-aligned quad whose four edges alternate horizontal and
        // vertical (including the closing edge back to p0), so open L-borders, trapezoids, and
        // multi-subpath borders go through `closed` and winding instead of covering their box.
        let els = shape.elements();
        let horiz = |p: kurbo::Point, q: kurbo::Point| (p.y - q.y).abs() < 0.3;
        let vert = |p: kurbo::Point, q: kurbo::Point| (p.x - q.x).abs() < 0.3;
        let corners = match els {
            [PathEl::MoveTo(p0), PathEl::LineTo(p1), PathEl::LineTo(p2), PathEl::LineTo(p3)]
            | [PathEl::MoveTo(p0), PathEl::LineTo(p1), PathEl::LineTo(p2), PathEl::LineTo(p3), PathEl::ClosePath] => Some([*p0, *p1, *p2, *p3]),
            [PathEl::MoveTo(p0), PathEl::LineTo(p1), PathEl::LineTo(p2), PathEl::LineTo(p3), PathEl::LineTo(p4)]
            | [PathEl::MoveTo(p0), PathEl::LineTo(p1), PathEl::LineTo(p2), PathEl::LineTo(p3), PathEl::LineTo(p4), PathEl::ClosePath]
                if horiz(*p4, *p0) && vert(*p4, *p0) =>
            {
                Some([*p0, *p1, *p2, *p3])
            }
            _ => None,
        };
        let rect = corners.is_some_and(|[p0, p1, p2, p3]| {
            (horiz(p0, p1) && vert(p1, p2) && horiz(p2, p3) && vert(p3, p0))
                || (vert(p0, p1) && horiz(p1, p2) && vert(p2, p3) && horiz(p3, p0))
        });
        // A map's water, a chart's area, its thousands of segments: not a badge over its text.
        if !rect && els.len() > 64 {
            return;
        }
        let shape = if rect { shape } else { closed(&shape) };
        let inside = |p| match (mode, kurbo::Shape::winding(&shape, p)) {
            (DrawMode::Fill(FillRule::EvenOdd), n) => n % 2 != 0,
            (_, n) => n != 0,
        };
        self.fills += 1;
        let cell = |v: f64| (v / COVER_CELL).floor() as i32;
        let (x0, y0, x1, y1) = (cell(b.x0), cell(b.y0), cell(b.x1), cell(b.y1));
        let mut cover_ids = |ids: &[usize]| {
            for &i in ids {
                if self.stamp[i] == self.fills || self.out.glyphs[i].covered {
                    continue;
                }
                self.stamp[i] = self.fills;
                let g = self.out.glyphs[i].quad.bbox();
                let gb = KRect::new(g.x0 as f64, g.y0 as f64, g.x1 as f64, g.y1 as f64);
                let area = gb.area().max(1e-6);
                let over = if rect {
                    b.intersect(gb).area()
                } else if b.contains(gb.origin()) && b.contains(kurbo::Point::new(gb.x1, gb.y1)) && inside(gb.center()) {
                    area
                } else {
                    0.0
                };
                if over > 0.0 {
                    self.painted[i] += over as f32;
                    if self.painted[i] as f64 >= 0.8 * area {
                        self.out.glyphs[i].covered = true;
                    }
                }
            }
        };
        let area = (i64::from(x1) - i64::from(x0) + 1) as u64;
        let area = area.saturating_mul((i64::from(y1) - i64::from(y0) + 1) as u64);
        // A fill may extend billions of points beyond the page. Visit at most the occupied
        // cells, not every point of an attacker-controlled bounding box.
        if area > self.cells.len() as u64 {
            for (&(cx, cy), ids) in &self.cells {
                if (x0..=x1).contains(&cx) && (y0..=y1).contains(&cy) {
                    cover_ids(ids);
                }
            }
        } else {
            for cx in x0..=x1 {
                for cy in y0..=y1 {
                    if let Some(ids) = self.cells.get(&(cx, cy)) {
                        cover_ids(ids);
                    }
                }
            }
        }
    }

    fn charge(&mut self) {
        self.charge_n(1);
    }

    fn charge_n(&mut self, n: u64) {
        self.calls = self.calls.saturating_add(n);
        if self.calls > MAX_TEXT_CALLS {
            std::panic::resume_unwind(Box::new(super::render::StopRender));
        }
    }

    fn add_cell(&mut self, index: usize, q: Quad) {
        let g = q.bbox();
        let cell = |v: f32| (v as f64 / COVER_CELL).floor() as i32;
        for cx in cell(g.x0)..=cell(g.x1).min(cell(g.x0).saturating_add(4)) {
            for cy in cell(g.y0)..=cell(g.y1).min(cell(g.y0).saturating_add(4)) {
                self.cells.entry((cx, cy)).or_default().push(index);
            }
        }
    }

    fn remove_cell(&mut self, index: usize, q: Quad) {
        let g = q.bbox();
        let cell = |v: f32| (v as f64 / COVER_CELL).floor() as i32;
        for cx in cell(g.x0)..=cell(g.x1).min(cell(g.x0).saturating_add(4)) {
            for cy in cell(g.y0)..=cell(g.y1).min(cell(g.y0).saturating_add(4)) {
                if let Some(ids) = self.cells.get_mut(&(cx, cy)) {
                    if ids.last() == Some(&index) {
                        ids.pop();
                    } else {
                        ids.retain(|&id| id != index);
                    }
                }
            }
        }
    }

    /// Resolve a completed `/ActualText` marked-content span over `actual.start..`.
    fn finish_actual_text(&mut self, actual: ActualText) {
        let start = actual.start;
        let end = self.out.glyphs.len();
        if start >= end {
            return;
        }
        // Charge proportional to span length so deeply nested `/ActualText` BDCs around a large
        // glyph run cannot bypass `MAX_TEXT_CALLS`.
        self.charge_n((end - start) as u64);
        let glyphs = &self.out.glyphs[start..end];
        let zero_advs = &self.zero_advance[start..end];
        let mut drawn = String::new();
        for g in glyphs {
            drawn.push_str(&g.text);
        }
        // When ToUnicode already matches `/ActualText` with no unmapped glyphs, no zero-advance
        // marks, and no complex-script clustering, keep the original per-glyph boxes intact
        // instead of collapsing proportional glyphs into a single equal-split quad. Complex
        // clusters with empty-ToUnicode companion glyphs (e.g. Typst Hindi `दा`) or zero-advance
        // marks (e.g. CoreText `सें`) still coalesce so their joint advance box stays whole.
        if drawn == actual.text
            && (glyphs.len() == 1
                || (!actual.text.chars().any(is_complex_char)
                    && !zero_advs.iter().any(|&z| z)
                    && !glyphs.iter().any(is_unmapped_glyph)))
        {
            if glyphs.len() == 1 {
                self.from_actual[start] = true;
            }
            return;
        }
        let Some(quad) = joint_quad(glyphs, zero_advs) else {
            return;
        };
        if !should_use_actual(&drawn, &actual.text, glyphs) {
            return;
        }
        let rep_offset = zero_advs.iter().position(|&z| !z).unwrap_or(0);
        let rep = &glyphs[rep_offset];
        let size = rep.size;
        let font = rep.font;
        let weight = glyphs.iter().map(|g| g.weight).max().unwrap_or(0);
        let ink = glyphs.iter().map(|g| g.ink).fold(0.0f32, f32::max);
        let invisible = glyphs.iter().all(|g| g.invisible);
        let has_pos = zero_advs.iter().any(|&z| !z);
        let covered = glyphs
            .iter()
            .zip(zero_advs)
            .filter(|&(_, &z)| !has_pos || !z)
            .all(|(g, _)| g.covered);
        let mcid = rep.mcid.or_else(|| glyphs.iter().find_map(|g| g.mcid));
        let all_zero = !has_pos;

        if self.styled {
            // Remove in reverse order so `remove_cell` hits its O(1) `pop()` fast path on every glyph.
            for i in (start..end).rev() {
                let old_q = self.out.glyphs[i].quad;
                self.remove_cell(i, old_q);
            }
            self.painted.truncate(start);
            self.stamp.truncate(start);
        }
        self.out.glyphs.truncate(start);
        self.zero_advance.truncate(start);
        self.from_actual.truncate(start);

        // `text::glyph_name` drops single glyphs whose text looks like an all-caps icon glyph name
        // (e.g. "SECRET" or "HTML"). Split such `/ActualText` words into per-character glyphs so
        // real text supplied via `/ActualText` is never mistaken for an icon glyph name.
        if crate::text::glyph_name(&actual.text) {
            let chars: Vec<char> = actual.text.chars().collect();
            let n = chars.len() as f32;
            let [tl, tr, br, bl] = quad.points;
            let lerp = |a: Point, b: Point, t: f32| Point::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t);
            for (i, ch) in chars.into_iter().enumerate() {
                let (t0, t1) = (i as f32 / n, (i + 1) as f32 / n);
                let q = Quad { points: [lerp(tl, tr, t0), lerp(tl, tr, t1), lerp(bl, br, t1), lerp(bl, br, t0)] };
                if self.styled {
                    self.add_cell(self.out.glyphs.len(), q);
                    self.painted.push(0.0);
                    self.stamp.push(0);
                }
                // Sequential characters of one word are never independent zero-advance mark pieces.
                self.zero_advance.push(false);
                self.from_actual.push(false);
                self.out.glyphs.push(RawGlyph { text: ch.to_string(), quad: q, size, invisible, covered, mcid, font, weight, ink });
            }
        } else {
            if self.styled {
                self.add_cell(start, quad);
                self.painted.push(0.0);
                self.stamp.push(0);
            }
            self.accents |= single_char(&actual.text).and_then(combining).is_some();
            self.zero_advance.push(all_zero);
            self.from_actual.push(true);
            self.out.glyphs.push(RawGlyph { text: actual.text, quad, size, invisible, covered, mcid, font, weight, ink });
        }
    }

    /// Drop zero-advance combining-mark pieces that repeat an adjacent cluster's full text (e.g.
    /// Typst drawing a combining mark in its own `/ActualText` span whose text repeats the
    /// neighbouring base glyph's cluster, as in Arabic `جدّتي`). Single O(N) pass over contiguous
    /// non-empty runs so repeated glyphs at one position cannot go quadratic.
    fn drop_duplicate_zero_advance_marks(&mut self) {
        let n = self.out.glyphs.len();
        if n < 2 || !self.zero_advance.iter().any(|&z| z) {
            return;
        }
        let mut drop = vec![false; n];
        let mut run: Vec<usize> = Vec::new();
        let mut run_key = String::new();
        let mut run_has_mark = false;

        let flush = |run: &mut Vec<usize>, run_has_mark: bool, glyphs: &[RawGlyph], zero_adv: &[bool], from_actual: &[bool], drop: &mut [bool]| {
            if run.len() < 2 || !run_has_mark {
                run.clear();
                return;
            }
            let pos_peer = run.iter().copied().find(|&idx| !zero_adv[idx]);
            if let Some(peer) = pos_peer {
                for &idx in run.iter() {
                    if zero_adv[idx]
                        && (from_actual[idx] || glyphs[idx].text.chars().count() > 1)
                        && same_cluster_place(&glyphs[idx], &glyphs[peer], false)
                    {
                        drop[idx] = true;
                    }
                }
            } else {
                // All glyphs in the run have zero advance: only drop subsequent copies that sit
                // right on top of the first kept glyph, so distinct clusters (e.g. "दादा" in a
                // zero-advance font) stay intact.
                let first = run[0];
                for &idx in &run[1..] {
                    if (from_actual[idx] || glyphs[idx].text.chars().count() > 1)
                        && same_cluster_place(&glyphs[idx], &glyphs[first], true)
                    {
                        drop[idx] = true;
                    }
                }
            }
            run.clear();
        };

        for i in 0..n {
            if self.out.glyphs[i].text.is_empty() {
                continue;
            }
            let same = if let Some(&first) = run.first() {
                let both_zero = self.zero_advance[first] && self.zero_advance[i];
                let place_ok = same_cluster_place(&self.out.glyphs[first], &self.out.glyphs[i], false)
                    || (!both_zero && same_cluster_place(&self.out.glyphs[i], &self.out.glyphs[first], false));
                if place_ok {
                    let t = &self.out.glyphs[i].text;
                    t == &run_key || t.nfkc().eq(run_key.chars())
                } else {
                    false
                }
            } else {
                false
            };
            if same {
                run.push(i);
            } else {
                flush(&mut run, run_has_mark, &self.out.glyphs, &self.zero_advance, &self.from_actual, &mut drop);
                run_key.clear();
                run_key.extend(self.out.glyphs[i].text.nfkc());
                run_has_mark = has_combining_mark(&run_key);
                run.push(i);
            }
        }
        flush(&mut run, run_has_mark, &self.out.glyphs, &self.zero_advance, &self.from_actual, &mut drop);

        if drop.iter().any(|&d| d) {
            let mut idx = 0;
            self.out.glyphs.retain(|_| {
                let keep = !drop[idx];
                idx += 1;
                keep
            });
            idx = 0;
            self.zero_advance.retain(|_| {
                let keep = !drop[idx];
                idx += 1;
                keep
            });
        }
    }
}

fn quad(t: Affine, x0: f64, y0: f64, x1: f64, y1: f64) -> Quad {
    // Glyph space is y-up; page space is y-down, which `t` already flips.
    let p = |x: f64, y: f64| {
        let q = t * kurbo::Point::new(x, y);
        Point::new(q.x as f32, q.y as f32)
    };
    Quad { points: [p(x0, y1), p(x1, y1), p(x1, y0), p(x0, y0)] }
}

/// A glyph set in a vertical CMap: an em wide across the column about its vertical origin
/// (`origin`, in glyph space), its advance down it, with the text running down the page and its
/// top to the right, as on a page turned a quarter clockwise, so a column's glyphs make one line
/// (#467). Set upright, each was a line of its own; about the glyph's own origin, half an em left
/// of its ink and 0.88 em below.
fn column_quad(t: Affine, origin: kurbo::Vec2, advance: f64) -> Quad {
    let p = |x: f64, y: f64| {
        let q = t * kurbo::Point::new(origin.x + x, origin.y + y);
        Point::new(q.x as f32, q.y as f32)
    };
    Quad { points: [p(500.0, 0.0), p(500.0, -advance), p(-500.0, -advance), p(-500.0, 0.0)] }
}

impl<'a> Device<'a> for Collect {
    fn text_only(&self) -> bool {
        // Unstyled extraction discards every path and paint (only the count and the clips
        // survive), so the interpreter may skip resolving and painting them; styled
        // extraction measures fonts, ink, rules and cover, and needs everything.
        !self.styled
    }
    fn draw_path(&mut self, path: &BezPath, props: DrawProps<'a>, mode: &DrawMode) {
        self.charge();
        self.last_fill = None;
        self.out.paths += 1;
        if self.styled {
            rules(path, props.transform, mode, &mut self.out.rules);
            self.cover(path, &props, mode);
        }
    }
    fn push_clip_path(&mut self, clip: &ClipPath) {
        self.last_fill = None;
        let b = kurbo::Shape::bounding_box(&clip.path);
        let inside = self.clips.last().map_or(b, |c| c.intersect(b));
        self.clips.push(inside);
    }
    fn push_transparency_group(&mut self, opacity: f32, mask: Option<SoftMask<'a>>, blend: BlendMode) {
        self.last_fill = None;
        self.groups.push(opacity < 1.0 || mask.is_some() || !matches!(blend, BlendMode::Normal));
    }
    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, mode: &DrawMode) {
        self.charge();
        let g_start = self.out.glyphs.len();
        let c_start = self.clipped.as_ref().map_or(0, Vec::len);
        let prev_fill = if matches!(mode, DrawMode::Stroke(_)) {
            self.last_fill.take()
        } else {
            self.last_fill = None;
            None
        };
        // Render mode 7 (clip-only) arrives as `DrawMode::Invisible`, but its outlines clip the
        // fill, shading or image drawn after `ET` so it is visible rather than hidden (mode 3).
        let clip_only = run.is_clip_only() && self.clipped.is_some();
        let invisible = matches!(mode, DrawMode::Invisible) && !clip_only;
        let vertical = run.writing_mode() == WritingMode::Vertical;
        let mcid = self.marked.iter().rev().find_map(|m| m.mcid);
        // The run's font: its dictionary's name and descriptor, and its program's weight.
        let (font, weight) = if self.styled { self.font_of(run) } else { (0, 0) };
        let em = match run.font_dict() {
            Some(dict) if run.glyphs().iter().any(|g| matches!(&**g, Glyph::Type3(_))) => {
                let bytes = dict.data();
                let at = (bytes.as_ptr() as usize, bytes.len());
                match self.type3.iter().find(|t| t.0 == at) {
                    Some(&(_, em)) => em,
                    None => {
                        let em = type3_em(dict);
                        self.type3.push((at, em));
                        em
                    }
                }
            }
            _ => 1.0,
        };
        for g in run.glyphs() {
            // A substitute's glyph is fitted to its width (condensed, or centred): its box is the
            // cell the PDF gives it, so it's taken from the transform without that fit.
            let fit = match &**g {
                Glyph::Outline(o) => o.fit(),
                Glyph::Type3(_) => Affine::IDENTITY,
            };
            let t = props.transform * g.transform() * if fit.determinant().abs() > 1e-9 { fit.inverse() } else { Affine::IDENTITY };
            // Down a column, the glyph's vertical advance: its width (none in a vertical font,
            // so half an em) left gaps between a column's Latin letters, read as word breaks.
            let column = match &**g {
                Glyph::Outline(o) if vertical => o.vertical_metrics(),
                _ => None,
            };
            let raw_advance = match &**g {
                Glyph::Outline(_) if vertical => column.map(|c| c.1),
                Glyph::Outline(o) => o.advance_width(),
                Glyph::Type3(t3) => t3.advance_width(),
            };
            let (text, is_accent) = match g.as_unicode() {
                Some(BfString::Char(c)) => (c.to_string(), combining(c).is_some()),
                Some(BfString::String(s)) => (s, false),
                None => (String::new(), false),
            };
            let zero_adv = raw_advance.is_some_and(|a| a.is_finite() && a <= 0.0);
            // A zero-advance or empty-outline soft hyphen is undrawn: keep a tiny positive advance
            // (0.001 em) so its quad keeps line direction and clip intersection without crossing
            // the 0.15 em drawn-hyphen threshold.
            let undrawn_shy = text == "\u{00AD}" && (zero_adv || matches!(&**g, Glyph::Outline(o) if o.outline().elements().is_empty()));
            let advance = if undrawn_shy {
                1.0
            } else {
                raw_advance
                    .filter(|a| a.is_finite() && *a > 0.0)
                    .unwrap_or(if vertical { 1000.0 } else { 500.0 }) as f64
            };
            let em = if matches!(&**g, Glyph::Type3(_)) { em } else { 1.0 };
            let q = if vertical { column_quad(t, column.map_or(kurbo::Vec2::new(500.0, 880.0), |c| c.0), advance) } else { quad(t, 0.0, DESCENT * em, advance, ASCENT * em) };
            // Form appearances can place text outside their /BBox. Such text is clipped
            // from the page, and must not escape a widget's text-export region.
            let clipped = self.clips.last().is_some_and(|clip| {
                let b = q.bbox();
                clip.intersect(KRect::new(b.x0 as f64, b.y0 as f64, b.x1 as f64, b.y1 as f64)).area() <= 0.0
            });
            if clipped && self.clipped.is_none() {
                continue;
            }
            let [a, b, c, d, ..] = t.as_coeffs();
            let size = ((a * d - b * c).abs().sqrt() * 1000.0 * em) as f32;
            if clipped && let Some(out) = &mut self.clipped {
                self.clipped_accents |= is_accent;
                self.clipped_zero_advance.push(zero_adv);
                out.push(RawGlyph { text, quad: q, size, invisible, ..Default::default() });
                continue;
            }
            self.accents |= is_accent;
            let ink = match &**g {
                Glyph::Outline(o) if self.styled && text.chars().next().is_some_and(|c| c.is_alphanumeric()) => {
                    let area = *self.areas.entry(o.identifier().cache_key()).or_insert_with(|| kurbo::Shape::area(&o.outline()).abs());
                    (area / (advance * 1000.0)) as f32
                }
                _ => 0.0,
            };
            if self.styled {
                if !clip_only {
                    self.add_cell(self.out.glyphs.len(), q);
                }
                self.painted.push(0.0);
                self.stamp.push(0);
            }
            self.zero_advance.push(zero_adv);
            self.from_actual.push(false);
            self.out.glyphs.push(RawGlyph { text, quad: q, size, invisible, covered: false, mcid, font, weight, ink });
        }
        if matches!(mode, DrawMode::Fill(_)) {
            self.last_fill = Some((g_start, c_start));
        } else if let Some((pg0, pc0)) = prev_fill {
            let same_run = |slice: &[RawGlyph], a0: usize, a1: usize| {
                let b1 = slice.len();
                a1 - a0 == b1 - a1
                    && slice[a0..a1]
                        .iter()
                        .zip(&slice[a1..b1])
                        .all(|(x, y)| x.text == y.text && x.quad == y.quad && x.invisible == y.invisible && x.mcid == y.mcid)
            };
            let clipped_same = self.clipped.as_ref().is_none_or(|c| same_run(c, pc0, c_start));
            if same_run(&self.out.glyphs, pg0, g_start) && clipped_same {
                if self.styled {
                    for i in (g_start..self.out.glyphs.len()).rev() {
                        let old_q = self.out.glyphs[i].quad;
                        self.remove_cell(i, old_q);
                    }
                    self.painted.truncate(g_start);
                    self.stamp.truncate(g_start);
                }
                self.out.glyphs.truncate(g_start);
                self.zero_advance.truncate(g_start);
                self.from_actual.truncate(g_start);
                if let Some(c) = &mut self.clipped {
                    c.truncate(c_start);
                    self.clipped_zero_advance.truncate(c_start);
                }
            }
        }
    }
    fn begin_marked_content(&mut self, _tag: &[u8], properties: Option<&hayro_interpret::hayro_syntax::object::Dict<'_>>) {
        self.charge();
        self.last_fill = None;
        let mcid = properties.and_then(|p| p.get::<i32>(b"MCID"));
        let actual = properties
            .and_then(|p| p.get::<PdfString<'_>>(b"ActualText"))
            .and_then(|s| decode_actual_text(s.as_bytes()))
            .map(|text| ActualText { text, start: self.out.glyphs.len() });
        self.marked.push(Marked { mcid, actual });
    }
    fn end_marked_content(&mut self) {
        self.last_fill = None;
        if let Some(frame) = self.marked.pop()
            && let Some(actual) = frame.actual
        {
            self.finish_actual_text(actual);
        }
    }
    fn abort_marked_content(&mut self) {
        self.last_fill = None;
        self.marked.pop();
    }
    fn draw_image(&mut self, image: Image<'a, '_>, props: ImageDrawProps<'a>) {
        self.charge();
        self.last_fill = None;
        // The transform maps the image's pixel grid.
        let (w, h) = (image.width() as f64, image.height() as f64);
        let q = quad(props.transform, 0.0, 0.0, w, h);
        if let Some(mcid) = self.marked.iter().rev().find_map(|m| m.mcid) {
            self.out.image_mcids.push((mcid, q));
        }
        self.out.images.push(q);
    }
    fn pop_clip(&mut self) {
        self.last_fill = None;
        self.clips.pop();
    }
    fn pop_transparency_group(&mut self) {
        self.last_fill = None;
        self.groups.pop();
    }
}

pub(crate) fn content(b: &HayroBackend, index: usize) -> PageContent {
    let mut c = collect_raw(b, index, false, false, b.current_visibility());
    if c.accents {
        join_accents(&mut c.out.glyphs, &c.zero_advance);
    }
    c.out
}

pub(crate) fn content_styled(b: &HayroBackend, index: usize) -> PageContent {
    let mut c = collect_raw(b, index, true, false, b.current_visibility());
    if c.accents {
        join_accents(&mut c.out.glyphs, &c.zero_advance);
    }
    c.out
}

pub(crate) fn hidden_glyphs(b: &HayroBackend, index: usize) -> Vec<(HiddenBy, Vec<RawGlyph>)> {
    let mut c = collect_raw(b, index, true, true, b.current_visibility());
    // An OCMD (`/P /AllOff`, `/VE [/Not ..]`) can hide content even without `/OCProperties` in the
    // catalog, so check `hid_oc` from the first pass as well as `has_ocgs()`.
    let check_layers = b.has_ocgs() || c.hid_oc;
    // Snapshot pre-merge glyph placements before pairing accents so an OFF-layer accent drawn over
    // a visible base letter is reported by itself under `HiddenBy::Layer` rather than pulling the
    // visible letter into the layer diff.
    let pass1_raw: FxHashSet<(String, [u32; 4])> = if check_layers {
        c.out.glyphs.iter().chain(&c.clipped).map(place).collect()
    } else {
        FxHashSet::default()
    };
    if c.accents {
        join_accents(&mut c.out.glyphs, &c.zero_advance);
    }
    if c.clipped_accents {
        join_accents(&mut c.clipped, &c.clipped_zero_advance);
    }
    let (unseen, shown): (Vec<_>, Vec<_>) = c.out.glyphs.into_iter().partition(|g| g.covered || g.invisible);
    let (covered, invisible) = unseen.into_iter().partition(|g| g.covered);
    // Text also shown at the same place hides nothing (a shadow, a redrawn cell). Both reads place
    // a glyph alike, so what only the one with every layer holds is a layer's.
    let mut known: FxHashSet<(String, [u32; 4])> = shown.iter().map(place).collect();
    let mut hidden = vec![(HiddenBy::Clip, c.clipped), (HiddenBy::Fill, covered), (HiddenBy::RenderMode, invisible)];
    if check_layers {
        let all = collect_raw(b, index, false, true, OcgVisibility::everything());
        let filter_layer = |glyphs: Vec<RawGlyph>, zeros: Vec<bool>, has_accents: bool| {
            let (mut lg, lz): (Vec<RawGlyph>, Vec<bool>) = glyphs
                .into_iter()
                .zip(zeros)
                .filter(|(g, _)| !pass1_raw.contains(&place(g)))
                .unzip();
            if has_accents {
                join_accents(&mut lg, &lz);
            }
            lg
        };
        let layer_glyphs = filter_layer(all.out.glyphs, all.zero_advance, all.accents);
        let layer_clipped = filter_layer(all.clipped, all.clipped_zero_advance, all.clipped_accents);
        hidden.push((HiddenBy::Layer, layer_glyphs.into_iter().chain(layer_clipped).collect()));
    }
    for (_, glyphs) in &mut hidden {
        glyphs.retain(|g| known.insert(place(g)));
    }
    hidden
}

/// A glyph's text and box, exactly.
fn place(g: &RawGlyph) -> (String, [u32; 4]) {
    let b = g.quad.bbox();
    (g.text.clone(), [b.x0, b.y0, b.x1, b.y1].map(f32::to_bits))
}

struct Collected {
    out: PageContent,
    zero_advance: Vec<bool>,
    accents: bool,
    clipped: Vec<RawGlyph>,
    clipped_zero_advance: Vec<bool>,
    clipped_accents: bool,
    hid_oc: bool,
}

fn collect_raw(b: &HayroBackend, index: usize, styled: bool, keep_clipped: bool, visibility: Arc<OcgVisibility>) -> Collected {
    let mut dev = Collect {
        areas: Default::default(),
        cells: Default::default(),
        painted: Vec::new(),
        clips: Vec::new(),
        groups: Vec::new(),
        stamp: Vec::new(),
        fills: 0,
        out: PageContent::default(),
        clipped: keep_clipped.then(Vec::new),
        clipped_zero_advance: Vec::new(),
        clipped_accents: false,
        calls: 0,
        styled,
        marked: Vec::new(),
        zero_advance: Vec::new(),
        from_actual: Vec::new(),
        accents: false,
        last_fill: None,
        fonts: Vec::new(),
        seen: Vec::new(),
        type3: Vec::new(),
    };
    // The thread's render cache holds the document's parsed fonts: a fresh cache per page spent
    // 37% of extraction parsing them again. A stop at the call cap keeps what was collected.
    let mut hid_oc = false;
    super::raster::guarded(b, || {
        super::raster::with_cache(b, |pdf, cache| {
            let Some(page) = pdf.pages().get(index) else { return };
            // A detached copy: the shared page would keep its decoded content stream for good,
            // so a pass over every page would hold all of them.
            let page = &page.detached();
            // Fonts this page shares with the last stay; the rest go (`raster::page`).
            cache.interpreter_cache.age_fonts();
            let (w, h) = page.render_dimensions();
            if dev.clipped.is_some() {
                // The page's edge clips too, and the interpreter doesn't say so.
                dev.clips.push(KRect::new(0.0, 0.0, w as f64, h as f64));
            }
            // The document's layer state, so text hidden now isn't extracted.
            let mut settings = b.settings.clone();
            settings.ocg_visibility = Some(visibility);
            let mut ctx = Context::new(
                page.initial_transform(true).to_kurbo(),
                KRect::new(0.0, 0.0, w as f64, h as f64),
                &cache.interpreter_cache,
                page.xref(),
                settings,
            );
            dev.areas = cache.glyph_areas.take();
            interpret_page(page, &mut ctx, &mut dev);
            hid_oc = ctx.hid_optional_content();
            cache.glyph_areas.replace(std::mem::take(&mut dev.areas));
        })
    });
    dev.drop_duplicate_zero_advance_marks();
    Collected {
        out: dev.out,
        zero_advance: dev.zero_advance,
        accents: dev.accents,
        clipped: dev.clipped.unwrap_or_default(),
        clipped_zero_advance: dev.clipped_zero_advance,
        clipped_accents: dev.clipped_accents,
        hid_oc,
    }
}
