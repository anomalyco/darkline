use crate::common::*;
use std::{fs, path::Path};

fn s(path: &Path) -> &str {
    path.to_str().unwrap()
}

#[test]
fn sign_twice_and_detect_changed_page_text() {
    let d = tmp("signatures");
    let input = fixture(&d);
    let first = d.join("first.pdf");
    let second = d.join("second.pdf");
    // The same self-signed P-256 test identity in both formats, valid from 2000 through 2099.
    let keys = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/signing");
    let p12 = keys.join("test.p12");
    let args = ["sign", "--p12", s(&p12), "--password-stdin", s(&input), "-o", s(&first)];
    let wrong = run_stdin(&args, b"wrong\n");
    assert!(!wrong.status.success());
    assert!(!first.exists(), "wrong password left a signed copy");

    let signed = run_stdin(&args, b"fixture\n");
    assert!(signed.status.success(), "{}", String::from_utf8_lossy(&signed.stderr));
    let original_revision = fs::read(&first).unwrap();
    ok(&["sign", "--pem", s(&keys.join("test.pem")), s(&first), "-o", s(&second)]);
    let mut bytes = fs::read(&second).unwrap();
    assert!(bytes.starts_with(&original_revision), "second signing rewrote the first revision");

    let report = json(&["signatures", s(&second)]);
    assert_eq!(report["schema"], "reader.signatures/1");
    let signatures = report["signatures"].as_array().unwrap();
    assert_eq!(signatures.len(), 2, "{report}");
    for later in [true, false] {
        assert!(signatures.iter().any(|sig| sig["later_revision"] == later && sig["integrity"] == "valid"), "{report}");
    }
    let version = d.join("signed-version.pdf");
    let extract = ["signatures", s(&second), "--signed-version", "1", "-o", s(&version)];
    ok(&extract);
    assert_eq!(fs::read(&version).unwrap(), original_revision);
    assert!(!run(&extract).status.success(), "overwrote an existing file");
    fs::remove_file(&version).unwrap();

    // Change text covered by both signatures without shifting any PDF offsets.
    let text = b"Hello World";
    let at = bytes.windows(text.len()).position(|w| w == text).unwrap();
    bytes[at] = b'J';
    fs::write(&second, bytes).unwrap();
    let failed = run(&["signatures", s(&second), "--json"]);
    assert!(!failed.status.success());
    let report: serde_json::Value =
        serde_json::from_slice(&failed.stdout).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&failed.stderr)));
    let signatures = report["signatures"].as_array().unwrap();
    assert_eq!(signatures.len(), 2, "{report}");
    assert!(signatures.iter().all(|sig| sig["integrity"] == "invalid"), "{report}");
    assert!(!run(&extract).status.success());
    assert!(!version.exists(), "published a revision with changed signed bytes");
}
