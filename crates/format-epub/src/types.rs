//! Shared, UI-free value types describing EPUB metadata, layout options, and rendered pages.

use kurbo::{Affine, BezPath};
use rustc_hash::FxHashMap;
use std::sync::Arc;

/// Shared immutable byte buffer (memory-mapped file or owned `Vec<u8>`).
pub type SharedBytes = Arc<dyn AsRef<[u8]> + Send + Sync>;

/// A font file's bytes and the face index inside a collection (`.ttc`).
pub type FontFace = (SharedBytes, u32);

/// Generic typographic family requested from the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GenericFamily {
    Serif,
    Sans,
    Mono,
}

/// Host-supplied font lookup so this crate stays free of OS font-discovery dependencies.
pub trait FontProvider: Send + Sync {
    /// Look up a named family near the requested weight and slant.
    fn family(&self, name: &str, bold: bool, italic: bool) -> Option<FontFace>;
    /// Look up the host's default face for a generic family.
    fn generic(&self, family: GenericFamily, bold: bool, italic: bool) -> Option<FontFace>;
    /// Look up a fallback face covering `ch` for the given ISO 15924 script and optional BCP 47 tag.
    fn covering(&self, ch: char, script: [u8; 4], lang: Option<&str>) -> Option<FontFace>;
}

/// User-selected typeface override for reflowable books.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum LayoutFont {
    Publisher,
    Serif,
    Sans,
    Mono,
    Named(String),
}

/// User-selected paragraph alignment override for reflowable books.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LayoutAlign {
    Publisher,
    Start,
    Justify,
}

/// How a reflowable chapter is divided into pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PaginationMode {
    Paginated,
    ContinuousChapter,
}

/// Layout parameters for a reflowable EPUB snapshot (coordinates in points, 72 pt = 1 in).
#[derive(Clone, Debug, PartialEq)]
pub struct LayoutOptions {
    pub page_width_pt: f32,
    pub page_height_pt: f32,
    pub font: LayoutFont,
    pub font_size_pt: f32,
    pub line_height: f32,
    pub margin_horizontal_pt: f32,
    pub margin_vertical_pt: f32,
    pub align: LayoutAlign,
    pub hyphenate: bool,
    pub publisher_styles: bool,
    pub pagination: PaginationMode,
    pub eager: bool,
}

impl Default for LayoutOptions {
    fn default() -> Self {
        Self {
            page_width_pt: 420.0,
            page_height_pt: 595.0,
            font: LayoutFont::Publisher,
            font_size_pt: 12.0,
            line_height: 1.45,
            margin_horizontal_pt: 48.0,
            margin_vertical_pt: 42.0,
            align: LayoutAlign::Publisher,
            hyphenate: true,
            publisher_styles: true,
            pagination: PaginationMode::Paginated,
            eager: false,
        }
    }
}

impl LayoutOptions {
    /// Return a copy with finite, safe bounds clamped so layout can never divide by zero or stall.
    pub fn sanitized(&self) -> Self {
        let page_width_pt = if self.page_width_pt.is_finite() { self.page_width_pt.clamp(120.0, 2880.0) } else { 420.0 };
        let page_height_pt = if self.page_height_pt.is_finite() { self.page_height_pt.clamp(120.0, 4320.0) } else { 595.0 };
        let font_size_pt = if self.font_size_pt.is_finite() { self.font_size_pt.clamp(6.0, 48.0) } else { 12.0 };
        let line_height = if self.line_height.is_finite() { self.line_height.clamp(0.95, 3.0) } else { 1.45 };
        let max_mh = (page_width_pt * 0.35).max(8.0);
        let max_mv = (page_height_pt * 0.35).max(8.0);
        let margin_horizontal_pt = if self.margin_horizontal_pt.is_finite() {
            self.margin_horizontal_pt.clamp(0.0, max_mh)
        } else {
            48.0_f32.min(max_mh)
        };
        let margin_vertical_pt = if self.margin_vertical_pt.is_finite() {
            self.margin_vertical_pt.clamp(0.0, max_mv)
        } else {
            42.0_f32.min(max_mv)
        };
        Self {
            page_width_pt,
            page_height_pt,
            font: self.font.clone(),
            font_size_pt,
            line_height,
            margin_horizontal_pt,
            margin_vertical_pt,
            align: self.align,
            hyphenate: self.hyphenate,
            publisher_styles: self.publisher_styles,
            pagination: self.pagination,
            eager: self.eager,
        }
    }

    /// Stable hashable key ignoring `eager`.
    pub fn cache_key(&self) -> LayoutKey {
        let s = self.sanitized();
        LayoutKey {
            w: s.page_width_pt.to_bits(),
            h: s.page_height_pt.to_bits(),
            font: s.font,
            size: s.font_size_pt.to_bits(),
            lh: s.line_height.to_bits(),
            mh: s.margin_horizontal_pt.to_bits(),
            mv: s.margin_vertical_pt.to_bits(),
            align: s.align,
            hyphenate: s.hyphenate,
            publisher_styles: s.publisher_styles,
            pagination: s.pagination,
        }
    }
}

/// Hashable key for [`LayoutOptions`] (excluding `eager`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LayoutKey {
    pub w: u32,
    pub h: u32,
    pub font: LayoutFont,
    pub size: u32,
    pub lh: u32,
    pub mh: u32,
    pub mv: u32,
    pub align: LayoutAlign,
    pub hyphenate: bool,
    pub publisher_styles: bool,
    pub pagination: PaginationMode,
}

/// Whether all spine items have been laid out to exact page counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaginationState {
    Exact,
    Provisional { laid_out: usize, total_spine: usize },
}

/// Stable reading position inside a reflowable publication.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct FlowLocation {
    pub spine: u32,
    pub block: u32,
    pub char_offset: u32,
    pub anchor: Option<String>,
}

/// Spine `page-progression-direction`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PageProgression {
    #[default]
    Default,
    Ltr,
    Rtl,
}

/// Per-spine spread placement hint.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PageSpread {
    #[default]
    Auto,
    Left,
    Right,
    Center,
}

/// Publication metadata parsed from the OPF package document.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Metadata {
    pub version: String,
    pub title: Option<String>,
    pub creators: Vec<String>,
    pub subjects: Vec<String>,
    pub description: Option<String>,
    pub publisher: Option<String>,
    pub date: Option<String>,
    pub modified: Option<String>,
    pub languages: Vec<String>,
    pub unique_identifier: Option<String>,
    pub identifiers: Vec<String>,
    pub progression: PageProgression,
    pub fixed_layout: bool,
    pub cover_path: Option<String>,
}

impl Metadata {
    pub fn primary_language(&self) -> Option<&str> {
        self.languages.first().map(String::as_str)
    }
    pub fn author_string(&self) -> Option<String> {
        if self.creators.is_empty() { None } else { Some(self.creators.join(", ")) }
    }
}

/// Unresolved table-of-contents node (relative to spine index and optional fragment).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TocEntry {
    pub title: String,
    pub spine: Option<u32>,
    pub anchor: Option<String>,
    pub external_uri: Option<String>,
    pub children: Vec<TocEntry>,
}

/// Table-of-contents node resolved against a specific [`crate::EpubLayout`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ResolvedTocEntry {
    pub title: String,
    pub page: Option<usize>,
    pub top: Option<f32>,
    pub external_uri: Option<String>,
    pub children: Vec<ResolvedTocEntry>,
}

/// Extracted preview of a footnote or endnote target.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NotePreview {
    pub title: Option<String>,
    pub text: String,
    pub page: Option<usize>,
    pub top: Option<f32>,
}

/// Axis-aligned rectangle in page-space points (origin top-left, Y down).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl Rect {
    pub const fn new(x0: f32, y0: f32, x1: f32, y1: f32) -> Self {
        Self { x0, y0, x1, y1 }
    }
    pub fn width(self) -> f32 {
        (self.x1 - self.x0).max(0.0)
    }
    pub fn height(self) -> f32 {
        (self.y1 - self.y0).max(0.0)
    }
    pub fn is_empty(self) -> bool {
        !(self.x1 > self.x0 && self.y1 > self.y0)
    }
    pub fn is_finite(self) -> bool {
        self.x0.is_finite() && self.y0.is_finite() && self.x1.is_finite() && self.y1.is_finite()
    }
    pub fn translate(self, dx: f32, dy: f32) -> Self {
        Self { x0: self.x0 + dx, y0: self.y0 + dy, x1: self.x1 + dx, y1: self.y1 + dy }
    }
    pub fn to_kurbo(self) -> kurbo::Rect {
        kurbo::Rect::new(f64::from(self.x0), f64::from(self.y0), f64::from(self.x1), f64::from(self.y1))
    }
}

/// Straight-alpha sRGB color.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Color(pub [u8; 4]);

impl Color {
    pub const BLACK: Self = Self([0, 0, 0, 255]);
    pub const WHITE: Self = Self([255, 255, 255, 255]);
    pub const TRANSPARENT: Self = Self([0, 0, 0, 0]);
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self([r, g, b, a])
    }
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self([r, g, b, 255])
    }
    pub fn with_alpha_mul(self, factor: f32) -> Self {
        let a = (f32::from(self.0[3]) * factor.clamp(0.0, 1.0)).round().clamp(0.0, 255.0) as u8;
        Self([self.0[0], self.0[1], self.0[2], a])
    }
    pub const fn is_transparent(self) -> bool {
        self.0[3] == 0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FillRule {
    #[default]
    NonZero,
    EvenOdd,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineCap {
    #[default]
    Butt,
    Round,
    Square,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineJoin {
    #[default]
    Miter,
    Round,
    Bevel,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StrokeStyle {
    pub width: f32,
    pub cap: LineCap,
    pub join: LineJoin,
    pub miter_limit: f32,
    pub dash: Vec<f64>,
    pub dash_offset: f64,
}

impl Default for StrokeStyle {
    fn default() -> Self {
        Self { width: 1.0, cap: LineCap::Butt, join: LineJoin::Miter, miter_limit: 4.0, dash: Vec::new(), dash_offset: 0.0 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GradientStop {
    pub offset: f32,
    pub color: Color,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Gradient {
    Linear { x1: f32, y1: f32, x2: f32, y2: f32, stops: Vec<GradientStop>, transform: Affine },
    Radial { cx: f32, cy: f32, r: f32, fx: f32, fy: f32, stops: Vec<GradientStop>, transform: Affine },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Paint {
    Solid(Color),
    Gradient(Gradient),
}

/// Decoded straight-alpha RGBA8 raster image.
#[derive(Clone, Debug)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<[u8]>,
    pub has_alpha: bool,
}

/// A single positioned glyph inside a [`DrawCmd::GlyphRun`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PositionedGlyph {
    pub gid: u32,
    /// Glyph origin X in page-space points.
    pub x: f32,
    /// Glyph baseline Y in page-space points (Y down).
    pub y: f32,
}

/// Backend-neutral drawing command in page-space points (origin top-left, Y down).
#[derive(Clone, Debug)]
pub enum DrawCmd {
    FillRect {
        rect: Rect,
        color: Color,
        is_text: bool,
    },
    FillPath {
        path: BezPath,
        fill_rule: FillRule,
        paint: Paint,
        transform: Affine,
        is_text: bool,
    },
    StrokePath {
        path: BezPath,
        stroke: StrokeStyle,
        paint: Paint,
        transform: Affine,
    },
    GlyphRun {
        font_id: u32,
        font_size: f32,
        color: Color,
        glyphs: Vec<PositionedGlyph>,
        synthetic_italic: bool,
        synthetic_bold: bool,
    },
    /// Reference to a raster image stored in the container (or `data:` URI) decoded lazily.
    Image {
        rect: Rect,
        image_key: String,
        is_cover: bool,
        is_paper_sized: bool,
    },
    /// Inline decoded raster image (for example, an embedded `data:` image inside an SVG).
    InlineImage {
        rect: Rect,
        image: Arc<DecodedImage>,
        is_cover: bool,
        is_paper_sized: bool,
    },
    PushClipRect(Rect),
    PushClipPath {
        path: BezPath,
        transform: Affine,
    },
    PopClip,
    PushOpacity(f32),
    PopOpacity,
}

/// One selectable/searchable glyph or cluster on a laid-out page.
#[derive(Clone, Debug, PartialEq)]
pub struct TextGlyph {
    pub text: String,
    pub rect: Rect,
    pub size: f32,
    pub font_id: u32,
    pub weight: u16,
    pub invisible: bool,
}

/// Metadata for a loaded font face, keyed by `font_id`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FontMeta {
    pub id: u32,
    pub name: String,
    pub bold: bool,
    pub italic: bool,
    pub mono: bool,
}

/// Target of a hyperlink on a laid-out page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkTarget {
    Internal { spine: u32, anchor: Option<String> },
    External(String),
}

/// Clickable/hoverable hyperlink rectangle on a laid-out page.
#[derive(Clone, Debug, PartialEq)]
pub struct PageLink {
    pub rect: Rect,
    pub target: LinkTarget,
    pub is_noteref: bool,
}

/// Vertical span of a block (or fragment of a block) on a page, for `anchor_at` / `locate`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlockSpan {
    pub block: u32,
    pub char_start: u32,
    pub char_end: u32,
    pub y_top: f32,
    pub y_bottom: f32,
}

/// The meaning of one laid-out semantic node for assistive technology.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SemanticRole {
    /// A heading, `level` in `1..=6`.
    Heading { level: u8 },
    Paragraph,
    Link,
    Figure,
    List,
    ListItem,
    Table,
    Row,
    HeaderCell,
    DataCell,
    Group,
}

/// One semantic node laid out in page space, stored in preorder on its page.
#[derive(Clone, Debug, PartialEq)]
pub struct SemanticEntry {
    pub role: SemanticRole,
    pub rect: Rect,
    pub label: String,
    /// Nesting depth in the page's preorder tree (0 at the top level).
    pub depth: u16,
}

/// One completely laid-out page.
#[derive(Clone, Debug)]
pub struct PageLayout {
    pub width: f32,
    pub height: f32,
    pub cmds: Vec<DrawCmd>,
    pub glyphs: Vec<TextGlyph>,
    pub images: Vec<Rect>,
    pub rules: Vec<Rect>,
    pub links: Vec<PageLink>,
    pub anchors: Vec<(String, f32)>,
    pub blocks: Vec<BlockSpan>,
    pub start: FlowLocation,
    pub is_fxl: bool,
    pub spread: PageSpread,
    /// Structured page semantics in preorder, bounded by the layout's own limits.
    pub semantics: Vec<SemanticEntry>,
    pub semantics_truncated: bool,
}

impl PageLayout {
    pub fn approx_bytes(&self) -> usize {
        let mut n = std::mem::size_of::<Self>();
        n += self.cmds.len() * std::mem::size_of::<DrawCmd>();
        for c in &self.cmds {
            match c {
                DrawCmd::GlyphRun { glyphs, .. } => n += glyphs.len() * std::mem::size_of::<PositionedGlyph>(),
                DrawCmd::FillPath { path, .. } | DrawCmd::StrokePath { path, .. } | DrawCmd::PushClipPath { path, .. } => {
                    n += std::mem::size_of_val(path.elements());
                }
                DrawCmd::Image { image_key, .. } => n += image_key.len(),
                DrawCmd::InlineImage { image, .. } => n += image.rgba.len(),
                _ => {}
            }
        }
        n += self.glyphs.len() * (std::mem::size_of::<TextGlyph>() + 4);
        n += self.images.len() * std::mem::size_of::<Rect>();
        n += self.rules.len() * std::mem::size_of::<Rect>();
        n += self.links.len() * (std::mem::size_of::<PageLink>() + 16);
        n += self.anchors.len() * 32;
        n += self.blocks.len() * std::mem::size_of::<BlockSpan>();
        n += self.semantics.len() * (std::mem::size_of::<SemanticEntry>() + 4);
        for entry in &self.semantics {
            n += entry.label.len();
        }
        n
    }
}

/// All laid-out pages of a single spine item.
#[derive(Clone, Debug)]
pub struct ChapterLayout {
    pub spine: u32,
    pub pages: Vec<PageLayout>,
    /// Fragment id -> `(local_page_index, y_top_pt)`.
    pub anchors: FxHashMap<String, (usize, f32)>,
    pub approx_bytes: usize,
}

/// Compact summary retained for every settled spine item even after its full [`ChapterLayout`]
/// is evicted from the LRU cache.
#[derive(Clone, Debug)]
pub struct ChapterSummary {
    pub page_count: usize,
    pub page_sizes: Vec<(f32, f32)>,
    pub page_starts: Vec<FlowLocation>,
    pub anchors: FxHashMap<String, (usize, f32)>,
}

impl ChapterSummary {
    pub fn from_layout(ch: &ChapterLayout) -> Self {
        Self {
            page_count: ch.pages.len().max(1),
            page_sizes: ch.pages.iter().map(|p| (p.width, p.height)).collect(),
            page_starts: ch.pages.iter().map(|p| p.start.clone()).collect(),
            anchors: ch.anchors.clone(),
        }
    }
}
