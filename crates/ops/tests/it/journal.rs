//! The recovery journal: unsaved operations kept, read back and replayed to the same document;
//! a changed or damaged file noticed; saves that never leave a torn file.

use reader_ops::Bytes;
use reader_ops::edit::annots::{self, Markup, Shape};
use reader_ops::edit::journal::{self, Fit, Journal};
use reader_ops::edit::{self, Anchor, EditDoc, Op, Pick, SaveOptions, StampFont, StampSpec};
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn tiny(title: &str) -> Vec<u8> {
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 200 300] >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /Contents 5 0 R >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /Contents 5 0 R >>".to_string(),
        "<< /Length 0 >>\nstream\n\nendstream".to_string(),
        format!("<< /Title ({title}) >>"),
    ];
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let x = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", objs.len() + 1).as_bytes());
    for o in offs {
        out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R /Info 6 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

/// The bytes with the trailer's /ID (fresh at every write) taken out. Its strings are hex or,
/// when mostly printable, literal, and a literal one can hold a `]` (a random ID did, about one
/// run in 1,400): the array ends at the `]` after its strings, not the first one.
fn without_id(mut b: Vec<u8>) -> Vec<u8> {
    let Some(i) = b.windows(4).rposition(|w| w == b"/ID[") else { return b };
    let mut j = i + 4;
    while j < b.len() && b[j] != b']' {
        match b[j] {
            b'<' => j += b[j..].iter().position(|c| *c == b'>').unwrap_or(b.len() - j),
            b'(' => {
                let mut depth = 0;
                while j < b.len() {
                    match b[j] {
                        b'\\' => j += 1,
                        b'(' => depth += 1,
                        b')' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    j += 1;
                }
            }
            _ => {}
        }
        j += 1;
    }
    b.drain(i..(j + 1).min(b.len()));
    b
}

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("reader-journal-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn open(path: &Path) -> EditDoc {
    edit::open(Arc::new(Bytes::open(path).unwrap()), None, Some(path)).unwrap()
}

fn spec() -> StampSpec {
    StampSpec { font: StampFont::Helvetica, size: 12.0, color: [1.0, 0.0, 0.0], opacity: 1.0, rotate: 0.0, anchor: Anchor::Bottom, margin: 18.0, offset: (0.0, 0.0), under: false, face: None, origin: None, invisible: false, letter_spacing: 0.0, ocg: None, artifact_subtype: None }
}

/// A session with many kinds of edit, over `path` and `other` (pages inserted from it) and a
/// blank page made in memory.
fn session(path: &Path, other: &Path) -> EditDoc {
    let mut d = open(path);
    let k = d.add_source(Arc::new(edit::source(Arc::new(Bytes::open(other).unwrap()), None, Some(other), 1).unwrap()));
    let blank = edit::source(Arc::new(Bytes::Owned(tiny("Blank"))), None, None, 2).unwrap();
    let b = d.add_source(Arc::new(blank));
    d.apply(Op::Rotate { pages: vec![0], degrees: 90, absolute: false }).unwrap();
    let (id, date) = annots::stamp();
    d.apply(Op::AddMarkup { page: 1, markup: Markup { shape: Shape::Ink(vec![vec![[10.0, 10.0], [50.0, 60.0]]]), color: [0.0, 0.0, 1.0], opacity: 1.0, width: 2.0, contents: Some("ünïcode note".into()), ..Markup::default() }, id, date }).unwrap();
    d.stamp_pages(vec![(0, "Draft".into())], spec()).unwrap();
    d.apply(Op::SetMetadata { changes: vec![("title".into(), Some("Journaled".into()))], clear: false, strip_xmp: false }).unwrap();
    let mut picks = d.picks();
    picks.insert(1, Pick { source: k, page: 1, rotate: 0 });
    picks.push(Pick { source: b, page: 0, rotate: 0 });
    d.set_pages(picks, Default::default()).unwrap();
    d
}

fn a_journal_brings_the_same_document_back() {
    let w = dir("same");
    let (path, other) = (w.join("a.pdf"), w.join("b.pdf"));
    std::fs::write(&path, tiny("A")).unwrap();
    std::fs::write(&other, tiny("B")).unwrap();
    let d = session(&path, &other);
    let j = Journal::of(&d, 0).unwrap();
    let file = j.write(&w.join("recovery")).unwrap();
    assert_eq!(journal::list(&w.join("recovery")), vec![file.clone()]);
    let back = Journal::read(&file).unwrap();
    assert_eq!(back.ops.len(), d.history().len());
    assert_eq!(back.fit(), Fit::Same);
    let mut r = back.open(None).unwrap();
    assert_eq!(back.replay(&mut r), (d.history().len(), None));
    // The same edits, the same bytes; and they're undoable.
    let o = SaveOptions::default();
    assert_eq!(without_id(r.to_bytes(&o).unwrap()), without_id(d.to_bytes(&o).unwrap()));
    let inc = SaveOptions { mode: edit::SaveMode::Incremental, ..Default::default() };
    let d_err = d.to_bytes(&inc).unwrap_err().to_string();
    let r_err = r.to_bytes(&inc).unwrap_err().to_string();
    assert_eq!(d_err, r_err);
    assert!(d_err.contains("removing pages"), "{d_err}");
    assert!(r.can_undo());
    journal::remove(&w.join("recovery"), &path).unwrap();
    assert!(journal::list(&w.join("recovery")).is_empty());
    let _ = std::fs::remove_dir_all(&w);
}

fn saves_replace_the_file_whole() {
    let w = dir("whole");
    let path = w.join("a.pdf");
    let base = tiny("A");
    std::fs::write(&path, &base).unwrap();
    let mut d = open(&path);
    d.apply(Op::Rotate { pages: vec![0], degrees: 90, absolute: false }).unwrap();
    let r = d.save(&path, true, &SaveOptions::default()).unwrap();
    assert_eq!(r.mode, "incremental", "{}", r.reason);
    let after = std::fs::read(&path).unwrap();
    assert!(after.starts_with(&base) && after.len() > base.len());
    let mut d = open(&path);
    d.apply(Op::Rotate { pages: vec![0, 1], degrees: 90, absolute: false }).unwrap();
    let r = d.save(&path, true, &SaveOptions { mode: edit::SaveMode::Rewrite, ..Default::default() }).unwrap();
    assert_eq!(r.mode, "rewrite");
    assert_eq!(open(&path).page_count(), 2);
    assert_eq!(std::fs::read_dir(&w).unwrap().count(), 1, "no temporary file is left");
    let _ = std::fs::remove_dir_all(&w);
}

/// A markup added to one copy of a duplicated page stays on it: in the session, the saved file,
/// undo and redo, and the journal's replay.
fn each_copy_keeps_its_own_markups() {
    let w = dir("copies");
    let path = w.join("a.pdf");
    std::fs::write(&path, tiny("A")).unwrap();
    let mut d = open(&path);
    let mut picks = d.picks();
    picks.push(picks[1]);
    d.apply(Op::SetPages { picks, options: Default::default() }).unwrap();
    for page in [0, 1] {
        let markup = Markup { shape: Shape::Highlight(vec![[20.0, 20.0, 120.0, 40.0]]), color: [1.0, 0.9, 0.2], opacity: 0.4, width: 1.0, contents: None, ..Markup::default() };
        d.apply(Op::AddMarkup { page, markup, id: format!("m{page}"), date: "D:20261204000000Z".into() }).unwrap();
    }
    let marks = |d: &EditDoc| (0..d.page_count()).map(|p| annots::list(d, p).unwrap().len()).collect::<Vec<_>>();
    let saved = |d: &EditDoc| marks(&edit::open(Arc::new(Bytes::Owned(d.to_bytes(&SaveOptions::default()).unwrap())), None, None).unwrap());
    assert_eq!(marks(&d), [1, 1, 0]);
    assert_eq!(saved(&d), [1, 1, 0]);
    d.undo().unwrap();
    assert_eq!(marks(&d), [1, 0, 0]);
    d.redo().unwrap();
    assert_eq!(marks(&d), [1, 1, 0]);
    let back = Journal::read(&Journal::of(&d, 0).unwrap().write(&w.join("recovery")).unwrap()).unwrap();
    let mut r = back.open(None).unwrap();
    assert_eq!(back.replay(&mut r).1, None);
    assert_eq!(saved(&r), [1, 1, 0]);
    let _ = std::fs::remove_dir_all(&w);
}

/// A state's mark names it: the root's, an edit's, and after undoing it the root's again; a
/// new edit after an undo never takes the mark of the state it left.
fn state_marks_name_a_history_state() {
    let w = dir("marks");
    let path = w.join("a.pdf");
    std::fs::write(&path, tiny("A")).unwrap();
    let mut d = open(&path);
    let root = d.state_mark();
    d.apply(Op::Rotate { pages: vec![0], degrees: 90, absolute: false }).unwrap();
    let turned = d.state_mark();
    assert_ne!(turned, root);
    d.undo().unwrap();
    assert_eq!(d.state_mark(), root);
    d.redo().unwrap();
    assert_eq!(d.state_mark(), turned);
    d.undo().unwrap();
    d.apply(Op::Rotate { pages: vec![1], degrees: 90, absolute: false }).unwrap();
    assert_ne!(d.state_mark(), root);
    assert_ne!(d.state_mark(), turned, "a new edit can't come round to the state it replaced");
    let _ = std::fs::remove_dir_all(&w);
}

/// A save after undoing past an earlier one writes the undone state whole over the file: the
/// appended update it no longer holds is dropped, not left in place.
fn saving_after_undoing_past_a_save_writes_the_undone_state() {
    let w = dir("undone");
    let path = w.join("a.pdf");
    let base = tiny("A");
    std::fs::write(&path, &base).unwrap();
    let mut d = open(&path);
    let stamp = || {
        let m = std::fs::metadata(&path).unwrap();
        let at = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos() as i128);
        (m.len(), at)
    };
    d.apply(Op::SetMetadata { changes: vec![("title".into(), Some("Saved".into()))], clear: false, strip_xmp: false }).unwrap();
    assert_eq!(d.save(&path, true, &SaveOptions::default()).unwrap().mode, "incremental");
    assert!(std::fs::read(&path).unwrap().len() > base.len());
    // What the app keeps of its own save, so the next may append over it.
    let mut o = SaveOptions { saved_file: Some(stamp()), ..Default::default() };
    d.apply(Op::Rotate { pages: vec![0], degrees: 90, absolute: false }).unwrap();
    assert_eq!(d.save(&path, true, &o).unwrap().mode, "incremental");
    assert_eq!(edit::get_metadata(&open(&path), false).title.as_deref(), Some("Saved"));
    o.saved_file = Some(stamp());
    d.undo().unwrap();
    assert_eq!(d.save(&path, true, &o).unwrap().mode, "incremental");
    o.saved_file = Some(stamp());
    d.undo().unwrap();
    assert_eq!(d.save(&path, true, &o).unwrap().mode, "incremental");
    assert_eq!(std::fs::read(&path).unwrap(), base, "the file is the document as opened again");
    assert_eq!(edit::get_metadata(&open(&path), false).title.as_deref(), Some("A"));
    let _ = std::fs::remove_dir_all(&w);
}

/// A journal written after a save that appended its update replays on the file's own beginning:
/// the document as it was opened, with the edits still undoable.
fn a_journal_after_an_appended_save_replays_the_state() {
    let w = dir("appended");
    let path = w.join("a.pdf");
    let base = tiny("A");
    std::fs::write(&path, &base).unwrap();
    let mut d = open(&path);
    d.apply(Op::Rotate { pages: vec![0], degrees: 90, absolute: false }).unwrap();
    assert_eq!(d.save(&path, true, &SaveOptions::default()).unwrap().mode, "incremental");
    let j = Journal::of_saved(&d, &path, true, &w).unwrap();
    assert_eq!(j.appended, Some(base.len() as u64));
    assert_eq!(j.fit(), Fit::Same);
    let mut r = j.open(None).unwrap();
    assert_eq!(j.replay(&mut r), (d.history().len(), None));
    assert_eq!(without_id(r.to_bytes(&SaveOptions::default()).unwrap()), without_id(d.to_bytes(&SaveOptions::default()).unwrap()));
    // Undone past the save, the same journal is still the document as opened with fewer edits.
    d.undo().unwrap();
    let j = Journal::of_saved(&d, &path, true, &w).unwrap();
    assert_eq!(j.fit(), Fit::Same);
    let mut r = j.open(None).unwrap();
    assert_eq!(j.replay(&mut r), (0, None));
    let opened = edit::open(Arc::new(Bytes::Owned(base.clone())), None, None).unwrap();
    assert_eq!(without_id(r.to_bytes(&SaveOptions::default()).unwrap()), without_id(opened.to_bytes(&SaveOptions::default()).unwrap()));
    journal::remove(&w, &path).unwrap();
    let _ = std::fs::remove_dir_all(&w);
}

/// A journal written after a Save As (a rewrite to another file, or over the file) keeps the
/// document's bytes as opened beside it: replaying the edits on them gives the same document.
fn a_journal_after_a_rewrite_save_replays_the_state() {
    let w = dir("rewritten");
    let path = w.join("a.pdf");
    let base = tiny("A");
    std::fs::write(&path, &base).unwrap();
    let mut d = open(&path);
    d.apply(Op::SetMetadata { changes: vec![("title".into(), Some("Renamed".into()))], clear: false, strip_xmp: false }).unwrap();
    assert_eq!(d.save(&path, true, &SaveOptions { mode: edit::SaveMode::Rewrite, ..Default::default() }).unwrap().mode, "rewrite");
    let j = Journal::of_saved(&d, &path, false, &w).unwrap();
    assert!(j.path.is_some(), "the file no longer begins with the document as opened");
    assert_eq!(j.fit(), Fit::Same);
    assert!(std::fs::metadata(journal::base_file(&w, &path)).unwrap().len() == base.len() as u64);
    let mut r = j.open(None).unwrap();
    assert_eq!(j.replay(&mut r), (d.history().len(), None));
    assert_eq!(without_id(r.to_bytes(&SaveOptions::default()).unwrap()), without_id(d.to_bytes(&SaveOptions::default()).unwrap()));
    // Undone past the save: the replayed document is the one opened, not the rewritten file.
    d.undo().unwrap();
    let j = Journal::of_saved(&d, &path, false, &w).unwrap();
    let mut r = j.open(None).unwrap();
    assert_eq!(j.replay(&mut r), (0, None));
    assert_eq!(edit::get_metadata(&r, false).title.as_deref(), Some("A"));
    journal::remove(&w, &path).unwrap();
    assert!(!journal::base_file(&w, &path).exists(), "the kept bytes go with the journal");
    let _ = std::fs::remove_dir_all(&w);
}

/// A save over the document's own file, appended or written whole, refuses a file another app
/// changed since (it was written whole over it, the other app's version lost); saving over it on
/// purpose (`in_place` false) writes it, and a save's own file is the document's.
fn a_save_never_replaces_a_file_another_app_changed() {
    let w = dir("changed");
    let path = w.join("a.pdf");
    std::fs::write(&path, tiny("A")).unwrap();
    let mut d = open(&path);
    d.apply(Op::Rotate { pages: vec![0], degrees: 90, absolute: false }).unwrap();
    let theirs = tiny("Theirs");
    std::fs::write(&path, &theirs).unwrap();
    for mode in [edit::SaveMode::Rewrite, Default::default()] {
        let e = d.save(&path, true, &SaveOptions { mode, ..Default::default() }).unwrap_err();
        assert_eq!(e.kind, reader_core::ErrorKind::Changed);
        assert_eq!(std::fs::read(&path).unwrap(), theirs, "the other app's version stays");
    }
    assert!(!d.file_fits(&path, None));
    d.save(&path, false, &SaveOptions { mode: edit::SaveMode::Rewrite, ..Default::default() }).unwrap();
    assert_ne!(std::fs::read(&path).unwrap(), theirs);
    let m = std::fs::metadata(&path).unwrap();
    let at = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos() as i128);
    assert!(d.file_fits(&path, Some((m.len(), at))), "the file its save wrote is its own");
    let _ = std::fs::remove_dir_all(&w);
}

/// After Save As (file A -> file B), recovery verifies the replay base (A) as well as destination B:
/// modifying or deleting A must report Changed / Missing instead of Fit::Same.
fn save_as_journal_verifies_replay_base() {
    let w = dir("save-as-base");
    let a = w.join("a.pdf");
    let b = w.join("b.pdf");
    std::fs::write(&a, tiny("Original")).unwrap();
    let mut d = open(&a);
    d.apply(Op::Rotate { pages: vec![0], degrees: 90, absolute: false }).unwrap();
    assert_eq!(d.save(&b, false, &SaveOptions { new_file: true, mode: edit::SaveMode::Rewrite, ..Default::default() }).unwrap().mode, "rewrite");
    d.apply(Op::Rotate { pages: vec![0], degrees: 90, absolute: false }).unwrap();
    let j = Journal::of_saved(&d, &b, false, &w).unwrap();
    assert_eq!(j.file.path, a);
    assert_eq!(j.path.as_deref(), Some(b.as_path()));
    assert_eq!(j.fit(), Fit::Same);

    // Modifying replay base A while destination B is untouched must be caught.
    std::fs::write(&a, tiny("ModifiedElsewhere")).unwrap();
    assert!(matches!(j.fit(), Fit::Changed(_)), "modified replay base must report Changed");

    // Removing replay base A while destination B is untouched must report Missing.
    std::fs::remove_file(&a).unwrap();
    assert_eq!(j.fit(), Fit::Missing, "missing replay base must report Missing");

    let _ = std::fs::remove_dir_all(&w);
}

/// Recovery: a journal brings the same document back; saves replace the file whole.
#[test]
fn recovery() {
    let cases: &[(&str, fn())] = &[
        ("a_journal_brings_the_same_document_back", a_journal_brings_the_same_document_back),
        ("saves_replace_the_file_whole", saves_replace_the_file_whole),
        ("each_copy_keeps_its_own_markups", each_copy_keeps_its_own_markups),
        ("state_marks_name_a_history_state", state_marks_name_a_history_state),
        ("saving_after_undoing_past_a_save_writes_the_undone_state", saving_after_undoing_past_a_save_writes_the_undone_state),
        ("a_journal_after_an_appended_save_replays_the_state", a_journal_after_an_appended_save_replays_the_state),
        ("a_journal_after_a_rewrite_save_replays_the_state", a_journal_after_a_rewrite_save_replays_the_state),
        ("a_save_never_replaces_a_file_another_app_changed", a_save_never_replaces_a_file_another_app_changed),
        ("save_as_journal_verifies_replay_base", save_as_journal_verifies_replay_base),
    ];
    for (name, case) in cases {
        eprintln!("case: {name}");
        case();
    }
}
