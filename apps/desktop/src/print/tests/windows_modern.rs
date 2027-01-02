use super::super::windows_outcome::{
    Completion, MIN_MODERN_BUILD, ModernRun, Outcome, PRINT_SYSTEM_FAILED, SCALE_ACTUAL, SCALE_FIT,
    SCALE_SHRINK, WaitSnapshot, WaitStop, decide, poll_wait, scale_of, supports_modern_dialog,
};

#[test]
fn windows_modern_dialog_requires_windows_11_build() {
    assert_eq!(MIN_MODERN_BUILD, 22000);
    assert!(!supports_modern_dialog(6, 3, 9600));
    assert!(!supports_modern_dialog(10, 0, 19041));
    assert!(!supports_modern_dialog(10, 0, 19044));
    assert!(!supports_modern_dialog(10, 0, 19045));
    assert!(!supports_modern_dialog(10, 0, 21999));
    assert!(supports_modern_dialog(10, 0, 22000));
    assert!(supports_modern_dialog(10, 0, 22621));
    assert!(supports_modern_dialog(10, 0, 26100));
    assert!(supports_modern_dialog(10, 0, 26300));
    assert!(supports_modern_dialog(11, 0, 0));
}

#[test]
fn windows_modern_wait_bounds_stalled_panels_and_preserves_live_dialogs() {
    // Active spooling (`MakeDocument`) always keeps pumping regardless of timeouts/completion.
    assert_eq!(
        poll_wait(WaitSnapshot {
            document_active: 1,
            requested: true,
            has_completion: true,
            source_timed_out: true,
            stalled_dismissed: true,
            ..Default::default()
        }),
        WaitStop::Continue
    );

    // Waiting for PrintTaskRequested: continue until REQUEST_TIMEOUT, then stop.
    assert_eq!(poll_wait(WaitSnapshot::default()), WaitStop::Continue);
    assert_eq!(poll_wait(WaitSnapshot { request_timed_out: true, ..Default::default() }), WaitStop::Done);

    // Once PrintTaskRequested fires without document source connection: wait until timeout (only
    // when no modal panel is actively holding the owner disabled or in dismiss grace) or user
    // dismissal of the stalled panel (dismissal takes precedence over timeout).
    assert_eq!(poll_wait(WaitSnapshot { requested: true, ..Default::default() }), WaitStop::Continue);
    assert_eq!(
        poll_wait(WaitSnapshot { requested: true, panel_active: true, source_timed_out: true, ..Default::default() }),
        WaitStop::Continue
    );
    assert_eq!(
        poll_wait(WaitSnapshot { requested: true, panel_active: false, source_timed_out: true, ..Default::default() }),
        WaitStop::SourceConnectTimeout
    );
    assert_eq!(
        poll_wait(WaitSnapshot { requested: true, stalled_dismissed: true, ..Default::default() }),
        WaitStop::StalledDismissed
    );
    assert_eq!(
        poll_wait(WaitSnapshot { requested: true, source_timed_out: true, stalled_dismissed: true, ..Default::default() }),
        WaitStop::StalledDismissed
    );

    // Once Windows connects to our document source (`GetPreviewPageCollection` / `MakeDocument`),
    // a working dialog can stay open indefinitely and must not exit on connect timeout or owner
    // re-enable.
    assert_eq!(
        poll_wait(WaitSnapshot {
            requested: true,
            source_connected: true,
            source_timed_out: true,
            stalled_dismissed: true,
            ..Default::default()
        }),
        WaitStop::Continue
    );

    // Completion or setup error ends the wait once MakeDocument is idle.
    assert_eq!(
        poll_wait(WaitSnapshot { requested: true, source_connected: true, has_completion: true, ..Default::default() }),
        WaitStop::Done
    );
    assert_eq!(
        poll_wait(WaitSnapshot { requested: true, has_setup_error: true, ..Default::default() }),
        WaitStop::Done
    );
}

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

    // Issue #1145: PrintTaskRequested succeeded, but Windows never connected to the document
    // source before SOURCE_CONNECT_TIMEOUT -> fall back to classic PrintDlgEx.
    assert_eq!(
        decide(ModernRun {
            source_timed_out: true,
            ..Default::default()
        }),
        Outcome::FallbackToClassic("modern print dialog timed out waiting for document source".into())
    );
    assert_eq!(
        decide(ModernRun {
            source_timed_out: true,
            preview_error: Some("GetPreviewPageCollection: E_FAIL".into()),
            ..Default::default()
        }),
        Outcome::FallbackToClassic("modern print dialog timed out waiting for document source (GetPreviewPageCollection: E_FAIL)".into())
    );

    // Issue #1145: user cancelled a stalled panel that never connected and never delivered
    // PrintTask::Completed -> treat as dismissed (Ok) so Ctrl+P unlocks without popping up a
    // second dialog.
    assert_eq!(
        decide(ModernRun {
            stalled_dismissed: true,
            ..Default::default()
        }),
        Outcome::Ok
    );
    // If Completion::Failed arrived at the same moment, explicit completion takes precedence.
    assert!(matches!(
        decide(ModernRun {
            stalled_dismissed: true,
            completion: Some(Completion::Failed),
            ..Default::default()
        }),
        Outcome::FallbackToClassic(_)
    ));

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
            source_timed_out: true,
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

#[test]
fn print_reopens_after_done_or_failed_event() {
    use super::super::{Event, Failure, open, poll};
    use std::path::PathBuf;

    let mut s = crate::app::init_headless();
    s.tabs.clear();
    s.active = 0;
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 200] >>",
        "<< /Type /Page /Parent 2 0 R >>",
    ];
    let mut tab = crate::tab::Tab::new(1, PathBuf::from("test.pdf"));
    tab.doc = Some(reader_core::Document::from_bytes(super::pdf(&objs), None).unwrap());
    s.tabs.push(tab);

    // While a print job is active, a second Ctrl+P is ignored.
    s.print.busy = true;
    s.print.active_job = Some(1);
    let mut tx = rune::Tx::default();
    open(&mut s, &mut tx);
    assert!(s.print.choice.is_none());

    // Once Event::Done arrives (e.g. cancelled dialog or dismissed stalled panel), Ctrl+P works
    // again without restarting the app.
    s.print.tx.send((1, Event::Done)).unwrap();
    poll(&mut s, &mut tx);
    assert!(!s.print.busy);
    assert_eq!(s.print.active_job, None);
    open(&mut s, &mut tx);
    assert_eq!(s.print.choice.map(|(id, _)| id), Some(1));

    // Same after Event::Failed.
    s.print.choice = None;
    s.print.busy = true;
    s.print.active_job = Some(2);
    let path = PathBuf::from("test.pdf");
    s.print.tx.send((2, Event::Failed(Failure::new(reader_i18n::t::print_failed(), "", &path)))).unwrap();
    poll(&mut s, &mut tx);
    assert!(!s.print.busy);
    assert_eq!(s.print.active_job, None);
    open(&mut s, &mut tx);
    assert_eq!(s.print.choice.map(|(id, _)| id), Some(1));
}

#[test]
fn windows_modern_scale_choice_mapping_and_placement() {
    use super::super::{Layout, Orientation};
    use reader_ops::print::{Scale, Sheet, place};

    // First choice ("shrink") and unknown IDs match Layout::sheet's default (Scale::Printable).
    let default_sheet = Layout { mode: Orientation::Auto, landscape: false }.sheet(Sheet::new(595.28, 841.89), true);
    assert_eq!(default_sheet.scale, Scale::Printable);
    assert_eq!(scale_of(SCALE_SHRINK), Scale::Printable);
    assert_eq!(scale_of(SCALE_FIT), Scale::Fit);
    assert_eq!(scale_of(SCALE_ACTUAL), Scale::Actual);
    assert_eq!(scale_of(""), Scale::Printable);
    assert_eq!(scale_of("unexpected"), Scale::Printable);

    // Small page (467.7 x 680.3 pt) on A4 (595.28 x 841.89 pt) with 18 pt margins:
    // Fit enlarges (> 1.0), while Shrink/Printable and Actual stay at 1.0.
    let mut a4 = Sheet::new(595.28, 841.89);
    a4.margins = [18.0; 4];

    a4.scale = scale_of(SCALE_FIT);
    let fit = place((467.7, 680.3), &a4);
    assert!(fit.scale > 1.15, "Fit must enlarge small page, got {}", fit.scale);

    a4.scale = scale_of(SCALE_SHRINK);
    let shrink = place((467.7, 680.3), &a4);
    assert!((shrink.scale - 1.0).abs() < 1e-6, "Shrink keeps small page at 100%, got {}", shrink.scale);

    a4.scale = scale_of(SCALE_ACTUAL);
    let actual = place((467.7, 680.3), &a4);
    assert!((actual.scale - 1.0).abs() < 1e-6, "Actual keeps small page at 100%, got {}", actual.scale);

    // Full-bleed A4 page with hardware margins: Printable shrinks inside margins, Actual stays 100%.
    a4.scale = scale_of(SCALE_SHRINK);
    let full_shrink = place((595.28, 841.89), &a4);
    assert!(full_shrink.scale < 1.0, "Printable shrinks full-bleed inside margins, got {}", full_shrink.scale);

    a4.scale = scale_of(SCALE_ACTUAL);
    let full_actual = place((595.28, 841.89), &a4);
    assert!((full_actual.scale - 1.0).abs() < 1e-6, "Actual keeps full-bleed at 100%, got {}", full_actual.scale);
}