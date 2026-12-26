use super::super::windows_outcome::{Completion, ModernRun, Outcome, PRINT_SYSTEM_FAILED, decide};

#[test]
fn windows_modern_print_falls_back_before_submission_and_reports_after() {
    // Issue #799 (Windows 11 IoT Enterprise LTSC): PrintTaskRequested succeeded, MakeDocument was
    // never called, and Windows immediately fired PrintTaskCompletion::Failed.
    let ltsc = decide(ModernRun {
        completion: Some(Completion::Failed),
        ..Default::default()
    });
    assert!(matches!(ltsc, Outcome::FallbackToClassic(ref why) if why.contains("Failed")), "unexpected outcome: {ltsc:?}");

    // Preview/D3D failure before submission followed by PrintTaskCompletion::Failed also falls
    // back to classic PrintDlgEx and carries the preview diagnostic for the log.
    let preview_fail = decide(ModernRun {
        preview_error: Some("MakePage: D3D11 device unavailable".into()),
        completion: Some(Completion::Failed),
        ..Default::default()
    });
    assert_eq!(preview_fail, Outcome::FallbackToClassic("PrintTaskCompletion::Failed (MakePage: D3D11 device unavailable)".into()));

    // ShowPrintUIForWindowAsync failing before or after PrintTaskRequested (before MakeDocument)
    // falls back to classic and preserves setup/preview diagnostics.
    assert_eq!(
        decide(ModernRun {
            show_error: Some("ShowPrintUIForWindowAsync: Error".into()),
            ..Default::default()
        }),
        Outcome::FallbackToClassic("ShowPrintUIForWindowAsync: Error".into())
    );
    assert_eq!(
        decide(ModernRun {
            show_error: Some("ShowPrintUIForWindowAsync: Completed, false".into()),
            setup_error: Some("PrintTaskRequested: E_FAIL".into()),
            ..Default::default()
        }),
        Outcome::FallbackToClassic("ShowPrintUIForWindowAsync: Completed, false (PrintTaskRequested: E_FAIL)".into())
    );
    assert_eq!(
        decide(ModernRun {
            show_error: Some("ShowPrintUIForWindowAsync: Error".into()),
            preview_error: Some("MakePage: D3D11 failed".into()),
            ..Default::default()
        }),
        Outcome::FallbackToClassic("ShowPrintUIForWindowAsync: Error (MakePage: D3D11 failed)".into())
    );
    assert_eq!(
        decide(ModernRun {
            show_error: Some("ShowPrintUIForWindowAsync: Error".into()),
            setup_error: Some("PrintTaskRequested: E_FAIL".into()),
            preview_error: Some("MakePage: D3D11 failed".into()),
            ..Default::default()
        }),
        Outcome::FallbackToClassic("ShowPrintUIForWindowAsync: Error (PrintTaskRequested: E_FAIL; MakePage: D3D11 failed)".into())
    );

    // Setup failure in PrintTaskRequested (before task.Completed could be registered) falls back.
    assert_eq!(
        decide(ModernRun {
            setup_error: Some("PrintTaskRequested: CreatePrintTask failed".into()),
            ..Default::default()
        }),
        Outcome::FallbackToClassic("PrintTaskRequested: CreatePrintTask failed".into())
    );

    // ShowPrintUIForWindowAsync returned true but PrintTaskRequested never fired.
    assert_eq!(decide(ModernRun::default()), Outcome::FallbackToClassic("PrintTaskRequested was not invoked".into()));

    // User-dismissed modern dialogs (Canceled / Abandoned) and Submitted must never reopen classic.
    assert_eq!(decide(ModernRun { completion: Some(Completion::Canceled), ..Default::default() }), Outcome::Ok);
    assert_eq!(
        decide(ModernRun {
            preview_error: Some("MakePage: preview skipped".into()),
            completion: Some(Completion::Abandoned),
            ..Default::default()
        }),
        Outcome::Ok
    );
    assert_eq!(decide(ModernRun { completion: Some(Completion::Submitted), ..Default::default() }), Outcome::Ok);

    // Once MakeDocument has started (user clicked Print), never fall back to a second dialog.
    assert_eq!(
        decide(ModernRun {
            submitted: true,
            completion: Some(Completion::Submitted),
            ..Default::default()
        }),
        Outcome::Ok
    );
    assert_eq!(
        decide(ModernRun {
            submitted: true,
            setup_error: Some("late duplicate request".into()),
            completion: Some(Completion::Submitted),
            ..Default::default()
        }),
        Outcome::Ok
    );
    assert_eq!(
        decide(ModernRun {
            submitted: true,
            completion: Some(Completion::Canceled),
            ..Default::default()
        }),
        Outcome::Ok
    );
    assert_eq!(
        decide(ModernRun {
            submitted: true,
            completion: Some(Completion::Abandoned),
            ..Default::default()
        }),
        Outcome::Ok
    );
    assert_eq!(
        decide(ModernRun {
            submitted: true,
            completion: Some(Completion::Failed),
            ..Default::default()
        }),
        Outcome::Error(PRINT_SYSTEM_FAILED.into())
    );
    assert_eq!(
        decide(ModernRun {
            submitted: true,
            completion: None,
            ..Default::default()
        }),
        Outcome::Error(PRINT_SYSTEM_FAILED.into())
    );
    assert_eq!(
        decide(ModernRun {
            submitted: true,
            spool_error: Some("page could not be rendered completely".into()),
            completion: Some(Completion::Failed),
            ..Default::default()
        }),
        Outcome::Error("page could not be rendered completely".into())
    );
    assert_eq!(
        decide(ModernRun {
            submitted: true,
            spool_error: Some("page could not be rendered completely".into()),
            completion: Some(Completion::Canceled),
            ..Default::default()
        }),
        Outcome::Error("page could not be rendered completely".into())
    );
    assert_eq!(
        decide(ModernRun {
            show_error: Some("ShowPrintUIForWindowAsync: Error".into()),
            submitted: true,
            spool_error: Some("XPS write failed".into()),
            ..Default::default()
        }),
        Outcome::Error("XPS write failed".into())
    );
    assert_eq!(
        decide(ModernRun {
            show_error: Some("ShowPrintUIForWindowAsync: Error".into()),
            submitted: true,
            ..Default::default()
        }),
        Outcome::Error("ShowPrintUIForWindowAsync: Error".into())
    );
}
