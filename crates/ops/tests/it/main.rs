//! reader-ops' integration tests.
//! Each file here was its own test binary, linked on its own; one binary links once.

mod actions;
mod annots;
mod audit;
mod common;
mod direct_edit;
mod files;
mod forms;
mod image_pages;
mod journal;
mod limits;
mod links_ocg;
mod markup_summary;
mod measure;
mod media;
mod overlay_replace_pages;
mod page_images_hit;
mod print;
mod redact;
mod redact_leaks;
#[cfg(feature = "jpeg-encode")]
mod reduce;
mod repair;
mod scripts;
mod standards;
mod table_edit;
mod text;
mod tool_palette;
mod zeroize;
