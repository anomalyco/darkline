//! Outcome decision for the Windows modern print dialog (`IPrintManagerInterop`).
//!
//! Kept free of WinRT types so the version gate, wait loop, and fallback state machine compile
//! and run in tests on every platform.

use reader_ops::print::Scale;

/// Choice IDs for the Windows 11 print dialog's Scale option list.
pub const SCALE_SHRINK: &str = "shrink";
pub const SCALE_FIT: &str = "fit";
pub const SCALE_ACTUAL: &str = "actual";

/// Maps the Windows 11 print dialog's Scale option choice `id` to core's `Scale`.
/// Any other value falls back to the first choice (`Scale::Printable`), matching `Layout::sheet`.
pub fn scale_of(id: &str) -> Scale {
    match id {
        SCALE_FIT => Scale::Fit,
        SCALE_ACTUAL => Scale::Actual,
        _ => Scale::Printable,
    }
}

/// Minimum Windows build where unpackaged Win32 apps reliably host the modern WinRT print dialog
/// (`IPrintManagerInterop`): Windows 11 21H2 (build 22000).
///
/// On Windows 10 builds (including LTSC 19044 and domain-joined 19045 systems),
/// `ShowPrintUIForWindowAsync` can open the panel and invoke `PrintTaskRequested`, then stall
/// indefinitely on "Connecting..." without ever connecting the document source or firing
/// `PrintTask::Completed`.
pub const MIN_MODERN_BUILD: u32 = 22000;

/// Whether the real Windows version `(major, minor, build)` supports the modern
/// `IPrintManagerInterop` print dialog for an unpackaged desktop app.
pub fn supports_modern_dialog(major: u32, _minor: u32, build: u32) -> bool {
    major > 10 || (major == 10 && build >= MIN_MODERN_BUILD)
}

/// Platform-neutral mirror of `windows::Graphics::Printing::PrintTaskCompletion`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Completion {
    Abandoned,
    Canceled,
    Failed,
    Submitted,
}

/// Why `modern::show`'s message pump stopped waiting for the print task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitStop {
    /// Keep pumping messages.
    Continue,
    /// Task completed normally, failed setup, or timed out before `PrintTaskRequested`.
    Done,
    /// `PrintTaskRequested` fired, but Windows never connected to the document source
    /// (`GetPreviewPageCollection` or `MakeDocument`) within the connect timeout.
    SourceConnectTimeout,
    /// The stalled panel (before document source connection) was dismissed by the user (the
    /// owner window was re-enabled or closed) and Windows never delivered `PrintTask::Completed`.
    StalledDismissed,
}

/// Snapshot of lifecycle signals polled by `modern::show`'s STA message pump.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WaitSnapshot {
    pub document_active: usize,
    pub requested: bool,
    pub source_connected: bool,
    pub has_completion: bool,
    pub has_setup_error: bool,
    pub request_timed_out: bool,
    /// True while a modal modern print panel is currently disabling the owner window, or within
    /// the post-dismissal grace window waiting for `PrintTask::Completed`. Suppresses
    /// `source_timed_out` so we never open a duplicate classic dialog over a live modern panel or
    /// right after the user cancels one.
    pub panel_active: bool,
    pub source_timed_out: bool,
    pub stalled_dismissed: bool,
}

/// Decide whether `modern::show`'s STA message pump should keep waiting or exit.
pub fn poll_wait(s: WaitSnapshot) -> WaitStop {
    if s.document_active > 0 {
        return WaitStop::Continue;
    }
    if s.has_completion || s.has_setup_error {
        return WaitStop::Done;
    }
    if !s.requested {
        return if s.request_timed_out { WaitStop::Done } else { WaitStop::Continue };
    }
    if !s.source_connected {
        if s.stalled_dismissed {
            return WaitStop::StalledDismissed;
        }
        if s.source_timed_out && !s.panel_active {
            return WaitStop::SourceConnectTimeout;
        }
    }
    WaitStop::Continue
}

/// Signals observed while running `modern::show`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModernRun {
    /// Error from `ShowPrintUIForWindowAsync` (failed, cancelled, or returned `false`).
    pub show_error: Option<String>,
    /// Error inside `PrintTaskRequested` before `task.Completed` could be registered.
    pub setup_error: Option<String>,
    /// Diagnostic error while preparing or rendering the preview (`GetPreviewPageCollection`,
    /// `Paginate`, or `MakePage`), attached to the fallback reason if the dialog aborts before
    /// printing.
    pub preview_error: Option<String>,
    /// True once `IPrintDocumentPageSource::MakeDocument` was entered (the user clicked Print).
    pub submitted: bool,
    /// Error recorded during `MakeDocument` (`plan` or XPS spooling).
    pub spool_error: Option<String>,
    /// Final `PrintTaskCompletedEventArgs::Completion`, if received.
    pub completion: Option<Completion>,
    /// True when `PrintTaskRequested` fired, but Windows never connected to the document source
    /// within the connect timeout.
    pub source_timed_out: bool,
    /// True when a stalled panel (before document source connection) was dismissed by the user
    /// without Windows ever firing `PrintTask::Completed`.
    pub stalled_dismissed: bool,
}

/// What `modern::show` returns to `windows::run`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Dialog finished normally (printed, cancelled, or dismissed).
    Ok,
    /// Modern print UI failed to host or display before the user submitted a job: keep `Job`
    /// intact and fall back to the classic `PrintDlgEx` dialog.
    FallbackToClassic(String),
    /// Printing failed after the user submitted a job: surface the error without reopening a
    /// second dialog.
    Error(String),
}

pub const PRINT_SYSTEM_FAILED: &str = "the print system failed the job";

pub fn decide(run: ModernRun) -> Outcome {
    if let Some(show_err) = run.show_error {
        if run.submitted {
            return Outcome::Error(run.spool_error.unwrap_or(show_err));
        }
        let detail = match (run.setup_error, run.preview_error) {
            (Some(setup), Some(preview)) => Some(format!("{setup}; {preview}")),
            (Some(setup), None) => Some(setup),
            (None, Some(preview)) => Some(preview),
            (None, None) => None,
        };
        let why = match detail {
            Some(detail) => format!("{show_err} ({detail})"),
            None => show_err,
        };
        return Outcome::FallbackToClassic(why);
    }

    if run.submitted {
        if let Some(err) = run.spool_error {
            return Outcome::Error(err);
        }
        return match run.completion {
            Some(Completion::Submitted | Completion::Canceled | Completion::Abandoned) => Outcome::Ok,
            Some(Completion::Failed) | None => Outcome::Error(PRINT_SYSTEM_FAILED.into()),
        };
    }

    if let Some(setup) = run.setup_error {
        return Outcome::FallbackToClassic(setup);
    }

    match run.completion {
        Some(Completion::Failed) => {
            // On Windows 11 IoT Enterprise LTSC and other systems where PrintDialog.exe is
            // absent or cannot host the print UI, Windows accepts PrintTaskRequested and
            // immediately fires PrintTaskCompletion::Failed without ever calling MakeDocument.
            let why = match run.preview_error {
                Some(preview) => format!("PrintTaskCompletion::Failed ({preview})"),
                None => "PrintTaskCompletion::Failed before print submission".into(),
            };
            Outcome::FallbackToClassic(why)
        }
        // WinRT reports Canceled when the user presses Cancel and Abandoned when the print UI is
        // dismissed without pressing Print or Cancel (for example focus loss or closing the host).
        // Never reopen a modal classic dialog after the user dismissed the modern one.
        Some(Completion::Canceled | Completion::Abandoned | Completion::Submitted) => Outcome::Ok,
        None if run.stalled_dismissed => Outcome::Ok,
        None if run.source_timed_out => {
            let why = match run.preview_error {
                Some(preview) => format!("modern print dialog timed out waiting for document source ({preview})"),
                None => "modern print dialog timed out waiting for document source".into(),
            };
            Outcome::FallbackToClassic(why)
        }
        None => Outcome::FallbackToClassic("PrintTaskRequested was not invoked".into()),
    }
}