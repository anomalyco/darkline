//! Editing through the C interface: saving into a descriptor (the security audit's H-6), and
//! edits kept through a file that changed under them.

use super::pdf;
use reader::*;
use std::ffi::CString;
use std::ptr;


fn c(p: &std::path::Path) -> CString {
    CString::new(p.to_str().unwrap()).unwrap()
}

/// Page `page`'s annotations: (id, kind, rect, text).
unsafe fn annots(e: *const ReaderEdit, page: u32) -> Vec<(u64, u32, ReaderRect, String)> {
    let mut a = ptr::null_mut();
    assert_eq!(unsafe { reader_edit_annots(e, page, &mut a) }, ReaderStatus::Ok);
    let (mut n, mut sl) = (0, 0);
    let items = unsafe { std::slice::from_raw_parts(reader_annots_items(a, &mut n), n) };
    let strings = unsafe { reader_annots_strings(a, &mut sl) };
    let out = items.iter().map(|i| (i.id, i.kind, i.rect, unsafe { String::from_utf8(std::slice::from_raw_parts(strings.add(i.text_offset as usize), i.text_len as usize).to_vec()).unwrap() })).collect();
    unsafe { reader_annots_free(a) };
    out
}

/// Pixels of page 0 at 1x that aren't white, in the document handle given.
unsafe fn inked(d: *const ReaderDocument) -> usize {
    let (w, h) = (612u32, 792u32);
    let mut px = vec![0u8; (w * h * 4) as usize];
    assert_eq!(unsafe { reader_render(d, 0, 1.0, 0, 0, w, h, px.as_mut_ptr(), (w * 4) as usize, px.len(), ptr::null(), READER_RENDER_RGBX, ptr::null_mut()) }, ReaderStatus::Ok);
    px.chunks(4).filter(|p| p[0] < 200 || p[1] < 200 || p[2] < 200).count()
}

/// H-6 (deep security pass): a save into a descriptor that rewrites the file (shorter: an
/// unreferenced 5 MB object dropped) never changes bytes a document still maps. The document
/// opened from that descriptor goes on rendering (SIGBUS before: its pages lay past the new end).
#[cfg(unix)]
#[test]
fn a_descriptor_save_never_rewrites_under_a_mapping() {
    use std::os::fd::AsRawFd;
    let dir = std::env::temp_dir().join(format!("reader-edit-map-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let junk = "0".repeat(5 << 20);
    let text = "BT /F1 24 Tf 72 700 Td (Mapped) Tj ET";
    let bytes = pdf(&[
        "<< /Type /Catalog /Pages 3 0 R >>".into(),
        format!("<< /Length {} >>\nstream\n{junk}\nendstream", junk.len()),
        "<< /Type /Pages /Kids [4 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 3 0 R /MediaBox [0 0 612 792] /Contents 5 0 R /Resources << /Font << /F1 6 0 R >> >> /Annots [7 0 R] >>".into(),
        format!("<< /Length {} >>\nstream\n{text}\nendstream", text.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        "<< /Type /Annot /Subtype /Square /Rect [100 100 200 200] /C [1 0 0] >>".into(),
    ]);
    let file = dir.join("big.pdf");
    std::fs::write(&file, &bytes).unwrap();
    unsafe {
        // Its private copy in a temp folder of the app's (the fallback, read into memory, is what
        // the other descriptor tests take).
        assert_eq!(reader_set_temp_dir(c(&dir).as_ptr()), ReaderStatus::Ok);
        assert_eq!(reader_set_temp_dir(c"/no/such/folder".as_ptr()), ReaderStatus::InvalidArgument);
        let ro = std::fs::File::open(&file).unwrap();
        let mut d = ptr::null_mut();
        assert_eq!(reader_open_fd(ro.as_raw_fd(), ptr::null(), 0, &mut d), ReaderStatus::Ok);
        drop(ro);
        let mut e = ptr::null_mut();
        assert_eq!(reader_edit_begin(d, ptr::null(), 0, ptr::null(), ptr::null(), &mut e), ReaderStatus::Ok);
        // A deletion: the save rewrites the file whole, without the unreferenced object.
        let id = annots(e, 0)[0].0;
        let mut st = ReaderEditState::default();
        assert_eq!(reader_edit_delete_annots(e, 0, [id].as_ptr(), 1, &mut st), ReaderStatus::Ok);
        let rw = std::fs::OpenOptions::new().read(true).write(true).open(&file).unwrap();
        let mut rep = ReaderSaveReport::default();
        assert_eq!(reader_edit_save(e, rw.as_raw_fd(), &mut rep, &mut st), ReaderStatus::Ok);
        drop(rw);
        assert!(rep.incremental == 0 && std::fs::metadata(&file).unwrap().len() < 1 << 20, "{rep:?}");
        // The document opened before draws its page, as it was.
        assert!(inked(d) > 500);
        let mut shown = ptr::null_mut();
        assert_eq!(reader_edit_document(e, &mut shown), ReaderStatus::Ok);
        assert!(inked(shown) > 500);
        reader_close(shown);
        reader_edit_end(e);
        reader_close(d);
        // The copies were unlinked: nothing left in the folder but the file.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        assert_eq!(reader_set_temp_dir(ptr::null()), ReaderStatus::Ok);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

fn page(widths: &[u32]) -> Vec<u8> {
    let mut objs = vec!["<< /Type /Catalog /Pages 2 0 R >>".to_string()];
    let kids: Vec<String> = (0..widths.len()).map(|i| format!("{} 0 R", i + 3)).collect();
    objs.push(format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), widths.len()));
    objs.extend(widths.iter().map(|w| format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} 500] >>")));
    pdf(&objs)
}

const RED: ReaderMarkupStyle = ReaderMarkupStyle { color: [1.0, 0.0, 0.0], opacity: 1.0, width: 2.0 };

/// A session ended by a kill whose file another app then rewrote offered nothing (recoverable 0):
/// the edits were hidden, and the next change replaced their journal. They come back now, onto
/// the bytes they were made on (kept with the journal), and the changed file is written only when
/// the person says so (Replace).
#[test]
fn edits_on_a_file_another_app_changed_come_back() {
    let dir = std::env::temp_dir().join(format!("reader-edit-changed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (file, journals) = (dir.join("doc.pdf"), dir.join("journals"));
    std::fs::write(&file, page(&[300])).unwrap();
    let (jc, key) = (c(&journals), c"doc");
    unsafe {
        let mut d = ptr::null_mut();
        assert_eq!(reader_open_path(c(&file).as_ptr(), ptr::null(), 0, &mut d), ReaderStatus::Ok);
        let mut e = ptr::null_mut();
        assert_eq!(reader_edit_begin(d, ptr::null(), 0, jc.as_ptr(), key.as_ptr(), &mut e), ReaderStatus::Ok);
        let mut st = ReaderEditState::default();
        assert_eq!(reader_edit_add_shape(e, 0, READER_MARKUP_SQUARE, 10.0, 10.0, 90.0, 90.0, &RED, &mut st), ReaderStatus::Ok);
        assert_eq!(st.journaled, 1);
        // Killed: the session never ends. Another app writes the file.
        std::fs::write(dir.join("other.pdf"), page(&[400, 500])).unwrap();
        std::fs::rename(dir.join("other.pdf"), &file).unwrap();
        let mut d2 = ptr::null_mut();
        assert_eq!(reader_open_path(c(&file).as_ptr(), ptr::null(), 0, &mut d2), ReaderStatus::Ok);
        let mut e2 = ptr::null_mut();
        assert_eq!(reader_edit_begin(d2, ptr::null(), 0, jc.as_ptr(), key.as_ptr(), &mut e2), ReaderStatus::Ok);
        assert_eq!(reader_edit_recoverable(e2), 1);
        assert_eq!(reader_edit_fit(e2), READER_FIT_CHANGED);
        assert_eq!(reader_edit_recover(e2, &mut st), ReaderStatus::Ok);
        assert_eq!((st.page_count, st.unsaved, st.journaled), (1, 1, 1));
        assert_eq!(annots(e2, 0).len(), 1);
        // Save refuses; Replace writes the edits, on their page, over the other app's file.
        let mut rep = ReaderSaveReport::default();
        assert_eq!(reader_edit_save(e2, -1, &mut rep, &mut st), ReaderStatus::Changed);
        assert_eq!(std::fs::read(&file).unwrap(), page(&[400, 500]));
        assert_eq!(reader_edit_save_over(e2, -1, &mut rep, &mut st), ReaderStatus::Ok);
        assert_eq!((st.page_count, st.unsaved, reader_edit_fit(e2)), (1, 0, READER_FIT_SAME));
        let mut saved = ptr::null_mut();
        assert_eq!(reader_open_path(c(&file).as_ptr(), ptr::null(), 0, &mut saved), ReaderStatus::Ok);
        assert_eq!(reader_page_count(saved), 1);
        assert_eq!(reader_document_annots(saved, 0, ptr::null_mut(), 0), 1);
        // Saved: its journal and base are gone.
        assert!(std::fs::read_dir(&journals).unwrap().all(|f| f.unwrap().metadata().unwrap().len() == 0));
        for x in [saved, d2, d] {
            reader_close(x);
        }
        reader_edit_end(e2);
        reader_edit_end(e);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A save into a descriptor that appends nothing (no edits: Replace, or Save As of a signed file)
/// failed its own check ("ends without the update's cross-reference data"): it writes the
/// document as it is.
#[cfg(unix)]
#[test]
fn a_descriptor_save_with_nothing_to_append_writes_the_document() {
    use std::os::fd::AsRawFd;
    let dir = std::env::temp_dir().join(format!("reader-edit-empty-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("doc.pdf");
    std::fs::write(&file, page(&[300])).unwrap();
    unsafe {
        let rw = std::fs::OpenOptions::new().read(true).write(true).open(&file).unwrap();
        let mut d = ptr::null_mut();
        assert_eq!(reader_open_fd(rw.as_raw_fd(), ptr::null(), 0, &mut d), ReaderStatus::Ok);
        let mut e = ptr::null_mut();
        assert_eq!(reader_edit_begin(d, ptr::null(), 0, c(&dir.join("journals")).as_ptr(), c"doc".as_ptr(), &mut e), ReaderStatus::Ok);
        // Another app writes it in place.
        std::fs::write(&file, page(&[400, 500])).unwrap();
        assert_eq!(reader_edit_fit(e), READER_FIT_CHANGED);
        let mut st = ReaderEditState::default();
        assert_eq!(reader_edit_save_over(e, rw.as_raw_fd(), &mut ReaderSaveReport::default(), &mut st), ReaderStatus::Ok);
        assert_eq!(std::fs::read(&file).unwrap(), page(&[300]));
        reader_edit_end(e);
        reader_close(d);
    }
    let _ = std::fs::remove_dir_all(&dir);
}