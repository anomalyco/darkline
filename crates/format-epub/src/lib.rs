#![forbid(unsafe_code)]
//! Pure-Rust, UI-free native EPUB 2/3 parser, typesetter, and paginator.
//!
//! No HTML/CSS/browser runtime, no network or filesystem access, and no `unsafe` code.

mod book;
mod budget;
mod container;
mod drm;
mod error;
mod fonts;
mod image;
mod ir;
mod layout;
mod package;
mod sanitize;
mod shape;
mod style;
mod svg;
mod types;
mod woff;
mod xhtml;

pub use book::{EpubBook, EpubLayout};
pub use budget::{Budget, CancelFn, Limits};
pub use container::probe;
pub use error::{DrmScheme, Error, Result};
pub use types::{
    BlockSpan, ChapterLayout, ChapterSummary, Color, DecodedImage, DrawCmd, FillRule, FlowLocation, FontFace, FontMeta,
    FontProvider, GenericFamily, Gradient, GradientStop, LayoutAlign, LayoutFont, LayoutKey, LayoutOptions, LineCap,
    LineJoin, LinkTarget, Metadata, NotePreview, PageLayout, PageLink, PageProgression, PageSpread, PaginationMode,
    PaginationState, Paint, PositionedGlyph, Rect, ResolvedTocEntry, SemanticEntry, SemanticRole, SharedBytes,
    StrokeStyle, TextGlyph, TocEntry,
};
