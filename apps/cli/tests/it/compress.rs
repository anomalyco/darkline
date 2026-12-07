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

