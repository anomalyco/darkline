//! Files on disk (security audit H-6, M-3, L-5): temporary files are never reached
//! through a symlink planted at their path, replacing a file never takes a symlink target's
//! permissions (the image spill file's are checked in edit::compress), journals never hold an encrypted
//! document's edits or a pending redaction's pixels, and a file cut short underneath doesn't
//! crash the process.

use reader_ops::Bytes;
use reader_ops::edit::{self, EncryptOptions, Op, SaveMode, SaveOptions, journal};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A PDF from object bodies (each without `N 0 obj`), with a correct cross-reference table.
fn pdf(objs: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(o);
        out.extend_from_slice(b"\nendobj\n");
    }
    let x = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", objs.len() + 1).as_bytes());
    for o in offs {
        out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut o = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    o.extend_from_slice(data);
    o.extend_from_slice(b"\nendstream");
    o
}

/// One page of text (`lines` lines of it).
fn text_pdf(lines: usize) -> Vec<u8> {
    let content = "BT /F1 12 Tf 72 720 Td (A line of text on the page.) Tj ET\n".repeat(lines);
    pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 612 792] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_vec(),
        stream("", content.as_bytes()),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
    ])
}

/// One page with a `side` x `side` RGB image (its pixels `px`, unfiltered) drawn 100 pt wide.
fn image_pdf(side: u32, px: &[u8]) -> Vec<u8> {
    pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 300] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /XObject << /Im1 5 0 R >> >> >>".to_vec(),
        stream("", b"q 100 0 0 100 50 50 cm /Im1 Do Q"),
        stream(&format!("/Type /XObject /Subtype /Image /Width {side} /Height {side} /ColorSpace /DeviceRGB /BitsPerComponent 8"), px),
    ])
}

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("reader-files-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn open(path: &Path, password: Option<&str>) -> edit::EditDoc {
    edit::open(Arc::new(Bytes::open(path).unwrap()), password, Some(path)).unwrap()
}

fn encrypt(pw: &str) -> SaveOptions {
    let e = EncryptOptions {
        user_password: pw.into(),
        owner_password: pw.into(),
        print: true,
        print_high_quality: true,
        modify: true,
        copy: true,
        annotate: true,
        fill_forms: true,
        accessibility: true,
        assemble: true,
        encrypt_metadata: true,
    };
    SaveOptions { mode: SaveMode::Rewrite, encrypt: Some(e), ..Default::default() }
}

/// H-6: a save writes a temporary file beside its target; a symlink planted at every name it
/// could take (this process's id and a counter) leads nowhere.
#[cfg(unix)]
fn a_save_never_writes_through_a_symlink_at_its_temporary_path() {
    let d = scratch("save-symlink");
    let target = d.join("doc.pdf");
    std::fs::write(&target, text_pdf(3)).unwrap();
    let victim = d.join("victim");
    std::fs::write(&victim, b"the victim's file").unwrap();
    let pid = std::process::id();
    for k in 0..1_000 {
        let _ = std::os::unix::fs::symlink(&victim, d.join(format!(".doc.pdf.save-{pid}-{k}.tmp")));
    }
    let mut doc = open(&target, None);
    doc.apply(Op::Rotate { pages: vec![0], degrees: 90, absolute: false }).unwrap();
    doc.save(&target, true, &SaveOptions { mode: SaveMode::Rewrite, ..Default::default() }).unwrap();
    assert!(std::fs::read(&victim).unwrap() == b"the victim's file", "the save wrote through a planted symlink");
    assert_eq!(edit::open(Arc::new(Bytes::open(&target).unwrap()), None, None).unwrap().page_count(), 1);
    let _ = std::fs::remove_dir_all(&d);
}

/// H-6: replacing a file that is a symlink doesn't give the new file the link target's
/// permissions (another user's 0666 file would make ours world-writable).
#[cfg(unix)]
fn replacing_a_symlink_never_takes_its_targets_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let d = scratch("replace-symlink");
    let victim = d.join("victim");
    std::fs::write(&victim, b"the victim's file").unwrap();
    std::fs::set_permissions(&victim, std::fs::Permissions::from_mode(0o666)).unwrap();
    let dest = d.join("doc.pdf");
    std::os::unix::fs::symlink(&victim, &dest).unwrap();
    let tmp = d.join(".doc.pdf.new");
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp).unwrap();
        std::io::Write::write_all(&mut f, b"new bytes").unwrap();
    }
    reader_ops::pdf::durable::replace(&tmp, &dest).unwrap();
    let m = std::fs::symlink_metadata(&dest).unwrap();
    assert!(m.is_file());
    assert_eq!(m.permissions().mode() & 0o777, 0o600, "took the symlink target's permissions");
    assert_eq!(std::fs::read(&victim).unwrap(), b"the victim's file");
    let _ = std::fs::remove_dir_all(&d);
}

/// M-3: an encrypted file whose cross-reference table is damaged is read repaired, and its
/// edits still aren't journaled in clear.
fn a_repaired_encrypted_document_is_never_journaled() {
    let d = scratch("repaired-encrypted");
    let plain = d.join("plain.pdf");
    std::fs::write(&plain, text_pdf(3)).unwrap();
    let locked = open(&plain, None).to_bytes(&encrypt("pw")).unwrap();
    // Point startxref at the start of the file: the table is found by scanning.
    let at = locked.windows(9).rposition(|w| w == b"startxref").unwrap();
    let mut broken = locked[..at].to_vec();
    broken.extend_from_slice(b"startxref\n9\n%%EOF\n");
    let path = d.join("locked.pdf");
    std::fs::write(&path, &broken).unwrap();
    let mut doc = open(&path, Some("pw"));
    assert_eq!(doc.page_count(), 1, "read repaired");
    doc.apply(Op::SetMetadata { changes: vec![("title".into(), Some("typed secret".into()))], clear: false, strip_xmp: false }).unwrap();
    assert!(!journal::allowed(&doc), "a repaired encrypted document would be journaled in clear");
    let _ = std::fs::remove_dir_all(&d);
}

/// M-3: a redaction waiting to be saved holds the pixels of the images under it as they were;
/// they never reach the journal on disk.
fn a_pending_redactions_pixels_never_reach_the_journal() {
    let d = scratch("redact-journal");
    let side = 16u32;
    // A pattern no other part of the journal has.
    let px: Vec<u8> = (0..side * side * 3).map(|i| [0x5A, 0xC3, 0x96][i as usize % 3]).collect();
    let path = d.join("doc.pdf");
    std::fs::write(&path, image_pdf(side, &px)).unwrap();
    let mut doc = open(&path, None);
    // Page space runs down from the top: the image is at 50..150 across, 150..250 down.
    let areas = vec![(0usize, vec![[60.0, 160.0, 80.0, 180.0]])];
    let images = edit::redact::images_under(&doc, &areas).unwrap();
    assert_eq!(images.len(), 1, "the image under the area");
    assert_eq!(images[0].data, px);
    doc.apply(Op::Redact { areas, images, fill: None, terms: Vec::new(), remove_hidden: false }).unwrap();
    let body = match journal::Journal::of(&doc, 0) {
        Ok(j) => j.encode(),
        Err(_) => Vec::new(),
    };
    // base64 of the pattern, aligned to its 3-byte period: "WsOW" repeated.
    assert!(!body.windows(16).any(|w| w == b"WsOWWsOWWsOWWsOW"), "the journal holds the unredacted pixels");
    let _ = std::fs::remove_dir_all(&d);
}

/// L-5: a file cut short while it's open (another program truncating it, a network share
/// going away) gives an error or the old bytes, never a crash. Run in a child process, since a
/// crash would take the test runner with it.
#[cfg(unix)]
#[test]
fn a_file_truncated_underneath_doesnt_crash() {
    if let Some(path) = std::env::var_os("READER_TRUNCATE_CHILD") {
        let path = PathBuf::from(path);
        let doc = open(&path, None);
        std::fs::OpenOptions::new().write(true).open(&path).unwrap().set_len(0).unwrap();
        let _ = doc.to_bytes(&SaveOptions { mode: SaveMode::Rewrite, ..Default::default() });
        return;
    }
    let d = scratch("truncate");
    let path = d.join("doc.pdf");
    std::fs::write(&path, text_pdf(4000)).unwrap();
    let name = match module_path!().split_once("::") {
        Some((_, m)) => format!("{m}::a_file_truncated_underneath_doesnt_crash"),
        None => "a_file_truncated_underneath_doesnt_crash".into(),
    };
    let out = std::process::Command::new(std::env::current_exe().unwrap()).args([name.as_str(), "--exact", "--test-threads=1"]).env("READER_TRUNCATE_CHILD", &path).output().unwrap();
    use std::os::unix::process::ExitStatusExt;
    assert!(out.status.success(), "the child crashed: {:?} (signal {:?})", out.status, out.status.signal());
    let _ = std::fs::remove_dir_all(&d);
}

/// H-6 (security audit): a save's temporary file, and replacing a file that is a symlink.
#[cfg(unix)]
#[test]
fn temp_files_are_never_reached_through_symlinks() {
    let cases: &[(&str, fn())] = &[
        ("a_save_never_writes_through_a_symlink_at_its_temporary_path", a_save_never_writes_through_a_symlink_at_its_temporary_path),
        ("replacing_a_symlink_never_takes_its_targets_permissions", replacing_a_symlink_never_takes_its_targets_permissions),
    ];
    for (name, case) in cases {
        eprintln!("case: {name}");
        case();
    }
}

/// M-3 (security audit): a repaired encrypted document, and a pending redaction's pixels.
#[test]
fn journals_never_hold_secrets() {
    let cases: &[(&str, fn())] = &[
        ("a_repaired_encrypted_document_is_never_journaled", a_repaired_encrypted_document_is_never_journaled),
        ("a_pending_redactions_pixels_never_reach_the_journal", a_pending_redactions_pixels_never_reach_the_journal),
    ];
    for (name, case) in cases {
        eprintln!("case: {name}");
        case();
    }
}

/// Windows takes a path only up to MAX_PATH (260) unless it starts with `\\?\`: `std` adds that
/// itself, the raw `ReplaceFileW`/`MoveFileExW` calls a save ends in must too, or a document in
/// a deep OneDrive folder is written and then "not found" to the rename that has to move it.
#[test]
fn files_are_replaced_at_paths_past_max_path() {
    let d = scratch("long-path");
    let deep = d.join("a".repeat(96)).join("b".repeat(96)).join("c".repeat(64));
    let dest = deep.join("doc.pdf");
    assert!(dest.as_os_str().len() > 265, "the path is {} characters", dest.as_os_str().len());
    std::fs::create_dir_all(&deep).unwrap();
    // `create_beside` adds about 35 characters: a 235-character target puts its temporary file
    // over MAX_PATH, the case that failed although the target itself was short enough.
    let short = d.join("p".repeat(235usize.saturating_sub(d.as_os_str().len() + 9))).join("doc.pdf");
    assert_eq!(short.as_os_str().len(), 235);
    assert!(reader_ops::pdf::durable::temp_beside(&short, "test").as_os_str().len() > 260);
    std::fs::create_dir_all(short.parent().unwrap()).unwrap();
    for dest in [&dest, &short] {
        // A new file, then one replaced in place (ReplaceFileW, not only the rename for a new one).
        reader_ops::pdf::durable::write(dest, b"new").unwrap();
        assert_eq!(std::fs::read(dest).unwrap(), b"new");
        let (tmp, mut f) = reader_ops::pdf::durable::create_beside(dest, "test").unwrap();
        std::io::Write::write_all(&mut f, b"replaced").unwrap();
        reader_ops::pdf::durable::sync_file(&f).unwrap();
        drop(f);
        reader_ops::pdf::durable::replace(&tmp, dest).unwrap();
        assert_eq!(std::fs::read(dest).unwrap(), b"replaced");
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// Issue #746: on macOS SMB/network shares, `F_FULLFSYNC` fails with `ENOTSUP` (os error 45,
/// which Rust maps to `ErrorKind::Uncategorized` on Darwin) while `fsync()` succeeds.
/// Verify the fallback policy accepts unsupported codes, falls back to `fsync`, never swallows
/// real I/O errors (`EIO`, `ENOSPC`, `EDQUOT`, `ESTALE`, `ECONNRESET`, `EBADF`, `EROFS`),
/// and on Apple systems verify real `sync_file` / `sync_data` succeed on `/dev/null` where
/// `F_FULLFSYNC` fails with `ENODEV`.
#[cfg(unix)]
#[test]
fn sync_falls_back_on_unsupported_fullfsync_and_propagates_io_errors() {
    use reader_core::private::{fullfsync_unsupported, sync_with_fallback};
    use reader_ops::pdf::durable;
    use std::io;

    #[cfg(target_vendor = "apple")]
    {
        assert_eq!(libc::ENOTSUP, 45);
        // Live macOS kernel proof: `File::sync_all` (`F_FULLFSYNC`) fails on /dev/null with
        // ENODEV (os error 19), while `durable::sync_file` and `durable::sync_data` fall back
        // to `libc::fsync` and succeed.
        let dev_null = std::fs::OpenOptions::new().write(true).open("/dev/null").unwrap();
        let raw = dev_null.sync_all().expect_err("F_FULLFSYNC should fail on /dev/null");
        assert_eq!(raw.raw_os_error(), Some(libc::ENODEV));
        durable::sync_file(&dev_null).expect("sync_file should fall back to fsync on /dev/null");
        durable::sync_data(&dev_null).expect("sync_data should fall back to fsync on /dev/null");
    }

    assert!(fullfsync_unsupported(&io::Error::from(io::ErrorKind::Unsupported)));
    assert!(fullfsync_unsupported(&io::Error::from_raw_os_error(libc::ENOSYS)));

    // Unsupported F_FULLFSYNC errors trigger fallback -> succeeds when fsync succeeds.
    for code in [libc::ENOTSUP, libc::EOPNOTSUPP, libc::ENOTTY, libc::EINVAL, libc::ENODEV] {
        let mut fell_back = false;
        let res = sync_with_fallback(
            || Err(io::Error::from_raw_os_error(code)),
            || {
                fell_back = true;
                Ok(())
            },
            fullfsync_unsupported,
        );
        assert!(fell_back, "expected fallback for errno {code}");
        assert!(res.is_ok(), "expected Ok after fallback for errno {code}: {res:?}");
    }

    // If fallback fsync itself fails with a real I/O error, that error MUST propagate.
    for fatal in [libc::EIO, libc::ENOSPC, libc::EDQUOT, libc::ESTALE, libc::ECONNRESET] {
        let err = sync_with_fallback(
            || Err(io::Error::from_raw_os_error(libc::ENOTSUP)),
            || Err(io::Error::from_raw_os_error(fatal)),
            fullfsync_unsupported,
        )
        .expect_err("fallback I/O failure must propagate");
        assert_eq!(err.raw_os_error(), Some(fatal));
    }

    // Real I/O errors from F_FULLFSYNC MUST NOT trigger fallback or be swallowed.
    for fatal in [libc::EIO, libc::ENOSPC, libc::EDQUOT, libc::ESTALE, libc::ECONNRESET, libc::EBADF, libc::EROFS, libc::EACCES, libc::EPERM] {
        let mut fell_back = false;
        let err = sync_with_fallback(
            || Err(io::Error::from_raw_os_error(fatal)),
            || {
                fell_back = true;
                Ok(())
            },
            fullfsync_unsupported,
        )
        .expect_err("primary I/O failure must propagate");
        assert!(!fell_back, "fatal errno {fatal} must not fall back");
        assert_eq!(err.raw_os_error(), Some(fatal));
    }

    // Directory sync treats unsupported codes (including ENOTSUP=45 on macOS) as non-fatal,
    // but still propagates real I/O failures.
    for ignored in [libc::ENOTSUP, libc::EOPNOTSUPP, libc::EINVAL, libc::ENOTTY, libc::ENODEV, libc::EROFS, libc::EBADF] {
        assert!(
            durable::dir_sync_unsupported(&io::Error::from_raw_os_error(ignored)),
            "dir_sync_unsupported should ignore errno {ignored}"
        );
    }
    for fatal in [libc::EIO, libc::ENOSPC, libc::EDQUOT, libc::ESTALE, libc::ECONNRESET] {
        assert!(
            !durable::dir_sync_unsupported(&io::Error::from_raw_os_error(fatal)),
            "dir_sync_unsupported must NOT ignore fatal errno {fatal}"
        );
    }
}

/// Saving in place over a file larger than `MAP_ABOVE` while an open `Document` and `EditDoc`
/// still hold read-only memory mappings of it must succeed (on Unix via `rename`, on Windows via
/// POSIX rename semantics fallback when `ReplaceFileW`/`MoveFileExW` reject the mapped target).
#[test]
fn saving_over_an_open_mapped_pdf_succeeds() {
    let d = scratch("save-over-mapped");
    let path = d.join("large.pdf");
    let payload = vec![b' '; reader_core::document::MAP_ABOVE as usize + 4096];
    let bytes = pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 612 792] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R >>".to_vec(),
        stream("", &payload),
    ]);
    std::fs::write(&path, &bytes).unwrap();
    let live_doc = reader_core::Document::open(&path).unwrap();
    let mut ed = edit::open_engine(live_doc.engine_file().unwrap(), None, Some(&path)).unwrap();
    ed.apply(Op::Rotate { pages: vec![0], degrees: 90, absolute: false }).unwrap();
    ed.save(&path, true, &SaveOptions::default()).expect("save over actively mapped file");

    // Existing open mapping remains valid and renderable after atomic replace.
    let cancel = reader_core::CancelToken::new();
    let bmp = live_doc.render(&reader_core::RenderRequest::page(0, 1.0), &cancel).expect("live mapped doc remains renderable");
    assert!(bmp.width > 0 && bmp.height > 0);
    let reopened = reader_core::Document::open(&path).unwrap();
    let sz = reopened.page_size(0).unwrap();
    assert!(sz.w > sz.h, "saved rotation should persist on disk (got {sz:?})");
    // A second consecutive save over the same path also succeeds while both mappings are live.
    let m = std::fs::metadata(&path).unwrap();
    let at = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos() as i128);
    let opts = SaveOptions { saved_file: Some((m.len(), at)), ..Default::default() };
    ed.apply(Op::Rotate { pages: vec![0], degrees: 90, absolute: false }).unwrap();
    ed.save(&path, true, &opts).expect("second consecutive save over actively mapped file");
    let reopened2 = reader_core::Document::open(&path).unwrap();
    let sz2 = reopened2.page_size(0).unwrap();
    assert!(sz2.h > sz2.w, "second rotation should persist on disk (got {sz2:?})");
    drop(reopened2);
    drop(ed);
    drop(live_doc);
    drop(reopened);
    let _ = std::fs::remove_dir_all(&d);
}

/// Mac App Store sandbox: the real `NSFileManager` item replacement swaps a file without
/// writing beside it, keeping its permissions and extended attributes; a symlink at the
/// destination is refused with `PermissionDenied` and orphaned staged temporaries clean up.
#[cfg(target_os = "macos")]
#[test]
fn macos_item_replacement_replaces_atomically_and_preserves_metadata() {
    use reader_ops::pdf::durable;
    use std::ffi::CString;
    use std::io::Write;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;

    let d = scratch("macos-item-replacement");
    let dest = d.join("doc.pdf");
    std::fs::write(&dest, b"before").unwrap();
    std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o640)).unwrap();
    let attr = CString::new("user.reader_test").unwrap();
    let value = b"kept";
    let c_dest = CString::new(dest.as_os_str().as_bytes()).unwrap();
    // SAFETY: `c_dest` and `attr` are valid NUL-terminated strings; `value` is valid for its length.
    #[allow(unsafe_code)]
    let set = unsafe { libc::setxattr(c_dest.as_ptr(), attr.as_ptr(), value.as_ptr().cast(), value.len(), 0, 0) };
    assert_eq!(set, 0, "setting the test extended attribute: {}", std::io::Error::last_os_error());

    let (tmp, mut f) = durable::create_in_replacement_dir(&dest, "save").unwrap();
    assert_ne!(tmp.parent(), dest.parent(), "the temporary file is not beside the destination");
    assert!(durable::is_staged(&tmp), "the temporary file is tracked as staged");
    f.write_all(b"after-replacement").unwrap();
    durable::sync_file(&f).unwrap();
    drop(f);
    durable::replace(&tmp, &dest).unwrap();

    assert_eq!(std::fs::read(&dest).unwrap(), b"after-replacement");
    let mode = std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o640, "permissions preserved");
    let mut buf = [0u8; 16];
    // SAFETY: `c_dest` and `attr` are valid NUL-terminated strings; `buf` is valid for its length.
    #[allow(unsafe_code)]
    let n = unsafe { libc::getxattr(c_dest.as_ptr(), attr.as_ptr(), buf.as_mut_ptr().cast(), buf.len(), 0, 0) };
    assert!(n >= 0, "reading the test extended attribute: {}", std::io::Error::last_os_error());
    assert_eq!(&buf[..n as usize], &value[..]);
    assert!(!tmp.exists(), "temporary file removed");
    assert!(tmp.parent().is_some_and(|p| !p.exists()), "staging directory removed");
    assert!(!durable::is_staged(&tmp), "staged bookkeeping removed");

    let new_dest = d.join("new.pdf");
    let (tmp, mut f) = durable::create_in_replacement_dir(&new_dest, "save").unwrap();
    f.write_all(b"fresh").unwrap();
    durable::sync_file(&f).unwrap();
    drop(f);
    durable::replace(&tmp, &new_dest).unwrap();
    assert_eq!(std::fs::read(&new_dest).unwrap(), b"fresh");
    assert!(!tmp.exists(), "temporary file removed");
    assert!(tmp.parent().is_some_and(|p| !p.exists()), "staging directory removed");
    assert!(!durable::is_staged(&tmp), "staged bookkeeping removed");

    let victim = d.join("victim");
    std::fs::write(&victim, b"untouched").unwrap();
    let link = d.join("link.pdf");
    std::os::unix::fs::symlink(&victim, &link).unwrap();
    let (tmp, mut f) = durable::create_in_replacement_dir(&link, "save").unwrap();
    f.write_all(b"replacement").unwrap();
    durable::sync_file(&f).unwrap();
    drop(f);
    let err = durable::replace_with_item_replacement(&tmp, &link).expect_err("a symlink target is refused");
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    assert_eq!(std::fs::read(&victim).unwrap(), b"untouched");
    assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
    assert!(tmp.exists(), "the refused temporary is left for remove_temp");
    assert!(durable::is_staged(&tmp));
    durable::remove_temp(&tmp);
    assert!(!tmp.exists());
    assert!(tmp.parent().is_some_and(|p| !p.exists()), "staging directory removed");
    assert!(!durable::is_staged(&tmp), "staged bookkeeping removed");

    let _ = std::fs::remove_dir_all(&d);
}

/// Mac App Store replacement paths: `publish_new` creates only a new file and refuses an
/// existing one with `AlreadyExists`; a refused staged temporary cleans up on `remove_temp`; and
/// `durable::write` keeps its private 0600 mode on both normal and sandbox paths.
#[cfg(target_os = "macos")]
#[test]
fn macos_item_replacement_publishes_new_and_keeps_private_writes() {
    use reader_ops::pdf::durable;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    let d = scratch("macos-item-replacement-new");

    let fresh = d.join("fresh.pdf");
    let (tmp, mut f) = durable::create_in_replacement_dir(&fresh, "save").unwrap();
    assert!(durable::is_staged(&tmp));
    f.write_all(b"fresh").unwrap();
    durable::sync_file(&f).unwrap();
    drop(f);
    durable::replace_with_item_replacement(&tmp, &fresh).unwrap();
    assert_eq!(std::fs::read(&fresh).unwrap(), b"fresh");
    assert!(!tmp.exists());
    assert!(tmp.parent().is_some_and(|p| !p.exists()));
    assert!(!durable::is_staged(&tmp));

    let published = d.join("published.pdf");
    let (tmp, mut f) = durable::create_in_replacement_dir(&published, "pub").unwrap();
    assert!(durable::is_staged(&tmp));
    f.write_all(b"published").unwrap();
    durable::sync_file(&f).unwrap();
    drop(f);
    durable::publish_new(&tmp, &published).unwrap();
    assert_eq!(std::fs::read(&published).unwrap(), b"published");
    assert!(!tmp.exists());
    assert!(tmp.parent().is_some_and(|p| !p.exists()));
    assert!(!durable::is_staged(&tmp));

    let (tmp, mut f) = durable::create_in_replacement_dir(&published, "pub").unwrap();
    assert!(durable::is_staged(&tmp));
    f.write_all(b"again").unwrap();
    durable::sync_file(&f).unwrap();
    drop(f);
    let err = durable::publish_new(&tmp, &published).expect_err("existing destination must not be replaced");
    assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(&published).unwrap(), b"published");
    assert!(tmp.exists(), "the caller removes the unpublished temporary");
    durable::remove_temp(&tmp);
    assert!(!tmp.exists());
    assert!(tmp.parent().is_some_and(|p| !p.exists()), "staging directory removed");
    assert!(!durable::is_staged(&tmp), "staged bookkeeping removed");

    let private = d.join("private.pdf");
    durable::write(&private, b"private").unwrap();
    assert_eq!(std::fs::read(&private).unwrap(), b"private");
    let mode = std::fs::metadata(&private).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "durable::write keeps the private mode");

    let _ = std::fs::remove_dir_all(&d);
}
