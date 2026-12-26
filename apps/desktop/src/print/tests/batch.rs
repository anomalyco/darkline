use super::super::*;
use reader_i18n::t;
use reader_ops::print::batch::BatchSource;
use reader_ops::print::PrintPermission;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

fn app() -> App {
    let mut s = crate::app::init_headless();
    s.tabs.clear();
    s.active = 0;
    s
}

fn loaded_doc() -> reader_core::Document {
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 200] >>",
        "<< /Type /Page /Parent 2 0 R >>",
    ];
    reader_core::Document::from_bytes(super::pdf(&objs), None).unwrap()
}

fn push(app: &mut App, id: u64, name: &str, start: bool, loaded: bool) {
    let mut tab = crate::tab::Tab::new(id, PathBuf::from(name));
    tab.start = start;
    if loaded {
        tab.doc = Some(loaded_doc());
    }
    app.tabs.push(tab);
}

#[test]
fn collect_batch_items_skips_start_tabs_and_keeps_order() {
    let mut s = app();
    push(&mut s, 1, "first.pdf", false, true);
    push(&mut s, 2, "splash.pdf", true, false);
    push(&mut s, 3, "missing.pdf", false, false);
    push(&mut s, 4, "fourth.pdf", false, true);
    s.active = 3;
    let ids_before: Vec<u64> = s.tabs.iter().map(|t| t.id).collect();
    let active_before = s.active;
    let items = collect_batch_items(&s);
    assert_eq!(items.iter().map(|i| i.id).collect::<Vec<_>>(), vec![1, 3, 4]);
    assert_eq!(items.iter().map(|i| i.title.as_str()).collect::<Vec<_>>(), vec!["first.pdf", "missing.pdf", "fourth.pdf"]);
    match &items[0].source {
        BatchSource::File { path, .. } => assert_eq!(path, Path::new("first.pdf")),
        _ => panic!("a loaded tab without edits is a file"),
    }
    match &items[1].source {
        BatchSource::Unavailable(reason) => assert_eq!(reason, t::print_all_tabs_not_open()),
        _ => panic!("an unloaded tab is unavailable"),
    }
    match &items[2].source {
        BatchSource::File { path, .. } => assert_eq!(path, Path::new("fourth.pdf")),
        _ => panic!("a loaded tab without edits is a file"),
    }
    assert_eq!(s.active, active_before);
    assert_eq!(s.tabs.iter().map(|t| t.id).collect::<Vec<_>>(), ids_before);
    assert_eq!(s.tabs.iter().filter(|t| t.doc.is_some()).count(), 2);
}

#[test]
fn has_printable_tabs_needs_a_loaded_non_start_tab() {
    let mut s = app();
    assert!(!has_printable_tabs(&s));
    push(&mut s, 1, "splash.pdf", true, false);
    assert!(!has_printable_tabs(&s));
    push(&mut s, 2, "loading.pdf", false, false);
    assert!(!has_printable_tabs(&s));
    assert_eq!(printable_tab_count(&s), 1);
    push(&mut s, 3, "ready.pdf", false, true);
    assert!(has_printable_tabs(&s));
    assert_eq!(printable_tab_count(&s), 2);
}

#[test]
fn cancel_clears_the_batch_and_stale_events_are_ignored() {
    let mut s = app();
    let cancel = Arc::new(AtomicBool::new(false));
    s.print.busy = true;
    s.print.preparing = Some(rune::time::Instant::now());
    s.print.batch = Some(BatchProgress { generation: 1, done: 1, total: 3, cancel: cancel.clone() });
    s.print.batch_is_active_job = true;
    cancel_batch(&mut s);
    assert!(cancel.load(Ordering::Relaxed));
    assert!(s.print.batch.is_none());
    assert!(!s.print.busy);
    assert!(s.print.preparing.is_none());
    assert!(!s.print.batch_is_active_job);

    // A stale batch's events don't touch a newer one.
    let cancel2 = Arc::new(AtomicBool::new(false));
    s.print.busy = true;
    s.print.batch = Some(BatchProgress { generation: 2, done: 1, total: 2, cancel: cancel2.clone() });
    s.print.batch_is_active_job = true;
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 200] >>",
        "<< /Type /Page /Parent 2 0 R >>",
    ];
    let doc = reader_ops::edit::open(Arc::new(reader_ops::Bytes::Owned(super::pdf(&objs))), None, None).unwrap();
    let job = Job {
        layout: Orientation::Auto.layout(&[], &[]),
        doc,
        path: PathBuf::from("batch.pdf"),
        title: String::new(),
        current: 0,
        selected: Vec::new(),
        permission: PrintPermission::Allowed,
        sizes: Vec::new(),
        snapshot: None,
        rewrite: None,
    };
    s.print.tx.send((1, Event::BatchProgress { generation: 1, done: 9, total: 9 })).unwrap();
    s.print.tx.send((1, Event::BatchFailed { generation: 1, failure: Failure::new(t::print_all_tabs_failed(), t::print_all_tabs_not_open(), Path::new("")) })).unwrap();
    s.print.tx.send((1, Event::BatchReady { generation: 1, job: Box::new(job), partial: None })).unwrap();
    let mut tx = rune::Tx::default();
    super::super::poll(&mut s, &mut tx);
    let b = s.print.batch.as_ref().expect("the newer batch is still active");
    assert_eq!((b.generation, b.done, b.total), (2, 1, 2));
    assert!(s.print.busy);
    assert!(s.print.error.is_none());
    assert!(s.print.batch_is_active_job);
    assert!(!cancel2.load(Ordering::Relaxed));
}

#[test]
fn print_all_tabs_command_is_in_the_file_menu_and_enabled_with_a_tab() {
    let c = crate::commands::all().iter().find(|c| c.id() == "print-all-tabs").expect("the print-all-tabs command");
    assert_eq!(c.group(), t::menu_file());
    let mut s = app();
    assert!(!c.is_enabled(&s));
    push(&mut s, 1, "ready.pdf", false, true);
    assert!(c.is_enabled(&s));
}

#[test]
fn save_failed_during_a_batch_leaves_the_batch_untouched() {
    let mut s = app();
    let cancel = Arc::new(AtomicBool::new(false));
    s.print.active_job = Some(2);
    s.print.busy = true;
    s.print.preparing = Some(rune::time::Instant::now());
    s.print.batch = Some(BatchProgress { generation: 2, done: 1, total: 3, cancel });
    s.print.batch_is_active_job = true;
    let f = Failure::new(t::print_all_tabs_failed(), "", Path::new(""));
    s.print.tx.send((0, Event::SaveFailed(f))).unwrap();
    let mut tx = rune::Tx::default();
    poll(&mut s, &mut tx);
    assert!(s.print.error.is_some());
    assert!(s.print.busy);
    assert!(s.print.preparing.is_some());
    assert_eq!(s.print.batch.as_ref().map(|b| b.generation), Some(2));
    assert!(s.print.batch_is_active_job);
    assert_eq!(s.print.active_job, Some(2));
}

#[test]
fn stale_job_events_do_not_clear_a_newer_job_or_batch() {
    let mut s = app();
    let cancel = Arc::new(AtomicBool::new(false));
    s.print.active_job = Some(2);
    s.print.busy = true;
    s.print.preparing = Some(rune::time::Instant::now());
    s.print.batch = Some(BatchProgress { generation: 2, done: 1, total: 3, cancel });
    s.print.batch_is_active_job = true;
    s.print.tx.send((1, Event::Done)).unwrap();
    s.print.tx.send((1, Event::Failed(Failure::new(t::cant_print(""), "", Path::new(""))))).unwrap();
    let mut tx = rune::Tx::default();
    poll(&mut s, &mut tx);
    assert!(s.print.error.is_none());
    assert!(s.print.busy);
    assert!(s.print.preparing.is_some());
    assert_eq!(s.print.batch.as_ref().map(|b| b.generation), Some(2));
    assert!(s.print.batch_is_active_job);
    assert_eq!(s.print.active_job, Some(2));
}

#[test]
fn batch_failure_and_no_dialog_offer_no_save_as_pdf_fix() {
    let mut s = app();
    s.print.active_job = Some(3);
    s.print.busy = true;
    s.print.batch_is_active_job = true;
    let f = Failure::new(t::print_all_tabs_failed(), "", Path::new(""));
    s.print.tx.send((3, Event::Failed(f))).unwrap();
    let mut tx = rune::Tx::default();
    poll(&mut s, &mut tx);
    let e = s.print.error.as_ref().expect("the batch failure is shown");
    assert!(!e.fix, "a failed batch does not offer Save as PDF");
    assert!(!s.print.busy);
    assert!(!s.print.batch_is_active_job);

    s.print.error = None;
    s.print.active_job = Some(4);
    s.print.busy = true;
    s.print.batch_is_active_job = true;
    let f = Failure::new(t::print_no_portal(), "", Path::new(""));
    s.print.tx.send((4, Event::NoDialog(f))).unwrap();
    poll(&mut s, &mut tx);
    let e = s.print.error.as_ref().expect("the no-dialog failure is shown");
    assert!(!e.fix, "a batch without a dialog does not offer Save as PDF");
    assert!(!s.print.busy);
    assert!(s.print.preparing.is_none());
    assert!(!s.print.batch_is_active_job);
    assert_eq!(s.print.active_job, None);
}
