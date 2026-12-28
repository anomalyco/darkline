//! Errors with stable, machine-readable codes (the CLI prints `code()`).

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ErrorKind {
    /// Reading the file failed.
    Io,
    /// The bytes are not a PDF the engine can parse.
    InvalidPdf,
    /// The file is a PDF cut short, and none of its pages are in the part that's there.
    Truncated,
    /// The document is encrypted and the password is missing or wrong.
    Encrypted,
    /// A page index past the end.
    PageOutOfRange,
    /// A malformed argument (page range, scale, region).
    InvalidArgument,
    /// The work was cancelled before it finished.
    Cancelled,
    /// The engine failed to render.
    Render,
    /// The engine returned only part of the requested page.
    IncompleteRender,
    /// The engine cannot do this.
    Unsupported,
    /// A count, byte or operation budget was exceeded (a 3D model past its limits).
    Limit,
    /// The document's file changed on disk since it was opened (another app wrote it): not
    /// written over unless the person chooses to.
    Changed,
    /// The document is protected by digital rights management.
    DrmProtected,
    /// The document's format was recognised but its bytes are invalid.
    InvalidDocument,
    /// Support for the document's format is turned off in settings.
    FormatDisabled,
}

impl ErrorKind {
    pub fn code(self) -> &'static str {
        match self {
            ErrorKind::Io => "io",
            ErrorKind::InvalidPdf => "invalid_pdf",
            ErrorKind::Truncated => "truncated",
            ErrorKind::Encrypted => "encrypted",
            ErrorKind::PageOutOfRange => "page_out_of_range",
            ErrorKind::InvalidArgument => "invalid_argument",
            ErrorKind::Cancelled => "cancelled",
            ErrorKind::Render | ErrorKind::IncompleteRender => "render_failed",
            ErrorKind::Unsupported => "unsupported",
            ErrorKind::Limit => "limit",
            ErrorKind::Changed => "changed",
            ErrorKind::DrmProtected => "drm_protected",
            ErrorKind::InvalidDocument => "invalid_document",
            ErrorKind::FormatDisabled => "format_disabled",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub kind: ErrorKind,
    pub message: String,
}

impl Error {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self { kind, message: message.into() }
    }
    pub fn code(&self) -> &'static str {
        self.kind.code()
    }
    pub fn cancelled() -> Self {
        Self::new(ErrorKind::Cancelled, "cancelled")
    }
    pub fn page(index: usize, count: usize) -> Self {
        Self::new(ErrorKind::PageOutOfRange, format!("page index {index} is out of range (the document has {count} pages)"))
    }
    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Unsupported, message)
    }
    /// A DRM-protected document. Callers must not use the substring "password-protected" in the
    /// message: the desktop app treats that substring as an encrypted PDF asking for a password.
    pub fn drm_protected(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::DrmProtected, message)
    }
    pub fn format_disabled(id: crate::format::FormatId) -> Self {
        Self::new(ErrorKind::FormatDisabled, format!("{}: {} support is turned off in settings", id.code(), id.display_name()))
    }
    pub fn invalid_document(id: crate::format::FormatId, why: impl std::fmt::Display) -> Self {
        Self::new(ErrorKind::InvalidDocument, format!("{}: {why}", id.code()))
    }
}

/// The format code in a format error message (a leading id.code() before ':'), accepting either
/// the bare message or its Display form with the error code prefix.
pub fn parse_format_error_code(message: &str) -> Option<&str> {
    let message = message
        .strip_prefix("format_disabled: ")
        .or_else(|| message.strip_prefix("invalid_document: "))
        .unwrap_or(message);
    let (code, _) = message.split_once(':')?;
    let code = code.trim();
    (!code.is_empty() && code.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))).then_some(code)
}

/// `f`'s result, with a panic inside it (a bug in the engine on this file or page) as a `kind`
/// error, so it fails that call and not the thread, the render worker or the app; the panic hook
/// has logged it.
pub(crate) fn contained<T>(kind: ErrorKind, what: &str, f: impl FnOnce() -> Result<T>) -> Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|_| Err(Error::new(kind, format!("{what} failed: an engine bug"))))
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code(), self.message)
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::new(ErrorKind::Io, e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;
