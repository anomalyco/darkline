//! The on-disk OCR cache: hits skip the recogniser, a different file or recogniser misses,
//! a damaged entry is redone, and the folder stays under its bound.
#![cfg(feature = "ocr")]

use reader_core::{Bitmap, CancelToken, Document, OcrCache, OcrLine, OcrPage, OcrParams, OcrWord, Quad, Rect, Recognizer, Result};
use std::sync::atomic::{AtomicUsize, Ordering};

/// A one-page PDF; `label` makes files with different bytes.
fn pdf(label: &str) -> Vec<u8> {
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Label ({label}) >>"),
        "<< /Length 0 >>\nstream\n\nendstream".to_string(),
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offs = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend(format!("{} 0 obj\n{o}\nendobj\n", i + 1).bytes());
    }
    let xref = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).bytes());
    for o in offs {
        out.extend(format!("{o:010} 00000 n \n").bytes());
    }
    out.extend(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).bytes());
    out
}

struct Fake {
    calls: AtomicUsize,
    id: &'static str,
}

impl Recognizer for Fake {
    fn recognize(&self, _image: &Bitmap, _cancel: &CancelToken) -> Result<OcrPage> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let w = OcrWord { text: "cached".into(), quad: Quad::from_rect(Rect::new(10.0, 10.0, 60.0, 22.0)), confidence: 0.9 };
        Ok(OcrPage { lines: vec![OcrLine { words: vec![w], ..Default::default() }], engine: self.id.into(), ..Default::default() })
    }
    fn cache_id(&self) -> Option<String> {
        Some(self.id.into())
    }
}

fn force() -> OcrParams {
    OcrParams { force: true, dpi: 72.0 }
}

fn dir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("reader-ocr-cache-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

/// `pdf(label)` encrypted (AES-256) with `password` to open it (none: opens without one), as
/// reader-ops writes it.
fn encrypted(label: &str, password: &str) -> Vec<u8> {
    use reader_ops::edit::{EncryptOptions, SaveMode, SaveOptions};
    let doc = reader_ops::edit::open(std::sync::Arc::new(reader_ops::Bytes::Owned(pdf(label))), None, None).unwrap();
    let e = EncryptOptions { user_password: password.into(), owner_password: "owner".into(), print: true, print_high_quality: true, modify: true, copy: true, annotate: true, fill_forms: true, accessibility: true, assemble: true, encrypt_metadata: true };
    doc.to_bytes(&SaveOptions { mode: SaveMode::Rewrite, encrypt: Some(e), ..Default::default() }).unwrap()
}

fn entries(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect()
}

/// H-5 (security audit): the text recognised in an encrypted document (with or without
/// a password to open it) never goes to the cache on disk, where it would be readable without it.
fn an_encrypted_documents_text_is_never_cached() {
    let d = dir("encrypted");
    let cache = OcrCache::new(&d, 1 << 20);
    let a = Fake { calls: AtomicUsize::new(0), id: "engine-a/1" };
    let c = CancelToken::new();
    for pw in ["pw", ""] {
        let doc = Document::from_bytes(encrypted("secret", pw), if pw.is_empty() { None } else { Some(pw) }).unwrap();
        let page = doc.recognize_cached(0, &a, force(), Some(&cache), &c).unwrap();
        assert!(!page.lines.is_empty(), "recognised");
    }
    assert_eq!(a.calls.load(Ordering::SeqCst), 2);
    assert!(entries(&d).is_empty(), "cached: {:?}", entries(&d));
    let _ = std::fs::remove_dir_all(&d);
}

/// H-5: the cache's folder and entries are this user's only.
#[cfg(unix)]
fn the_cache_is_this_users_only() {
    use std::os::unix::fs::PermissionsExt;
    let d = dir("private").join("ocr");
    let cache = OcrCache::new(&d, 1 << 20);
    let a = Fake { calls: AtomicUsize::new(0), id: "engine-a/1" };
    Document::from_bytes(pdf("private"), None).unwrap().recognize_cached(0, &a, force(), Some(&cache), &CancelToken::new()).unwrap();
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&d), 0o700, "the cache folder");
    let files = entries(&d);
    assert_eq!(files.len(), 1);
    assert_eq!(mode(&files[0]), 0o600, "a cache entry");
    let _ = std::fs::remove_dir_all(d.parent().unwrap());
}

/// H-5: an entry is written to a temporary file first; a symlink planted at its name leads
/// nowhere.
#[cfg(unix)]
fn a_symlink_at_the_caches_temporary_path_is_never_followed() {
    let d = dir("symlink");
    std::fs::create_dir_all(&d).unwrap();
    let victim = d.with_extension("victim");
    std::fs::write(&victim, b"the victim's file").unwrap();
    let key = "0123456789abcdef";
    std::os::unix::fs::symlink(&victim, d.join(format!("{key}.{}.tmp", std::process::id()))).unwrap();
    let w = OcrWord { text: "cached".into(), quad: Quad::from_rect(Rect::new(10.0, 10.0, 60.0, 22.0)), confidence: 0.9 };
    OcrCache::new(&d, 1 << 20).put(key, &OcrPage { lines: vec![OcrLine { words: vec![w], ..Default::default() }], ..Default::default() });
    assert!(std::fs::read(&victim).unwrap() == b"the victim's file", "the cache wrote through a planted symlink");
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_file(&victim);
}

/// H-5 (security audit): an encrypted document's text is never cached; on Unix, the cache is this
/// user's only and its temporary file is never written through a symlink.
#[test]
fn ocr_cache_is_private_and_never_holds_encrypted_text() {
    #[allow(unused_mut)]
    let mut cases: Vec<(&str, fn())> = vec![("an_encrypted_documents_text_is_never_cached", an_encrypted_documents_text_is_never_cached)];
    #[cfg(unix)]
    cases.extend([
        ("the_cache_is_this_users_only", the_cache_is_this_users_only as fn()),
        ("a_symlink_at_the_caches_temporary_path_is_never_followed", a_symlink_at_the_caches_temporary_path_is_never_followed),
    ]);
    for (name, case) in cases {
        eprintln!("case: {name}");
        case();
    }
}

/// Scoped cancellation hooks fire immediately when already cancelled, fire once on `cancel()`, and
/// unregister without retaining closures when the guard drops.
#[test]
fn cancel_token_scoped_hooks_fire_and_unregister_cleanly() {
    use std::sync::Arc;

    // Already cancelled: fires immediately, and repeat `cancel()` does not re-fire.
    let c = CancelToken::new();
    c.cancel();
    let hits = Arc::new(AtomicUsize::new(0));
    let _g = c.on_cancel_scoped({
        let hits = Arc::clone(&hits);
        move || {
            hits.fetch_add(1, Ordering::SeqCst);
        }
    });
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    c.cancel();
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // Uncancelled: fires once when `cancel()` is called, never after dropped guard unregisters.
    let c = CancelToken::new();
    let dropped_hits = Arc::new(AtomicUsize::new(0));
    let live_hits = Arc::new(AtomicUsize::new(0));
    {
        let _gone = c.on_cancel_scoped({
            let dropped_hits = Arc::clone(&dropped_hits);
            move || {
                dropped_hits.fetch_add(1, Ordering::SeqCst);
            }
        });
    }
    let _live = c.on_cancel_scoped({
        let live_hits = Arc::clone(&live_hits);
        move || {
            live_hits.fetch_add(1, Ordering::SeqCst);
        }
    });
    assert_eq!(live_hits.load(Ordering::SeqCst), 0);
    c.cancel();
    assert_eq!(dropped_hits.load(Ordering::SeqCst), 0);
    assert_eq!(live_hits.load(Ordering::SeqCst), 1);
    c.cancel();
    assert_eq!(live_hits.load(Ordering::SeqCst), 1);

    // Reusing one token across many operations drops each closure as soon as its guard drops.
    let c = CancelToken::new();
    let probe = Arc::new(());
    for _ in 0..1000 {
        let held = Arc::clone(&probe);
        let guard = c.on_cancel_scoped(move || drop(held));
        assert_eq!(Arc::strong_count(&probe), 2);
        drop(guard);
        assert_eq!(Arc::strong_count(&probe), 1);
    }

    // A panicking hook must not suppress sibling cancellation hooks.
    let c = CancelToken::new();
    let sibling_hits = Arc::new(AtomicUsize::new(0));
    let _g1 = c.on_cancel_scoped(|| panic!("boom"));
    let _g2 = c.on_cancel_scoped({
        let sibling_hits = Arc::clone(&sibling_hits);
        move || {
            sibling_hits.fetch_add(1, Ordering::SeqCst);
        }
    });
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| c.cancel())).is_err());
    assert_eq!(sibling_hits.load(Ordering::SeqCst), 1);
}
