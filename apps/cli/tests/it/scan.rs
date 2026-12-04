//! `scan` end to end against the fake eSCL scanner on 127.0.0.1, over real HTTP (the eSCL
//! backend's own device id, so no discovery): a feeder of two sheets into a new PDF.

#[path = "../../../../crates/scan/dev/escl_fake.rs"]
#[allow(dead_code)]
mod escl_fake;

use crate::common::{bin, tmp};
use std::process::Command;

#[test]
fn scan_into_a_new_pdf() {
    let fake = escl_fake::Fake::start(escl_fake::Script { sheets: 2, reports_feeder: true, ..Default::default() });
    let root = tmp("scan-escl");
    let out = root.join("scanned.pdf");
    let device = format!("escl:{}", fake.url);
    // The fake's drawn pages are mostly white: kept, not dropped as blank.
    let o = Command::new(bin()).args(["scan", &device, "--source", "feeder", "--dpi", "100", "--no-ocr", "--keep-blank", "-o", out.to_str().unwrap(), "--json"]).env("RUNE_DIRS_ROOT", &root).output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let events: Vec<serde_json::Value> = String::from_utf8_lossy(&o.stdout).lines().filter(|l| !l.trim().is_empty()).map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(events.iter().filter(|e| e["event"] == "page").count(), 2, "{events:?}");
    let o = Command::new(bin()).args(["info", out.to_str().unwrap(), "--json"]).output().unwrap();
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&o.stdout).unwrap()["page_count"], 2);
}

/// A feeder left jammed doesn't fail a scan from the glass.
#[test]
fn a_jammed_feeder_leaves_the_glass_working() {
    let fake = escl_fake::Fake::start(escl_fake::Script { sheets: 1, reports_feeder: true, jam_after: Some(0), ..Default::default() });
    let root = tmp("scan-jam-glass");
    let device = format!("escl:{}", fake.url);
    let scan = |source: &str| Command::new(bin()).args(["scan", &device, "--source", source, "--dpi", "100", "--no-ocr", "--keep-blank", "-o", root.join(format!("{source}.pdf")).to_str().unwrap(), "--json"]).env("RUNE_DIRS_ROOT", &root).output().unwrap();
    let o = scan("feeder");
    assert!(!o.status.success() && String::from_utf8_lossy(&o.stderr).contains("jam"), "{:?} {}", o.status, String::from_utf8_lossy(&o.stderr));
    let o = scan("glass");
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}


/// A hostile "scanner" on 127.0.0.1: each connection's request head is recorded and answered
/// with `reply` (or held open unanswered when it returns None).
struct Hostile {
    url: String,
    seen: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

fn hostile(reply: fn(&str) -> Option<Vec<u8>>) -> Hostile {
    use std::io::{Read, Write};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://127.0.0.1:{}/eSCL", l.local_addr().unwrap().port());
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let s = seen.clone();
    std::thread::spawn(move || {
        for mut c in l.incoming().flatten() {
            let s = s.clone();
            std::thread::spawn(move || {
                let _ = c.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                let mut head = Vec::new();
                let mut b = [0u8; 4096];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match c.read(&mut b) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => head.extend_from_slice(&b[..n]),
                    }
                }
                let text = String::from_utf8_lossy(&head).into_owned();
                s.lock().unwrap().push(text.clone());
                match reply(&text) {
                    Some(r) => {
                        let _ = c.write_all(&r);
                    }
                    None => std::thread::sleep(std::time::Duration::from_secs(30)),
                }
            });
        }
    });
    Hostile { url, seen }
}

fn ok_xml(body: &[u8]) -> Vec<u8> {
    let mut r = format!("HTTP/1.1 200 OK\r\nContent-Type: text/xml\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
    r.extend_from_slice(body);
    r
}

/// A process that ended by itself (an error is fine), not killed by a signal (a stack overflow,
/// SIGBUS) or a panic.
fn ended_cleanly(o: &std::process::Output) -> bool {
    o.status.code().is_some_and(|c| c != 101) && !String::from_utf8_lossy(&o.stderr).contains("panicked")
}

fn scan_status(device: &str) -> std::process::Output {
    Command::new(bin()).args(["scan", "status", device, "--json"]).output().unwrap()
}

/// H-1: a scanner answering `100 Continue` forever is an error after a few interim answers on
/// the same connection, not a new connection each (each kept open: the descriptors run out first,
/// then, where there are more of them, the stack).
fn endless_continue_is_an_error() {
    let h = hostile(|_| Some(b"HTTP/1.1 100 Continue\r\n\r\n".to_vec()));
    let o = scan_status(&format!("escl:{}", h.url));
    let n = h.seen.lock().unwrap().len();
    assert!(ended_cleanly(&o) && !o.status.success() && n <= 2, "{n} connections; {:?} {}", o.status, String::from_utf8_lossy(&o.stderr));
}

/// H-1: capabilities nested 50,000 deep are refused, not a stack overflow.
fn deeply_nested_xml_is_refused() {
    let h = hostile(|_| Some(ok_xml(&["<a>".repeat(50_000), "</a>".repeat(50_000)].concat().into_bytes())));
    let o = scan_status(&format!("escl:{}", h.url));
    assert!(ended_cleanly(&o) && !o.status.success(), "{:?} {}", o.status, String::from_utf8_lossy(&o.stderr));
}

/// H-1: a device address carrying CR LF never smuggles a header into a request.
fn crlf_in_an_address_never_reaches_the_wire() {
    let h = hostile(|_| Some(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_vec()));
    let o = scan_status(&format!("escl:{} HTTP/1.1\r\nX-Injected: 1\r\nX-Pad: x", h.url));
    assert!(ended_cleanly(&o), "{:?}", o.status);
    let seen = h.seen.lock().unwrap();
    assert!(!seen.iter().any(|r| r.contains("X-Injected")), "a header was smuggled in: {seen:?}");
}

/// H-1: an answer past the control endpoints' cap (1 MiB) is refused, not read whole.
fn oversized_answers_are_refused() {
    let h = hostile(|_| Some(ok_xml(&vec![b' '; 3 << 20])));
    let o = scan_status(&format!("escl:{}", h.url));
    let err = String::from_utf8_lossy(&o.stderr).into_owned();
    assert!(ended_cleanly(&o) && err.contains("larger than"), "{:?} {err}", o.status);
}

/// M-4: a scanner's tiny page (4 x 4 pixels at 300 dpi) is processed, not a panic.
fn a_tiny_scan_is_processed() {
    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, 90).encode(&[255u8; 16], 4, 4, jpeg_encoder::ColorType::Luma).unwrap();
    let fake = escl_fake::Fake::start(escl_fake::Script { sheets: 1, reports_feeder: true, images: std::sync::Arc::new(vec![jpeg]), ..Default::default() });
    let root = tmp("scan-tiny");
    let out = root.join("tiny.pdf");
    let o = Command::new(bin()).args(["scan", &format!("escl:{}", fake.url), "--source", "feeder", "--dpi", "300", "--no-ocr", "--keep-blank", "-o", out.to_str().unwrap(), "--json"]).env("RUNE_DIRS_ROOT", &root).output().unwrap();
    assert!(ended_cleanly(&o), "{:?} {}", o.status, String::from_utf8_lossy(&o.stderr));
}

/// H-1: a page declaring 12,000 x 12,000 pixels (over the 64-megapixel cap) is refused before it's
/// decoded.
fn a_huge_page_is_refused() {
    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, 90).encode(&[255u8; 64], 8, 8, jpeg_encoder::ColorType::Luma).unwrap();
    // The frame header's height and width (SOF0: FF C0, length, precision, then the sizes).
    let sof = jpeg.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
    jpeg[sof + 5..sof + 9].copy_from_slice(&[0x2E, 0xE0, 0x2E, 0xE0]);
    let fake = escl_fake::Fake::start(escl_fake::Script { sheets: 1, reports_feeder: true, images: std::sync::Arc::new(vec![jpeg]), ..Default::default() });
    let root = tmp("scan-huge");
    let out = root.join("huge.pdf");
    let o = Command::new(bin()).args(["scan", &format!("escl:{}", fake.url), "--source", "feeder", "--dpi", "300", "--no-ocr", "--keep-blank", "-o", out.to_str().unwrap(), "--json"]).env("RUNE_DIRS_ROOT", &root).output().unwrap();
    let all = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    assert!(ended_cleanly(&o) && all.contains("too large"), "{:?} {all}", o.status);
}

/// The MCP server on stdin and stdout, for the calls below (one request at a time).
fn mcp(args: &[&str]) -> (std::process::Child, std::process::ChildStdin, std::io::Lines<std::io::BufReader<std::process::ChildStdout>>) {
    use std::io::{BufRead, Write};
    let mut child = Command::new(bin()).arg("mcp").args(args).current_dir(std::env::temp_dir()).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
    writeln!(stdin, r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2025-06-18","capabilities":{{}},"clientInfo":{{"name":"t","version":"1"}}}}}}"#).unwrap();
    lines.next();
    writeln!(stdin, r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#).unwrap();
    (child, stdin, lines)
}

fn call(stdin: &mut std::process::ChildStdin, lines: &mut std::io::Lines<std::io::BufReader<std::process::ChildStdout>>, id: u32, name: &str, args: serde_json::Value) -> serde_json::Value {
    use std::io::Write;
    writeln!(stdin, "{}", serde_json::json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": args}})).unwrap();
    for l in lines.by_ref() {
        let v: serde_json::Value = serde_json::from_str(&l.unwrap()).unwrap();
        if v["id"] == id {
            return v["result"].clone();
        }
    }
    panic!("the server stopped")
}

/// L-4: MCP's scan_status never reads a device as a flag.
fn mcp_scan_devices_are_never_flags() {
    let (mut child, mut stdin, mut lines) = mcp(&[]);
    let r = call(&mut stdin, &mut lines, 2, "scan_status", serde_json::json!({"device": "--help"}));
    let _ = child.kill();
    assert!(r["isError"] == true && !r.to_string().contains("Usage"), "the device was read as a flag: {r}");
}

/// H-1: MCP's scan tools reach only scanners discovered on the network, not any address a
/// prompt names (`mcp --allow-any-scanner` opts in).
fn mcp_scan_tools_reach_no_arbitrary_address() {
    let h = hostile(|_| Some(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_vec()));
    let (mut child, mut stdin, mut lines) = mcp(&[]);
    let r = call(&mut stdin, &mut lines, 2, "scan_status", serde_json::json!({"device": format!("escl:{}", h.url)}));
    let s = call(&mut stdin, &mut lines, 3, "scan_start", serde_json::json!({"device": format!("escl:{}", h.url), "output": "x.pdf"}));
    let _ = child.kill();
    // Both refused before any session starts, so nothing runs on to reach the address later.
    assert!(h.seen.lock().unwrap().is_empty(), "the server reached an address it was given: {r} {s}");
    assert_eq!((r["isError"].clone(), s["isError"].clone()), (serde_json::json!(true), serde_json::json!(true)), "{r} {s}");
}

/// L-4: MCP's scan sessions are capped (each a thread while it runs).
fn mcp_scan_sessions_are_capped() {
    let h = hostile(|_| None);
    let (mut child, mut stdin, mut lines) = mcp(&["--allow-any-scanner"]);
    let refused = (0..6u32).map(|i| call(&mut stdin, &mut lines, 10 + i, "scan_start", serde_json::json!({"device": format!("escl:{}", h.url), "output": format!("s{i}.pdf"), "session": format!("s{i}")}))).filter(|r| r["isError"] == true).count();
    let _ = child.kill();
    assert!(refused >= 2, "six sessions ran at once ({refused} refused)");
}

/// H-1, M-4, L-4 (deep security pass): hostile scanners and callers end in errors, not crashes,
/// smuggled requests or unbounded work.
#[test]
fn hostile_scanners_and_callers_are_refused() {
    let cases: &[(&str, fn())] = &[
        ("endless_continue_is_an_error", endless_continue_is_an_error),
        ("deeply_nested_xml_is_refused", deeply_nested_xml_is_refused),
        ("crlf_in_an_address_never_reaches_the_wire", crlf_in_an_address_never_reaches_the_wire),
        ("oversized_answers_are_refused", oversized_answers_are_refused),
        ("a_tiny_scan_is_processed", a_tiny_scan_is_processed),
        ("a_huge_page_is_refused", a_huge_page_is_refused),
        ("mcp_scan_devices_are_never_flags", mcp_scan_devices_are_never_flags),
        ("mcp_scan_tools_reach_no_arbitrary_address", mcp_scan_tools_reach_no_arbitrary_address),
        ("mcp_scan_sessions_are_capped", mcp_scan_sessions_are_capped),
    ];
    let mut failed = Vec::new();
    for (name, case) in cases {
        if std::panic::catch_unwind(case).is_err() {
            failed.push(*name);
        }
    }
    assert!(failed.is_empty(), "failed: {failed:?}");
}
