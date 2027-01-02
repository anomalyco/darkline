use crate::common::*;
use std::{fs, path::Path};

#[cfg(unix)]
#[test]
fn certificate_inputs_reject_special_files() {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};

    let dir = tmp("signature-special-files");
    let input = fixture(&dir);
    let keys = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/signing");
    let pem = keys.join("test.pem");
    let fifo = dir.join("identity.fifo");
    let path = std::ffi::CString::new(s(&fifo)).unwrap();
    // SAFETY: the path is a live, NUL-terminated string.
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);

    let mut accepted = Vec::new();
    for args in [
        vec!["certs", "list", "--pem", s(&fifo)],
        vec!["certs", "list", "--pem", s(&pem), "--key", s(&fifo)],
        vec!["signatures", s(&input), "--trust-root", s(&fifo)],
        vec!["signatures", s(&input), "--timestamp-root", s(&fifo)],
    ] {
        let path = fifo.clone();
        let bytes = fs::read(&pem).unwrap();
        let writer = std::thread::spawn(move || {
            // The writer only lets an open of the FIFO return; a reader that rejects the file and
            // closes it early (broken pipe) is what the test wants, not a failure.
            if let Ok(mut file) = fs::OpenOptions::new().write(true).open(path) {
                let _ = file.write_all(&bytes);
            }
        });
        let output = run(&args);
        // The rejecting implementation never opens the FIFO. Give the writer
        // a reader before joining it; the small fixture fits in the pipe.
        let reader = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&fifo)
            .unwrap();
        writer.join().unwrap();
        drop(reader);
        if output.status.success()
            || !String::from_utf8_lossy(&output.stderr).contains("not a regular file")
        {
            accepted.push(format!(
                "{args:?}: status {:?}, stderr {}",
                output.status.code(),
                String::from_utf8_lossy(&output.stderr)
            ));
        }
    }
    let path = fifo.clone();
    let bytes = fs::read(&pem).unwrap();
    let writer = std::thread::spawn(move || {
        // The writer only lets an open of the FIFO return; a reader that rejects the file and
        // closes it early (broken pipe) is what the test wants, not a failure.
        if let Ok(mut file) = fs::OpenOptions::new().write(true).open(path) {
            let _ = file.write_all(&bytes);
        }
    });
    // Construction reads the local root but never sends a timestamp request.
    let result = reader_ops::edit::certificate::TimestampServer::new(
        "http://timestamp.invalid",
        Some(&fifo),
    );
    let reader = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&fifo)
        .unwrap();
    writer.join().unwrap();
    drop(reader);
    if !result.is_err_and(|e| e.to_string().contains("not a regular file")) {
        accepted.push("timestamp server root".into());
    }
    assert!(
        accepted.is_empty(),
        "special files were not rejected: {accepted:#?}"
    );
}

#[test]
fn verification_roots_reject_oversized_files() {
    let dir = tmp("signature-root-size");
    let input = fixture(&dir);
    let pem = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/signing/test.pem");
    let oversized = dir.join("root.pem");
    fs::copy(pem, &oversized).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&oversized)
        .unwrap()
        .set_len((16 << 20) + 1)
        .unwrap();
    let mut accepted = Vec::new();
    for flag in ["--trust-root", "--timestamp-root"] {
        let output = run(&["signatures", s(&input), flag, s(&oversized)]);
        if output.status.success()
            || !String::from_utf8_lossy(&output.stderr).contains("exceeds 16 MiB")
        {
            accepted.push(flag);
        }
    }
    let result = reader_ops::edit::certificate::TimestampServer::new(
        "http://timestamp.invalid",
        Some(&oversized),
    );
    if !result.is_err_and(|e| e.to_string().contains("exceeds 16 MiB")) {
        accepted.push("timestamp server root");
    }
    assert!(
        accepted.is_empty(),
        "oversized roots were not rejected: {accepted:?}"
    );
}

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

/// The offset of the last cross-reference section, which a later revision's /Prev names.
fn last_xref(bytes: &[u8]) -> u64 {
    let text = String::from_utf8_lossy(bytes);
    let at = text.trim_end().rfind("startxref").expect("a startxref");
    text[at + 9..].trim().lines().next().and_then(|n| n.trim().parse().ok()).expect("a startxref offset")
}

/// Under DocMDP 2 a later revision may not redraw a page, whether it moves a box the page
/// inherits from its page-tree node or frees the page's content stream (a freed object reads
/// as null in the current revision), and whether the freeing section is a table or a stream.
#[test]
fn later_revisions_that_redraw_pages_are_forbidden() {
    let d = tmp("signatures-redrawn-pages");
    let base = d.join("base.pdf");
    fs::write(
        &base,
        pdf_bytes(&[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Count 1 /Kids [3 0 R] /MediaBox [0 0 612 792] >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_vec(),
            stream_obj("", b"BT /F1 24 Tf 72 700 Td (Hello World) Tj ET"),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        ]),
    )
    .unwrap();
    let signed = d.join("signed.pdf");
    let pem = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/signing/test.pem");
    ok(&["sign", "--pem", s(&pem), "--certify", "2", s(&base), "-o", s(&signed)]);
    let bytes = fs::read(&signed).unwrap();
    let prev = last_xref(&bytes);
    let at = bytes.len();
    assert!(at < 65536, "the signed revision fits the stream's two offset bytes");

    let mut inherited = bytes.clone();
    inherited.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Count 1 /Kids [3 0 R] /MediaBox [0 0 612 400] >>\nendobj\n");
    let xref = inherited.len();
    inherited.extend_from_slice(format!("xref\n2 1\n{at:010} 00000 n\r\ntrailer\n<< /Size 9 /Root 1 0 R /Prev {prev} >>\nstartxref\n{xref}\n%%EOF\n").as_bytes());

    let mut table = bytes.clone();
    table.extend_from_slice(format!("xref\n4 1\n0000000000 65535 f\r\ntrailer\n<< /Size 9 /Root 1 0 R /Prev {prev} >>\nstartxref\n{at}\n%%EOF\n").as_bytes());

    // A type 0 row frees object 4; the stream lists itself as object 9.
    let mut stream = bytes.clone();
    stream.extend_from_slice(format!("9 0 obj\n<< /Type /XRef /Size 10 /Root 1 0 R /Prev {prev} /W [1 2 1] /Index [4 1 9 1] /Length 8 >>\nstream\n").as_bytes());
    stream.extend_from_slice(&[0, 0, 0, 0, 1, (at >> 8) as u8, at as u8, 0]);
    stream.extend_from_slice(format!("\nendstream\nendobj\nstartxref\n{at}\n%%EOF\n").as_bytes());

    for (name, file) in [("inherited", inherited), ("table", table), ("stream", stream)] {
        let path = d.join(format!("{name}.pdf"));
        fs::write(&path, file).unwrap();
        let out = run(&["signatures", s(&path), "--json"]);
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{name}: {e}"));
        let sig = &report["signatures"][0];
        assert_eq!(sig["integrity"], "valid", "{name}: {report}");
        assert_eq!(sig["changes"]["page_content"], true, "{name}: {report}");
        assert_eq!(sig["changes"]["permissions"], "forbidden", "{name}: {report}");
        assert!(!out.status.success(), "{name}: {report}");
    }
}

#[derive(Clone)]
enum Asn1 {
    Primitive(u8, Vec<u8>),
    Constructed { tag: u8, indefinite: bool, children: Vec<Asn1> },
}

impl Asn1 {
    fn parse_partial(bytes: &[u8]) -> (Asn1, &[u8]) {
        let tag = bytes[0];
        let (len, used) = parse_len(&bytes[1..]);
        let value = &bytes[1 + used..1 + used + len];
        let rest = &bytes[1 + used + len..];
        if tag & 0x20 != 0 {
            let mut children = vec![];
            let mut cur = value;
            while !cur.is_empty() {
                let (child, rem) = Self::parse_partial(cur);
                children.push(child);
                cur = rem;
            }
            (Asn1::Constructed { tag, indefinite: false, children }, rest)
        } else {
            (Asn1::Primitive(tag, value.to_vec()), rest)
        }
    }

    fn encode(&self) -> Vec<u8> {
        let mut out = vec![];
        self.encode_into(&mut out);
        out
    }

    fn encode_into(&self, out: &mut Vec<u8>) {
        match self {
            Asn1::Primitive(tag, value) => {
                out.push(*tag);
                encode_len(value.len(), out);
                out.extend_from_slice(value);
            }
            Asn1::Constructed { tag, indefinite, children } => {
                let mut body = vec![];
                for child in children {
                    child.encode_into(&mut body);
                }
                out.push(*tag);
                if *indefinite {
                    out.push(0x80);
                    out.extend_from_slice(&body);
                    out.extend_from_slice(&[0, 0]);
                } else {
                    encode_len(body.len(), out);
                    out.extend_from_slice(&body);
                }
            }
        }
    }

    fn node_mut(&mut self, path: &[usize]) -> &mut Asn1 {
        let mut node = self;
        for &index in path {
            let Asn1::Constructed { children, .. } = node else { panic!("expected constructed node") };
            node = &mut children[index];
        }
        node
    }

    fn make_indefinite(&mut self, path: &[usize]) {
        match self.node_mut(path) {
            Asn1::Constructed { indefinite, .. } => *indefinite = true,
            _ => panic!("expected constructed node at {path:?}"),
        }
    }
}

fn parse_len(bytes: &[u8]) -> (usize, usize) {
    let first = bytes[0];
    if first < 0x80 {
        (usize::from(first), 1)
    } else {
        let count = usize::from(first & 0x7f);
        let mut len = 0usize;
        for &byte in &bytes[1..1 + count] {
            len = (len << 8) | usize::from(byte);
        }
        (len, 1 + count)
    }
}

fn encode_len(len: usize, out: &mut Vec<u8>) {
    if len < 0x80 {
        out.push(len as u8);
    } else {
        let bytes = len.to_be_bytes();
        let start = bytes.iter().position(|&byte| byte != 0).unwrap();
        out.push(0x80 | (bytes.len() - start) as u8);
        out.extend_from_slice(&bytes[start..]);
    }
}

fn hex_decode(text: &[u8]) -> Vec<u8> {
    assert!(text.len().is_multiple_of(2), "hex string has an odd length");
    text.as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            let digit = |byte: u8| match byte {
                b'0'..=b'9' => byte - b'0',
                b'a'..=b'f' => byte - b'a' + 10,
                b'A'..=b'F' => byte - b'A' + 10,
                _ => panic!("invalid hex digit"),
            };
            (digit(pair[0]) << 4) | digit(pair[1])
        })
        .collect()
}

fn hex_encode(bytes: &[u8]) -> Vec<u8> {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = Vec::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(DIGITS[usize::from(byte >> 4)]);
        out.push(DIGITS[usize::from(byte & 0xf)]);
    }
    out
}

fn contents_hex_range(pdf: &[u8]) -> (usize, usize) {
    let key = b"/Contents";
    let mut search = 0;
    while let Some(offset) = pdf[search..].windows(key.len()).position(|window| window == key) {
        let mut pos = search + offset + key.len();
        while pos < pdf.len() && pdf[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos < pdf.len() && pdf[pos] == b'<' {
            let start = pos + 1;
            let end = start + pdf[start..].iter().position(|&byte| byte == b'>').expect("closing >");
            if end - start > 1024 && pdf[start..end].iter().all(u8::is_ascii_hexdigit) {
                return (start, end);
            }
            search = end;
        } else {
            search = pos;
        }
    }
    panic!("signature /Contents hex string not found");
}

#[test]
fn ber_indefinite_cades_envelope_verifies() {
    let d = tmp("signatures-ber");
    let input = fixture(&d);
    let keys = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/signing");
    let pem = keys.join("test.pem");
    let signed = d.join("signed.pdf");
    ok(&["sign", "--pem", s(&pem), s(&input), "-o", s(&signed)]);

    let bytes = fs::read(&signed).unwrap();
    let (start, end) = contents_hex_range(&bytes);
    let slot = (end - start) / 2;
    let padded = hex_decode(&bytes[start..end]);
    let (mut tree, padding) = Asn1::parse_partial(&padded);
    assert!(padding.iter().all(|&byte| byte == 0), "unexpected nonzero data after the CMS signature");
    for path in [&[][..], &[1], &[1, 0], &[1, 0, 2], &[1, 0, 3], &[1, 0, 4], &[1, 0, 4, 0]] {
        tree.make_indefinite(path);
    }
    let ber = tree.encode();
    assert!(ber.starts_with(&[0x30, 0x80]), "outer ContentInfo was not encoded with an indefinite length");
    assert!(ber.len() <= slot, "BER envelope exceeds the reserved /Contents capacity");
    let mut padded_ber = ber;
    padded_ber.resize(slot, 0);
    let hex = hex_encode(&padded_ber);
    assert_eq!(hex.len(), end - start);

    let mut repacked = bytes.clone();
    repacked[start..end].copy_from_slice(&hex);
    let ber_pdf = d.join("ber.pdf");
    fs::write(&ber_pdf, &repacked).unwrap();

    let inspected = json(&["signatures", s(&ber_pdf), "--trust-root", s(&pem)]);
    let signature = &inspected["signatures"][0];
    assert_eq!(signature["integrity"], "valid", "{inspected}");
    assert_eq!(signature["trust"], "trusted", "{inspected}");
    assert!(signature["error"].is_null(), "{inspected}");

    let verified = json(&["verify", s(&ber_pdf), "--trust-root", s(&pem)]);
    let signature = &verified["signatures"][0];
    assert_eq!(signature["integrity"], "valid", "{verified}");
    assert_eq!(signature["trust"], "trusted", "{verified}");
    assert!(signature["error"].is_null(), "{verified}");

    let mut changed = repacked;
    let text = b"Hello World";
    let at = changed.windows(text.len()).position(|window| window == text).expect("page text");
    changed[at] = b'J';
    let damaged = d.join("damaged.pdf");
    fs::write(&damaged, changed).unwrap();
    let output = run(&["signatures", s(&damaged), "--trust-root", s(&pem), "--json"]);
    assert!(!output.status.success());
    let report: serde_json::Value =
        serde_json::from_slice(&output.stdout).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&output.stderr)));
    assert_eq!(report["signatures"][0]["integrity"], "invalid", "{report}");
}

const CLIENT_AUTH_PEM: &str = r#"-----BEGIN CERTIFICATE-----
MIIBtjCCAVugAwIBAgIUE4aEFxUc6AE6EkkFmt6Q1vZGGIkwCgYIKoZIzj0EAwIw
HjEcMBoGA1UEAwwTQ2xpZW50IEF1dGggRml4dHVyZTAgFw0yNjEyMjkxMzUyNDla
GA8yMDU0MDUxNjEzNTI0OVowHjEcMBoGA1UEAwwTQ2xpZW50IEF1dGggRml4dHVy
ZTBZMBMGByqGSM49AgEGCCqGSM49AwEHA0IABLHNdqJ1NKOVdwuOl2jpFj/QLfFx
v5RqJ1OY9Mk09ivmvuZUr1BXYwrRgqrVBRRx4RQJjdu/arRZoIS3eeyZOZ+jdTBz
MB0GA1UdDgQWBBRzzGA7ARV8YMWJEIcnj/z2FcpG/TAfBgNVHSMEGDAWgBRzzGA7
ARV8YMWJEIcnj/z2FcpG/TAMBgNVHRMBAf8EAjAAMA4GA1UdDwEB/wQEAwIHgDAT
BgNVHSUEDDAKBggrBgEFBQcDAjAKBggqhkjOPQQDAgNJADBGAiEA0QnKUQ+pOyW+
8ipRShXjeyPU3NW9EuHr5kvjKTYfnNQCIQDR6WnA8f2b7Q2gCHmYZEHcVJd46r2y
M566fKPW9io7hw==
-----END CERTIFICATE-----
-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgZsvYB8LgPpQpN2Kq
fhHGtqnzO/1SeFF5aLDjOfqjHCWhRANCAASxzXaidTSjlXcLjpdo6RY/0C3xcb+U
aidTmPTJNPYr5r7mVK9QV2MK0YKq1QUUceEUCY3bv2q0WaCEt3nsmTmf
-----END PRIVATE KEY-----
"#;

#[test]
fn non_document_signing_certificate_requires_opt_in() {
    let dir = tmp("signatures-non-document");
    let input = fixture(&dir);
    let pem = dir.join("client-auth.pem");
    fs::write(&pem, CLIENT_AUTH_PEM).unwrap();

    let listed = json(&["certs", "list", "--pem", s(&pem)]);
    assert_eq!(listed["certificates"], serde_json::json!([]), "{listed}");
    let ineligible = listed["ineligible"].as_array().unwrap();
    assert_eq!(ineligible.len(), 1, "{listed}");
    assert_eq!(ineligible[0]["reason"], "eku_excludes_document_signing", "{listed}");
    assert_eq!(ineligible[0]["opt_in_eligible"], true, "{listed}");
    assert_eq!(ineligible[0]["purposes"], serde_json::json!(["client_auth"]), "{listed}");
    let fingerprint = ineligible[0]["fingerprint"].as_str().unwrap().to_owned();

    let human = run(&["certs", "list", "--pem", s(&pem)]);
    assert!(human.status.success(), "{}", String::from_utf8_lossy(&human.stderr));
    let stdout = String::from_utf8_lossy(&human.stdout);
    assert!(stdout.contains("[ineligible: extended key usage excludes document signing]"), "{stdout}");
    assert!(stdout.contains("(client authentication)"), "{stdout}");
    let stderr = String::from_utf8_lossy(&human.stderr);
    assert!(stderr.contains("--allow-non-document-cert"), "{stderr}");

    let selected = run(&["sign", s(&input), "--pem", s(&pem), "--certificate", &fingerprint, "-o", s(&dir.join("denied.pdf"))]);
    assert_eq!(selected.status.code(), Some(2), "{}", String::from_utf8_lossy(&selected.stderr));
    let stderr = String::from_utf8_lossy(&selected.stderr);
    assert!(stderr.contains("selected certificate cannot be used for signing: extended key usage excludes document signing"), "{stderr}");
    assert!(stderr.contains("--allow-non-document-cert"), "{stderr}");

    let omitted = run(&["sign", s(&input), "--pem", s(&pem), "-o", s(&dir.join("omitted.pdf"))]);
    assert_eq!(omitted.status.code(), Some(2), "{}", String::from_utf8_lossy(&omitted.stderr));
    let stderr = String::from_utf8_lossy(&omitted.stderr);
    assert!(stderr.contains("no eligible signing certificate found (extended key usage excludes document signing)"), "{stderr}");
    assert!(stderr.contains("--allow-non-document-cert"), "{stderr}");

    let allowed = json(&["certs", "list", "--pem", s(&pem), "--allow-non-document-cert"]);
    assert_eq!(allowed["certificates"][0]["fingerprint"], fingerprint, "{allowed}");
    assert_eq!(allowed["certificates"][0]["non_document_signing"], true, "{allowed}");
    assert!(allowed.get("ineligible").is_none(), "{allowed}");
    let human_allowed = ok(&["certs", "list", "--pem", s(&pem), "--allow-non-document-cert"]);
    assert!(human_allowed.contains("[not marked for document signing]"), "{human_allowed}");

    let signed = dir.join("signed.pdf");
    ok(&["sign", s(&input), "--pem", s(&pem), "--allow-non-document-cert", "-o", s(&signed)]);
    assert!(signed.is_file());

    let conflict = run(&["sign", "--list", "--csc-url", "https://example.com", "--allow-non-document-cert"]);
    assert_eq!(conflict.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&conflict.stderr).contains("--allow-non-document-cert"));
}

#[test]
fn csc_rejects_cleartext_http_urls() {
    for url in ["http://example.com", "http://127.0.0.1:8080"] {
        let output = run(&["sign", "--list", "--csc-url", url, "--csc-token-env", "READER_TEST_CSC_TOKEN"]);
        assert_eq!(output.status.code(), Some(2), "{url}: {}", String::from_utf8_lossy(&output.stderr));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("HTTPS"), "{url}: {stderr}");
    }
}

#[test]
fn eutl_offline_and_missing_cache_fail_closed() {
    let dir = tmp("eutl-offline");
    let input = fixture(&dir);
    let empty = dir.join("empty-eutl");
    fs::create_dir_all(&empty).unwrap();
    let missing = dir.join("missing-eutl");
    for cache in [&empty, &missing] {
        let output = run(&["verify", s(&input), "--eutl-dir", s(cache), "--json"]);
        assert_eq!(output.status.code(), Some(2), "{cache:?}: {}", String::from_utf8_lossy(&output.stderr));
        let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap_or_else(|e| {
            panic!("{e}: {}", String::from_utf8_lossy(&output.stderr))
        });
        assert_eq!(error["error"]["code"], "eutl", "{cache:?}: {error}");
    }
    let corrupt = dir.join("corrupt-eutl");
    fs::create_dir_all(&corrupt).unwrap();
    fs::write(corrupt.join("eutl-v1.bin"), b"not a trust list").unwrap();
    let output = run(&["verify", s(&input), "--eutl-dir", s(&corrupt), "--json"]);
    assert_eq!(output.status.code(), Some(2), "{}", String::from_utf8_lossy(&output.stderr));
    let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap_or_else(|e| {
        panic!("{e}: {}", String::from_utf8_lossy(&output.stderr))
    });
    assert_eq!(error["error"]["code"], "eutl", "{error}");

    // Without --eutl, an unsigned file fails verification cleanly and a sample-signed file
    // verifies with no qualification key when the certificate carries no qcStatements.
    let unsigned = run(&["verify", s(&input), "--json"]);
    assert_eq!(unsigned.status.code(), Some(1), "{}", String::from_utf8_lossy(&unsigned.stderr));
    let report: serde_json::Value = serde_json::from_slice(&unsigned.stdout).unwrap();
    assert_eq!(report["verified"], false, "{report}");
    assert_eq!(report["signatures"], serde_json::json!([]), "{report}");

    let keys = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/signing");
    let pem = keys.join("test.pem");
    let signed = dir.join("signed.pdf");
    ok(&["sign", "--pem", s(&pem), s(&input), "-o", s(&signed)]);
    let verified = json(&["verify", s(&signed), "--trust-root", s(&pem)]);
    assert_eq!(verified["verified"], true, "{verified}");
    let signature = &verified["signatures"][0];
    assert_eq!(signature["integrity"], "valid", "{verified}");
    assert_eq!(signature["trust"], "trusted", "{verified}");
    assert!(signature.get("qualification").is_none(), "{verified}");

    let signed_input = json(&["signatures", s(&signed), "--trust-root", s(&pem)]);
    assert!(signed_input["signatures"][0].get("qualification").is_none(), "{signed_input}");
}

#[test]
fn mcp_verify_rejects_eutl_and_network_args() {
    use serde_json::json;

    let dir = tmp("mcp-verify-eutl");
    let input = fixture(&dir);
    let keys = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/signing");
    let signed = dir.join("signed.pdf");
    ok(&["sign", "--pem", s(&keys.join("test.pem")), s(&input), "-o", s(&signed)]);
    let messages = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "verify", "arguments": {"file": s(&signed), "eutl_refresh": true}}}),
        json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "verify", "arguments": {"file": s(&signed), "eutl_dir": "/tmp"}}}),
    ]
    .iter()
    .map(|m| m.to_string() + "\n")
    .collect::<String>();
    let output = run_stdin(&["mcp", "--root", s(&dir)], messages.as_bytes());
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let replies: Vec<serde_json::Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let reply = |id: i64| replies.iter().find(|r| r["id"] == id).unwrap();
    let tools = reply(2)["result"]["tools"].as_array().unwrap();
    let verify = tools.iter().find(|t| t["name"] == "verify").unwrap();
    let schema = &verify["inputSchema"];
    let properties = schema["properties"].as_object().unwrap();
    for forbidden in ["eutl", "eutl_refresh", "eutl_dir"] {
        assert!(!properties.contains_key(forbidden), "{forbidden} advertised: {verify}");
    }
    assert_eq!(schema["additionalProperties"], false, "{verify}");
    for id in [3, 4] {
        let result = &reply(id)["result"];
        assert_eq!(result["isError"], true, "{result}");
        assert!(
            result["content"][0]["text"].as_str().is_some_and(|text| text.contains("takes only file, signed_version and output")),
            "{result}"
        );
    }
}

/// A signed copy of an encrypted input stays encrypted with the same password: the appended
/// signature and update are written under the file's key, and `/Contents` stays readable.
#[test]
fn sign_an_encrypted_pdf_and_keep_its_password() {
    let dir = tmp("signatures-encrypted");
    let input = fixture(&dir);
    let keys = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/signing");
    let p12 = keys.join("test.p12");
    let secret_file = |name: &str, text: &str| {
        let path = dir.join(name);
        fs::write(&path, text).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        path
    };
    let pdf_password = secret_file("pdf-password", "open sesame\n");
    let key_password = secret_file("key-password", "fixture\n");
    let wrong_password = secret_file("wrong-password", "not the password\n");
    let encrypted = dir.join("encrypted.pdf");
    ok(&["encrypt", s(&input), "-o", s(&encrypted), "--user-password-file", s(&pdf_password)]);

    let unsigned = dir.join("unsigned-signed.pdf");
    let no_pdf_password = run(&[
        "sign", "--p12", s(&p12), "--password-file", s(&key_password), s(&encrypted), "-o", s(&unsigned),
    ]);
    assert!(!no_pdf_password.status.success(), "signed an encrypted PDF without its password");
    assert!(!unsigned.exists(), "a refused signature left a copy");

    let signed = dir.join("signed.pdf");
    ok(&[
        "sign", "--p12", s(&p12), "--password-file", s(&key_password), "--input-password-file", s(&pdf_password),
        s(&encrypted), "-o", s(&signed),
    ]);
    let wrong = run(&["signatures", s(&signed), "--password-file", s(&wrong_password)]);
    assert!(!wrong.status.success(), "the signed copy opened with another password");
    let report = json(&["signatures", s(&signed), "--password-file", s(&pdf_password)]);
    assert_eq!(report["signatures"][0]["integrity"], "valid", "{report}");
    assert_eq!(report["signatures"][0]["later_revision"], false, "{report}");
    // The signed copy still renders the same pages.
    let render = run(&["render", s(&signed), "-o", s(&dir.join("page.png")), "-p", "1", "--password-file", s(&pdf_password)]);
    assert!(render.status.success(), "{}", String::from_utf8_lossy(&render.stderr));
}
