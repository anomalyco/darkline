//! Find text: case-, diacritic- and whitespace-insensitive by default, across line breaks and
//! hyphenation, with whole-word and regular-expression modes.
//!
//! Every page is searched as one normalised string (its *search text*): whitespace collapsed to
//! single spaces, lines joined by a space (none between CJK or Southeast Asian / Tibetan
//! characters, none between them and adjacent quotes/dashes/ellipses, none after a word-joining
//! hyphen), each character expanded to its compatibility decomposition (NFKD: ligatures,
//! full-width forms, precomposed accents become base letter plus mark; Hangul stays composed),
//! curly quotes and dash variants folded to ASCII, then lower-cased. The same steps turn a query
//! into a needle, so a match is a plain substring match. Case-sensitive search compares the
//! characters before lower-casing (kept as a short list of exceptions); diacritic-insensitive
//! search drops combining marks from both sides.
//!
//! `TextPage::find` is the direct, per-page search; `Document::find` searches a whole document
//! through the text index (`text_index.rs`). Both use this module's normalisation and matching,
//! so they find the same hits.

use crate::error::{Error, ErrorKind, Result};
use crate::geom::Rect;
use crate::text::{TextPage, is_cjk};
use memchr::memmem;
use std::sync::Arc;
use unicode_normalization::char::{decompose_compatible, is_combining_mark};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SearchOptions {
    pub case_sensitive: bool,
    pub whole_word: bool,
    /// Match letters regardless of accents and other combining marks ("cafe" finds "café").
    pub ignore_diacritics: bool,
    /// The query is a regular expression (`regex` crate syntax) over the page's search text.
    pub regex: bool,
}

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct SearchHit {
    pub page: usize,
    /// Caret range of the match on the page.
    pub start: usize,
    pub end: usize,
    /// Highlight rectangles in page space, one per line.
    pub rects: Vec<Rect>,
}

/// A concise single-line context snippet around a search match, with the match's UTF-8 byte
/// span inside `text`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchSnippet {
    pub text: String,
    /// UTF-8 byte range of the matched text inside `text`.
    pub highlight: std::ops::Range<usize>,
}

/// A match as a byte range of the page's search text. Compact (8 bytes) so a search can keep
/// many; `Document::resolve_matches` turns it into caret positions and rectangles.
const MATCH_LEADING_HYPHEN: u8 = 1;
const MATCH_TRAILING_HYPHEN: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TextMatch {
    pub start: u32,
    pub end: u32,
    pub(crate) flags: u8,
}

// ---- Normalisation ----

/// Hangul syllables stay composed: decomposing them would triple Korean text for no gain
/// (queries typed with an IME are composed too).
fn is_hangul_syllable(c: char) -> bool {
    matches!(c as u32, 0xAC00..=0xD7A3)
}

/// The search form of one character, before lower-casing: zero or more characters.
#[inline]
pub(crate) fn expand(c: char, mut out: impl FnMut(char)) {
    if c.is_ascii() {
        out(c);
        return;
    }
    match c {
        // Invisible: soft hyphen, zero-width spaces and joiners, word joiner, BOM.
        '\u{00AD}' | '\u{200B}'..='\u{200F}' | '\u{2060}' | '\u{FEFF}' => {}
        '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' | '\u{2032}' | '\u{02BC}' => out('\''),
        '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{201F}' | '\u{2033}' => out('"'),
        '\u{2010}'..='\u{2015}' | '\u{2212}' => out('-'),
        _ if is_hangul_syllable(c) => out(c),
        _ => decompose_compatible(c, out),
    }
}

/// Lower-case one character when it maps to exactly one character (simple case folding);
/// final sigma folds to sigma.
#[inline]
pub(crate) fn fold(c: char) -> char {
    if c.is_ascii() {
        return c.to_ascii_lowercase();
    }
    if c == 'ς' {
        return 'σ';
    }
    let mut l = c.to_lowercase();
    match (l.next(), l.next()) {
        (Some(x), None) => x,
        _ => c,
    }
}

/// A short text (an outline title) in search form, for matching it as the document search does:
/// case- and diacritic-insensitive, whitespace runs as one space. Appends to `out`, and for each
/// byte appended the byte offset in `s` of the character it came from to `from` (to highlight a
/// match in `s`). Allocates nothing when the buffers have room.
pub fn fold_text(s: &str, out: &mut String, from: &mut Vec<u32>) {
    let mut space = false;
    for (i, c) in s.char_indices() {
        if c.is_whitespace() {
            space = !out.is_empty();
            continue;
        }
        if space {
            out.push(' ');
            from.push(i as u32);
            space = false;
        }
        expand(c, |e| {
            if !is_combining_mark(e) {
                let f = fold(e);
                out.push(f);
                from.extend(std::iter::repeat_n(i as u32, f.len_utf8()));
            }
        });
    }
}

/// Arabic combining diacritics (harakat / tashkeel, superscript alef, Quranic marks),
/// excluding U+0653..=U+0655 (maddah/hamza above/below) so NFKD of distinct letters
/// (`أ`, `إ`, `آ`, `ؤ`, `ئ`) stays distinct unless `ignore_diacritics` is enabled.
/// Every code point in these ranges is a Unicode nonspacing combining mark (`Mn`).
#[inline]
fn is_arabic_diacritic(c: char) -> bool {
    matches!(
        c as u32,
        0x0610..=0x061A
            | 0x064B..=0x0652
            | 0x0656..=0x065F
            | 0x0670
            | 0x06D6..=0x06DC
            | 0x06DF..=0x06E4
            | 0x06E7..=0x06E8
            | 0x06EA..=0x06ED
    )
}

/// Whether a combining mark is ignored during matching: all combining marks when
/// `ignore_diacritics` is set, and Arabic harakat when `strip_arabic` is set (always true
/// for literal queries, and true for regexes that do not explicitly reference Arabic marks).
#[inline]
fn is_ignored_mark(c: char, ignore_diacritics: bool, strip_arabic: bool) -> bool {
    if ignore_diacritics {
        is_combining_mark(c)
    } else {
        strip_arabic && is_arabic_diacritic(c)
    }
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || is_combining_mark(c)
}

fn is_non_shy_invisible(c: char) -> bool {
    matches!(c, '\u{200B}'..='\u{200F}' | '\u{2060}' | '\u{FEFF}')
}

fn is_invisible(c: char) -> bool {
    c == '\u{00AD}' || is_non_shy_invisible(c)
}

fn is_hyphen(c: char) -> bool {
    matches!(c, '-' | '\u{00AD}' | '\u{2010}' | '\u{2011}')
}

/// Scripts written without inter-word spaces: CJK (including full-width forms), Thai, Lao,
/// Tibetan, Myanmar (Burmese), and Khmer.
fn is_spaceless(c: char) -> bool {
    is_cjk(c)
        || matches!(
            c as u32,
            0x0E00..=0x0EFF
                | 0x0F00..=0x0FFF
                | 0x1000..=0x109F
                | 0x1780..=0x17FF
                | 0x19E0..=0x19FF
                | 0xA9E0..=0xA9FF
                | 0xAA60..=0xAA7F
                | 0x116D0..=0x116FF
        )
}

/// Korean Hangul (syllables and jamo): words are spaced, but lines can break mid-word.
fn is_hangul(c: char) -> bool {
    matches!(c as u32, 0x1100..=0x11FF | 0x3130..=0x318F | 0xA960..=0xA97F | 0xAC00..=0xD7A3 | 0xD7B0..=0xD7FF)
}

/// Scripts next to which spaces are optional in literal, non-whole-word search.
fn is_cjk_like(c: char) -> bool {
    is_spaceless(c) || is_hangul(c)
}

/// Quotes, dashes and ellipses that commonly sit at a CJK line edge without a space.
fn is_cjk_join_punct(c: char) -> bool {
    matches!(c, '"' | '\'' | '\u{2018}'..='\u{201F}' | '\u{2013}'..='\u{2015}' | '\u{2026}')
}

/// Drop runs of spaces adjacent to CJK, Hangul, or Southeast Asian / Tibetan characters.
fn strip_cjk_spaces(chars: Vec<char>) -> Vec<char> {
    let mut out = Vec::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == ' ' {
            let start = i;
            while i < chars.len() && chars[i] == ' ' {
                i += 1;
            }
            let prev_cjk = out.last().is_some_and(|&p| is_cjk_like(p));
            let next_cjk = chars.get(i).is_some_and(|&n| is_cjk_like(n));
            if !prev_cjk && !next_cjk {
                out.extend_from_slice(&chars[start..i]);
            }
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

/// Walk a page's search text: `emit(c, caret, dropped_hyphen)` gets each character (expanded,
/// not yet lower-cased), the caret index of the page character it came from, and the caret index
/// of a dropped line-break hyphen right before it (if any).
pub(crate) fn walk_page(tp: &TextPage, mut emit: impl FnMut(char, usize, Option<usize>)) {
    let chars = &tp.chars;
    let mut any = false;
    // A space waiting to be emitted (collapsed whitespace, a line join) and its caret.
    let mut space: Option<usize> = None;
    // Raw page character of the last emitted non-whitespace glyph (kept before compatibility
    // decomposition so full-width punctuation like U+FF0C stays CJK).
    let mut last = ' ';
    let mut join = false;
    let mut pending_hyphen: Option<usize> = None;
    // Monotonic lookahead cursor to the next line carrying a visible character (O(L) total).
    let mut next_vis_line = 0usize;
    let mut next_vis_char: Option<char> = None;
    for (li, line) in tp.lines.iter().enumerate() {
        let r = line.chars.clone();
        if r.is_empty() {
            continue;
        }
        // Where the line's text ends, without trailing whitespace or non-SHY invisibles.
        let mut end = r.end;
        while end > r.start && (chars[end - 1].c.is_whitespace() || is_non_shy_invisible(chars[end - 1].c)) {
            end -= 1;
        }
        // Skip lines with no visible characters so they never reset `join` or `pending_hyphen`.
        let Some(first) = chars[r.start..end].iter().map(|c| c.c).find(|&c| !c.is_whitespace() && !is_invisible(c)) else {
            continue;
        };
        let mut start = r.start;
        if join {
            while start < end && (chars[start].c.is_whitespace() || is_invisible(chars[start].c)) {
                start += 1;
            }
        }
        let mut drop_hyphen_caret: Option<usize> = None;
        let mut next_join = false;
        if end > start && is_hyphen(chars[end - 1].c) {
            // OCR marks its lines; for the PDF's own text, a hyphen right after a letter with a
            // lower-case letter starting the next line may split a word or a hyphenated compound.
            // A soft hyphen always drops. A kept hyphen right after an alphanumeric followed by an
            // alphanumeric (e.g. GPT-/4, 64-/bit) stays and joins without a space.
            let prev_base = chars[start..end - 1]
                .iter()
                .rev()
                .map(|c| c.c)
                .find(|&c| !is_combining_mark(c) && !is_invisible(c));
            let before_alpha = prev_base.is_some_and(char::is_alphabetic);
            let before_alnum = prev_base.is_some_and(char::is_alphanumeric);
            let soft = chars[end - 1].c == '\u{00AD}';
            let next_first = if !line.hyphenated && !soft && before_alnum {
                if next_vis_line <= li {
                    next_vis_char = None;
                    next_vis_line = li + 1;
                    while next_vis_line < tp.lines.len() {
                        if let Some(c) = chars[tp.lines[next_vis_line].chars.clone()]
                            .iter()
                            .map(|c| c.c)
                            .find(|&c| !c.is_whitespace() && !is_invisible(c))
                        {
                            next_vis_char = Some(c);
                            break;
                        }
                        next_vis_line += 1;
                    }
                }
                next_vis_char
            } else {
                None
            };
            let drop_hyphen = line.hyphenated || soft || (before_alpha && next_first.is_some_and(char::is_lowercase));
            if drop_hyphen {
                end -= 1;
                drop_hyphen_caret = Some(end);
                next_join = true;
            } else if before_alnum && next_first.is_some_and(char::is_alphanumeric) {
                next_join = true;
            }
        }
        if any && !join {
            // Lines join with a space, except between spaceless-script characters (or between one
            // and adjacent quotes, dashes, or ellipses).
            let spaceless_join = (is_spaceless(last) && (is_spaceless(first) || is_cjk_join_punct(first)))
                || (is_cjk_join_punct(last) && is_spaceless(first));
            if !spaceless_join {
                space.get_or_insert(r.start);
            }
        }
        join = next_join;
        let mut line_emitted = false;
        for (i, ch) in chars.iter().enumerate().take(end).skip(start) {
            let mut ch_emitted = false;
            expand(ch.c, |e| {
                if e.is_whitespace() {
                    if any {
                        space.get_or_insert(i);
                    }
                } else {
                    if let Some(s) = space.take() {
                        emit(' ', s, None);
                    }
                    let dh = pending_hyphen.take();
                    emit(e, i, dh);
                    ch_emitted = true;
                    line_emitted = true;
                    any = true;
                }
            });
            if ch_emitted {
                last = ch.c;
            }
        }
        if let Some(hc) = drop_hyphen_caret
            && line_emitted
        {
            pending_hyphen = Some(hc);
        }
    }
}

/// A query's search form: expanded characters, whitespace collapsed and trimmed.
fn query_chars(q: &str) -> Vec<char> {
    let mut v = Vec::with_capacity(q.len());
    let mut space = false;
    for c in q.chars() {
        expand(c, |e| {
            if e.is_whitespace() {
                space = !v.is_empty();
            } else {
                if space {
                    v.push(' ');
                    space = false;
                }
                v.push(e);
            }
        });
    }
    v
}

// ---- A page's search text, compactly ----

/// A page's search text: lower-cased UTF-8, plus the characters whose case differs (for
/// case-sensitive search). About one byte per character for Latin text.
#[derive(Clone, Debug, Default)]
pub(crate) struct PageText {
    pub text: Box<str>,
    /// Varints: `delta << 1 | 1` for an ASCII capital (the original is the folded letter
    /// upper-cased), `delta << 1` followed by the original character otherwise. `delta` is the
    /// byte offset in `text` from the previous exception.
    pub case: Box<[u8]>,
    /// Varint-delta-encoded byte offsets in `text` where a line-break hyphen was dropped.
    pub hyphens: Box<[u8]>,
    /// The text has combining marks (diacritic-insensitive search needs a filtered view).
    pub marks: bool,
    /// The text has Arabic combining diacritics (harakat; filtered even when `ignore_diacritics` is false).
    pub arabic_marks: bool,
    /// The text has a space adjacent to CJK, Hangul, or Southeast Asian / Tibetan text.
    pub cjk_spaces: bool,
}

fn put_varint(out: &mut Vec<u8>, mut v: u32) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn get_varint(b: &[u8], i: &mut usize) -> u32 {
    let mut v = 0u32;
    let mut shift = 0;
    while let Some(&x) = b.get(*i) {
        *i += 1;
        v |= ((x & 0x7F) as u32) << shift;
        if x < 0x80 {
            break;
        }
        shift += 7;
    }
    v
}

impl PageText {
    pub fn build(tp: &TextPage) -> PageText {
        let mut text = String::with_capacity(tp.chars.len() + tp.lines.len());
        let mut case = Vec::new();
        let mut hyphens = Vec::new();
        let mut prev = 0u32;
        let mut prev_hyphen = 0u32;
        let mut marks = false;
        let mut arabic_marks = false;
        let mut cjk_spaces = false;
        let mut prev_char: Option<char> = None;
        let mut prev_non_mark: Option<char> = None;
        walk_page(tp, |c, _, dropped_hyphen| {
            if dropped_hyphen.is_some() {
                let at = text.len() as u32;
                put_varint(&mut hyphens, at - prev_hyphen);
                prev_hyphen = at;
            }
            let f = fold(c);
            if f != c {
                let at = text.len() as u32;
                let delta = at - prev;
                prev = at;
                if c.is_ascii_uppercase() {
                    put_varint(&mut case, delta << 1 | 1);
                } else {
                    put_varint(&mut case, delta << 1);
                    put_varint(&mut case, c as u32);
                }
            }
            let is_mark = !f.is_ascii() && is_combining_mark(f);
            marks |= is_mark;
            arabic_marks |= is_mark && is_arabic_diacritic(f);
            if f == ' ' {
                if prev_char.is_some_and(is_cjk_like) || prev_non_mark.is_some_and(is_cjk_like) {
                    cjk_spaces = true;
                }
            } else if prev_non_mark == Some(' ') && is_cjk_like(f) {
                cjk_spaces = true;
            }
            prev_char = Some(f);
            if !is_mark {
                prev_non_mark = Some(f);
            }
            text.push(f);
        });
        PageText {
            text: text.into_boxed_str(),
            case: case.into_boxed_slice(),
            hyphens: hyphens.into_boxed_slice(),
            marks,
            arabic_marks,
            cjk_spaces,
        }
    }

    /// Heap bytes held.
    pub fn bytes(&self) -> usize {
        self.text.len() + self.case.len() + self.hyphens.len()
    }

    /// The case exceptions as (byte offset, original character), sorted.
    fn exceptions(&self) -> Vec<(u32, char)> {
        let mut out = Vec::new();
        let (mut i, mut at) = (0, 0u32);
        while i < self.case.len() {
            let v = get_varint(&self.case, &mut i);
            at += v >> 1;
            let c = if v & 1 == 1 {
                self.text[at as usize..].chars().next().map_or(' ', |c| c.to_ascii_uppercase())
            } else {
                char::from_u32(get_varint(&self.case, &mut i)).unwrap_or(' ')
            };
            out.push((at, c));
        }
        out
    }

    /// Decode dropped line-break hyphen byte offsets (sorted, strictly increasing) into `out`.
    fn fill_hyphens(&self, out: &mut Vec<u32>) {
        out.clear();
        let (mut i, mut at) = (0, 0u32);
        while i < self.hyphens.len() {
            at += get_varint(&self.hyphens, &mut i);
            out.push(at);
        }
    }
}

/// The character before lower-casing at byte offset `at` of the search text.
fn original_at(exc: &[(u32, char)], at: u32, folded: char) -> char {
    match exc.binary_search_by_key(&at, |e| e.0) {
        Ok(i) => exc[i].1,
        Err(_) => folded,
    }
}

// ---- Compiled queries ----

#[allow(clippy::large_enum_variant)]
enum Kind {
    Literal {
        finder: memmem::Finder<'static>,
        /// The needle before lower-casing (for case-sensitive checks).
        original: Vec<char>,
        len: usize,
        /// Lower-casing changes the needle.
        cased: bool,
        /// Contains at least one '-' and at least one non-'-' character (may match across a
        /// dropped line-break hyphen).
        has_hyphen: bool,
    },
    Regex(regex::Regex),
    /// Candidates, each checked (`patterns.rs`).
    Pattern(crate::patterns::Pattern, regex::Regex),
}

struct QueryInner {
    text: String,
    opts: SearchOptions,
    /// Strip Arabic combining diacritics from page text during matching (always true for
    /// literal queries; for regexes when `!opts.ignore_diacritics`, disabled if the pattern
    /// itself explicitly contains an Arabic diacritic).
    strip_arabic: bool,
    /// The lower-cased needle (literal queries), for refinement checks.
    needle: String,
    original: String,
    kind: Kind,
}

/// A compiled query. Cheap to clone and share between threads.
#[derive(Clone)]
pub struct Query(Arc<QueryInner>);

impl std::fmt::Debug for Query {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Query({:?}, {:?})", self.0.text, self.0.opts)
    }
}

impl Query {
    /// Compile `text`. Fails with `invalid_argument` for an empty query or a bad regular
    /// expression.
    pub fn new(text: &str, opts: SearchOptions) -> Result<Query> {
        let strip_arabic = if opts.regex && !opts.ignore_diacritics {
            let mut has_arabic_mark = false;
            for c in text.chars() {
                expand(c, |e| has_arabic_mark |= is_arabic_diacritic(e));
            }
            !has_arabic_mark
        } else {
            true
        };
        let keep = |c: &char| !is_ignored_mark(*c, opts.ignore_diacritics, strip_arabic);
        let (needle, original, kind) = if opts.regex {
            // Decompose the pattern's own characters the way the text is.
            let mut pat = String::with_capacity(text.len());
            for c in text.chars() {
                expand(c, |e| {
                    if keep(&e) {
                        pat.push(e)
                    }
                });
            }
            let re = regex::RegexBuilder::new(&pat)
                .case_insensitive(!opts.case_sensitive)
                .size_limit(32 << 20)
                .build()
                .map_err(|e| Error::new(ErrorKind::InvalidArgument, format!("invalid regular expression: {e}")))?;
            (String::new(), pat, Kind::Regex(re))
        } else {
            let mut original: Vec<char> = query_chars(text).into_iter().filter(keep).collect();
            if !opts.whole_word {
                original = strip_cjk_spaces(original);
            }
            let needle: String = original.iter().map(|c| fold(*c)).collect();
            let finder = memmem::Finder::new(needle.as_bytes()).into_owned();
            let len = needle.len();
            let cased = original.iter().copied().ne(needle.chars());
            let has_hyphen = needle.as_bytes().contains(&b'-') && needle.bytes().any(|b| b != b'-');
            (needle, original.iter().collect::<String>(), Kind::Literal { finder, original, len, cased, has_hyphen })
        };
        if (opts.regex && text.is_empty()) || (!opts.regex && needle.is_empty()) {
            return Err(Error::new(ErrorKind::InvalidArgument, "the query is empty"));
        }
        Ok(Query(Arc::new(QueryInner { text: text.to_string(), opts, strip_arabic, needle, original, kind })))
    }

    /// A query for a kind of text (email addresses, card numbers...), each match checked.
    pub fn pattern(p: crate::patterns::Pattern) -> Query {
        // The patterns are constants, and compile.
        let re = regex::RegexBuilder::new(&p.regex()).case_insensitive(true).build().expect("a pattern's regular expression");
        let opts = SearchOptions::default();
        Query(Arc::new(QueryInner { text: format!("pattern:{}", p.name()), opts, strip_arabic: true, needle: String::new(), original: String::new(), kind: Kind::Pattern(p, re) }))
    }

    pub fn text(&self) -> &str {
        &self.0.text
    }
    pub fn options(&self) -> SearchOptions {
        self.0.opts
    }

    /// All matches of `self` in plain `text`, as UTF-8 byte ranges, using the same
    /// normalisation and [`SearchOptions`] as [`TextPage::find_query`].
    pub fn find_in_str(&self, text: &str) -> Vec<std::ops::Range<usize>> {
        if text.is_empty() {
            return Vec::new();
        }
        let zero = Rect { x0: 0.0, y0: 0.0, x1: 0.0, y1: 0.0 };
        let quad = crate::geom::Quad::from_rect(zero);
        let mut offsets = Vec::with_capacity(text.len() + 1);
        let mut chars = Vec::with_capacity(text.len());
        for (at, c) in text.char_indices() {
            offsets.push(at);
            chars.push(crate::text::TextChar { c, quad, size: 0.0, synthetic: false, style: 0 });
        }
        offsets.push(text.len());
        let len = chars.len();
        let tp = TextPage {
            page: 0,
            size: crate::geom::Size::default(),
            chars,
            words: Vec::new(),
            lines: vec![crate::text::TextLine { chars: 0..len, words: 0..0, bbox: zero, rtl: false, hyphenated: false, ocr: false }],
            source: crate::text::TextSource::Document,
            styles: Vec::new(),
        };
        let pt = PageText::build(&tp);
        let mut scratch = Scratch::default();
        let mut found = Vec::new();
        self.find_in(&pt, &mut scratch, &mut found, usize::MAX);
        if found.is_empty() {
            return Vec::new();
        }
        caret_ranges(&tp, &found).into_iter().filter(|&(a, b)| a < b && b <= len).map(|(a, b)| offsets[a]..offsets[b]).collect()
    }

    /// Whether every page with a match of `self` also has a match of `prev`, so a search for
    /// `self` only needs the pages where `prev` matched: the same options, both literal, and the
    /// needle contains the previous one (as a prefix ending at a word boundary for whole-word
    /// search).
    pub fn narrows(&self, prev: &Query) -> bool {
        let (a, b) = (&self.0, &prev.0);
        if a.opts != b.opts || a.opts.regex || !matches!((&a.kind, &b.kind), (Kind::Literal { .. }, Kind::Literal { .. })) {
            return false;
        }
        let (new, old) = if a.opts.case_sensitive { (&a.original, &b.original) } else { (&a.needle, &b.needle) };
        // A query of only hyphens cannot match a zero-width dropped line-break hyphen, whereas a
        // longer query containing it can.
        if old.bytes().all(|c| c == b'-') {
            return false;
        }
        if a.opts.whole_word {
            // Across a dropped line-break hyphen, `self-attention` can match as a whole word even
            // though `self` alone did not.
            new.starts_with(old.as_str()) && new[old.len()..].chars().next().is_none_or(|c| !is_word(c) && c != '-')
        } else {
            // When diacritics matter, `old` does not match if a combining mark immediately follows
            // it (even across a dropped hyphen), whereas `new` including the mark does.
            new.match_indices(old.as_str()).any(|(i, _)| {
                a.opts.ignore_diacritics
                    || new[i + old.len()..]
                        .chars()
                        .find(|&c| c != '-')
                        .is_none_or(|c| !is_combining_mark(c))
            })
        }
    }

    /// Find matches in a page's search text: pushes up to `limit` of them to `out` and returns
    /// how many there are in all.
    pub(crate) fn find_in(&self, page: &PageText, scratch: &mut Scratch, out: &mut Vec<TextMatch>, limit: usize) -> usize {
        let q = &*self.0;
        let opts = q.opts;
        let full: &str = &page.text;
        // The text searched: the page's, a view without marks or CJK-adjacent spaces, or for
        // case-sensitive regular expressions the original case; `map` and `end_map` take view
        // start/end byte offsets back to the page text.
        let filter = (opts.ignore_diacritics && page.marks) || (q.strip_arabic && page.arabic_marks);
        let strip_spaces = !opts.whole_word && !opts.regex && matches!(q.kind, Kind::Literal { .. }) && page.cjk_spaces;
        let need_exc = opts.case_sensitive && !page.case.is_empty();
        // A page with no case exceptions has no capitals: a needle with one can't match it.
        if opts.case_sensitive && !need_exc && matches!(q.kind, Kind::Literal { cased: true, .. }) {
            return 0;
        }
        let regex_view = matches!(q.kind, Kind::Regex(_)) && need_exc;
        // Decoded when first needed: a literal search reads them only to check a candidate
        // (case-sensitive "zzzzqq" over the PDF spec's indexed pages: 0.47 -> 0.16 ms).
        let exc = std::cell::LazyCell::new(|| page.exceptions());
        let mapped = filter || strip_spaces || regex_view;
        if mapped {
            scratch.view.clear();
            scratch.map.clear();
            scratch.end_map.clear();
            scratch.end_map.push(0);
            let mut prev: Option<char> = None;
            // Buffer a run of consecutive spaces (which can occur when `filter` drops combining
            // marks between spaces) so the whole run is dropped iff adjacent to `is_cjk_like`,
            // matching `strip_cjk_spaces`.
            let mut pending_spaces: Vec<(usize, usize)> = Vec::new();
            let flush_spaces = |pending: &mut Vec<(usize, usize)>,
                                prev_cjk: bool,
                                next_cjk: bool,
                                view: &mut String,
                                map: &mut Vec<u32>,
                                end_map: &mut Vec<u32>| {
                if !pending.is_empty() {
                    if !prev_cjk && !next_cjk {
                        for &(sb, seb) in pending.iter() {
                            map.push(sb as u32);
                            end_map.push(seb as u32);
                            view.push(' ');
                        }
                    }
                    pending.clear();
                }
            };
            for (b, c) in full.char_indices() {
                if filter && is_ignored_mark(c, opts.ignore_diacritics, q.strip_arabic) {
                    continue;
                }
                // End in `full`: past any combining marks filtered off `c`, but not past a
                // skipped space (so a hit does not highlight a trailing space).
                let mut end_b = b + c.len_utf8();
                if filter {
                    while let Some(m) = full[end_b..].chars().next() {
                        if is_ignored_mark(m, opts.ignore_diacritics, q.strip_arabic) {
                            end_b += m.len_utf8();
                        } else {
                            break;
                        }
                    }
                }
                if strip_spaces && c == ' ' {
                    pending_spaces.push((b, end_b));
                    continue;
                }
                flush_spaces(
                    &mut pending_spaces,
                    prev.is_some_and(is_cjk_like),
                    is_cjk_like(c),
                    &mut scratch.view,
                    &mut scratch.map,
                    &mut scratch.end_map,
                );
                let out_c = if regex_view { original_at(&exc, b as u32, c) } else { c };
                for _ in 0..out_c.len_utf8() {
                    scratch.map.push(b as u32);
                    scratch.end_map.push(end_b as u32);
                }
                scratch.view.push(out_c);
                prev = Some(c);
            }
            flush_spaces(
                &mut pending_spaces,
                prev.is_some_and(is_cjk_like),
                false,
                &mut scratch.view,
                &mut scratch.map,
                &mut scratch.end_map,
            );
            scratch.map.push(full.len() as u32);
        }
        let hay: &str = if mapped { &scratch.view } else { full };
        let map = &scratch.map;
        let end_map = &scratch.end_map;
        let back_start = |i: usize| -> u32 { if mapped { map[i] } else { i as u32 } };
        let back_end = |i: usize| -> u32 { if mapped { end_map[i] } else { i as u32 } };
        let hb = hay.as_bytes();
        // Boundary rules: whole words, and no match ending inside a letter's marks (checked in
        // `full` so a stripped space before a standalone mark never rejects the preceding letter).
        let ok_start = |s: usize| -> bool {
            !opts.whole_word || !hay[..s].chars().next_back().is_some_and(is_word)
        };
        let ok_end = |e: usize| -> bool {
            if !opts.ignore_diacritics
                && full[back_end(e) as usize..]
                    .chars()
                    .next()
                    .is_some_and(|c| is_combining_mark(c) && !(q.strip_arabic && is_arabic_diacritic(c)))
            {
                return false;
            }
            if opts.whole_word && hay[e..].chars().next().is_some_and(is_word) {
                return false;
            }
            true
        };
        let ok_bounds = |s: usize, e: usize| -> bool { ok_start(s) && ok_end(e) };
        let mut count = 0;
        let mut push = |s: usize, e: usize, flags: u8| {
            if count < limit {
                out.push(TextMatch { start: back_start(s), end: back_end(e), flags });
            }
            count += 1;
        };
        match &q.kind {
            Kind::Literal { finder, original, len, has_hyphen, .. } => {
                let case_matches = |s: usize, e: usize, orig: &[char]| -> bool {
                    !need_exc
                        || hay[s..e]
                            .char_indices()
                            .zip(orig)
                            .all(|((b, c), o)| original_at(&exc, back_start(s + b), c) == *o)
                };
                if *has_hyphen && !page.hyphens.is_empty() {
                    // Split needle into non-'-' segments separated by hyphen run lengths, plus
                    // leading and trailing hyphen counts. Removing literal '-' from `hay` lets
                    // one SIMD `memmem` pass find all candidate alignments (literal and
                    // dropped-hyphen alike) in reading order without backtracking.
                    let needle = &q.needle;
                    let nb = needle.as_bytes();
                    let leading = nb.iter().take_while(|&&b| b == b'-').count();
                    let trailing = nb.iter().rev().take_while(|&&b| b == b'-').count();
                    let inner = &needle[leading..needle.len() - trailing];
                    let mut flat_needle = String::with_capacity(inner.len());
                    // (flat_start, flat_end, orig_start, orig_end) per non-empty segment.
                    let mut segs: Vec<(usize, usize, usize, usize)> = Vec::new();
                    let mut gaps: Vec<usize> = Vec::new();
                    let mut ni = 0usize;
                    let mut oi = leading;
                    while ni < inner.len() {
                        let seg_start_b = ni;
                        let seg_orig_s = oi;
                        for ch in inner[ni..].chars() {
                            if ch == '-' {
                                break;
                            }
                            ni += ch.len_utf8();
                            oi += 1;
                        }
                        let fs = flat_needle.len();
                        flat_needle.push_str(&inner[seg_start_b..ni]);
                        segs.push((fs, flat_needle.len(), seg_orig_s, oi));
                        if ni < inner.len() {
                            let dash_start = ni;
                            while ni < inner.len() && inner.as_bytes()[ni] == b'-' {
                                ni += 1;
                                oi += 1;
                            }
                            gaps.push(ni - dash_start);
                        }
                    }
                    let sum_gaps: usize = gaps.iter().sum();
                    let max_gap: usize = gaps.iter().copied().max().unwrap_or(0);
                    let flat_len = flat_needle.len();

                    // A match holds every segment as it is in `hay`, so skip the dash-free view of
                    // a page without the longest ("self-test" over the PDF spec: 2.4 -> 0.24 ms).
                    let longest = segs.iter().map(|&(fs, fe, ..)| &flat_needle.as_bytes()[fs..fe]).max_by_key(|s| s.len());
                    if longest.is_some_and(|s| memmem::find(hb, s).is_none()) {
                        return 0;
                    }

                    // Build dash-free view of `hay` and O(1) prefix counts.
                    scratch.flat_hay.clear();
                    scratch.flat_to_hay.clear();
                    for (i, &b) in hb.iter().enumerate() {
                        if b != b'-' {
                            scratch.flat_hay.push(b);
                            scratch.flat_to_hay.push(i as u32);
                        }
                    }
                    let flat_hay = &scratch.flat_hay;
                    let flat_to_hay = &scratch.flat_to_hay;
                    if flat_hay.len() < flat_len {
                        return 0;
                    }
                    page.fill_hyphens(&mut scratch.raw_hyphens);
                    scratch.dh_prefix.clear();
                    scratch.dh_prefix.resize(hb.len() + 2, 0);
                    for &h in &scratch.raw_hyphens {
                        let hv = if mapped { map.partition_point(|&m| m < h) } else { h as usize };
                        scratch.dh_prefix[hv + 1] = 1;
                    }
                    for i in 1..scratch.dh_prefix.len() {
                        scratch.dh_prefix[i] += scratch.dh_prefix[i - 1];
                    }
                    let dh_prefix = &scratch.dh_prefix;
                    let dh_in = |a: usize, b: usize| -> usize {
                        if a > b { 0 } else { (dh_prefix[b + 1] - dh_prefix[a]) as usize }
                    };

                    scratch.dashes_before.clear();
                    scratch.dashes_before.resize(hb.len() + 1, 0);
                    for (i, &b) in hb.iter().enumerate() {
                        scratch.dashes_before[i + 1] = if b == b'-' { scratch.dashes_before[i] + 1 } else { 0 };
                    }
                    scratch.dashes_after.clear();
                    scratch.dashes_after.resize(hb.len() + 1, 0);
                    for (i, &b) in hb.iter().enumerate().rev() {
                        scratch.dashes_after[i] = if b == b'-' { scratch.dashes_after[i + 1] + 1 } else { 0 };
                    }
                    let dashes_before = &scratch.dashes_before;
                    let dashes_after = &scratch.dashes_after;

                    scratch.eff_prefix.clear();
                    if sum_gaps > 0 {
                        scratch.eff_prefix.resize(flat_hay.len(), 0);
                        for j in 1..flat_hay.len() {
                            let prev_end = flat_to_hay[j - 1] as usize + 1;
                            let cur_start = flat_to_hay[j] as usize;
                            let a = cur_start - prev_end;
                            let cap = (a + dh_in(prev_end, cur_start)).min(max_gap) as u32;
                            scratch.eff_prefix[j] = scratch.eff_prefix[j - 1] + cap;
                        }
                    }
                    let eff_prefix = &scratch.eff_prefix;

                    let flat_finder = memmem::Finder::new(flat_needle.as_bytes());
                    // SAFETY: `flat_hay` is `hay` with only ASCII '-' (0x2D) bytes removed.
                    let flat_str = std::str::from_utf8(flat_hay).unwrap_or("");
                    let mut pos_flat = 0usize;
                    let mut prev_e = 0usize;
                    let mut prev_trailing_dh = false;
                    while pos_flat + flat_len <= flat_hay.len() {
                        let Some(rel) = flat_finder.find(&flat_hay[pos_flat..]) else { break };
                        let s_flat = pos_flat + rel;
                        let e_flat = s_flat + flat_len;
                        let s0 = flat_to_hay[s_flat] as usize;
                        if s0 < prev_e {
                            pos_flat = flat_to_hay.partition_point(|&x| (x as usize) < prev_e);
                            continue;
                        }
                        let e0 = flat_to_hay[e_flat - 1] as usize + 1;
                        let next_flat = s_flat + flat_str[s_flat..].chars().next().map_or(1, char::len_utf8);

                        if sum_gaps > 0 {
                            let lit_inside = (e0 - s0) - flat_len;
                            if lit_inside > sum_gaps || (eff_prefix[e_flat - 1] - eff_prefix[s_flat]) < sum_gaps as u32 {
                                pos_flat = next_flat;
                                continue;
                            }
                        }

                        // Verify every internal segment (no literal '-' inside, matching case)
                        // and every internal hyphen gap.
                        let mut segs_ok = true;
                        for (idx, &(fs, fe, os, oe)) in segs.iter().enumerate() {
                            let hs = flat_to_hay[s_flat + fs] as usize;
                            let he = flat_to_hay[s_flat + fe - 1] as usize + 1;
                            if he - hs != fe - fs || !case_matches(hs, he, &original[os..oe]) {
                                segs_ok = false;
                                break;
                            }
                            if let Some(&need_gap) = gaps.get(idx) {
                                let next_hs = flat_to_hay[s_flat + fe] as usize;
                                let a = next_hs - he;
                                if a > need_gap || a + dh_in(he, next_hs) < need_gap {
                                    segs_ok = false;
                                    break;
                                }
                            }
                        }
                        if !segs_ok {
                            pos_flat = next_flat;
                            continue;
                        }

                        // Resolve leading hyphens (largest valid `a_l` gives leftmost `s`).
                        let min_dh = if prev_trailing_dh { prev_e + 1 } else { prev_e };
                        let start_pick = if leading == 0 {
                            ok_start(s0).then_some((s0, false))
                        } else {
                            let max_a = leading.min(dashes_before[s0] as usize).min(s0 - prev_e);
                            let try_a = |a: usize| -> Option<(usize, bool)> {
                                let s = s0 - a;
                                let avail = a + dh_in(s.max(min_dh), s0);
                                if avail >= leading && ok_start(s) {
                                    let without_s = a + dh_in((s + 1).max(min_dh), s0);
                                    Some((s, s >= min_dh && without_s < leading))
                                } else {
                                    None
                                }
                            };
                            try_a(max_a).or_else(|| (max_a > 0).then(|| try_a(max_a - 1)).flatten())
                        };
                        let Some((s, leading_dh)) = start_pick else {
                            pos_flat = next_flat;
                            continue;
                        };

                        // Resolve trailing hyphens (largest valid `a_r` gives longest `e`).
                        let end_pick = if trailing == 0 {
                            ok_end(e0).then_some((e0, false))
                        } else {
                            let max_a = trailing.min(dashes_after[e0] as usize);
                            let try_a = |a: usize| -> Option<(usize, bool)> {
                                let e = e0 + a;
                                if a + dh_in(e0, e) >= trailing && ok_end(e) {
                                    let without_e = if a == 0 { 0 } else { a + dh_in(e0, e - 1) };
                                    Some((e, without_e < trailing))
                                } else {
                                    None
                                }
                            };
                            try_a(max_a).or_else(|| (max_a > 0).then(|| try_a(max_a - 1)).flatten())
                        };
                        let Some((e, trailing_dh)) = end_pick else {
                            pos_flat = next_flat;
                            continue;
                        };

                        let flags = (if leading_dh { MATCH_LEADING_HYPHEN } else { 0 })
                            | (if trailing_dh { MATCH_TRAILING_HYPHEN } else { 0 });
                        push(s, e, flags);
                        prev_e = e;
                        prev_trailing_dh = trailing_dh;
                        pos_flat = flat_to_hay.partition_point(|&x| (x as usize) < e);
                    }
                    return count;
                }
                let mut pos = 0;
                while pos + len <= hb.len() {
                    let Some(i) = finder.find(&hb[pos..]) else { break };
                    let s = pos + i;
                    let e = s + len;
                    if case_matches(s, e, original) && ok_bounds(s, e) {
                        push(s, e, 0);
                        pos = e;
                    } else {
                        pos = s + hay[s..].chars().next().map_or(1, char::len_utf8);
                    }
                }
            }
            Kind::Regex(re) => {
                for m in re.find_iter(hay) {
                    if m.start() < m.end() && ok_bounds(m.start(), m.end()) {
                        push(m.start(), m.end(), 0);
                    }
                }
            }
            Kind::Pattern(p, re) => {
                // A candidate that isn't one may hide one starting later in it: looked for again
                // from its next character.
                let mut at = 0;
                while let Some(m) = re.find_at(hay, at) {
                    let s = m.start();
                    let around = |e: usize| {
                        let (mut b, mut a) = (hay[..s].chars().rev(), hay[e..].chars());
                        let (b1, b0) = (b.next(), b.next());
                        ([b0, b1], [a.next(), a.next()])
                    };
                    match p.check(m.as_str()) {
                        Some(n) if n > 0 && { let (b, a) = around(s + n); p.bounded(b, a) } => {
                            push(s, s + n, 0);
                            at = s + n;
                        }
                        _ => at = s + hay[s..].chars().next().map_or(1, char::len_utf8),
                    }
                }
            }
        }
        count
    }
}

/// Per-thread buffers for `Query::find_in`.
#[derive(Default)]
pub(crate) struct Scratch {
    view: String,
    map: Vec<u32>,
    end_map: Vec<u32>,
    raw_hyphens: Vec<u32>,
    flat_hay: Vec<u8>,
    flat_to_hay: Vec<u32>,
    dh_prefix: Vec<u32>,
    dashes_before: Vec<u32>,
    dashes_after: Vec<u32>,
    eff_prefix: Vec<u32>,
}

/// Caret ranges for matches in `tp`'s search text.
pub(crate) fn caret_ranges(tp: &TextPage, matches: &[TextMatch]) -> Vec<(usize, usize)> {
    if matches.is_empty() {
        return Vec::new();
    }
    // (byte offset in the search text, caret) per character, plus dropped line-break hyphens.
    let mut at: Vec<(u32, u32)> = Vec::with_capacity(tp.chars.len() + 8);
    let mut dh_carets: Vec<(u32, u32)> = Vec::new();
    let mut len = 0u32;
    walk_page(tp, |c, caret, dropped_hyphen| {
        if let Some(hc) = dropped_hyphen {
            dh_carets.push((len, hc as u32));
        }
        at.push((len, caret as u32));
        len += fold(c).len_utf8() as u32;
    });
    let index_of = |b: u32| match at.binary_search_by_key(&b, |x| x.0) {
        Ok(i) => i,
        Err(i) => i.saturating_sub(1),
    };
    matches
        .iter()
        .filter(|m| !at.is_empty() && m.start < len && m.start < m.end)
        .map(|m| {
            let mut a = at[index_of(m.start)].1 as usize;
            let mut b = at[index_of(m.end.min(len) - 1)].1 as usize + 1;
            if m.flags & MATCH_LEADING_HYPHEN != 0 {
                let idx = dh_carets.partition_point(|&(off, _)| off <= m.start);
                if idx > 0 {
                    a = a.min(dh_carets[idx - 1].1 as usize);
                }
            }
            if m.flags & MATCH_TRAILING_HYPHEN != 0 {
                let idx = dh_carets.partition_point(|&(off, _)| off <= m.end);
                if idx > 0 {
                    b = b.max(dh_carets[idx - 1].1 as usize + 1);
                }
            }
            (a, b.max(a + 1))
        })
        .collect()
}

/// Collapse runs of whitespace (including newlines and tabs) into one ASCII space, keeping a
/// leading or trailing space when the input had whitespace there.
fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_ws = false;
    for c in s.chars() {
        if c.is_whitespace() {
            if !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else {
            out.push(c);
            in_ws = false;
        }
    }
    out
}

impl TextPage {
    /// All matches of `query` on this page, in reading order (nothing for an empty query or a
    /// bad regular expression). To search a whole document use `Document::find`.
    pub fn find(&self, query: &str, opts: SearchOptions) -> Vec<SearchHit> {
        let Ok(q) = Query::new(query, opts) else { return Vec::new() };
        self.find_query(&q)
    }

    /// `TextPage::find` with a compiled query.
    pub fn find_query(&self, q: &Query) -> Vec<SearchHit> {
        let pt = PageText::build(self);
        let mut m = Vec::new();
        q.find_in(&pt, &mut Scratch::default(), &mut m, usize::MAX);
        self.hits_for(&m)
    }

    /// Hits with caret ranges and rectangles for matches in this page's search text.
    pub fn hits_for(&self, matches: &[TextMatch]) -> Vec<SearchHit> {
        caret_ranges(self, matches)
            .into_iter()
            .map(|(start, end)| SearchHit { page: self.page, start, end, rects: self.range_rects(start..end) })
            .collect()
    }

    /// A concise single-line snippet around the caret `range`, with `context` characters on
    /// each side and the match's UTF-8 byte span inside the snippet text.
    pub fn snippet(&self, range: std::ops::Range<usize>, context: usize) -> SearchSnippet {
        let len = self.chars.len();
        let start = range.start.min(len);
        let end = range.end.min(len).max(start);
        let before_start = start.saturating_sub(context);
        let after_end = end.saturating_add(context).min(len);

        let mut raw_before = self.text_range(before_start..start);
        let mut raw_match = self.text_range(start..end);
        let mut raw_after = self.text_range(end..after_end);
        let line_of = |idx: usize| self.lines.partition_point(|l| l.chars.end <= idx);
        if before_start < start && start < len {
            let l0 = line_of(start - 1);
            let l1 = line_of(start);
            if l0 != l1
                && let Some(prev) = self.lines.get(l0)
            {
                if prev.hyphenated && raw_before.ends_with('-') {
                    raw_before.pop();
                } else if !(is_cjk(self.chars[start - 1].c) && is_cjk(self.chars[start].c)) {
                    raw_before.push(' ');
                }
            }
        }
        if start < end && end < after_end {
            let l0 = line_of(end - 1);
            let l1 = line_of(end);
            if l0 != l1
                && let Some(prev) = self.lines.get(l0)
            {
                if prev.hyphenated && raw_match.ends_with('-') {
                    raw_match.pop();
                } else if !(is_cjk(self.chars[end - 1].c) && is_cjk(self.chars[end].c)) {
                    raw_after.insert(0, ' ');
                }
            }
        }

        let collapsed_before = collapse_ws(&raw_before);
        let before_trailing_ws = collapsed_before.ends_with(' ');
        let mut before = collapsed_before.trim_start().to_string();
        if before_start > 0 {
            if before.is_empty() {
                before.push('…');
                if before_trailing_ws {
                    before.push(' ');
                }
            } else {
                let mut space_at = None;
                for (n, (i, c)) in before.char_indices().enumerate() {
                    if n >= 12 {
                        break;
                    }
                    if c == ' ' {
                        space_at = Some(i);
                        break;
                    }
                }
                if let Some(i) = space_at {
                    let rest = &before[i + 1..];
                    if !rest.is_empty() {
                        before = rest.to_string();
                    }
                }
                before.insert(0, '…');
            }
        }

        let mut matched = collapse_ws(&raw_match);
        if matched.chars().count() > 120 {
            let cut = matched.char_indices().nth(119).map_or(matched.len(), |(i, _)| i);
            matched.truncate(cut);
            matched.push('…');
        }

        let collapsed_after = collapse_ws(&raw_after);
        let after_starts_ws = collapsed_after.starts_with(' ');
        let mut after = collapsed_after.trim_end().to_string();
        if after_end < len {
            let total = after.chars().count();
            let window = total.saturating_sub(12);
            let mut cut = None;
            for (n, (i, c)) in after.char_indices().enumerate() {
                if n >= window && c == ' ' && i > 0 {
                    cut = Some(i);
                }
            }
            if let Some(i) = cut {
                after.truncate(i);
            }
            if after.is_empty() && after_starts_ws {
                after.push(' ');
            }
            after.push('…');
        }

        let highlight = before.len()..before.len() + matched.len();
        let mut text = before;
        text.push_str(&matched);
        text.push_str(&after);
        SearchSnippet { text, highlight }
    }

    /// Snippets for matches in this page's search text, in the same order as `hits_for`.
    pub fn snippets_for(&self, matches: &[TextMatch], context: usize) -> Vec<SearchSnippet> {
        caret_ranges(self, matches)
            .into_iter()
            .map(|(start, end)| self.snippet(start..end, context))
            .collect()
    }

}

/// Pages in search order from `start`: forward to the end, then from the first page back to
/// `start` (the order "next match" walks).
pub fn pages_from(start: usize, n: usize) -> impl Iterator<Item = usize> {
    let s = if n == 0 { 0 } else { start.min(n - 1) };
    (s..n).chain(0..s)
}

/// Pages outward from `start`: start, start+1, start-1, start+2, ...
pub fn pages_outward(start: usize, n: usize) -> impl Iterator<Item = usize> {
    let s = if n == 0 { 0 } else { start.min(n - 1) } as isize;
    (0..2 * n as isize).filter_map(move |k| {
        let d = (k + 1) / 2;
        let p = if k % 2 == 1 { s + d } else { s - d };
        (0..n as isize).contains(&p).then_some(p as usize)
    })
}
