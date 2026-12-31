//! Error types returned by EPUB parsing, decoding, and layout.

use std::fmt;

/// Neutral technical classification of detected content encryption.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DrmScheme {
    /// AES-128-CBC content encryption with a rights envelope.
    Aes128Rights,
    /// AES-256-CBC licensed content protection.
    Lcp,
    /// `META-INF/sinf.xml` or `dataenc` content encryption.
    Sinf,
    /// Any other unsupported encryption algorithm covering a spine resource.
    EncryptedContent,
}

impl DrmScheme {
    /// Short neutral diagnostic code (safe for logs and Details panels).
    pub const fn code(self) -> &'static str {
        match self {
            Self::Aes128Rights => "aes128-rights",
            Self::Lcp => "lcp",
            Self::Sinf => "sinf",
            Self::EncryptedContent => "encrypted-content",
        }
    }
}

impl fmt::Display for DrmScheme {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

/// Failure from reading, decoding, or laying out an EPUB archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// Malformed or incomplete container, XML, or resource.
    Invalid(String),
    /// Valid feature outside what this reader supports (for example, an unsupported ZIP method).
    Unsupported(String),
    /// One or more spine content resources are encrypted with DRM.
    DrmProtected(DrmScheme),
    /// A configured security or memory bound in [`crate::Limits`] was exceeded.
    Limit(String),
    /// The caller's cancellation callback fired.
    Cancelled,
}

impl Error {
    pub fn invalid(msg: impl Into<String>) -> Self {
        Self::Invalid(msg.into())
    }
    pub fn unsupported(msg: impl Into<String>) -> Self {
        Self::Unsupported(msg.into())
    }
    pub fn limit(msg: impl Into<String>) -> Self {
        Self::Limit(msg.into())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(m) => write!(f, "invalid EPUB: {m}"),
            Self::Unsupported(m) => write!(f, "unsupported EPUB: {m}"),
            Self::DrmProtected(s) => write!(f, "DRM-protected EPUB ({s})"),
            Self::Limit(m) => write!(f, "EPUB limit exceeded: {m}"),
            Self::Cancelled => f.write_str("cancelled"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;
