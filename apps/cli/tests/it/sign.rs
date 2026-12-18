//! Certificate signatures (`sign`, `signatures`): a signed file verifies, a second signature
//! keeps the first valid, and a change to signed bytes is caught.

use crate::common::*;

/// A self-signed P-256 identity valid until 2126 (its end date a GeneralizedTime), made for these
/// tests only: as PEM, and as a PKCS#12 whose password is `test`.
const KEY: &str = "-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgChgperOB9uI8JKRj
4ebNTJdm7v5cV6wDhvvXiiQRUG+hRANCAAQkKGf8clYOm7BhMrP9cYPJcWGozv2U
ToGw2zMuxl2xVG5m8tWFwkjxMA+qIH31h/AMMLDOOw19amWEfRyVEpRe
-----END PRIVATE KEY-----\n";
const CERT: &str = "-----BEGIN CERTIFICATE-----
MIIBkjCCATmgAwIBAgIUHip4dfu/y9nSGS9eo56KCbBVHlowCgYIKoZIzj0EAwIw
FjEUMBIGA1UEAwwLVGVzdCBTaWduZXIwIBcNMjYxMjE4MTY0MTA5WhgPMjEyNjEx
MjQxNjQxMDlaMBYxFDASBgNVBAMMC1Rlc3QgU2lnbmVyMFkwEwYHKoZIzj0CAQYI
KoZIzj0DAQcDQgAEJChn/HJWDpuwYTKz/XGDyXFhqM79lE6BsNszLsZdsVRuZvLV
hcJI8TAPqiB99YfwDDCwzjsNfWplhH0clRKUXqNjMGEwHQYDVR0OBBYEFLK2BvtF
qeHSdq7mHP/Fb8AQYyDEMB8GA1UdIwQYMBaAFLK2BvtFqeHSdq7mHP/Fb8AQYyDE
MA8GA1UdEwEB/wQFMAMBAf8wDgYDVR0PAQH/BAQDAgbAMAoGCCqGSM49BAMCA0cA
MEQCIB94TP2DwtUxnw1PklFBVipyaafbU/sgFWZxF0LtZMI7AiAJAC2f8WZ9gcL0
yl+ZvlldR1jgVH0YM9X5ZLstv8av2g==
-----END CERTIFICATE-----\n";
const P12_HEX: &[&str] = &[
    "3082042c020103308203e206092a864886f70d010701a08203d3048203cf308203cb3082027a06092a864886f70d010706a082026b30820267020100",
    "3082026006092a864886f70d010701305f06092a864886f70d01050d3052303106092a864886f70d01050c3024041058b385844608b48e8e335b6911",
    "a2f79902020800300c06082a864886f70d02090500301d060960864801650304012a04108e8390aadda681ff4dd7ff2312c86512808201f033c87353",
    "bbde1729c0b79bacf469f24c058c0765d1ffb5458b5cd0eaf9d7b87a4cf3c96ec9186b6b8b4fcc1d2569f07f4cfe0ed1dea09b75e6fefa19fecc032f",
    "9bb734ca5427556f14c545608e021d067eb0110eec408020c2411b285d7b208fd37d8f3e965d24cba796d0e4b2b0ea3335b327f94db78011f044cc3d",
    "6028076e19884aa02827c6833414d569926fbf67ae4f09cdd25050ccb2b887a372149f3c2c1af8b246cc9086ccb39e40e12f6559fb2594303d7731b5",
    "533fa7c5c3b3fbd1be199a1efefc6bc0dc89abab591a2bb21c36c42ba6e5f3dc621436fd12fc4902a038a3bbb460b087268dbff089548490f45eac91",
    "1acf28e92518440cb4239566f5f631bcb81a8c400aaa06e8365ac1a1d1e19fb0dbf98614c61e2b91eb641b2f0d9cdde0fbbc5eca066396bad4630959",
    "d1999ccef4da434cd2423c40ce4422cb1870aa92873549d2c8b02aa2eaebe357db6306d87905ce13e1031c9eae7344c7836cb313ec50e61af94c6849",
    "04df1d0738939c03c632855b74947cb85abdae7645cdcb4a97dc19c1d31d51e186f50d7eca4267acaa1045b1f99e70cd0172043cd0deeb233b8987de",
    "c3e85eb0cdc54206699d792553e22d256fbef0d9b86a4b5fe2f7a833a075e53de5a78966fc77faad9c69e9e32732f28021c09f7e2da2db9c4c7e7424",
    "6c2f2a81cecf2738d882e46c3082014906092a864886f70d010701a082013a04820136308201323082012e060b2a864886f70d010c0a0102a081f730",
    "81f4305f06092a864886f70d01050d3052303106092a864886f70d01050c30240410447720a748b089e33163dc8bf16d414b02020800300c06082a86",
    "4886f70d02090500301d060960864801650304012a041042ac8404bb14c50c9ff3de5d24a7147a048190dc04f08392b13bef97e7711e68bd3b3851d8",
    "09fc21e9be70d6a9e9bf5cc9670a034dc5d7eed101e6d4bb3c5a4072fe96b33cd5195d1fa8b1b67bfba564005e0634c3d95ab72cd12a91d333a02cc2",
    "99bf8fa2b43d41eeb1eeac50f0925ed1e8895210b7469a975f079513836e6dcf529a079c33dd94310c288e099d6df82bc72b95f6a2b17e4e3ae01ab4",
    "1c10ec6e1a423125302306092a864886f70d010915311604144047ec6b635672e7611e87ccb331e3efe5d9f38e30413031300d060960864801650304",
    "020105000420787ec824c9f413dc558b3fe73d42d5392c32d561528d4f0ec0355b7586ad078a040880a82fe836dbe68c02020800",
];

fn p12() -> Vec<u8> {
    let hex: String = P12_HEX.concat();
    (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect()
}

#[test]
fn sign_verify_and_tamper() {
    let dir = tmp("pades");
    let src = fixture(&dir);
    let (key, cert, p12_path) = (dir.join("k.pem"), dir.join("c.pem"), dir.join("id.p12"));
    std::fs::write(&key, KEY).unwrap();
    std::fs::write(&cert, CERT).unwrap();
    std::fs::write(&p12_path, p12()).unwrap();
    let pw = password_file(&dir, "test");
    let (one, two) = (dir.join("one.pdf"), dir.join("two.pdf"));
    let (s, o1, o2) = (src.to_str().unwrap(), one.to_str().unwrap(), two.to_str().unwrap());

    // Visible, from the PKCS#12.
    let r = json(&["sign", s, "--cert", p12_path.to_str().unwrap(), "--cert-password-file", &pw, "--page", "1", "--box", "300,40,220,60", "--reason", "Approved", "-o", o1]);
    assert_eq!(r["signer"]["name"], "Test Signer");
    assert_eq!(r["page"], 1);
    assert_eq!(r["level"], "B-B");
    // Invisible, from PEM, over the first: an update appended, the first still valid for its revision.
    json(&["sign", o1, "--cert", cert.to_str().unwrap(), "--key", key.to_str().unwrap(), "-o", o2]);
    let v = json(&["signatures", o2]);
    let sigs = v["signatures"].as_array().unwrap();
    assert_eq!(sigs.len(), 2, "{v}");
    assert!(sigs.iter().all(|s| s["integrity"] == "valid"), "{v}");
    assert_eq!(sigs.iter().filter(|s| s["covers_whole_file"] == true).count(), 1);
    assert!(sigs.iter().all(|s| s["chain_complete"] == true && s["certificate_valid_then"] == true));
    assert_eq!(sigs[0]["reason"], "Approved");

    // One byte of the signed text changed: caught, exit 1.
    let mut bytes = std::fs::read(&one).unwrap();
    let at = bytes.windows(11).position(|w| w == b"Hello World").unwrap();
    bytes[at] = b'J';
    let bad = dir.join("bad.pdf");
    std::fs::write(&bad, bytes).unwrap();
    let o = run(&["signatures", bad.to_str().unwrap(), "--json"]);
    assert_eq!(o.status.code(), Some(1));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["signatures"][0]["integrity"], "modified");

    // The wrong password is refused, and nothing is written.
    let wrong = password_file(&dir, "nope");
    let none = dir.join("none.pdf");
    let o = run(&["sign", s, "--cert", p12_path.to_str().unwrap(), "--cert-password-file", &wrong, "-o", none.to_str().unwrap()]);
    assert!(!o.status.success() && !none.exists());
}
