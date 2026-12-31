//! Native text shaping, bidirectional reordering, hyphenation, and line breaking.
//!
//! The pipeline is UI-free: flatten inline content, resolve fonts per cluster (with combining
//! marks attached and script fallback), shape with HarfRust, apply UAX #9 BiDi ordering and
//! UAX #14 break opportunities, then fit lines with optimal-fit justification or greedy wrapping
//! plus emergency overflow breaking so no content is ever clipped or dropped.

use crate::budget::Budget;
use crate::error::Result;
use crate::fonts::{FontStore, LoadedFont};
use crate::ir::{Direction, Inline, InlineLink, InlineStyle, MediaRef, TextAlign, VerticalAlign, WhiteSpace};
use crate::types::{Color, GenericFamily, LayoutFont};
use rustc_hash::FxHashMap;
use std::sync::Arc;

const DEGENERATE_FONT: u32 = u32::MAX;
const OBJECT_REPLACEMENT: char = '\u{FFFC}';
const SOFT_HYPHEN: char = '\u{00AD}';

const LINE_PENALTY: f32 = 10.0;
const HYPHEN_PENALTY: f32 = 50.0;
const DOUBLE_HYPHEN_DEMERITS: f32 = 10_000.0;
const FINAL_HYPHEN_DEMERITS: f32 = 5_000.0;
const ADJ_DEMERITS: f32 = 10_000.0;
const NUM_KP_STATES: usize = 12;

/// One shaped glyph cluster positioned inside a line run.
#[derive(Clone, Debug)]
pub struct ShapedGlyph {
    pub gid: u32,
    pub x_offset: f32,
    pub y_offset: f32,
    pub x_advance: f32,
    pub cluster_text: String,
    #[allow(dead_code)]
    pub char_offset: u32,
}

/// A run of glyphs sharing font, size, style, color, and inline decoration.
#[derive(Clone, Debug)]
pub struct LineRun {
    pub font_id: u32,
    pub font_size: f32,
    pub weight: u16,
    pub color: Color,
    pub transparent_text: bool,
    pub background_color: Option<Color>,
    pub underline: bool,
    pub line_through: bool,
    pub synthetic_bold: bool,
    pub synthetic_italic: bool,
    pub baseline_shift: f32,
    pub x: f32,
    pub width: f32,
    pub glyphs: Vec<ShapedGlyph>,
    pub link: Option<InlineLink>,
    /// True for a synthesized line-end hyphen (soft hyphen or dictionary hyphenation).
    /// It is painted but must not be emitted into searchable/selectable text glyphs.
    pub is_hyphen: bool,
}

/// One inline image on a shaped line.
#[derive(Clone, Debug)]
pub struct LineImage {
    pub x: f32,
    pub width: f32,
    pub height: f32,
    pub media: MediaRef,
}

/// A single wrapped line with visual-order runs and vertical metrics.
#[derive(Clone, Debug)]
pub struct ShapedLine {
    pub runs: Vec<LineRun>,
    pub images: Vec<LineImage>,
    pub anchors: Vec<String>,
    #[allow(dead_code)]
    pub width: f32,
    pub ascent: f32,
    #[allow(dead_code)]
    pub descent: f32,
    pub line_height: f32,
    pub baseline_y: f32,
    pub char_start: u32,
    pub char_end: u32,
    #[allow(dead_code)]
    pub ends_with_hyphen: bool,
    pub is_last: bool,
}

/// Shaped paragraph with resolved base direction and original scalar count.
#[derive(Clone, Debug)]
pub struct ParagraphLayout {
    pub lines: Vec<ShapedLine>,
    pub direction: Direction,
    #[allow(dead_code)]
    pub total_chars: u32,
}

/// Parameters for shaping and line breaking one paragraph-like inline block.
pub struct ShapeParams<'a> {
    pub max_width: f32,
    pub first_line_indent: f32,
    pub align: TextAlign,
    pub direction: Direction,
    pub base_font_size: f32,
    pub line_height_mult: f32,
    pub font_scale: f32,
    pub user_font: &'a LayoutFont,
    pub publisher_styles: bool,
    pub hyphenate: bool,
    pub is_heading: bool,
    pub is_code: bool,
    pub default_lang: Option<&'a str>,
    pub fonts: &'a FontStore,
    pub load_embedded: &'a dyn Fn(&str) -> Option<Vec<u8>>,
    pub measure_image: &'a dyn Fn(&MediaRef, f32) -> (f32, f32),
}

#[derive(Clone)]
struct SpanInfo {
    font_id: u32,
    synth_bold: bool,
    synth_italic: bool,
    bold: bool,
    italic: bool,
    font_size: f32,
    weight: u16,
    color: Color,
    transparent_text: bool,
    background_color: Option<Color>,
    underline: bool,
    line_through: bool,
    baseline_shift: f32,
    small_caps: bool,
    smcp: bool,
    letter_spacing: f32,
    word_spacing: f32,
    lang: Option<String>,
    white_space: WhiteSpace,
    is_mono: bool,
    link: Option<InlineLink>,
}

#[derive(Clone)]
struct FlatChar {
    ch: char,
    orig: u32,
    span: Option<usize>,
    image: Option<usize>,
    byte_start: u32,
}

struct FlatBlock {
    chars: Vec<FlatChar>,
    spans: Vec<SpanInfo>,
    images: Vec<MediaRef>,
    image_sizes: Vec<(f32, f32)>,
    anchors: Vec<(String, u32)>,
    shy: Vec<(usize, u32)>,
    total_chars: u32,
    text: String,
}

struct ShapedFont {
    loaded: Arc<LoadedFont>,
    data: Arc<harfrust::ShaperData>,
}

#[derive(Clone, Copy)]
struct RunRequest<'a> {
    text: &'a str,
    rtl: bool,
    script: [u8; 4],
    lang: Option<&'a str>,
    font_id: u32,
    font_size: f32,
    smcp: bool,
}

struct Ctx<'a> {
    fonts: &'a FontStore,
    load_embedded: &'a dyn Fn(&str) -> Option<Vec<u8>>,
    fallback: FxHashMap<(u32, char), Option<u32>>,
    smcp: FxHashMap<u32, bool>,
    hyphen: FxHashMap<(u32, u32), (u32, f32)>,
    shapers: FxHashMap<u32, ShapedFont>,
    loaded: FxHashMap<u32, Option<Arc<LoadedFont>>>,
}

impl<'a> Ctx<'a> {
    fn new(params: &'a ShapeParams<'_>) -> Self {
        Self {
            fonts: params.fonts,
            load_embedded: params.load_embedded,
            fallback: FxHashMap::default(),
            smcp: FxHashMap::default(),
            hyphen: FxHashMap::default(),
            shapers: FxHashMap::default(),
            loaded: FxHashMap::default(),
        }
    }

    fn loaded_font(&mut self, font_id: u32) -> Option<Arc<LoadedFont>> {
        if font_id == DEGENERATE_FONT {
            return None;
        }
        if let Some(entry) = self.loaded.get(&font_id) {
            return entry.clone();
        }
        let loaded = self.fonts.get(font_id);
        self.loaded.insert(font_id, loaded.clone());
        loaded
    }

    fn font_has_char(&mut self, font_id: u32, ch: char) -> bool {
        self.loaded_font(font_id).is_some_and(|loaded| loaded.has_char(ch))
    }

    fn resolve_span(&mut self, style: &InlineStyle, link: Option<InlineLink>, params: &ShapeParams<'_>) -> SpanInfo {
        let is_mono = style.is_monospace || params.is_code;
        let (generic, families): (GenericFamily, Vec<String>) = if is_mono {
            if params.publisher_styles {
                (GenericFamily::Mono, style.font_families.clone())
            } else {
                (GenericFamily::Mono, Vec::new())
            }
        } else if !params.publisher_styles {
            match params.user_font {
                LayoutFont::Named(name) => (GenericFamily::Serif, vec![name.clone()]),
                LayoutFont::Serif => (GenericFamily::Serif, Vec::new()),
                LayoutFont::Sans => (GenericFamily::Sans, Vec::new()),
                LayoutFont::Mono => (GenericFamily::Mono, Vec::new()),
                LayoutFont::Publisher => (GenericFamily::Serif, Vec::new()),
            }
        } else {
            match params.user_font {
                LayoutFont::Publisher => (GenericFamily::Serif, style.font_families.clone()),
                LayoutFont::Named(name) => (GenericFamily::Serif, vec![name.clone()]),
                LayoutFont::Serif => (GenericFamily::Serif, Vec::new()),
                LayoutFont::Sans => (GenericFamily::Sans, Vec::new()),
                LayoutFont::Mono => (GenericFamily::Mono, Vec::new()),
            }
        };
        let bold = style.font_weight >= 600;
        let italic = style.italic;
        let mut resolved = self.fonts.resolve(&families, generic, bold, italic, self.load_embedded);
        if is_mono {
            let mono_ok = resolved.and_then(|(id, sb, si)| self.fonts.meta(id).map(|m| (id, sb, si, m.mono)));
            resolved = match mono_ok {
                Some((id, sb, si, true)) => Some((id, sb, si)),
                _ => self
                    .fonts
                    .resolve(&[], GenericFamily::Mono, bold, italic, self.load_embedded),
            };
        }
        let (font_id, synth_bold, synth_italic) = resolved.unwrap_or((DEGENERATE_FONT, false, false));
        let raw_size = style.font_size_pt * params.font_scale;
        let font_size = if raw_size.is_finite() {
            raw_size.clamp(4.0, 96.0)
        } else {
            12.0
        };
        let weight = if style.font_weight == 0 {
            400
        } else {
            style.font_weight.clamp(100, 900)
        };
        let color = if params.publisher_styles || style.is_link {
            style.color.unwrap_or(Color::BLACK)
        } else {
            Color::BLACK
        };
        let base_fs = sanitize_base_font_size(params.base_font_size);
        let baseline_shift = match style.vertical_align {
            VerticalAlign::Super => -0.35 * base_fs,
            VerticalAlign::Sub => 0.20 * base_fs,
            VerticalAlign::Middle => -0.22 * base_fs,
            _ => 0.0,
        };
        let letter_spacing = {
            let v = style.letter_spacing_pt * params.font_scale;
            if v.is_finite() { v } else { 0.0 }
        };
        let word_spacing = {
            let v = style.word_spacing_pt * params.font_scale;
            if v.is_finite() { v } else { 0.0 }
        };
        let smcp = style.small_caps && font_id != DEGENERATE_FONT && self.font_has_smcp(font_id);
        let lang = style.lang.clone().or_else(|| params.default_lang.map(str::to_string));
        SpanInfo {
            font_id,
            synth_bold,
            synth_italic,
            bold,
            italic,
            font_size,
            weight,
            color,
            transparent_text: params.publisher_styles && style.transparent_text,
            background_color: if params.publisher_styles {
                style.background_color
            } else {
                None
            },
            underline: style.underline,
            line_through: style.line_through,
            baseline_shift,
            small_caps: style.small_caps,
            smcp,
            letter_spacing,
            word_spacing,
            lang,
            white_space: style.white_space,
            is_mono,
            link,
        }
    }

    fn font_has_smcp(&mut self, font_id: u32) -> bool {
        if let Some(&v) = self.smcp.get(&font_id) {
            return v;
        }
        let has = self.fonts.has_smcp(font_id);
        self.smcp.insert(font_id, has);
        has
    }

    fn fallback_font(&mut self, primary: u32, ch: char, lang: Option<&str>) -> u32 {
        if let Some(&cached) = self.fallback.get(&(primary, ch)) {
            return cached.unwrap_or(primary);
        }
        let script = crate::fonts::detect_script(ch);
        let candidate = self.fonts.resolve_fallback(ch, script, lang);
        let found = match candidate {
            Some(fid) if fid != primary && self.font_has_char(fid, ch) => Some(fid),
            _ => None,
        };
        self.fallback.insert((primary, ch), found);
        found.unwrap_or(primary)
    }

    fn shape_run(&mut self, req: &RunRequest<'_>) -> Vec<RawGlyph> {
        let RunRequest {
            text,
            rtl,
            script,
            lang,
            font_id,
            font_size,
            smcp,
        } = *req;
        if text.is_empty() || font_id == DEGENERATE_FONT {
            return Vec::new();
        }
        if !self.shapers.contains_key(&font_id) {
            let Some(loaded) = self.loaded_font(font_id) else {
                return Vec::new();
            };
            let Some(data) = self.fonts.shaper_data(font_id) else {
                return Vec::new();
            };
            self.shapers.insert(font_id, ShapedFont { loaded, data });
        }
        let Some(entry) = self.shapers.get(&font_id) else {
            return Vec::new();
        };
        let bytes = font_bytes(&entry.loaded);
        let Ok(font_ref) = harfrust::FontRef::from_index(bytes, entry.loaded.index) else {
            return Vec::new();
        };
        let shaper = entry.data.shaper(&font_ref).build();
        let mut buffer = harfrust::UnicodeBuffer::new();
        buffer.push_str(text);
        buffer.set_direction(if rtl {
            harfrust::Direction::RightToLeft
        } else {
            harfrust::Direction::LeftToRight
        });
        if let Some(sc) = harfrust::Script::from_iso15924_tag(harfrust::Tag::new(&script)) {
            buffer.set_script(sc);
        }
        if let Some(lang_str) = lang
            && let Some(language) = harfrust::Language::new(lang_str)
        {
            buffer.set_language(language);
        }
        let mut features: Vec<harfrust::Feature> = Vec::with_capacity(3);
        features.push(harfrust::Feature::new(harfrust::Tag::new(b"kern"), 1, ..));
        features.push(harfrust::Feature::new(harfrust::Tag::new(b"liga"), 1, ..));
        if smcp {
            features.push(harfrust::Feature::new(harfrust::Tag::new(b"smcp"), 1, ..));
        }
        let out = shaper.shape(buffer, harfrust::ShapeOptions::new().features(&features));
        let upem = if entry.loaded.metrics.units_per_em > 0 {
            f32::from(entry.loaded.metrics.units_per_em)
        } else {
            1000.0
        };
        let scale = font_size / upem;
        let mut glyphs = Vec::with_capacity(out.len());
        for (info, pos) in out.glyph_infos().iter().zip(out.glyph_positions()) {
            glyphs.push(RawGlyph {
                cluster: info.cluster,
                gid: info.glyph_id,
                x_offset: pos.x_offset as f32 * scale,
                y_offset: -(pos.y_offset as f32) * scale,
                x_advance: pos.x_advance as f32 * scale,
            });
        }
        glyphs
    }

    fn hyphen_glyph(&mut self, font_id: u32, font_size: f32) -> (u32, f32) {
        let key = (font_id, font_size.to_bits());
        if let Some(&v) = self.hyphen.get(&key) {
            return v;
        }
        let mut gid = 0u32;
        let mut width = 0.33 * font_size;
        if font_id != DEGENERATE_FONT && self.loaded_font(font_id).is_some() {
            let ch = if self.font_has_char(font_id, '-') {
                '-'
            } else if self.font_has_char(font_id, '\u{2010}') {
                '\u{2010}'
            } else {
                '-'
            };
            let mut s = String::new();
            s.push(ch);
            let req = RunRequest {
                text: &s,
                rtl: false,
                script: *b"Zyyy",
                lang: None,
                font_id,
                font_size,
                smcp: false,
            };
            let raws = self.shape_run(&req);
            if raws.len() == 1 && raws[0].gid != 0 {
                let w = raws[0].x_advance.abs();
                if w.is_finite() && w > 0.0 {
                    gid = raws[0].gid;
                    width = w;
                }
            }
        }
        if !width.is_finite() || width <= 0.0 {
            width = 0.33 * font_size;
        }
        let v = (gid, width);
        self.hyphen.insert(key, v);
        v
    }
}

fn font_bytes(loaded: &LoadedFont) -> &[u8] {
    let inner: &(dyn AsRef<[u8]> + Send + Sync) = &*loaded.data;
    inner.as_ref()
}

struct RawGlyph {
    cluster: u32,
    gid: u32,
    x_offset: f32,
    y_offset: f32,
    x_advance: f32,
}

struct PendingCluster {
    flat_start: usize,
    orig_start: u32,
    span: Option<usize>,
    font_id: u32,
    font_size: f32,
    synth_bold: bool,
    synth_italic: bool,
    level: u8,
    script: [u8; 4],
    source: String,
    display: String,
    glyphs: Vec<ShapedGlyph>,
    is_image: bool,
    image_idx: usize,
    image_w: f32,
    image_h: f32,
    byte_start: u32,
}

struct SegCluster {
    flat_start: usize,
    orig_start: u32,
    span: Option<usize>,
    font_id: u32,
    font_size: f32,
    synth_bold: bool,
    synth_italic: bool,
    glyphs: Vec<ShapedGlyph>,
    width: f32,
    is_space: bool,
    is_word_space: bool,
    is_nbsp: bool,
    is_image: bool,
    image_idx: usize,
    image_w: f32,
    image_h: f32,
    url_delim: bool,
    byte_start: u32,
}

struct SegmentInfo {
    flat_start: usize,
    flat_end: usize,
    byte_start: u32,
    byte_end: u32,
    orig_start: u32,
    orig_end: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BreakKind {
    Start,
    Auto,
    Hyphen,
    End,
}

#[derive(Clone)]
struct HyphenGlyph {
    span: usize,
    font_id: u32,
    font_size: f32,
    synth_bold: bool,
    synth_italic: bool,
    gid: u32,
    width: f32,
    char_offset: u32,
}

struct BreakCand {
    pos: usize,
    kind: BreakKind,
    hyphen: Option<HyphenGlyph>,
}

struct BreakAccum {
    cands: Vec<BreakCand>,
    m: usize,
}

impl BreakAccum {
    fn new(m: usize) -> Self {
        Self { cands: Vec::new(), m }
    }

    fn add_auto(&mut self, pos: usize) {
        if pos > 0 && pos < self.m {
            self.cands.push(BreakCand {
                pos,
                kind: BreakKind::Auto,
                hyphen: None,
            });
        }
    }

    fn add_hyphen(&mut self, pos: usize, glyph: HyphenGlyph) {
        if pos > 0 && pos < self.m {
            self.cands.push(BreakCand {
                pos,
                kind: BreakKind::Hyphen,
                hyphen: Some(glyph),
            });
        }
    }

    fn finish(mut self) -> Vec<BreakCand> {
        self.cands.push(BreakCand {
            pos: self.m,
            kind: BreakKind::End,
            hyphen: None,
        });
        self.cands.sort_unstable_by_key(|c| (c.pos, kind_rank(c.kind)));
        self.cands.dedup_by_key(|c| c.pos);
        if self.cands.last().is_none_or(|c| c.pos != self.m) {
            self.cands.push(BreakCand {
                pos: self.m,
                kind: BreakKind::End,
                hyphen: None,
            });
            self.cands.sort_unstable_by_key(|c| c.pos);
        }
        self.cands
    }
}

fn kind_rank(kind: BreakKind) -> u8 {
    match kind {
        BreakKind::End | BreakKind::Start => 0,
        BreakKind::Auto => 1,
        BreakKind::Hyphen => 2,
    }
}

struct LineSpec {
    start: usize,
    end: usize,
    content_end: usize,
    hyphen: Option<HyphenGlyph>,
    hard_end: bool,
}

struct FitInput<'a> {
    clusters: &'a [SegCluster],
    cands: &'a [BreakCand],
    prefix: &'a [f32],
    space_count_prefix: &'a [u32],
    space_width_prefix: &'a [f32],
    max_space_run: f32,
    is_first_segment: bool,
    base_font_size: f32,
    max_width: f32,
    first_line_indent: f32,
    justify: bool,
    trim_spaces: bool,
}

impl FitInput<'_> {
    fn line_avail(&self, start_pos: usize) -> f32 {
        let first = self.is_first_segment && start_pos == 0;
        let indent = if first && self.first_line_indent.is_finite() {
            self.first_line_indent
        } else {
            0.0
        };
        (self.max_width - indent).max(1.0)
    }

    fn trim_end(&self, start: usize, end: usize) -> usize {
        trim_trailing_spaces(self.clusters, start, end, self.trim_spaces)
    }

    fn content_end(&self, start: usize, cand: &BreakCand) -> usize {
        if cand.hyphen.is_some() {
            cand.pos
        } else {
            self.trim_end(start, cand.pos)
        }
    }

    fn width_to(&self, start: usize, cand: &BreakCand) -> f32 {
        let ce = self.content_end(start, cand);
        let base = self.prefix.get(ce).copied().unwrap_or(0.0) - self.prefix.get(start).copied().unwrap_or(0.0);
        let mut w = base.max(0.0);
        if let Some(h) = &cand.hyphen {
            w += h.width.max(0.0);
        }
        w
    }
}

struct LineInput<'a, 't> {
    flat: &'a FlatBlock,
    bidi: &'a unicode_bidi::BidiInfo<'t>,
    clusters: &'a [SegCluster],
    seg: &'a SegmentInfo,
    prefix: &'a [f32],
    space_count_prefix: &'a [u32],
    space_width_prefix: &'a [f32],
    max_width: f32,
    first_line_indent: f32,
    direction: Direction,
    base_font_size: f32,
    line_height_mult: f32,
}

enum VisualItem {
    Cluster(usize),
    Hyphen,
}

#[derive(Clone, Copy)]
struct DpState {
    cost: f32,
    prev: u32,
    prev_state: u8,
}

/// Shape, order, hyphenate, and wrap one inline block into lines.
pub fn layout_paragraph(
    inlines: &[Inline],
    params: &ShapeParams<'_>,
    budget: &mut Budget<'_>,
) -> Result<ParagraphLayout> {
    let mut ctx = Ctx::new(params);
    let flat = flatten(inlines, params, &mut ctx, budget)?;
    let default_level = match params.direction {
        Direction::Ltr => Some(unicode_bidi::Level::ltr()),
        Direction::Rtl => Some(unicode_bidi::Level::rtl()),
        Direction::Auto => None,
    };
    let bidi = unicode_bidi::BidiInfo::new(&flat.text, default_level);
    let resolved_direction = match params.direction {
        Direction::Ltr => Direction::Ltr,
        Direction::Rtl => Direction::Rtl,
        Direction::Auto => {
            if bidi.paragraphs.first().is_some_and(|p| p.level.is_rtl()) {
                Direction::Rtl
            } else {
                Direction::Ltr
            }
        }
    };
    let base_fs = sanitize_base_font_size(params.base_font_size);
    let line_height_mult = if params.line_height_mult.is_finite() && params.line_height_mult > 0.0 {
        params.line_height_mult
    } else {
        1.2
    };
    let max_width = sanitize_max_width(params.max_width);
    let first_line_indent = if params.first_line_indent.is_finite() {
        params.first_line_indent
    } else {
        0.0
    };
    let segments = split_segments(&flat);
    let mut lines: Vec<ShapedLine> = Vec::new();
    let mut first_line_overall = true;
    for (seg_idx, seg) in segments.iter().enumerate() {
        budget.tick_op()?;
        if seg.flat_start >= seg.flat_end {
            lines.push(empty_shaped_line(seg, base_fs, line_height_mult, false));
            first_line_overall = false;
            continue;
        }
        let clusters = build_segment_clusters(seg, &flat, &bidi, &mut ctx, budget)?;
        if clusters.is_empty() {
            lines.push(empty_shaped_line(seg, base_fs, line_height_mult, false));
            first_line_overall = false;
            continue;
        }
        let mut cands = build_breaks(seg, &clusters, &flat, params, &mut ctx, budget, true)?;
        let mut all_cands = Vec::with_capacity(cands.len() + 1);
        all_cands.push(BreakCand {
            pos: 0,
            kind: BreakKind::Start,
            hyphen: None,
        });
        all_cands.append(&mut cands);
        let ws_mode = segment_white_space(&clusters, &flat);
        let trim_spaces =
            !params.is_code && !matches!(ws_mode, WhiteSpace::Pre | WhiteSpace::PreWrap | WhiteSpace::PreLine);
        let (prefix, space_count_prefix, space_width_prefix, max_space_run) = width_prefixes(&clusters);
        let fit = FitInput {
            clusters: &clusters,
            cands: &all_cands,
            prefix: &prefix,
            space_count_prefix: &space_count_prefix,
            space_width_prefix: &space_width_prefix,
            max_space_run,
            is_first_segment: seg_idx == 0,
            base_font_size: base_fs,
            max_width,
            first_line_indent,
            justify: params.align == TextAlign::Justify,
            trim_spaces,
        };
        let specs = fit_lines(&fit, budget)?;
        for spec in &specs {
            budget.tick_op()?;
            let input = LineInput {
                flat: &flat,
                bidi: &bidi,
                clusters: &clusters,
                seg,
                prefix: &prefix,
                space_count_prefix: &space_count_prefix,
                space_width_prefix: &space_width_prefix,
                max_width,
                first_line_indent,
                direction: resolved_direction,
                base_font_size: base_fs,
                line_height_mult,
            };
            let line = assemble_line(&input, params, spec, first_line_overall, false);
            lines.push(line);
            first_line_overall = false;
        }
    }
    if lines.is_empty() {
        let seg = SegmentInfo {
            flat_start: 0,
            flat_end: 0,
            byte_start: 0,
            byte_end: 0,
            orig_start: 0,
            orig_end: flat.total_chars,
        };
        lines.push(empty_shaped_line(&seg, base_fs, line_height_mult, false));
    }
    let last_idx = lines.len().saturating_sub(1);
    for (idx, line) in lines.iter_mut().enumerate() {
        line.is_last = idx == last_idx;
    }
    for (name, off) in &flat.anchors {
        let idx = assign_anchor_line(&lines, *off);
        if let Some(line) = lines.get_mut(idx) {
            line.anchors.push(name.clone());
        }
    }
    Ok(ParagraphLayout {
        lines,
        direction: resolved_direction,
        total_chars: flat.total_chars,
    })
}

/// Fast (min_content_width, max_content_width) for two-pass table column sizing.
pub fn measure_intrinsic_widths(
    inlines: &[Inline],
    params: &ShapeParams<'_>,
    budget: &mut Budget<'_>,
) -> Result<(f32, f32)> {
    measure_intrinsic_inner(inlines, params, budget)
}

fn measure_intrinsic_inner(
    inlines: &[Inline],
    params: &ShapeParams<'_>,
    budget: &mut Budget<'_>,
) -> Result<(f32, f32)> {
    let mut ctx = Ctx::new(params);
    let flat = flatten(inlines, params, &mut ctx, budget)?;
    if flat.chars.is_empty() {
        return Ok((0.0, 0.0));
    }
    let default_level = match params.direction {
        Direction::Ltr => Some(unicode_bidi::Level::ltr()),
        Direction::Rtl => Some(unicode_bidi::Level::rtl()),
        Direction::Auto => None,
    };
    let bidi = unicode_bidi::BidiInfo::new(&flat.text, default_level);
    let segments = split_segments(&flat);
    let mut min_content = 0.0f32;
    let mut max_content = 0.0f32;
    for seg in &segments {
        budget.tick_op()?;
        if seg.flat_start >= seg.flat_end {
            continue;
        }
        let clusters = build_segment_clusters(seg, &flat, &bidi, &mut ctx, budget)?;
        if clusters.is_empty() {
            continue;
        }
        let cands = build_breaks(seg, &clusters, &flat, params, &mut ctx, budget, false)?;
        let ws_mode = segment_white_space(&clusters, &flat);
        let trim_spaces =
            !params.is_code && !matches!(ws_mode, WhiteSpace::Pre | WhiteSpace::PreWrap | WhiteSpace::PreLine);
        let (prefix, _, _, _) = width_prefixes(&clusters);
        let total = prefix.last().copied().unwrap_or(0.0);
        if total > max_content {
            max_content = total;
        }
        let mut prev = 0usize;
        for cand in &cands {
            let ce = if cand.hyphen.is_some() {
                cand.pos
            } else {
                trim_trailing_spaces(&clusters, prev, cand.pos, trim_spaces)
            };
            let base = prefix.get(ce).copied().unwrap_or(0.0) - prefix.get(prev).copied().unwrap_or(0.0);
            let mut w = base.max(0.0);
            if let Some(h) = &cand.hyphen {
                w += h.width.max(0.0);
            }
            if w > min_content {
                min_content = w;
            }
            prev = cand.pos;
        }
    }
    if max_content > 0.0 && min_content <= 0.0 {
        min_content = max_content;
    }
    Ok((min_content, max_content))
}

fn sanitize_base_font_size(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 {
        v.clamp(4.0, 96.0)
    } else {
        12.0
    }
}

fn sanitize_max_width(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 {
        v.clamp(1.0, 1_000_000.0)
    } else {
        1.0
    }
}

fn flatten(
    inlines: &[Inline],
    params: &ShapeParams<'_>,
    ctx: &mut Ctx<'_>,
    budget: &mut Budget<'_>,
) -> Result<FlatBlock> {
    let mut out = FlatBlock {
        chars: Vec::new(),
        spans: Vec::new(),
        images: Vec::new(),
        image_sizes: Vec::new(),
        anchors: Vec::new(),
        shy: Vec::new(),
        total_chars: 0,
        text: String::new(),
    };
    let mut orig: u32 = 0;
    for inline in inlines {
        budget.tick_op()?;
        match inline {
            Inline::Text { text, style, link } => {
                let span_idx = out.spans.len();
                let info = ctx.resolve_span(style, link.clone(), params);
                out.spans.push(info);
                for ch in text.chars() {
                    let this_orig = orig;
                    orig = orig.saturating_add(1);
                    if ch == SOFT_HYPHEN {
                        out.shy.push((out.chars.len(), this_orig));
                        continue;
                    }
                    let byte_start = out.text.len() as u32;
                    out.text.push(ch);
                    out.chars.push(FlatChar {
                        ch,
                        orig: this_orig,
                        span: Some(span_idx),
                        image: None,
                        byte_start,
                    });
                }
            }
            Inline::Break => {
                let this_orig = orig;
                orig = orig.saturating_add(1);
                let byte_start = out.text.len() as u32;
                out.text.push('\n');
                out.chars.push(FlatChar {
                    ch: '\n',
                    orig: this_orig,
                    span: None,
                    image: None,
                    byte_start,
                });
            }
            Inline::Image(media) => {
                let this_orig = orig;
                orig = orig.saturating_add(1);
                let idx = out.images.len();
                out.images.push(media.clone());
                out.image_sizes.push(measure_image_size(media, params));
                let byte_start = out.text.len() as u32;
                out.text.push(OBJECT_REPLACEMENT);
                out.chars.push(FlatChar {
                    ch: OBJECT_REPLACEMENT,
                    orig: this_orig,
                    span: None,
                    image: Some(idx),
                    byte_start,
                });
            }
            Inline::Anchor(name) => out.anchors.push((name.clone(), orig)),
        }
    }
    out.total_chars = orig;
    Ok(out)
}

fn measure_image_size(media: &MediaRef, params: &ShapeParams<'_>) -> (f32, f32) {
    let max_w = sanitize_max_width(params.max_width);
    let (w, h) = (params.measure_image)(media, max_w);
    let mut w = if w.is_finite() && w > 0.0 { w } else { 0.0 };
    let mut h = if h.is_finite() && h > 0.0 { h } else { 0.0 };
    if w > max_w && max_w > 0.0 {
        h *= max_w / w;
        w = max_w;
    }
    (w, h)
}

fn split_segments(flat: &FlatBlock) -> Vec<SegmentInfo> {
    let mut segs = Vec::new();
    let n = flat.chars.len();
    let mut start = 0usize;
    let mut orig_start = 0u32;
    let mut byte_start = 0u32;
    for (i, fc) in flat.chars.iter().enumerate() {
        if fc.ch == '\n' {
            let newline_orig = fc.orig;
            let newline_byte = fc.byte_start;
            segs.push(SegmentInfo {
                flat_start: start,
                flat_end: i,
                byte_start,
                byte_end: newline_byte,
                orig_start,
                orig_end: newline_orig,
            });
            start = i + 1;
            orig_start = newline_orig.saturating_add(1);
            byte_start = newline_byte.saturating_add(1);
        }
    }
    segs.push(SegmentInfo {
        flat_start: start,
        flat_end: n,
        byte_start,
        byte_end: flat.text.len() as u32,
        orig_start,
        orig_end: flat.total_chars,
    });
    segs
}

fn build_segment_clusters(
    seg: &SegmentInfo,
    flat: &FlatBlock,
    bidi: &unicode_bidi::BidiInfo<'_>,
    ctx: &mut Ctx<'_>,
    budget: &mut Budget<'_>,
) -> Result<Vec<SegCluster>> {
    let len = seg.flat_end.saturating_sub(seg.flat_start);
    if len == 0 {
        return Ok(Vec::new());
    }
    let chars = flat.chars.get(seg.flat_start..seg.flat_end).unwrap_or(&[]);
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        let fc = &chars[i];
        if fc.image.is_some() {
            ranges.push((i, i + 1));
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < chars.len() {
            let next = &chars[j];
            if next.image.is_some() || !crate::fonts::is_combining_mark(next.ch) {
                break;
            }
            j += 1;
        }
        ranges.push((i, j));
        i = j;
    }
    let mut pending: Vec<PendingCluster> = Vec::with_capacity(ranges.len());
    let mut prev_script: Option<[u8; 4]> = None;
    for &(a, b) in &ranges {
        budget.tick_op()?;
        let Some(first) = chars.get(a) else {
            continue;
        };
        let level = bidi.levels.get(first.byte_start as usize).map_or(0, |l| l.number());
        if let Some(img_idx) = first.image {
            let (iw, ih) = flat.image_sizes.get(img_idx).copied().unwrap_or((0.0, 0.0));
            let script = prev_script.unwrap_or(*b"Zyyy");
            pending.push(PendingCluster {
                flat_start: a,
                orig_start: first.orig,
                span: None,
                font_id: DEGENERATE_FONT,
                font_size: 0.0,
                synth_bold: false,
                synth_italic: false,
                level,
                script,
                source: String::new(),
                display: String::new(),
                glyphs: Vec::new(),
                is_image: true,
                image_idx: img_idx,
                image_w: iw,
                image_h: ih,
                byte_start: first.byte_start,
            });
            continue;
        }
        let Some(sp_idx) = first.span else {
            continue;
        };
        let Some(span) = flat.spans.get(sp_idx) else {
            continue;
        };
        let base_ch = first.ch;
        let mut font_id = span.font_id;
        if font_id != DEGENERATE_FONT && !should_skip_fallback(base_ch) && !ctx.font_has_char(font_id, base_ch) {
            font_id = ctx.fallback_font(font_id, base_ch, span.lang.as_deref());
        }
        let (synth_bold, synth_italic) = if font_id == span.font_id {
            (span.synth_bold, span.synth_italic)
        } else if let Some(loaded) = ctx.loaded_font(font_id) {
            (span.bold && !loaded.meta.bold, span.italic && !loaded.meta.italic)
        } else {
            (span.synth_bold, span.synth_italic)
        };
        let synth_sc = span.small_caps && !span.smcp && base_ch.is_lowercase();
        let font_size = if synth_sc { span.font_size * 0.8 } else { span.font_size };
        let mut source = String::new();
        let mut display = String::new();
        for fc in chars.get(a..b).unwrap_or(&[]) {
            source.push(fc.ch);
            if synth_sc {
                display.extend(fc.ch.to_uppercase());
            } else {
                display.push(fc.ch);
            }
        }
        let raw_script = crate::fonts::detect_script(base_ch);
        let script = if raw_script == *b"Zyyy" || raw_script == *b"Zinh" {
            prev_script.unwrap_or(raw_script)
        } else {
            prev_script = Some(raw_script);
            raw_script
        };
        pending.push(PendingCluster {
            flat_start: a,
            orig_start: first.orig,
            span: Some(sp_idx),
            font_id,
            font_size,
            synth_bold,
            synth_italic,
            level,
            script,
            source,
            display,
            glyphs: Vec::new(),
            is_image: false,
            image_idx: 0,
            image_w: 0.0,
            image_h: 0.0,
            byte_start: first.byte_start,
        });
    }
    let mut start = 0usize;
    while start < pending.len() {
        if pending[start].is_image {
            start += 1;
            continue;
        }
        let key = pending_key(&pending[start]);
        let mut end = start + 1;
        while end < pending.len() && !pending[end].is_image && pending_key(&pending[end]) == key {
            end += 1;
        }
        budget.tick_op()?;
        if pending[start].font_id == DEGENERATE_FONT {
            for p in &mut pending[start..end] {
                let chars_count = p.source.chars().count().max(1) as f32;
                let adv = 0.5 * p.font_size * chars_count;
                let text = p.source.clone();
                let char_offset = p.orig_start;
                p.glyphs.push(ShapedGlyph {
                    gid: 0,
                    x_offset: 0.0,
                    y_offset: 0.0,
                    x_advance: adv,
                    cluster_text: text,
                    char_offset,
                });
            }
        } else {
            let mut run_text = String::new();
            let mut starts: Vec<usize> = Vec::with_capacity(end - start);
            for p in &pending[start..end] {
                starts.push(run_text.len());
                run_text.push_str(&p.display);
            }
            let rtl = pending[start].level % 2 == 1;
            let script = pending[start].script;
            let font_id = pending[start].font_id;
            let font_size = pending[start].font_size;
            let (lang, smcp) = pending[start]
                .span
                .and_then(|si| flat.spans.get(si))
                .map_or((None, false), |s| (s.lang.clone(), s.small_caps && s.smcp));
            let req = RunRequest {
                text: &run_text,
                rtl,
                script,
                lang: lang.as_deref(),
                font_id,
                font_size,
                smcp,
            };
            let raws = ctx.shape_run(&req);
            let mut offsets: Vec<u32> = raws.iter().map(|r| r.cluster).collect();
            offsets.sort_unstable();
            offsets.dedup();
            for raw in raws {
                let off = raw.cluster;
                let ci = starts.partition_point(|&s| s <= off as usize).saturating_sub(1);
                if ci >= end - start {
                    continue;
                }
                let idx = start + ci;
                let text = if pending[idx].glyphs.is_empty() {
                    let next_offset = offsets.get(offsets.partition_point(|&x| x <= off)).copied();
                    let cj = match next_offset {
                        Some(nx) => starts.partition_point(|&s| s < nx as usize).clamp(ci + 1, end - start),
                        None => end - start,
                    };
                    let mut t = String::new();
                    for p in &pending[start + ci..start + cj] {
                        t.push_str(&p.source);
                    }
                    t
                } else {
                    String::new()
                };
                let char_offset = pending[idx].orig_start;
                pending[idx].glyphs.push(ShapedGlyph {
                    gid: raw.gid,
                    x_offset: raw.x_offset,
                    y_offset: raw.y_offset,
                    x_advance: raw.x_advance,
                    cluster_text: text,
                    char_offset,
                });
            }
        }
        start = end;
    }
    let mut clusters = Vec::with_capacity(pending.len());
    for p in pending {
        let mut glyphs = p.glyphs;
        let mut width = if p.is_image {
            p.image_w
        } else {
            glyphs.iter().map(|g| g.x_advance).sum::<f32>().max(0.0)
        };
        let mut is_space = false;
        let mut is_word_space = false;
        let mut is_nbsp = false;
        let mut url_delim = false;
        if !p.is_image {
            let source_is_space = !p.source.is_empty()
                && p.source
                    .chars()
                    .all(|c| c.is_whitespace() && c != '\u{00A0}' && c != '\u{202F}');
            is_space = source_is_space;
            is_word_space = !p.source.is_empty() && p.source.chars().all(|c| c == ' ');
            is_nbsp = !p.source.is_empty() && p.source.chars().all(|c| c == '\u{00A0}' || c == '\u{202F}');
            url_delim = p
                .source
                .chars()
                .next_back()
                .is_some_and(|c| matches!(c, '/' | '?' | '&' | '=' | '.' | '_' | '-'));
            if let Some(sp_idx) = p.span
                && let Some(span) = flat.spans.get(sp_idx)
                && !glyphs.is_empty()
            {
                let glyph_text_chars: usize = glyphs.iter().map(|g| g.cluster_text.chars().count()).sum();
                let count = p.source.chars().count().max(glyph_text_chars) as f32;
                let ls = span.letter_spacing * count;
                if ls != 0.0 {
                    if let Some(last) = glyphs.last_mut() {
                        last.x_advance += ls;
                    }
                    width += ls;
                }
                if is_word_space && span.word_spacing != 0.0 {
                    if let Some(last) = glyphs.last_mut() {
                        last.x_advance += span.word_spacing;
                    }
                    width += span.word_spacing;
                }
            }
        }
        clusters.push(SegCluster {
            flat_start: p.flat_start,
            orig_start: p.orig_start,
            span: p.span,
            font_id: p.font_id,
            font_size: p.font_size,
            synth_bold: p.synth_bold,
            synth_italic: p.synth_italic,
            glyphs,
            width: width.max(0.0),
            is_space,
            is_word_space,
            is_nbsp,
            is_image: p.is_image,
            image_idx: p.image_idx,
            image_w: p.image_w,
            image_h: p.image_h,
            url_delim,
            byte_start: p.byte_start,
        });
    }
    Ok(clusters)
}

fn pending_key(p: &PendingCluster) -> (u8, usize, u32, [u8; 4], u32) {
    (
        p.level,
        p.span.unwrap_or(usize::MAX),
        p.font_id,
        p.script,
        p.font_size.to_bits(),
    )
}

fn should_skip_fallback(ch: char) -> bool {
    ch.is_whitespace() || ch.is_control() || ch == SOFT_HYPHEN || ch == OBJECT_REPLACEMENT
}

fn segment_white_space(clusters: &[SegCluster], flat: &FlatBlock) -> WhiteSpace {
    clusters
        .iter()
        .find_map(|c| c.span.and_then(|i| flat.spans.get(i)).map(|s| s.white_space))
        .unwrap_or(WhiteSpace::Normal)
}

fn width_prefixes(clusters: &[SegCluster]) -> (Vec<f32>, Vec<u32>, Vec<f32>, f32) {
    let m = clusters.len();
    let mut prefix = Vec::with_capacity(m + 1);
    let mut space_count = Vec::with_capacity(m + 1);
    let mut space_width = Vec::with_capacity(m + 1);
    prefix.push(0.0f32);
    space_count.push(0u32);
    space_width.push(0.0f32);
    let mut max_space_run = 0.0f32;
    let mut run = 0.0f32;
    for c in clusters {
        let w = if c.width.is_finite() { c.width.max(0.0) } else { 0.0 };
        let p = prefix.last().copied().unwrap_or(0.0) + w;
        prefix.push(p);
        space_count.push(space_count.last().copied().unwrap_or(0) + u32::from(c.is_word_space));
        let sw = space_width.last().copied().unwrap_or(0.0) + if c.is_word_space { w } else { 0.0 };
        space_width.push(sw);
        if c.is_space {
            run += w;
            if run > max_space_run {
                max_space_run = run;
            }
        } else {
            run = 0.0;
        }
    }
    (prefix, space_count, space_width, max_space_run)
}

fn trim_trailing_spaces(clusters: &[SegCluster], start: usize, end: usize, trim: bool) -> usize {
    let len = clusters.len();
    let mut e = end.min(len);
    let s = start.min(e);
    if !trim {
        return e;
    }
    while e > s && clusters.get(e - 1).is_some_and(|c| c.is_space) {
        e -= 1;
    }
    e
}

fn build_breaks(
    seg: &SegmentInfo,
    clusters: &[SegCluster],
    flat: &FlatBlock,
    params: &ShapeParams<'_>,
    ctx: &mut Ctx<'_>,
    budget: &mut Budget<'_>,
    allow_dict_hyphenation: bool,
) -> Result<Vec<BreakCand>> {
    let m = clusters.len();
    if m == 0 {
        return Ok(Vec::new());
    }
    let len = seg.flat_end.saturating_sub(seg.flat_start);
    let mut boundary: Vec<Option<usize>> = vec![None; len + 1];
    for (ci, c) in clusters.iter().enumerate() {
        if c.flat_start <= len && (!c.glyphs.is_empty() || c.is_image) {
            boundary[c.flat_start] = Some(ci);
        }
    }
    boundary[len] = Some(m);
    let mut rel = Vec::with_capacity(len + 1);
    for fc in flat.chars.iter().skip(seg.flat_start).take(len) {
        rel.push(fc.byte_start.saturating_sub(seg.byte_start));
    }
    rel.push(seg.byte_end.saturating_sub(seg.byte_start));
    let ws_mode = segment_white_space(clusters, flat);
    let allow_uax = !params.is_code && !matches!(ws_mode, WhiteSpace::NoWrap | WhiteSpace::Pre);
    let mut acc = BreakAccum::new(m);
    if allow_uax && let Some(seg_text) = flat.text.get(seg.byte_start as usize..seg.byte_end as usize) {
        for (byte_pos, _opp) in unicode_linebreak::linebreaks(seg_text) {
            if byte_pos == 0 || byte_pos >= seg_text.len() {
                continue;
            }
            let local = rel.partition_point(|&b| b < byte_pos as u32);
            if local == 0 || local >= len {
                continue;
            }
            let prev_ch = flat.chars.get(seg.flat_start + local - 1).map(|c| c.ch);
            let next_ch = flat.chars.get(seg.flat_start + local).map(|c| c.ch);
            if matches!(prev_ch, Some('\u{00A0}' | '\u{202F}')) || matches!(next_ch, Some('\u{00A0}' | '\u{202F}')) {
                continue;
            }
            if next_ch.is_some_and(char::is_whitespace) {
                continue;
            }
            if let Some(cpos) = boundary.get(local).copied().flatten()
                && cpos > 0
                && cpos < m
            {
                acc.add_auto(cpos);
            }
        }
    }
    for (ci, c) in clusters.iter().enumerate() {
        if c.is_image {
            if ci > 0 {
                acc.add_auto(ci);
            }
            if ci + 1 < m {
                acc.add_auto(ci + 1);
            }
        }
    }
    let shy_start = flat.shy.partition_point(|&(b, _)| b <= seg.flat_start);
    for &(flat_b, shy_orig) in &flat.shy[shy_start..] {
        if flat_b >= seg.flat_end {
            break;
        }
        let local = flat_b - seg.flat_start;
        if let Some(cpos) = boundary.get(local).copied().flatten()
            && cpos > 0
            && cpos < m
            && let Some(h) = make_hyphen(clusters, cpos - 1, flat, ctx, shy_orig)
        {
            acc.add_hyphen(cpos, h);
        }
    }
    #[cfg(feature = "hyphenation")]
    if allow_dict_hyphenation && allow_uax && params.hyphenate && !params.is_heading {
        add_dictionary_hyphens(seg, clusters, flat, &boundary, &mut acc, ctx, budget)?;
    }
    #[cfg(not(feature = "hyphenation"))]
    let _ = (allow_dict_hyphenation, budget);
    Ok(acc.finish())
}

fn make_hyphen(
    clusters: &[SegCluster],
    cluster_idx: usize,
    flat: &FlatBlock,
    ctx: &mut Ctx<'_>,
    char_offset: u32,
) -> Option<HyphenGlyph> {
    let cluster = clusters.get(cluster_idx)?;
    if cluster.is_image {
        return None;
    }
    let sp_idx = cluster.span?;
    flat.spans.get(sp_idx)?;
    let (gid, width) = ctx.hyphen_glyph(cluster.font_id, cluster.font_size);
    Some(HyphenGlyph {
        span: sp_idx,
        font_id: cluster.font_id,
        font_size: cluster.font_size,
        synth_bold: cluster.synth_bold,
        synth_italic: cluster.synth_italic,
        gid,
        width,
        char_offset,
    })
}

#[cfg(feature = "hyphenation")]
fn choose_hyphen_lang(lang: Option<&str>, ascii_alpha: bool) -> Option<hypher::Lang> {
    let mut iso: Option<[u8; 2]> = None;
    if let Some(s) = lang {
        let b = s.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1].is_ascii_alphabetic() {
            iso = Some([b[0].to_ascii_lowercase(), b[1].to_ascii_lowercase()]);
        }
    }
    if let Some(code) = iso
        && let Some(l) = hypher::Lang::from_iso(code)
    {
        return Some(l);
    }
    let allow_en = match lang {
        None => ascii_alpha,
        Some(s) => {
            let b = s.as_bytes();
            ascii_alpha && b.len() >= 2 && b[0].eq_ignore_ascii_case(&b'e') && b[1].eq_ignore_ascii_case(&b'n')
        }
    };
    if allow_en { hypher::Lang::from_iso(*b"en") } else { None }
}

#[cfg(feature = "hyphenation")]
fn add_dictionary_hyphens(
    seg: &SegmentInfo,
    clusters: &[SegCluster],
    flat: &FlatBlock,
    boundary: &[Option<usize>],
    acc: &mut BreakAccum,
    ctx: &mut Ctx<'_>,
    budget: &mut Budget<'_>,
) -> Result<()> {
    let len = seg.flat_end.saturating_sub(seg.flat_start);
    let m = clusters.len();
    let mut i = 0usize;
    while i < len {
        budget.tick_op()?;
        let Some(fc) = flat.chars.get(seg.flat_start + i) else {
            break;
        };
        if fc.ch.is_whitespace() || fc.image.is_some() {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < len {
            let Some(next) = flat.chars.get(seg.flat_start + j) else {
                break;
            };
            if next.ch.is_whitespace() || next.image.is_some() {
                break;
            }
            j += 1;
        }
        let token_start = i;
        let token_end = j;
        i = j;
        let shy_lo = seg.flat_start + token_start;
        let shy_hi = seg.flat_start + token_end;
        let shy_idx = flat.shy.partition_point(|&(b, _)| b <= shy_lo);
        let has_shy = flat.shy.get(shy_idx).is_some_and(|&(b, _)| b < shy_hi);
        if has_shy {
            continue;
        }
        let mut cs = token_start;
        while cs < token_end {
            match flat.chars.get(seg.flat_start + cs) {
                Some(c) if c.ch.is_alphanumeric() => break,
                _ => cs += 1,
            }
        }
        let mut ce = token_end;
        while ce > cs {
            match flat.chars.get(seg.flat_start + ce - 1) {
                Some(c) if c.ch.is_alphanumeric() => break,
                _ => ce -= 1,
            }
        }
        if ce <= cs {
            continue;
        }
        let mut core = String::new();
        let mut char_count = 0usize;
        let mut all_alpha = true;
        let mut sp_idx: Option<usize> = None;
        let mut same_span = true;
        if let Some(core_chars) = flat.chars.get(seg.flat_start + cs..seg.flat_start + ce) {
            for c in core_chars {
                if c.image.is_some() || !c.ch.is_alphabetic() {
                    all_alpha = false;
                    break;
                }
                match (sp_idx, c.span) {
                    (None, Some(s)) => sp_idx = Some(s),
                    (Some(prev), Some(s)) if prev == s => {}
                    _ => same_span = false,
                }
                core.push(c.ch);
                char_count += 1;
            }
        } else {
            all_alpha = false;
        }
        if !all_alpha || !same_span || char_count < 5 || core.len() > 64 {
            continue;
        }
        let Some(sp_idx) = sp_idx else {
            continue;
        };
        let Some(span) = flat.spans.get(sp_idx) else {
            continue;
        };
        if span.is_mono || matches!(span.white_space, WhiteSpace::NoWrap | WhiteSpace::Pre) {
            continue;
        }
        let lang_str = span.lang.clone();
        let Some(lang) = choose_hyphen_lang(lang_str.as_deref(), core.is_ascii()) else {
            continue;
        };
        let parts: Vec<usize> = hypher::hyphenate_bounded(&core, lang, 2, 3)
            .map(|syl| syl.chars().count())
            .collect();
        let mut acc_chars = 0usize;
        for (part_idx, part_len) in parts.iter().enumerate() {
            acc_chars += *part_len;
            if part_idx + 1 >= parts.len() {
                break;
            }
            if acc_chars < 2 || char_count.saturating_sub(acc_chars) < 3 {
                continue;
            }
            let local_b = cs + acc_chars;
            if let Some(cpos) = boundary.get(local_b).copied().flatten()
                && cpos > 0
                && cpos < m
            {
                let orig = flat
                    .chars
                    .get(seg.flat_start + local_b)
                    .map_or(seg.orig_end, |c| c.orig);
                if let Some(h) = make_hyphen(clusters, cpos - 1, flat, ctx, orig) {
                    acc.add_hyphen(cpos, h);
                }
            }
        }
    }
    Ok(())
}

fn fit_lines(input: &FitInput<'_>, budget: &mut Budget<'_>) -> Result<Vec<LineSpec>> {
    if input.clusters.is_empty() {
        return Ok(Vec::new());
    }
    if input.justify && input.cands.len() <= 401 {
        for pass in 1u8..=3 {
            if let Some(lines) = kp_fit(input, pass, budget)? {
                return Ok(lines);
            }
        }
    }
    greedy_fit(input, budget)
}

#[allow(clippy::needless_range_loop)]
fn kp_fit(input: &FitInput<'_>, pass: u8, budget: &mut Budget<'_>) -> Result<Option<Vec<LineSpec>>> {
    let n = input.cands.len();
    if n < 2 {
        return Ok(None);
    }
    let mut dp: Vec<[Option<DpState>; NUM_KP_STATES]> = vec![[None; NUM_KP_STATES]; n];
    dp[0][1] = Some(DpState {
        cost: 0.0,
        prev: 0,
        prev_state: 1,
    });
    for j in 1..n {
        budget.tick_op()?;
        let end_cand = &input.cands[j];
        if pass == 1 && end_cand.kind == BreakKind::Hyphen {
            continue;
        }
        let is_final = end_cand.kind == BreakKind::End || end_cand.pos == input.clusters.len();
        let is_hyph = end_cand.hyphen.is_some();
        for i in 0..j {
            let start_cand = &input.cands[i];
            if start_cand.pos >= end_cand.pos {
                continue;
            }
            let Some((badness, fitness)) = line_badness(input, start_cand.pos, end_cand, is_final, pass) else {
                continue;
            };
            let base = LINE_PENALTY + badness + if is_hyph { HYPHEN_PENALTY } else { 0.0 };
            let mut line_dem = base * base;
            if is_hyph {
                line_dem += HYPHEN_PENALTY * HYPHEN_PENALTY;
            }
            let row = dp[i];
            for (psi, slot) in row.iter().enumerate() {
                let Some(prev) = slot else {
                    continue;
                };
                let prev_hr = (psi / 4) as u8;
                let prev_fit = (psi % 4) as u8;
                if is_hyph && prev_hr >= 2 {
                    continue;
                }
                let new_hr = if is_hyph { prev_hr + 1 } else { 0 };
                let mut dem = line_dem;
                if is_hyph && prev_hr > 0 {
                    dem += DOUBLE_HYPHEN_DEMERITS;
                }
                if is_final && prev_hr > 0 {
                    dem += FINAL_HYPHEN_DEMERITS;
                }
                if i > 0 && (fitness as i32 - prev_fit as i32).abs() > 1 {
                    dem += ADJ_DEMERITS;
                }
                let cost = prev.cost + dem;
                let state_idx = (new_hr as usize) * 4 + fitness as usize;
                let better = dp[j][state_idx].is_none_or(|cur| cost < cur.cost);
                if better {
                    dp[j][state_idx] = Some(DpState {
                        cost,
                        prev: i as u32,
                        prev_state: psi as u8,
                    });
                }
            }
        }
    }
    let last = n - 1;
    let mut best: Option<(usize, f32)> = None;
    for (psi, slot) in dp[last].iter().enumerate() {
        if let Some(st) = slot
            && best.is_none_or(|(_, cost)| st.cost < cost)
        {
            best = Some((psi, st.cost));
        }
    }
    let Some((best_psi, _)) = best else {
        return Ok(None);
    };
    let mut steps: Vec<(usize, usize)> = Vec::new();
    let mut j = last;
    let mut psi = best_psi;
    let mut guard = 0usize;
    while j > 0 {
        guard += 1;
        if guard > n + 2 {
            return Ok(None);
        }
        let Some(st) = dp[j].get(psi).and_then(|s| *s) else {
            return Ok(None);
        };
        let i = st.prev as usize;
        if i >= j {
            return Ok(None);
        }
        steps.push((i, j));
        j = i;
        psi = st.prev_state as usize;
    }
    steps.reverse();
    let mut lines = Vec::with_capacity(steps.len());
    for (i, j) in steps {
        let start_cand = &input.cands[i];
        let end_cand = &input.cands[j];
        let content_end = input.content_end(start_cand.pos, end_cand);
        let hard_end = end_cand.kind == BreakKind::End || end_cand.pos == input.clusters.len();
        lines.push(LineSpec {
            start: start_cand.pos,
            end: end_cand.pos,
            content_end,
            hyphen: end_cand.hyphen.clone(),
            hard_end,
        });
    }
    if lines.is_empty() { Ok(None) } else { Ok(Some(lines)) }
}

fn line_badness(input: &FitInput<'_>, start: usize, end: &BreakCand, is_final: bool, pass: u8) -> Option<(f32, u8)> {
    let width = input.width_to(start, end);
    let avail = input.line_avail(start);
    if is_final {
        if width > avail + 0.01 {
            return None;
        }
        return Some((0.0, 1));
    }
    let ce = input.content_end(start, end);
    let n_spaces = input
        .space_count_prefix
        .get(ce)
        .copied()
        .unwrap_or(0)
        .saturating_sub(input.space_count_prefix.get(start).copied().unwrap_or(0)) as f32;
    let space_total = (input.space_width_prefix.get(ce).copied().unwrap_or(0.0)
        - input.space_width_prefix.get(start).copied().unwrap_or(0.0))
    .max(0.0);
    let d = avail - width;
    if d >= 0.0 {
        if d <= 1e-3 {
            return Some((0.0, 1));
        }
        // A non-final line with no inter-word glue cannot stretch to fill the measure.
        // Treating it as feasible makes single-word lines look optimal to the DP.
        let stretch = space_total * 0.5;
        if n_spaces <= 0.0 || space_total <= 1e-5 || stretch <= 1e-6 {
            return None;
        }
        let stretch = if pass >= 3 { stretch + 2.0 * input.base_font_size } else { stretch };
        let tol = match pass {
            1 => 1.0,
            2 => 2.0,
            _ => 4.0,
        };
        let ratio = d / stretch;
        if ratio > tol {
            return None;
        }
        let badness = 100.0 * ratio.powi(3);
        let fitness = if ratio <= 0.5 {
            1
        } else if ratio <= 1.0 {
            2
        } else {
            3
        };
        return Some((badness.min(1.0e5), fitness));
    }
    // Line overflows: only shrink inter-word glue, never past its shrink capacity.
    let over = -d;
    if n_spaces > 0.0 && space_total > 1e-5 {
        let shrink = space_total * 0.33;
        if shrink > 1e-6 && over <= shrink + 1e-3 {
            let ratio = (over / shrink).clamp(0.0, 1.0);
            let badness = 100.0 * ratio.powi(3);
            return Some((badness.min(1.0e5), 0));
        }
    }
    None
}

fn greedy_fit(input: &FitInput<'_>, budget: &mut Budget<'_>) -> Result<Vec<LineSpec>> {
    let m = input.clusters.len();
    let mut lines = Vec::new();
    if m == 0 {
        return Ok(lines);
    }
    let mut start_pos = 0usize;
    let mut cursor = 1usize;
    let mut consec_hyphen = 0u8;
    let mut iterations = 0usize;
    while start_pos < m {
        iterations += 1;
        if iterations > m + 32 {
            break;
        }
        budget.tick_op()?;
        let avail = input.line_avail(start_pos);
        let mut best: Option<usize> = None;
        let mut j = cursor;
        while j < input.cands.len() {
            let cand = &input.cands[j];
            if cand.pos <= start_pos {
                j += 1;
                continue;
            }
            if cand.pos > m {
                break;
            }
            let raw = input.prefix.get(cand.pos).copied().unwrap_or(0.0)
                - input.prefix.get(start_pos).copied().unwrap_or(0.0);
            let hyphen_allowed = cand.hyphen.is_some() && consec_hyphen < 2;
            if cand.hyphen.is_none() || hyphen_allowed {
                let w = input.width_to(start_pos, cand);
                if w <= avail + 0.001 {
                    best = Some(j);
                }
            }
            if raw > avail + input.max_space_run + 1.0 && cand.pos > start_pos {
                break;
            }
            j += 1;
        }
        if let Some(bj) = best {
            let cand = &input.cands[bj];
            let content_end = input.content_end(start_pos, cand);
            let hard_end = cand.kind == BreakKind::End || cand.pos == m;
            lines.push(LineSpec {
                start: start_pos,
                end: cand.pos,
                content_end,
                hyphen: cand.hyphen.clone(),
                hard_end,
            });
            consec_hyphen = if cand.hyphen.is_some() {
                consec_hyphen.saturating_add(1)
            } else {
                0
            };
            start_pos = cand.pos;
            cursor = (bj + 1).max(cursor);
            while cursor < input.cands.len() && input.cands[cursor].pos <= start_pos {
                cursor += 1;
            }
            continue;
        }
        let next_idx = (cursor..input.cands.len()).find(|&k| input.cands[k].pos > start_pos);
        let next_pos = next_idx.map_or(m, |k| input.cands[k].pos).clamp(start_pos + 1, m);
        let next_is_hyphen = next_idx.is_some_and(|k| input.cands[k].hyphen.is_some());
        let max_b = if next_is_hyphen && next_pos > start_pos + 1 {
            next_pos - 1
        } else {
            next_pos
        };
        let mut preferred: Option<usize> = None;
        let mut any: Option<usize> = None;
        for b in (start_pos + 1)..=max_b {
            let breaks_cluster = b < m
                && input
                    .clusters
                    .get(b)
                    .is_some_and(|c| c.glyphs.is_empty() && !c.is_image);
            let around_nbsp = input.clusters.get(b.saturating_sub(1)).is_some_and(|c| c.is_nbsp)
                || input.clusters.get(b).is_some_and(|c| c.is_nbsp);
            if breaks_cluster || around_nbsp {
                continue;
            }
            let ce = input.trim_end(start_pos, b);
            let base =
                input.prefix.get(ce).copied().unwrap_or(0.0) - input.prefix.get(start_pos).copied().unwrap_or(0.0);
            if base.max(0.0) > avail + 0.001 {
                continue;
            }
            any = Some(b);
            if input
                .clusters
                .get(b.saturating_sub(1))
                .is_some_and(|c| c.url_delim || c.is_space)
            {
                preferred = Some(b);
            }
        }
        let split = preferred.or(any).unwrap_or_else(|| {
            (start_pos + 1..=m)
                .find(|&b| {
                    b == m
                        || !input
                            .clusters
                            .get(b)
                            .is_some_and(|c| c.glyphs.is_empty() && !c.is_image)
                })
                .unwrap_or(m)
        });
        if split <= start_pos {
            break;
        }
        let content_end = input.trim_end(start_pos, split);
        let hard_end = split == m;
        lines.push(LineSpec {
            start: start_pos,
            end: split,
            content_end,
            hyphen: None,
            hard_end,
        });
        consec_hyphen = 0;
        start_pos = split;
        while cursor < input.cands.len() && input.cands[cursor].pos <= start_pos {
            cursor += 1;
        }
    }
    Ok(lines)
}

fn visual_items(input: &LineInput<'_, '_>, spec: &LineSpec) -> Vec<VisualItem> {
    let clusters = input.clusters;
    let m = clusters.len();
    let mut items: Vec<VisualItem> = Vec::new();
    let hyphen_idx = if spec.hyphen.is_some() && spec.content_end > spec.start {
        Some(spec.content_end - 1)
    } else {
        None
    };
    let mut hyphen_emitted = false;
    if spec.content_end > spec.start {
        let line_start_byte = clusters
            .get(spec.start)
            .map_or(input.seg.byte_start as usize, |c| c.byte_start as usize);
        let line_end_byte = if spec.content_end < m {
            clusters
                .get(spec.content_end)
                .map_or(input.seg.byte_end as usize, |c| c.byte_start as usize)
        } else {
            input.seg.byte_end as usize
        };
        let para = input
            .bidi
            .paragraphs
            .iter()
            .find(|p| p.range.start <= line_start_byte && line_start_byte < p.range.end)
            .or_else(|| {
                input
                    .bidi
                    .paragraphs
                    .iter()
                    .rev()
                    .find(|p| p.range.start <= line_start_byte)
            });
        if let Some(para) = para
            && line_end_byte > line_start_byte
        {
            let (levels, runs) = input.bidi.visual_runs(para, line_start_byte..line_end_byte);
            for run in runs {
                let rtl = levels.get(run.start).is_some_and(|l| l.is_rtl());
                let mut cs: Vec<usize> = (spec.start..spec.content_end)
                    .filter(|&ci| {
                        clusters.get(ci).is_some_and(|c| {
                            let b = c.byte_start as usize;
                            b >= run.start && b < run.end
                        })
                    })
                    .collect();
                if rtl {
                    cs.reverse();
                }
                for ci in cs {
                    if rtl && hyphen_idx == Some(ci) {
                        items.push(VisualItem::Hyphen);
                        hyphen_emitted = true;
                    }
                    items.push(VisualItem::Cluster(ci));
                    if !rtl && hyphen_idx == Some(ci) {
                        items.push(VisualItem::Hyphen);
                        hyphen_emitted = true;
                    }
                }
            }
        } else {
            for ci in spec.start..spec.content_end {
                items.push(VisualItem::Cluster(ci));
                if hyphen_idx == Some(ci) {
                    items.push(VisualItem::Hyphen);
                    hyphen_emitted = true;
                }
            }
        }
    }
    if spec.hyphen.is_some() && !hyphen_emitted {
        items.push(VisualItem::Hyphen);
    }
    items
}

fn run_matches(last: &LineRun, cluster: &SegCluster, span: &SpanInfo) -> bool {
    !last.is_hyphen
        && last.font_id == cluster.font_id
        && last.font_size.to_bits() == cluster.font_size.to_bits()
        && last.weight == span.weight
        && last.color == span.color
        && last.transparent_text == span.transparent_text
        && last.background_color == span.background_color
        && last.underline == span.underline
        && last.line_through == span.line_through
        && last.synthetic_bold == cluster.synth_bold
        && last.synthetic_italic == cluster.synth_italic
        && last.baseline_shift.to_bits() == span.baseline_shift.to_bits()
        && last.link == span.link
}

fn make_line_run(cluster: &SegCluster, span: &SpanInfo, x: f32, width: f32, glyphs: Vec<ShapedGlyph>) -> LineRun {
    LineRun {
        font_id: cluster.font_id,
        font_size: cluster.font_size,
        weight: span.weight,
        color: span.color,
        transparent_text: span.transparent_text,
        background_color: span.background_color,
        underline: span.underline,
        line_through: span.line_through,
        synthetic_bold: cluster.synth_bold,
        synthetic_italic: cluster.synth_italic,
        baseline_shift: span.baseline_shift,
        x,
        width,
        glyphs,
        link: span.link.clone(),
        is_hyphen: false,
    }
}

fn vertical_metrics(fonts: &FontStore, font_id: u32, font_size: f32) -> (f32, f32) {
    if font_id != DEGENERATE_FONT
        && let Some(loaded) = fonts.get(font_id)
    {
        let a = loaded.metrics.ascent * font_size;
        let d = loaded.metrics.descent * font_size;
        if a.is_finite() && d.is_finite() && a > 0.0 && d >= 0.0 {
            return (a, d);
        }
    }
    (0.8 * font_size, 0.2 * font_size)
}

fn assemble_line(
    input: &LineInput<'_, '_>,
    params: &ShapeParams<'_>,
    spec: &LineSpec,
    is_first_line: bool,
    is_last: bool,
) -> ShapedLine {
    let clusters = input.clusters;
    let m = clusters.len();
    let start = spec.start;
    let content_end = spec.content_end;
    let char_start = clusters.get(start).map_or(input.seg.orig_start, |c| c.orig_start);
    let char_end = if spec.end < m {
        clusters.get(spec.end).map_or(input.seg.orig_end, |c| c.orig_start)
    } else {
        input.seg.orig_end
    };
    let items = visual_items(input, spec);
    let natural_width = {
        let mut w =
            input.prefix.get(content_end).copied().unwrap_or(0.0) - input.prefix.get(start).copied().unwrap_or(0.0);
        if w < 0.0 {
            w = 0.0;
        }
        if let Some(h) = &spec.hyphen {
            w += h.width.max(0.0);
        }
        w
    };
    let indent = if is_first_line && input.first_line_indent.is_finite() {
        input.first_line_indent
    } else {
        0.0
    };
    let avail_region = if is_first_line {
        (input.max_width - indent).max(1.0)
    } else {
        input.max_width.max(1.0)
    };
    let region_x = if is_first_line && input.direction == Direction::Ltr {
        indent
    } else {
        0.0
    };
    let n_spaces = if content_end > start {
        input
            .space_count_prefix
            .get(content_end)
            .copied()
            .unwrap_or(0)
            .saturating_sub(input.space_count_prefix.get(start).copied().unwrap_or(0))
    } else {
        0
    };
    let space_total = if content_end > start {
        (input.space_width_prefix.get(content_end).copied().unwrap_or(0.0)
            - input.space_width_prefix.get(start).copied().unwrap_or(0.0))
        .max(0.0)
    } else {
        0.0
    };
    let mut justify_extra = 0.0f32;
    let mut justified = false;
    if params.align == TextAlign::Justify && !spec.hard_end && n_spaces > 0 && space_total > 1e-4 {
        let avg_space = space_total / n_spaces as f32;
        if avg_space > 0.0 {
            let delta = avail_region - natural_width;
            if delta.abs() <= 0.01 {
                justified = true;
            } else {
                let per = delta / n_spaces as f32;
                if per > 0.0 {
                    let max_per = avg_space * 3.5;
                    if per <= max_per + 1e-3 {
                        justify_extra = per;
                        justified = true;
                    }
                } else {
                    let shrink_cap = avg_space * 0.33;
                    if -per <= shrink_cap + 1e-3 {
                        justify_extra = per;
                        justified = true;
                    }
                }
            }
        }
    }
    let actual_width = (natural_width + justify_extra * n_spaces as f32).max(0.0);
    let align_eff = if params.align == TextAlign::Justify {
        if justified && (avail_region - actual_width).abs() < 0.5 {
            TextAlign::Justify
        } else {
            TextAlign::Start
        }
    } else {
        params.align
    };
    let resolved_align = match align_eff {
        TextAlign::Start => {
            if input.direction == Direction::Rtl {
                TextAlign::Right
            } else {
                TextAlign::Left
            }
        }
        TextAlign::End => {
            if input.direction == Direction::Rtl {
                TextAlign::Left
            } else {
                TextAlign::Right
            }
        }
        other => other,
    };
    let align_offset = match resolved_align {
        TextAlign::Right => avail_region - actual_width,
        TextAlign::Center => (avail_region - actual_width) * 0.5,
        _ => 0.0,
    };
    let dx = region_x + align_offset;
    let mut runs: Vec<LineRun> = Vec::new();
    let mut images: Vec<LineImage> = Vec::new();
    let mut pen_x = 0.0f32;
    let mut gap_barrier = false;
    for item in items {
        match item {
            VisualItem::Hyphen => {
                let Some(h) = &spec.hyphen else {
                    continue;
                };
                let Some(span) = input.flat.spans.get(h.span) else {
                    continue;
                };
                let glyph = ShapedGlyph {
                    gid: h.gid,
                    x_offset: 0.0,
                    y_offset: 0.0,
                    x_advance: h.width,
                    cluster_text: "-".to_string(),
                    char_offset: h.char_offset,
                };
                runs.push(LineRun {
                    font_id: h.font_id,
                    font_size: h.font_size,
                    weight: span.weight,
                    color: span.color,
                    transparent_text: span.transparent_text,
                    background_color: span.background_color,
                    underline: span.underline,
                    line_through: span.line_through,
                    synthetic_bold: h.synth_bold,
                    synthetic_italic: h.synth_italic,
                    baseline_shift: span.baseline_shift,
                    x: pen_x,
                    width: h.width,
                    glyphs: vec![glyph],
                    link: span.link.clone(),
                    is_hyphen: true,
                });
                pen_x += h.width.max(0.0);
                gap_barrier = true;
            }
            VisualItem::Cluster(ci) => {
                let Some(cluster) = clusters.get(ci) else {
                    continue;
                };
                if cluster.is_image {
                    if let Some(media) = input.flat.images.get(cluster.image_idx).cloned() {
                        images.push(LineImage {
                            x: pen_x,
                            width: cluster.image_w,
                            height: cluster.image_h,
                            media,
                        });
                        pen_x += cluster.image_w.max(0.0);
                        gap_barrier = true;
                    }
                    continue;
                }
                if cluster.glyphs.is_empty() {
                    continue;
                }
                let Some(sp_idx) = cluster.span else {
                    continue;
                };
                let Some(span) = input.flat.spans.get(sp_idx) else {
                    continue;
                };
                let mut width = cluster.width.max(0.0);
                let mut glyphs = cluster.glyphs.clone();
                if justify_extra != 0.0 && cluster.is_word_space {
                    if let Some(last) = glyphs.last_mut() {
                        last.x_advance = (last.x_advance + justify_extra).max(0.0);
                    }
                    width = (width + justify_extra).max(0.0);
                }
                let can_merge = !gap_barrier && runs.last().is_some_and(|last| run_matches(last, cluster, span));
                if can_merge && let Some(last) = runs.last_mut() {
                    last.glyphs.extend(glyphs);
                    last.width += width;
                    gap_barrier = false;
                    pen_x += width;
                    continue;
                }
                runs.push(make_line_run(cluster, span, pen_x, width, glyphs));
                gap_barrier = false;
                pen_x += width;
            }
        }
    }
    for run in &mut runs {
        run.x += dx;
    }
    for img in &mut images {
        img.x += dx;
    }
    let mut ascent = 0.0f32;
    let mut descent = 0.0f32;
    let mut line_font_size = 0.0f32;
    let mut has_normal = false;
    for run in &runs {
        if run.baseline_shift.abs() > 1e-4 {
            continue;
        }
        if run.font_size.is_finite() && run.font_size > line_font_size {
            line_font_size = run.font_size;
        }
        let (a, d) = vertical_metrics(params.fonts, run.font_id, run.font_size);
        if a > ascent {
            ascent = a;
        }
        if d > descent {
            descent = d;
        }
        has_normal = true;
    }
    if line_font_size <= 0.0 {
        line_font_size = input.base_font_size;
    }
    if !has_normal || ascent <= 0.0 {
        ascent = 0.8 * input.base_font_size;
        if descent <= 0.0 {
            descent = 0.2 * input.base_font_size;
        }
    }
    for img in &images {
        if img.height.is_finite() && img.height > ascent {
            ascent = img.height;
        }
    }
    let content_h = ascent + descent;
    let target_lh = (line_font_size * input.line_height_mult)
        .max(line_font_size * 1.05)
        .max(content_h);
    let line_height = target_lh.max(1.0);
    let baseline_y = (ascent + (target_lh - content_h) * 0.5).max(ascent * 0.85);
    ShapedLine {
        runs,
        images,
        anchors: Vec::new(),
        width: actual_width,
        ascent,
        descent,
        line_height,
        baseline_y,
        char_start,
        char_end,
        ends_with_hyphen: spec.hyphen.is_some(),
        is_last,
    }
}

fn empty_shaped_line(seg: &SegmentInfo, base_fs: f32, line_height_mult: f32, is_last: bool) -> ShapedLine {
    let ascent = 0.8 * base_fs;
    let descent = 0.2 * base_fs;
    let content_h = ascent + descent;
    let line_height = (base_fs * line_height_mult).max(content_h).max(1.0);
    let baseline_y = (ascent + (line_height - content_h) * 0.5).max(ascent * 0.85);
    ShapedLine {
        runs: Vec::new(),
        images: Vec::new(),
        anchors: Vec::new(),
        width: 0.0,
        ascent,
        descent,
        line_height,
        baseline_y,
        char_start: seg.orig_start,
        char_end: seg.orig_end,
        ends_with_hyphen: false,
        is_last,
    }
}

fn assign_anchor_line(lines: &[ShapedLine], off: u32) -> usize {
    if lines.is_empty() {
        return 0;
    }
    if let Some(i) = lines.iter().position(|l| l.char_start <= off && off < l.char_end) {
        return i;
    }
    if let Some(i) = lines.iter().rposition(|l| l.char_start <= off) {
        return i;
    }
    lines.len() - 1
}
