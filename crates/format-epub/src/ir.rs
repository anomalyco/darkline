//! Compact, immutable, UI-free intermediate representation (`BookIr`) of one EPUB chapter,
//! plus the bounded computed typographic style shared by `style`, `xhtml`, `shape`, and `layout`.

use crate::types::Color;

/// Base text direction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Direction {
    #[default]
    Ltr,
    Rtl,
    Auto,
}

/// Horizontal text alignment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextAlign {
    #[default]
    Start,
    End,
    Left,
    Right,
    Center,
    Justify,
}

/// Font slant.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FontStyle {
    #[default]
    Normal,
    Italic,
}

/// Inline vertical alignment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum VerticalAlign {
    #[default]
    Baseline,
    Super,
    Sub,
    Middle,
    Top,
    Bottom,
}

/// Whitespace handling mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WhiteSpace {
    #[default]
    Normal,
    NoWrap,
    Pre,
    PreWrap,
    PreLine,
}

/// Text case transformation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextTransform {
    #[default]
    None,
    Uppercase,
    Lowercase,
    Capitalize,
}

/// Canonical display category.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Display {
    #[default]
    Block,
    Inline,
    InlineBlock,
    ListItem,
    Table,
    TableRow,
    TableCell,
    TableHeaderGroup,
    TableRowGroup,
    TableFooterGroup,
    TableCaption,
    None,
}

/// Float side (used for drop caps and inset figures).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FloatSide {
    #[default]
    None,
    Left,
    Right,
}

/// Clear side.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ClearSide {
    #[default]
    None,
    Left,
    Right,
    Both,
}

/// Canonical page-break control (merges `break-*`, `page-break-*`, `-webkit-column-break-*`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BreakRule {
    #[default]
    Auto,
    Avoid,
    Page,
}

/// List marker style.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ListStyle {
    #[default]
    Disc,
    Circle,
    Square,
    Decimal,
    DecimalLeadingZero,
    LowerAlpha,
    UpperAlpha,
    LowerRoman,
    UpperRoman,
    None,
}

/// Border line style.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BorderStyle {
    #[default]
    None,
    Solid,
    Dashed,
    Dotted,
    Double,
}

/// Single border edge.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BorderEdge {
    pub width_pt: f32,
    pub style: BorderStyle,
    pub color: Option<Color>,
}

impl BorderEdge {
    pub fn visible(self) -> bool {
        self.width_pt > 0.0 && self.style != BorderStyle::None && self.color.is_none_or(|c| !c.is_transparent())
    }
}

/// Four-sided box measurement in points (or `auto` for horizontal centering).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Edges {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

/// Four-sided border.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Borders {
    pub top: BorderEdge,
    pub right: BorderEdge,
    pub bottom: BorderEdge,
    pub left: BorderEdge,
}

/// Length that may be absolute points or a percentage of the containing block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Dim {
    Pt(f32),
    Percent(f32),
}

impl Dim {
    pub fn resolve(self, basis: f32) -> f32 {
        match self {
            Self::Pt(v) => v,
            Self::Percent(p) => basis * (p / 100.0),
        }
    }
}

/// Positioning mode (only `Absolute` is acted on in fixed-layout viewports).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Position {
    #[default]
    Static,
    Relative,
    Absolute,
}

/// Background-size mode.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum BgSize {
    #[default]
    Auto,
    Cover,
    Contain,
    Explicit(Option<Dim>, Option<Dim>),
}

/// Hyphenation preference from author styles.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Hyphens {
    #[default]
    Auto,
    Manual,
    None,
}

/// An `@font-face` declaration discovered in a stylesheet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FontFaceRule {
    pub family: String,
    /// Resolved container-root-relative path (or `data:` URI).
    pub src: String,
    pub weight: u16,
    pub italic: bool,
}

/// Resolved typographic & box style for an element or inline span.
///
/// `font_size_pt` is computed at a nominal 12 pt root before layout scales by the user's
/// `LayoutOptions::font_size_pt / 12.0` (so `ChapterIr` is reusable across font-size reflows!).
#[derive(Clone, Debug, PartialEq)]
pub struct ComputedStyle {
    pub display: Display,
    pub font_families: Vec<String>,
    /// True for `pre`, `code`, `kbd`, `samp`, `tt`, or explicit `monospace` generic family.
    pub is_monospace: bool,
    /// Font size in points relative to a 12 pt nominal body (1rem = 12 pt).
    pub font_size_pt: f32,
    /// 100..=900 (400 normal, 700 bold).
    pub font_weight: u16,
    pub font_style: FontStyle,
    pub small_caps: bool,
    /// Optional explicit unitless line-height multiplier (e.g. 1.4).
    pub line_height: Option<f32>,
    pub letter_spacing_pt: f32,
    pub word_spacing_pt: f32,
    /// Foreground color (`None` means default ink, black before `PageTheme`).
    pub color: Option<Color>,
    /// True when author explicitly set `color: transparent` (keep searchable, do not paint).
    pub transparent_text: bool,
    pub background_color: Option<Color>,
    /// Resolved container-root-relative image path or `data:` URI.
    pub background_image: Option<String>,
    pub background_size: BgSize,
    pub text_align: TextAlign,
    pub text_align_explicit: bool,
    pub text_indent_pt: f32,
    pub underline: bool,
    pub line_through: bool,
    pub text_transform: TextTransform,
    pub vertical_align: VerticalAlign,
    pub white_space: WhiteSpace,
    pub hyphens: Hyphens,
    pub margin: Edges,
    pub margin_left_auto: bool,
    pub margin_right_auto: bool,
    pub padding: Edges,
    pub border: Borders,
    pub border_radius_pt: f32,
    pub border_collapse: bool,
    pub border_spacing_pt: f32,
    pub width: Option<Dim>,
    pub min_width: Option<Dim>,
    pub max_width: Option<Dim>,
    pub height: Option<Dim>,
    pub max_height: Option<Dim>,
    pub float: FloatSide,
    pub clear: ClearSide,
    pub list_style: ListStyle,
    pub break_before: BreakRule,
    pub break_after: BreakRule,
    pub break_inside: BreakRule,
    pub widows: u8,
    pub orphans: u8,
    pub direction: Direction,
    pub lang: Option<String>,
    pub opacity: f32,
    pub position: Position,
    pub left: Option<Dim>,
    pub top: Option<Dim>,
    pub right: Option<Dim>,
    pub bottom: Option<Dim>,
    pub z_index: i32,
}

/// Nominal body font size (1rem) used when building `ChapterIr`.
pub const NOMINAL_ROOT_PT: f32 = 12.0;

impl Default for ComputedStyle {
    fn default() -> Self {
        Self {
            display: Display::Block,
            font_families: Vec::new(),
            is_monospace: false,
            font_size_pt: NOMINAL_ROOT_PT,
            font_weight: 400,
            font_style: FontStyle::Normal,
            small_caps: false,
            line_height: None,
            letter_spacing_pt: 0.0,
            word_spacing_pt: 0.0,
            color: None,
            transparent_text: false,
            background_color: None,
            background_image: None,
            background_size: BgSize::Auto,
            text_align: TextAlign::Start,
            text_align_explicit: false,
            text_indent_pt: 0.0,
            underline: false,
            line_through: false,
            text_transform: TextTransform::None,
            vertical_align: VerticalAlign::Baseline,
            white_space: WhiteSpace::Normal,
            hyphens: Hyphens::Auto,
            margin: Edges::default(),
            margin_left_auto: false,
            margin_right_auto: false,
            padding: Edges::default(),
            border: Borders::default(),
            border_radius_pt: 0.0,
            border_collapse: false,
            border_spacing_pt: 1.5,
            width: None,
            min_width: None,
            max_width: None,
            height: None,
            max_height: None,
            float: FloatSide::None,
            clear: ClearSide::None,
            list_style: ListStyle::Disc,
            break_before: BreakRule::Auto,
            break_after: BreakRule::Auto,
            break_inside: BreakRule::Auto,
            widows: 2,
            orphans: 2,
            direction: Direction::Ltr,
            lang: None,
            opacity: 1.0,
            position: Position::Static,
            left: None,
            top: None,
            right: None,
            bottom: None,
            z_index: 0,
        }
    }
}

impl ComputedStyle {
    /// Inherit only the inheritable typographic properties from `parent`.
    pub fn inherit_from(parent: &Self) -> Self {
        Self {
            font_families: parent.font_families.clone(),
            is_monospace: parent.is_monospace,
            font_size_pt: parent.font_size_pt,
            font_weight: parent.font_weight,
            font_style: parent.font_style,
            small_caps: parent.small_caps,
            line_height: parent.line_height,
            letter_spacing_pt: parent.letter_spacing_pt,
            word_spacing_pt: parent.word_spacing_pt,
            color: parent.color,
            transparent_text: parent.transparent_text,
            text_align: parent.text_align,
            text_align_explicit: parent.text_align_explicit,
            text_indent_pt: parent.text_indent_pt,
            underline: parent.underline,
            line_through: parent.line_through,
            text_transform: parent.text_transform,
            white_space: parent.white_space,
            hyphens: parent.hyphens,
            list_style: parent.list_style,
            border_collapse: parent.border_collapse,
            border_spacing_pt: parent.border_spacing_pt,
            widows: parent.widows,
            orphans: parent.orphans,
            direction: parent.direction,
            lang: parent.lang.clone(),
            ..Self::default()
        }
    }

    #[allow(dead_code)]
    pub fn is_bold(&self) -> bool {
        self.font_weight >= 600
    }

    pub fn is_italic(&self) -> bool {
        self.font_style == FontStyle::Italic
    }
}

/// Compact inline style carried by each inline run.
#[derive(Clone, Debug, PartialEq)]
pub struct InlineStyle {
    pub font_families: Vec<String>,
    pub is_monospace: bool,
    pub font_size_pt: f32,
    pub font_weight: u16,
    pub italic: bool,
    pub small_caps: bool,
    pub letter_spacing_pt: f32,
    pub word_spacing_pt: f32,
    pub color: Option<Color>,
    pub transparent_text: bool,
    pub background_color: Option<Color>,
    pub underline: bool,
    pub line_through: bool,
    pub vertical_align: VerticalAlign,
    pub white_space: WhiteSpace,
    pub lang: Option<String>,
    pub is_link: bool,
}

impl InlineStyle {
    pub fn from_computed(s: &ComputedStyle, is_link: bool) -> Self {
        Self {
            font_families: s.font_families.clone(),
            is_monospace: s.is_monospace,
            font_size_pt: s.font_size_pt,
            font_weight: s.font_weight,
            italic: s.is_italic(),
            small_caps: s.small_caps,
            letter_spacing_pt: s.letter_spacing_pt,
            word_spacing_pt: s.word_spacing_pt,
            color: s.color,
            transparent_text: s.transparent_text,
            background_color: s.background_color,
            underline: s.underline,
            line_through: s.line_through,
            vertical_align: s.vertical_align,
            white_space: s.white_space,
            lang: s.lang.clone(),
            is_link,
        }
    }

    #[allow(dead_code)]
    pub fn is_bold(&self) -> bool {
        self.font_weight >= 600
    }
}

/// Resolved hyperlink attached to an inline run or image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InlineLink {
    /// Raw or resolved target: either container-root-relative path + fragment, or external URI.
    pub target: crate::types::LinkTarget,
    pub is_noteref: bool,
}

/// Reference to a raster image or SVG (external in container or inline markup).
#[derive(Clone, Debug, PartialEq)]
pub enum MediaKind {
    /// Container-root-relative path or `data:` URI (raster or `.svg`).
    Path(String),
    /// Inline `<svg>...</svg>` XML text plus the containing chapter's directory/path for relative `<image>` refs.
    InlineSvg { xml: String, base_path: String },
}

#[derive(Clone, Debug, PartialEq)]
pub struct MediaRef {
    pub kind: MediaKind,
    pub alt: String,
    pub width: Option<Dim>,
    pub height: Option<Dim>,
    pub max_width: Option<Dim>,
    pub max_height: Option<Dim>,
    pub link: Option<InlineLink>,
}

/// Inline content item inside a paragraph, heading, or code block.
#[derive(Clone, Debug, PartialEq)]
pub enum Inline {
    Text {
        text: String,
        style: InlineStyle,
        link: Option<InlineLink>,
    },
    Break,
    Image(MediaRef),
    Anchor(String),
}

/// One item in an ordered or unordered list.
#[derive(Clone, Debug, PartialEq)]
pub struct ListItem {
    pub anchors: Vec<String>,
    pub value: Option<i32>,
    pub style: ComputedStyle,
    pub blocks: Vec<Block>,
}

/// One cell in a table row.
#[derive(Clone, Debug, PartialEq)]
pub struct TableCell {
    pub anchors: Vec<String>,
    pub is_header: bool,
    pub colspan: usize,
    pub rowspan: usize,
    pub style: ComputedStyle,
    pub blocks: Vec<Block>,
}

/// One row in a table.
#[derive(Clone, Debug, PartialEq)]
pub struct TableRow {
    pub anchors: Vec<String>,
    pub style: ComputedStyle,
    pub cells: Vec<TableCell>,
}

/// Parsed table node.
#[derive(Clone, Debug, PartialEq)]
pub struct Table {
    pub caption: Vec<Inline>,
    pub col_widths: Vec<Option<Dim>>,
    pub header_rows: Vec<TableRow>,
    pub body_rows: Vec<TableRow>,
    pub footer_rows: Vec<TableRow>,
}

/// Block-level node in a chapter.
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    /// Monotonic ordinal within the chapter (used by `FlowLocation::block`).
    pub id: u32,
    /// Fragment identifiers (`id` and legacy `name`) anchored at the top of this block.
    pub anchors: Vec<String>,
    pub style: ComputedStyle,
    pub kind: BlockKind,
}

#[derive(Clone, Debug, PartialEq)]
pub enum BlockKind {
    Heading { level: u8, inlines: Vec<Inline> },
    Paragraph { inlines: Vec<Inline> },
    CodeBlock { inlines: Vec<Inline> },
    Blockquote { blocks: Vec<Block> },
    List { ordered: bool, start: i32, items: Vec<ListItem> },
    Rule,
    Image(MediaRef),
    Figure { blocks: Vec<Block>, caption: Vec<Block> },
    Table(Box<Table>),
    Container { blocks: Vec<Block> },
}

/// Fixed-layout viewport declared by `<meta name="viewport">` or root SVG `viewBox`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport {
    pub width: f32,
    pub height: f32,
}

/// Parsed, style-resolved chapter ready for layout.
#[derive(Clone, Debug, Default)]
pub struct ChapterIr {
    #[allow(dead_code)]
    pub title: Option<String>,
    pub base_path: String,
    pub body_style: ComputedStyle,
    pub viewport: Option<Viewport>,
    pub blocks: Vec<Block>,
    pub font_faces: Vec<FontFaceRule>,
    /// True when the chapter structurally contains only a single cover image/SVG and no text.
    pub is_single_image_page: bool,
    pub approx_bytes: usize,
}
