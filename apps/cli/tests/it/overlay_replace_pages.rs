//! Revision tools end to end: the overlay PDF of an old and a new drawing, and replacing pages
//! revised pages onto a base document while carrying its annotations across.

use crate::common::*;
use serde_json::Value;
use std::path::{Path, PathBuf};

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn blank(dir: &Path, name: &str, pages: &str) -> PathBuf {
    let f = dir.join(name);
    ok(&["create", "-o", s(&f), "--pages", pages, "--size", "letter"]);
    f
}

fn annots(file: &Path) -> Value {
    json(&["annotations", s(file), "--no-raw"])
}

#[test]
fn overlay_writes_pdf_and_reports_options() {
    let d = tmp("overlay-cli");
    let old = blank(&d, "old.pdf", "1");
    let new = blank(&d, "new.pdf", "1");
    let out = d.join("diff.pdf");

    let doc = json(&[
        "overlay",
        s(&old),
        s(&new),
        "-o",
        s(&out),
        "--dpi",
        "72",
        "--dx",
        "4",
        "--dy",
        "-2",
        "--dark",
    ]);
    assert_eq!(doc["schema"], "reader.overlay/1", "{doc}");
    assert_eq!(doc["old"], s(&old), "{doc}");
    assert_eq!(doc["new"], s(&new), "{doc}");
    assert_eq!(doc["output"], s(&out), "{doc}");
    assert_eq!(doc["pages"], 1, "{doc}");
    assert_eq!(doc["dpi"].as_f64(), Some(72.0), "{doc}");
    let bytes = std::fs::metadata(&out).unwrap().len();
    assert!(bytes > 0, "overlay PDF is empty");
    assert_eq!(doc["bytes"].as_u64(), Some(bytes), "{doc}");
}

#[test]
fn replace_pages_index_carries_annotations_to_output() {
    let d = tmp("replace-pages-index");
    let base = blank(&d, "base.pdf", "2");
    let revised = blank(&d, "revised.pdf", "2");
    ok(&[
        "annotate",
        "add",
        s(&base),
        "-p",
        "1",
        "--type",
        "square",
        "--box",
        "100,100,100,60",
        "--text",
        "Keep me",
        "--in-place",
    ]);
    let before = annots(&base);
    assert!(
        before["annotations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["subtype"] == "Square" && a["contents"] == "Keep me"),
        "{before}"
    );

    let out = d.join("out.pdf");
    let doc = json(&["replace-pages", s(&base), s(&revised), "--match", "index", "-o", s(&out)]);
    assert_eq!(doc["schema"], "reader.replace-pages/1", "{doc}");
    assert_eq!(doc["match_mode"], "index", "{doc}");
    assert_eq!(doc["dry_run"], false, "{doc}");
    assert_eq!(doc["matched"], 2, "{doc}");
    assert_eq!(doc["total_base"], 2, "{doc}");
    assert!(doc["markups_kept"].as_u64().unwrap() >= 1, "{doc}");
    assert_eq!(doc["pages"], 2, "{doc}");
    let bytes = std::fs::metadata(&out).unwrap().len();
    assert!(bytes > 0, "replace-pages output is empty");

    let after = annots(&out);
    assert!(
        after["annotations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["subtype"] == "Square" && a["contents"] == "Keep me"),
        "annotation did not survive: {after}"
    );
}

#[test]
fn replace_pages_dry_run_label_writes_nothing() {
    let d = tmp("replace-pages-dry-run");
    let base = blank(&d, "base.pdf", "2");
    let revised = blank(&d, "revised.pdf", "2");
    ok(&[
        "annotate",
        "add",
        s(&base),
        "-p",
        "1",
        "--type",
        "note",
        "--at",
        "120,120",
        "--text",
        "Dry note",
        "--in-place",
    ]);
    let out = d.join("dry-out.pdf");

    let doc = json(&[
        "replace-pages",
        s(&base),
        s(&revised),
        "--dry-run",
        "--match",
        "label",
        "-o",
        s(&out),
    ]);
    assert_eq!(doc["schema"], "reader.replace-pages/1", "{doc}");
    assert_eq!(doc["match_mode"], "label", "{doc}");
    assert_eq!(doc["dry_run"], true, "{doc}");
    assert_eq!(doc["matched"], 2, "{doc}");
    assert_eq!(doc["total_base"], 2, "{doc}");
    assert!(doc["markups_kept"].as_u64().unwrap() >= 1, "{doc}");
    assert_eq!(doc["pages"], 2, "{doc}");
    assert!(!out.exists(), "dry-run wrote {}", out.display());
}

#[test]
fn replace_pages_in_place_refuses_stdin() {
    let d = tmp("replace-pages-in-place-stdin");
    let revised = blank(&d, "revised.pdf", "1");
    let out = run_stdin(&["replace-pages", "-", s(&revised), "--in-place"], b"");
    assert_eq!(out.status.code(), Some(2), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(!out.stderr.is_empty(), "replace-pages --in-place - failed without a message");
}

#[test]
fn replace_pages_keeps_an_encrypted_bases_encryption() {
    let d = tmp("replace-pages-encrypted");
    let base = blank(&d, "base.pdf", "2");
    let revised = blank(&d, "revised.pdf", "2");
    ok(&[
        "annotate",
        "add",
        s(&base),
        "-p",
        "1",
        "--type",
        "square",
        "--box",
        "100,100,100,60",
        "--text",
        "Keep me",
        "--in-place",
    ]);
    let pw = password_file(&d, "pw");
    let enc = d.join("enc.pdf");
    ok(&["encrypt", s(&base), "--user-password-file", &pw, "--owner-password-file", &pw, "-o", s(&enc)]);
    let out = d.join("out.pdf");
    let doc = json(&[
        "replace-pages",
        s(&enc),
        s(&revised),
        "--match",
        "index",
        "--password-base-file",
        &pw,
        "-o",
        s(&out),
    ]);
    assert_eq!(doc["schema"], "reader.replace-pages/1", "{doc}");
    assert!(doc["markups_kept"].as_u64().unwrap() >= 1, "{doc}");

    let no_pw = run(&["info", s(&out)]);
    assert_eq!(no_pw.status.code(), Some(5), "the output opened without the password: {}", String::from_utf8_lossy(&no_pw.stderr));
    let info = json(&["info", s(&out), "--password-file", &pw]);
    assert_eq!(info["encrypted"], true, "{info}");
    assert_eq!(info["structure"]["security"]["method"], "AES-256", "{info}");
    let after = json(&["annotations", s(&out), "--password-file", &pw, "--no-raw"]);
    assert!(
        after["annotations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["subtype"] == "Square" && a["contents"] == "Keep me"),
        "annotation did not survive: {after}"
    );
}

#[test]
fn commands_lists_overlay_and_replace_pages() {
    let cmds = json(&["commands"]);
    let list = cmds["commands"].as_array().unwrap();
    let names: Vec<&str> = list.iter().map(|c| c["name"].as_str().unwrap()).collect();
    for want in ["overlay", "replace-pages"] {
        assert!(names.contains(&want), "{want} missing from {names:?}");
    }
    let overlay = list.iter().find(|c| c["name"] == "overlay").unwrap();
    assert!(overlay["outputs"].as_array().unwrap().iter().any(|o| o == "reader.overlay/1"), "{overlay}");
    assert_eq!(overlay["writes"], true, "{overlay}");
    let replace_pages = list.iter().find(|c| c["name"] == "replace-pages").unwrap();
    assert!(replace_pages["outputs"].as_array().unwrap().iter().any(|o| o == "reader.replace-pages/1"), "{replace_pages}");
    assert_eq!(replace_pages["writes"], true, "{replace_pages}");
}
