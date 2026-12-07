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

/// An encrypted file's compressed copy stays encrypted at every level, with its password and
/// permissions (it was written in the clear, with a warning).
#[test]
fn an_encrypted_file_stays_encrypted() {
    let d = tmp("compress-encrypted");
    let enc = d.join("enc.pdf");
    let (pw, own) = (password_file(&d, "pw"), password_file(&d, "own"));
    ok(&["encrypt", s(&fixture(&d)), "--user-password-file", &pw, "--owner-password-file", &own, "--allow", "print", "-o", s(&enc)]);
    let security = |f: &Path| json(&["info", s(f), "--password-file", &pw])["structure"]["security"].clone();
    for (level, flags) in LEVELS {
        let out = d.join(format!("{level}.pdf"));
        compress(&enc, &out, &[flags, &["--password-file", &pw]].concat());
        assert_eq!(run(&["info", s(&out)]).status.code(), Some(5), "{level}: the copy opens without the password");
        assert_eq!(security(&out), security(&enc), "{level}: encrypted differently");
        assert_eq!(ok(&["text", s(&out), "--password-file", &pw]), ok(&["text", s(&enc), "--password-file", &pw]), "{level}: the text");
    }
}
