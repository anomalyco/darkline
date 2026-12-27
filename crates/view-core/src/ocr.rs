//! The browser build's side of text recognition: the states its prompt shows and the errors it can
//! report, shared by every build and both browser surfaces (the desktop's pill in
//! `apps/desktop/src/ocr_view.rs`, the phone's in `reader-mobile-view`), so neither needs a `cfg`.

/// What the browser build says about text recognition: how far the models' download is (it
/// starts by itself on the first scanned page, as on the desktop), what it is recognising, or
/// what went wrong.
#[derive(Clone, Debug, PartialEq)]
pub enum WebOcrPrompt {
    Downloading { loaded: u64, total: u64 },
    /// A batch (Recognise All, a save or a search), `done` pages of `total`.
    Batch { done: usize, total: usize, saving: bool },
    /// The searchable PDF is having its text layer embedded and written: `done` of `total` pages
    /// processed so far (`done == total` while the file itself is being serialised and written).
    Saving { done: usize, total: usize },
    Error { kind: WebOcrErrorKind, detail: String, details_open: bool },
}

impl WebOcrPrompt {
    /// Progress fraction in `0.0..1.0` for [`Self::Saving`]: keeps one step past the last page for
    /// serialising and writing the file, so the bar stays short of full until the save finishes.
    pub fn saving_share(done: usize, total: usize) -> f32 {
        if total == 0 {
            0.0
        } else {
            done.min(total) as f32 / total.saturating_add(1) as f32
        }
    }
}

/// What kind of failure a browser OCR prompt reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WebOcrErrorKind {
    DownloadOffline,
    DownloadCorrupt,
    DownloadFailed,
    PageFailed,
    SaveFailed,
}

impl WebOcrErrorKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::DownloadOffline => "download-offline",
            Self::DownloadCorrupt => "download-corrupt",
            Self::DownloadFailed => "download-failed",
            Self::PageFailed => "page-failed",
            Self::SaveFailed => "save-failed",
        }
    }
}