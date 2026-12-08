//! Remote `/GoToR` names: the guards a link has to pass before it can reach the filesystem.
//!
//! These are security findings, not feature tests: a name that is a network share, a device, a
//! scheme, a hidden stream, a device alias, a traversal or a symlink escaping the document's
//! folder must be refused or surfaced, never silently opened. The destination rules are here too:
//! a remote page is the other document's, so it is never clamped to this document's page count,
//! and a remote name is never looked up in this document's destinations.

use reader_core::gotor::{self, FileSpec, Outside, Refusal, RemoteDest, Resolution};
use reader_core::{Document, LinkTarget};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

fn plain(s: &str) -> FileSpec {
    FileSpec::from_plain(s)
}

fn refused(s: &str) -> Refusal {
    match gotor::parse(&plain(s)) {
        Err(reason) => reason,
        Ok(path) => panic!("{s:?} parsed as {}", path.display),
    }
}

#[test]
fn names_that_can_never_be_files_are_refused() {
    // A network share leaks credentials before a byte is read.
    assert_eq!(refused(r"\\attacker\share\x.pdf"), Refusal::Unc);
    assert_eq!(refused("//attacker/share/x.pdf"), Refusal::Unc);
    // The NT namespace names devices, not files.
    assert_eq!(refused(r"\\?\C:\x.pdf"), Refusal::DevicePath);
    assert_eq!(refused(r"\\.\PhysicalDrive0"), Refusal::DevicePath);
    assert_eq!(refused("//?/C:/x.pdf"), Refusal::DevicePath);
    assert_eq!(refused("//./PhysicalDrive0"), Refusal::DevicePath);
    // A handler, a script URL, a remote shell: not a path.
    for scheme in ["http://x/a.pdf", "https://x/a.pdf", "file:///etc/a.pdf", "javascript:alert(1)", "cmd:a.pdf", "data:text/plain,a.pdf", "mailto:a.pdf"] {
        assert_eq!(refused(scheme), Refusal::Scheme, "{scheme}");
    }
    // `C:name.pdf` depends on that drive's current directory: process state, not a name.
    assert_eq!(refused(r"C:name.pdf"), Refusal::DriveRelative);
    // A stream inside a file is a second, hidden file.
    assert_eq!(refused("dir/a.pdf:stream"), Refusal::AlternateDataStream);
    assert_eq!(refused("dir/a.pdf:$DATA"), Refusal::AlternateDataStream);
    // Windows device aliases, on every platform, so a document behaves the same on Windows.
    for name in ["CON", "con.pdf", "PRN.pdf", "AUX.pdf", "NUL.pdf", "COM1.pdf", "com9.PDF", "LPT1.pdf", "lpt9.pdf"] {
        assert_eq!(refused(name), Refusal::ReservedName, "{name}");
    }
    // Only a PDF, by its last extension, with a stem.
    for name in ["a.txt", "a.pdf.exe", "report.pdf/extra.txt", "pdf", ".pdf"] {
        assert_eq!(refused(name), Refusal::NotPdf, "{name}");
    }
    assert_eq!(refused("report.pdf/"), Refusal::Malformed, "a trailing separator names a directory");
    // An extension that Windows would trim is refused, not repaired.
    assert_eq!(refused("a.pdf."), Refusal::Malformed);
    assert_eq!(refused("a.pdf "), Refusal::Malformed);
    assert_eq!(refused("sub/"), Refusal::Malformed);
    // A name that can't be shown can't be trusted in a dialog: NUL truncates, controls and bidi
    // reorder, zero-width characters hide.
    assert_eq!(refused("a\0.pdf"), Refusal::Nul);
    assert_eq!(refused("a\u{1f}.pdf"), Refusal::Control);
    assert_eq!(refused("a\u{7f}.pdf"), Refusal::Control);
    assert_eq!(refused("invoice\u{202E}fdp.pdf"), Refusal::Bidi);
    assert_eq!(refused("a\u{200B}.pdf"), Refusal::Bidi);
    // Invisible format characters outside the bidi block hide a name just as well.
    assert_eq!(refused("a\u{061C}.pdf"), Refusal::Bidi, "Arabic letter mark");
    assert_eq!(refused("a\u{180E}.pdf"), Refusal::Bidi, "Mongolian vowel separator");
    assert_eq!(refused("a\u{2060}.pdf"), Refusal::Bidi, "word joiner");
    assert_eq!(refused("\u{FEFF}a.pdf"), Refusal::Bidi);
    // A `/FS /URL` file specification says it is a URL.
    let mut url = plain("a.pdf");
    url.system = Some("URL".into());
    assert_eq!(gotor::parse(&url).err(), Some(Refusal::UnsupportedFs));
    let long = format!("{}.pdf", "a".repeat(gotor::MAX_BYTES));
    assert_eq!(refused(&long), Refusal::TooLong);
    let deep = (0..=gotor::MAX_DEPTH).map(|_| "d").collect::<Vec<_>>().join("/") + "/a.pdf";
    assert_eq!(refused(&deep), Refusal::TooDeep);
}

#[test]
fn safe_names_keep_their_shape() {
    let path = gotor::parse(&plain("reports/./2024/../q3.pdf")).expect("inside");
    assert_eq!((path.root, path.parts.len(), path.name.as_str()), (reader_core::gotor::Root::Relative, 2, "q3.pdf"));
    assert_eq!((path.display.as_str(), path.hint.as_str(), path.parent_escapes), ("reports/q3.pdf", "reports/q3.pdf", 0));
    // `/C/dir/a.pdf` is absolute: outside the folder, which is the safe answer either way.
    let path = gotor::parse(&plain("/C/dir/a.pdf")).expect("absolute");
    assert_eq!((path.root, path.display.as_str(), path.hint.as_str()), (reader_core::gotor::Root::Absolute, "/C/dir/a.pdf", ""));
    let path = gotor::parse(&plain(r"C:\docs\a.PDF")).expect("a drive path");
    assert_eq!((path.root, path.name.as_str()), (reader_core::gotor::Root::Drive('C'), "a.PDF"));
    // `/UF` wins over `/F`, and every key is validated by the same parser.
    let spec = FileSpec { unicode: Some("übung.pdf".into()), platform: Some("other.pdf".into()), ..FileSpec::default() };
    assert_eq!(spec.choose().map(|(key, _)| key), Ok("UF"));
    // A file that is a directory is not a PDF.
    assert_eq!(refused("folder.pdf/"), Refusal::Malformed);
}

fn temp(name: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!("reader-gotor-{}-{}-{name}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

#[test]
fn resolution_stays_inside_the_documents_folder() {
    let dir = temp("inside");
    let pdf = dir.join("chapter.pdf");
    std::fs::write(&pdf, b"%PDF-1.7\n%%EOF\n").unwrap();
    let dir_canon = std::fs::canonicalize(&dir).unwrap();

    let pdf_canon = dir_canon.join("chapter.pdf");
    assert_eq!(gotor::resolve(&plain("chapter.pdf"), Some(&dir)), Resolution::SameDirectory(pdf_canon.clone()));
    assert_eq!(gotor::resolve(&plain("./chapter.pdf"), Some(&dir)), Resolution::SameDirectory(pdf_canon.clone()));
    assert!(matches!(gotor::resolve(&plain("../chapter.pdf"), Some(&dir)), Resolution::OutsideDirectory { reason: Outside::ParentEscape, .. }));
    assert!(matches!(gotor::resolve(&plain("sub/../../chapter.pdf"), Some(&dir)), Resolution::OutsideDirectory { reason: Outside::ParentEscape, .. }));
    assert!(matches!(gotor::resolve(&plain("/etc/chapter.pdf"), Some(&dir)), Resolution::OutsideDirectory { reason: Outside::Absolute, .. }));
    assert!(matches!(gotor::resolve(&plain("missing.pdf"), Some(&dir)), Resolution::NotFound { expected_path, .. } if expected_path == dir.join("missing.pdf")));
    assert_eq!(gotor::resolve(&plain("chapter.pdf"), None), Resolution::Sandboxed { file_name: "chapter.pdf".into(), relative_hint: "chapter.pdf".into() });
    assert!(matches!(gotor::resolve(&plain("CON"), Some(&dir)), Resolution::Blocked { reason: Refusal::ReservedName }));

    // The file's header is checked, not its name.
    let file = gotor::verify_pdf_file(&pdf).expect("a PDF");
    assert_eq!(file.metadata().unwrap().len(), 15);
    let fake = dir.join("fake.pdf");
    std::fs::write(&fake, b"not a PDF at all").unwrap();
    assert_eq!(gotor::verify_pdf_file(&fake).err(), Some(Refusal::NotPdf));
    assert_eq!(gotor::verify_pdf_file(&dir).err(), Some(Refusal::Folder));

    // A name that resolves to a directory is a folder, not a PDF.
    std::fs::create_dir(dir.join("folder.pdf")).unwrap();
    assert!(matches!(gotor::resolve(&plain("folder.pdf"), Some(&dir)), Resolution::Blocked { reason: Refusal::Folder }));

    #[cfg(unix)]
    {
        // A shortcut inside the folder that leads outside it is an escape, canonical checked.
        let outside = temp("outside");
        let secret = outside.join("secret.pdf");
        std::fs::write(&secret, b"%PDF-1.7\n%%EOF\n").unwrap();
        std::os::unix::fs::symlink(&secret, dir.join("link.pdf")).unwrap();
        match gotor::resolve(&plain("link.pdf"), Some(&dir)) {
            Resolution::OutsideDirectory { resolved, reason: Outside::Symlink } => assert_eq!(resolved, std::fs::canonicalize(&secret).unwrap()),
            other => panic!("{other:?}"),
        }
        // A shortcut to a sibling inside the folder stays inside.
        std::os::unix::fs::symlink(&pdf, dir.join("sibling.pdf")).unwrap();
        assert_eq!(gotor::resolve(&plain("sibling.pdf"), Some(&dir)), Resolution::SameDirectory(pdf_canon.clone()));
        let _ = std::fs::remove_dir_all(outside);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A PDF from object bodies, numbered 1 on.
fn pdf(objs: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

#[test]
fn a_remote_destination_is_the_other_documents() {
    // One page here, a link into page 8 of another file, and a local destination called "Annex"
    // that must not be used to resolve the remote name.
    let bytes = pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R /Dests << /Annex [3 0 R /Fit] >> >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] /Annots [4 0 R 5 0 R] >>".to_vec(),
        b"<< /Type /Annot /Subtype /Link /Rect [0 0 100 20] /A << /S /GoToR /F (other.pdf) /D [7 /XYZ 0 100 0] /NewWindow true >> >>".to_vec(),
        b"<< /Type /Annot /Subtype /Link /Rect [0 30 100 50] /A << /S /GoToR /F (other.pdf) /D (Annex) >> >>".to_vec(),
    ]);
    let doc = Document::from_bytes(bytes, None).unwrap();
    let links = doc.links(0);
    assert_eq!(links.len(), 2);
    match &links[0].target {
        LinkTarget::GoToR { file, dest, new_window } => {
            assert_eq!(file.raw_display(), "other.pdf");
            assert_eq!(*dest, Some(RemoteDest::Explicit { page: 7, top: Some(100.0) }), "a remote page past this document's count is kept");
            assert_eq!(*new_window, Some(true));
        }
        other => panic!("{other:?}"),
    }
    match &links[1].target {
        LinkTarget::GoToR { dest, .. } => assert_eq!(*dest, Some(RemoteDest::Named("Annex".into())), "a remote name is never resolved here"),
        other => panic!("{other:?}"),
    }
    // The named destination does resolve when asked about *this* document.
    assert_eq!(doc.resolve_named_dest("Annex"), Some((0, None)));
}