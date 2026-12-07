//! `compress` end to end: what it promises about the file it writes. What a reduced copy keeps
//! (pages, text, links, forms, images below the resolution) is reader-ops' (tests/it/reduce.rs).

use crate::common::*;
use serde_json::Value;
use std::path::Path;

/// The app's levels (reader-ops' `compress::Level`) as `compress` flags.
const LEVELS: [(&str, &[&str]); 3] = [("lossless", &[]), ("balanced", &["--images", "--max-dpi", "150", "--quality", "75"]), ("smallest", &["--images", "--max-dpi", "72", "--quality", "60"])];

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn compress(f: &Path, out: &Path, flags: &[&str]) -> Value {
    let mut a = vec!["compress", s(f), "-o", s(out)];
    a.extend_from_slice(flags);
    json(&a)
}

/// An encrypted file's compressed copy stays encrypted, with its password and permissions (it was
/// written in the clear, with a warning). One level: the encryption is kept the same way after any
/// of them, and each open with a password takes half a second in a debug build.
#[test]
fn an_encrypted_file_stays_encrypted() {
    let d = tmp("compress-encrypted");
    let (enc, out) = (d.join("enc.pdf"), d.join("out.pdf"));
    let (pw, own) = (password_file(&d, "pw"), password_file(&d, "own"));
    ok(&["encrypt", s(&fixture(&d)), "--user-password-file", &pw, "--owner-password-file", &own, "--allow", "print", "-o", s(&enc)]);
    compress(&enc, &out, &[LEVELS[2].1, &["--password-file", &pw]].concat());
    assert_eq!(run(&["info", s(&out)]).status.code(), Some(5), "the copy opens without the password");
    let info = json(&["info", s(&out), "--password-file", &pw]);
    let security = &info["structure"]["security"];
    assert_eq!(security["method"], "AES-256", "{security}");
    let allowed: Vec<&str> = security["permissions"].as_object().unwrap().iter().filter(|(_, v)| v.as_bool() == Some(true)).map(|(k, _)| k.as_str()).collect();
    assert_eq!(allowed, ["print"], "{security}");
    assert_eq!(info["page_count"], 3);
}

/// A one-page PDF with nothing to compress, written as small as it can be: any rewrite is larger.
fn tiny(d: &Path) -> std::path::PathBuf {
    let objs = ["<< /Type /Catalog /Pages 2 0 R >>", "<< /Type /Pages /Kids [3 0 R] /Count 1 >>", "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] >>"];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offs = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let x = out.len();
    out.extend_from_slice(b"xref\n0 4\n0000000000 65535 f\r\n");
    for o in offs {
        out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n").as_bytes());
    let p = d.join("tiny.pdf");
    std::fs::write(&p, out).unwrap();
    p
}

/// A file compress can't make smaller is reported so and left as it was: written unchanged at
/// every level, and in place not replaced (it was, by the larger rewrite, while the report said
/// it was unchanged). --force writes the rewrite, in place too.
#[test]
fn a_file_that_cant_shrink_is_written_unchanged() {
    let d = tmp("compress-not-smaller");
    let f = tiny(&d);
    let read = |p: &Path| std::fs::read(p).unwrap();
    let was = read(&f);
    let unchanged = |r: &Value, what: &str| {
        assert!(r["warnings"].to_string().contains("wasn't smaller"), "{what}: {r}");
        assert_eq!(r["details"]["saved_bytes"], 0, "{what}: {r}");
    };
    for (level, flags) in LEVELS {
        let out = d.join(format!("{level}.pdf"));
        unchanged(&compress(&f, &out, flags), level);
        assert!(read(&out) == was, "{level}: not smaller, but not written unchanged");
    }
    unchanged(&json(&["compress", s(&f), "--in-place"]), "in place");
    assert!(read(&f) == was, "in place: not smaller, but replaced");
    let forced = d.join("forced.pdf");
    assert!(compress(&f, &forced, &["--force"])["details"]["saved_bytes"].as_i64().unwrap() < 0);
    ok(&["compress", s(&f), "--in-place", "--force"]);
    for p in [&forced, &f] {
        assert!(read(p) != was, "{}: --force didn't write the rewrite", s(p));
        assert_eq!(json(&["info", s(p)])["page_count"], 1);
    }
}

/// `-o -` writes the PDF to stdout by the same rule as a file: one compress can't make smaller
/// goes out unchanged, never as nothing (it was 0 bytes, with a report saying the rewrite was
/// kept), and --force writes the rewrite. A dry run writes no PDF there.
#[test]
fn a_file_that_cant_shrink_goes_to_stdout_unchanged() {
    let d = tmp("compress-stdout");
    let f = tiny(&d);
    let was = std::fs::read(&f).unwrap();
    let o = run(&["compress", s(&f), "-o", "-"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(o.stdout == was, "not smaller, but stdout wasn't the input: {} bytes from {}", o.stdout.len(), was.len());
    let o = run(&["compress", s(&f), "-o", "-", "--force"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(!o.stdout.is_empty() && o.stdout != was, "--force didn't write the rewrite: {} bytes", o.stdout.len());
    let forced = d.join("forced.pdf");
    std::fs::write(&forced, &o.stdout).unwrap();
    assert_eq!(json(&["info", s(&forced)])["page_count"], 1);
    let o = run(&["compress", s(&f), "-o", "-", "--dry-run"]);
    assert!(o.status.success() && !o.stdout.starts_with(b"%PDF"), "a dry run wrote the PDF to stdout");
}
/// A signed input is said to be signed, at every level and in place: a copy is a rewrite, so the
/// signatures it carries no longer hold. The copy still has the signature field with its value, so
/// nothing in the file itself says the signature went stale — which is why the warning has to.
#[test]
fn a_signed_input_is_told_it_loses_its_signatures() {
    let d = tmp("compress-signed");
    let f = signed_fixture(&d);
    assert!(json(&["forms", s(&f)])["signatures_exist"].as_bool().unwrap(), "the fixture isn't signed");
    let said = |r: &Value| r["warnings"].to_string().contains("signed");
    for (level, flags) in LEVELS {
        let out = d.join(format!("{level}.pdf"));
        let r = compress(&f, &out, flags);
        assert!(said(&r), "{level}: nothing said about the signatures: {r}");
        // Still looks signed, and the copy is a copy of the document: every page is there.
        assert!(json(&["forms", s(&out)])["signatures_exist"].as_bool().unwrap(), "{level}: the copy lost the field");
        assert_eq!(json(&["info", s(&out)])["page_count"], 3, "{level}");
    }
    assert!(said(&json(&["compress", s(&f), "--in-place"])), "in place: nothing said about the signatures");
    // Without --json too, where a person reads it.
    let plain = run(&["compress", s(&signed_fixture(&tmp("compress-signed-plain"))), "-o", s(&d.join("plain.pdf"))]);
    let out = String::from_utf8_lossy(&plain.stdout).to_string() + &String::from_utf8_lossy(&plain.stderr);
    assert!(out.contains("signed"), "nothing said about the signatures: {out}");
    // An unsigned file is not told it's signed.
    let plainer = compress(&fixture(&d), &d.join("unsigned.pdf"), &[]);
    assert!(!said(&plainer), "an unsigned file was called signed: {plainer}");
}
