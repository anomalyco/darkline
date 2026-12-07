//! Encrypted inputs end to end: the writing commands keep an input's encryption (its password and
//! permissions, as compress, redact and the apps' saves do); decrypt takes it off and encrypt sets
//! another.

use crate::common::*;
use serde_json::Value;
use std::path::{Path, PathBuf};

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

/// The fixture encrypted: user password `pw`, owner password `own`, allowing `allow`.
fn encrypted(d: &Path, name: &str, allow: &str) -> PathBuf {
    let out = d.join(name);
    ok(&["encrypt", s(&fixture(d)), "--user-password-file", &password_file(d, "pw"), "--owner-password-file", &password_file(d, "own"), "--allow", allow, "-o", s(&out)]);
    out
}

/// What `file` allows, sorted; and that it's AES-256 and opens only with `pw` (none: without one).
fn allowed(file: &Path, pw: Option<&str>) -> Vec<String> {
    let mut a = vec!["info", s(file)];
    if let Some(pw) = pw {
        assert_eq!(run(&a).status.code(), Some(5), "{} opens without the password", file.display());
        a.extend(["--password-file", pw]);
    }
    let info = json(&a);
    let sec = &info["structure"]["security"];
    assert_eq!(sec["method"], "AES-256", "{}: {sec}", file.display());
    let mut v: Vec<String> = sec["permissions"].as_object().unwrap().iter().filter(|(_, v)| **v == Value::Bool(true)).map(|(k, _)| k.clone()).collect();
    v.sort();
    v
}

/// Every way the commands write an edited file (one by one, pages, split, repair, the MCP document
/// tools, stdout) keeps an encrypted input encrypted with its password and permissions: they wrote
/// it in the clear, with a warning. One encrypted only to restrict stays restricted.
#[test]
fn edits_keep_an_encrypted_inputs_password_and_permissions() {
    let d = tmp("keep-encryption");
    let enc = encrypted(&d, "enc.pdf", "print");
    let pw = password_file(&d, "pw");
    let tree = d.join("tree.json");
    std::fs::write(&tree, r#"[{"title": "One", "page": 1}]"#).unwrap();
    let cases: &[(&[&str], &[&str])] = &[
        (&["rotate"], &[]),
        (&["crop"], &["--margins", "10"]),
        (&["metadata", "set"], &["--title", "T"]),
        (&["stamp"], &["--text", "DRAFT"]),
        (&["outline", "set"], &["--from", s(&tree)]),
        (&["pages"], &["-p", "2,1"]),
        (&["repair"], &[]),
    ];
    for (cmd, flags) in cases {
        let out = d.join(format!("{}.pdf", cmd[0]));
        let args = [*cmd, &[s(&enc), "--password-file", &pw, "-o", s(&out)], flags].concat();
        let rep = json(&args).to_string();
        assert!(!rep.contains("output is not"), "{rep}");
        assert_eq!(allowed(&out, Some(&pw)), ["print"], "{cmd:?}");
    }
    ok(&["split", s(&enc), "--password-file", &pw, "--every", "2", "-o", s(&d.join("part-{n}.pdf"))]);
    for part in ["part-1.pdf", "part-2.pdf"] {
        assert_eq!(allowed(&d.join(part), Some(&pw)), ["print"], "{part}");
    }
    // To stdout: the PDF alone there, encrypted.
    let o = run(&["rotate", s(&enc), "--password-file", &pw, "-o", "-"]);
    assert!(o.status.success() && o.stdout.starts_with(b"%PDF-") && o.stdout.trim_ascii_end().ends_with(b"%%EOF"), "{}", String::from_utf8_lossy(&o.stderr));
    std::fs::write(d.join("stdout.pdf"), &o.stdout).unwrap();
    assert_eq!(allowed(&d.join("stdout.pdf"), Some(&pw)), ["print"]);
    // The MCP server's document tools write through a path of their own.
    let call = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "pages", "arguments": {"op": "rotate", "file": s(&enc), "pages": "1", "degrees": 90, "output": s(&d.join("mcp.pdf")), "password_file": &pw}}});
    let o = run_stdin(&["mcp", "--root", s(&d)], format!("{call}\n").as_bytes());
    assert!(String::from_utf8_lossy(&o.stdout).contains(r#""isError":false"#), "{}", String::from_utf8_lossy(&o.stdout));
    assert_eq!(allowed(&d.join("mcp.pdf"), Some(&pw)), ["print"]);
    // No user password: it opens without one, and still only prints.
    let restricted = d.join("restricted.pdf");
    ok(&["encrypt", s(&fixture(&d)), "--owner-password-file", &password_file(&d, "own"), "--allow", "print", "-o", s(&restricted)]);
    ok(&["rotate", s(&restricted), "-o", s(&d.join("restricted-rotated.pdf"))]);
    assert_eq!(allowed(&d.join("restricted-rotated.pdf"), None), ["print"]);
}

/// merge: inputs in the clear give a file in the clear; inputs encrypted alike, that encryption;
/// inputs not alike (one in the clear, or one allowing more), the strictest of them, which the
/// report says: dropping it, or keeping the first input's, would hand a stricter input's pages to
/// whoever may open another.
#[test]
fn merge_keeps_the_strictest_encryption() {
    let d = tmp("merge-encryption");
    let (a, b, c) = (encrypted(&d, "a.pdf", "print,copy"), encrypted(&d, "b.pdf", "print,copy"), encrypted(&d, "c.pdf", "print"));
    let plain = fixture(&d);
    let pw = password_file(&d, "pw");
    let merge = |inputs: &[&Path], name: &str| -> (PathBuf, Value) {
        let out = d.join(name);
        let mut args = vec!["merge"];
        args.extend(inputs.iter().map(|p| s(p)));
        args.extend(["--password-file", &pw, "-o", s(&out)]);
        let rep = json(&args);
        (out, rep["warnings"].clone())
    };
    let (out, warned) = merge(&[&plain, &plain], "plain.pdf");
    assert!(json(&["info", s(&out)])["structure"]["security"].is_null() && warned.is_null(), "{warned}");
    let (out, warned) = merge(&[&a, &b], "alike.pdf");
    assert_eq!((allowed(&out, Some(&pw)), warned), (vec!["accessibility".to_string(), "copy".into(), "print".into()], Value::Null));
    for (inputs, name, allows) in [([a.as_path(), &plain], "mixed.pdf", vec!["accessibility", "copy", "print"]), ([&a, &c], "unlike.pdf", vec!["print"])] {
        let (out, warned) = merge(&inputs, name);
        assert_eq!(allowed(&out, Some(&pw)), allows, "{name}");
        assert!(warned.to_string().contains("strictest"), "{name}: {warned}");
    }
    // To stdout: the warning goes to stderr, the PDF alone to stdout.
    let o = run(&["merge", s(&plain), s(&c), "--password-file", &pw, "-o", "-"]);
    assert!(o.status.success() && o.stdout.starts_with(b"%PDF-") && String::from_utf8_lossy(&o.stderr).contains("strictest"), "{}", String::from_utf8_lossy(&o.stderr));
    std::fs::write(d.join("stdout.pdf"), &o.stdout).unwrap();
    assert_eq!(allowed(&d.join("stdout.pdf"), Some(&pw)), ["print"]);
}

/// decrypt still takes the encryption off, and encrypt replaces it with the one asked for.
#[test]
fn decrypt_takes_it_off_and_encrypt_sets_another() {
    let d = tmp("decrypt-encrypt");
    let enc = encrypted(&d, "enc.pdf", "print");
    let pw = password_file(&d, "pw");
    ok(&["decrypt", s(&enc), "--password-file", &pw, "-o", s(&d.join("dec.pdf"))]);
    assert!(json(&["info", s(&d.join("dec.pdf"))])["structure"]["security"].is_null());
    let new = password_file(&d, "new");
    ok(&["encrypt", s(&enc), "--password-file", &pw, "--user-password-file", &new, "--allow", "copy", "-o", s(&d.join("re.pdf"))]);
    assert_eq!(allowed(&d.join("re.pdf"), Some(&new)), ["accessibility", "copy"]);
    assert_eq!(run(&["info", s(&d.join("re.pdf")), "--password-file", &pw]).status.code(), Some(5), "the old password still opens it");
}

/// A damaged encrypted file's repaired copy keeps its restrictions, not only its password: read
/// repaired, its trailer couldn't be read, and the copy allowed everything.
#[test]
fn a_damaged_encrypted_files_repair_keeps_its_permissions() {
    let d = tmp("repair-encrypted");
    // A page in a cross-reference table (one in a stream isn't found again once lost), encrypted.
    let objs = ["<< /Type /Catalog /Pages 2 0 R >>", "<< /Type /Pages /Kids [3 0 R] /Count 1 >>", "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] >>"];
    let mut b = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offsets.push(b.len());
        b.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let x = b.len();
    b.extend_from_slice(b"xref\n0 4\n0000000000 65535 f\r\n");
    offsets.iter().for_each(|o| b.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes()));
    b.extend_from_slice(format!("trailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n").as_bytes());
    let plain = d.join("plain.pdf");
    std::fs::write(&plain, b).unwrap();
    let (enc, pw) = (d.join("enc.pdf"), password_file(&d, "pw"));
    ok(&["encrypt", s(&plain), "--user-password-file", &pw, "--allow", "print", "-o", s(&enc)]);
    // startxref pointing at the header: the cross-reference table is rebuilt by scanning.
    let mut b = std::fs::read(&enc).unwrap();
    let at = b.windows(9).rposition(|w| w == b"startxref").unwrap() + 9;
    let digits = b[at..].iter().position(|c| c.is_ascii_digit()).unwrap() + at;
    let end = b[digits..].iter().position(|c| !c.is_ascii_digit()).unwrap() + digits;
    b.splice(digits..end, *b"12");
    let damaged = d.join("damaged.pdf");
    std::fs::write(&damaged, b).unwrap();
    assert_eq!(run(&["repair", s(&damaged), "--check", "--password-file", &pw]).status.code(), Some(1), "the file isn't damaged");
    ok(&["repair", s(&damaged), "--password-file", &pw, "-o", s(&d.join("repaired.pdf"))]);
    assert_eq!(allowed(&d.join("repaired.pdf"), Some(&pw)), ["print"]);
}