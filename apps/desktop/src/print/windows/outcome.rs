//! Outcome decision for the Windows modern print dialog (`IPrintManagerInterop`).
//!
//! Kept free of WinRT types so the fallback state machine compiles and runs in tests on every
//! platform.

/// Platform-neutral mirror of `windows::Graphics::Printing::PrintTaskCompletion`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Completion {
    Abandoned,
    Canceled,
    Failed,
    Submitted,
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
        None => Outcome::FallbackToClassic("PrintTaskRequested was not invoked".into()),
    }
}
