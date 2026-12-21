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
    // Choosing only a timestamp root must not opt inspection into signer trust.
    let inspected = json(&["signatures", s(&first), "--timestamp-root", s(&keys.join("test.pem"))]);
    assert_eq!(inspected["signatures"][0]["trust"], "not_checked");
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

#[test]
fn certify_then_collect_four_approvals() {
    let dir = tmp("certified-approvals");
    let mut pdf = fixture(&dir);
    assert_eq!(run(&["verify", s(&pdf)]).status.code(), Some(1));

    // Certification permits signing existing fields, not adding new ones.
    for i in 1..=4 {
        let area = format!("72,{},220,48", 200 + 60 * i);
        ok(&["form", "add", s(&pdf), "--in-place", "-p", "1", "--name", &format!("approval{i}"), "--type", "signature", "--box", &area]);
    }
    let mut fingerprints = Vec::new();
    for i in 0..5 {
        let name = format!("Signer {i}");
        let pem = dir.join(format!("{i}.pem"));
        let create = ["certs", "create", "--name", &name, "-o", s(&pem)];
        ok(&create);
        if i == 0 {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(fs::metadata(&pem).unwrap().permissions().mode() & 0o777, 0o600);
            }
            assert!(!run(&create).status.success(), "replaced the private identity");
        }
        let certs = json(&["certs", "list", "--cert", s(&pem)]);
        fingerprints.push(certs["certificates"][0]["fingerprint"].as_str().unwrap().to_owned());
        let next = dir.join(format!("{i}.pdf"));
        let field = format!("approval{i}");
        let mut args = vec!["sign", s(&pdf), "--cert", s(&pem), "-o", s(&next)];
        if i == 0 {
            args.extend(["--certify", "2", "--visible", "72,200,220,48", "--pades", "b-b"]);
        } else {
            args.extend(["--field", &field]);
        }
        ok(&args);
        pdf = next;
        if i == 0 {
            let untrusted = run(&["verify", s(&pdf), "--json"]);
            assert_eq!(untrusted.status.code(), Some(1));
            let report: serde_json::Value = serde_json::from_slice(&untrusted.stdout).unwrap();
            assert_eq!(report["signatures"][0]["trust"], "untrusted", "{report}");
            let trusted = json(&["verify", s(&pdf), "--trust-root", s(&pem)]);
            assert_eq!(trusted["signatures"][0]["doc_mdp"], 2, "{trusted}");
            assert_eq!(trusted["signatures"][0]["trust"], "trusted", "{trusted}");
        }
        fs::remove_file(pem).unwrap();
    }
    let report = json(&["signatures", s(&pdf)]);
    let signatures = report["signatures"].as_array().unwrap();
    assert_eq!(signatures.len(), 5, "{report}");
    assert_eq!(signatures.iter().filter(|sig| sig["later_revision"] == true).count(), 4, "{report}");
    for fingerprint in fingerprints {
        assert!(signatures.iter().any(|sig| sig["fingerprint"] == fingerprint && sig["integrity"] == "valid"), "{report}");
    }
}
