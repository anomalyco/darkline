//! Errors returned by the shell thumbnail and preview engine, with `HRESULT` mapping on Windows.

use std::fmt;

use reader_core::ErrorKind;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShellError {
    Empty,
    TooLarge { limit: usize },
    OutOfMemory,
    Io(String),
    InvalidPdf(String),
    Encrypted,
    NoPages,
    InvalidArgument(String),
    Cancelled,
    TimedOut,
    Render(String),
    NotInitialized,
    AlreadyInitialized,
    Panicked,
}

impl ShellError {
    /// Short, plain-English message suitable for the Explorer preview pane when a document cannot
    /// be displayed.
    pub fn user_message(&self) -> &'static str {
        match self {
            ShellError::Empty => "This PDF file is empty.",
            ShellError::TooLarge { .. } => "This PDF is too large to preview.",
            ShellError::OutOfMemory => "Not enough memory to preview this PDF.",
            ShellError::Encrypted => "This PDF is password-protected.",
            ShellError::NoPages => "This PDF has no pages.",
            ShellError::InvalidPdf(_) => "This file cannot be previewed as a PDF.",
            ShellError::TimedOut => "Preview timed out for this page.",
            ShellError::Cancelled => "Preview cancelled.",
            ShellError::Io(_) => "Could not read this PDF.",
            ShellError::InvalidArgument(_) => "Invalid preview size.",
            ShellError::Render(_) | ShellError::Panicked => "Could not render this PDF page.",
            ShellError::NotInitialized => "No PDF loaded.",
            ShellError::AlreadyInitialized => "Preview is already initialized.",
        }
    }

    #[cfg(windows)]
    pub fn to_hresult(&self) -> windows::core::HRESULT {
        use windows::Win32::Foundation::{
            E_ABORT, E_FAIL, E_INVALIDARG, E_OUTOFMEMORY, E_UNEXPECTED, ERROR_ALREADY_INITIALIZED,
            ERROR_FILE_TOO_LARGE, ERROR_INVALID_PASSWORD, ERROR_TIMEOUT,
        };
        use windows::core::HRESULT;
        match self {
            ShellError::InvalidArgument(_) => E_INVALIDARG,
            ShellError::OutOfMemory => E_OUTOFMEMORY,
            ShellError::TooLarge { .. } => HRESULT::from_win32(ERROR_FILE_TOO_LARGE.0),
            ShellError::Encrypted => HRESULT::from_win32(ERROR_INVALID_PASSWORD.0),
            ShellError::AlreadyInitialized => HRESULT::from_win32(ERROR_ALREADY_INITIALIZED.0),
            ShellError::Cancelled => E_ABORT,
            ShellError::TimedOut => HRESULT::from_win32(ERROR_TIMEOUT.0),
            ShellError::NotInitialized | ShellError::Panicked => E_UNEXPECTED,
            ShellError::Empty
            | ShellError::Io(_)
            | ShellError::InvalidPdf(_)
            | ShellError::NoPages
            | ShellError::Render(_) => E_FAIL,
        }
    }

    #[cfg(windows)]
    pub fn to_win_error(&self) -> windows::core::Error {
        windows::core::Error::from_hresult(self.to_hresult())
    }
}

impl From<reader_core::Error> for ShellError {
    fn from(e: reader_core::Error) -> Self {
        match e.kind {
            ErrorKind::Io => ShellError::Io(e.message),
            ErrorKind::InvalidPdf
            | ErrorKind::Truncated
            | ErrorKind::Unsupported
            | ErrorKind::DrmProtected
            | ErrorKind::InvalidDocument
            | ErrorKind::FormatDisabled => ShellError::InvalidPdf(e.message),
            ErrorKind::Encrypted => ShellError::Encrypted,
            ErrorKind::PageOutOfRange | ErrorKind::InvalidArgument => ShellError::InvalidArgument(e.message),
            ErrorKind::Cancelled => ShellError::Cancelled,
            ErrorKind::Limit | ErrorKind::Render | ErrorKind::IncompleteRender | ErrorKind::Changed => {
                ShellError::Render(e.message)
            }
        }
    }
}

impl fmt::Display for ShellError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ShellError::Empty => f.write_str("empty stream"),
            ShellError::TooLarge { limit } => write!(f, "stream exceeds {limit} byte limit"),
            ShellError::OutOfMemory => f.write_str("out of memory"),
            ShellError::Io(m) => write!(f, "io error: {m}"),
            ShellError::InvalidPdf(m) => write!(f, "invalid pdf: {m}"),
            ShellError::Encrypted => f.write_str("encrypted pdf"),
            ShellError::NoPages => f.write_str("pdf has no pages"),
            ShellError::InvalidArgument(m) => write!(f, "invalid argument: {m}"),
            ShellError::Cancelled => f.write_str("cancelled"),
            ShellError::TimedOut => f.write_str("timed out"),
            ShellError::Render(m) => write!(f, "render failed: {m}"),
            ShellError::NotInitialized => f.write_str("not initialized"),
            ShellError::AlreadyInitialized => f.write_str("already initialized"),
            ShellError::Panicked => f.write_str("internal panic caught"),
        }
    }
}

impl std::error::Error for ShellError {}
