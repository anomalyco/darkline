//! Built-in non-PDF format plugins: the deterministic test format and EPUB.

#[cfg(feature = "format-epub")]
pub mod epub;
#[cfg(any(test, feature = "test-format"))]
pub mod test_format;