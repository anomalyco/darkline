//! print and printers end to end: argument rules, printer spooling against fake CUPS tools, and
//! the MCP printing gate.

use crate::common::*;
use serde_json::{Value, json};
use std::path::Path;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn run_with(args: &[&str], path: Option<&str>, envs: &[(&str, &str)]) -> Output {
    let mut c = Command::new(bin());
    c.args(args);
    if let Some(p) = path {
        c.env("PATH", p);
    }
    for (k, v) in envs {
        c.env(k, v);
    }
    c.output().expect("run the binary")
}

fn fail_json(o: &Output) -> Value {
    let stderr = String::from_utf8_lossy(&o.stderr);
    serde_json::from_str(stderr.trim()).unwrap_or_else(|e| panic!("stderr is not one JSON error ({e}): {stderr}"))
}

fn mcp_session_env(dir: &Path, extra: &[&str], calls: &[(&str, Value)], path: Option<&str>, envs: &[(&str, &str)]) -> Vec<Value> {
    let mut msgs = String::new();
    msgs.push_str(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#);
    msgs.push('\n');
    msgs.push_str(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
    msgs.push('\n');
    msgs.push_str(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#);
    msgs.push('\n');
    for (i, (name, args)) in calls.iter().enumerate() {
        let req = json!({"jsonrpc": "2.0", "id": 100 + i as i64, "method": "tools/call", "params": {"name": name, "arguments": args}});
        msgs.push_str(&req.to_string());
        msgs.push('\n');
    }
    let mut a: Vec<String> = vec!["mcp".into(), "--root".into(), s(dir).into()];
    for x in extra {
        a.push((*x).into());
    }
    let mut c = Command::new(bin());
    c.args(&a).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(p) = path {
        c.env("PATH", p);
    }
    for (k, v) in envs {
        c.env(k, v);
    }
    let mut child = c.spawn().unwrap();
    use std::io::Write;
    child.stdin.take().unwrap().write_all(msgs.as_bytes()).unwrap();
    let o = child.wait_with_output().unwrap();
    assert!(o.status.success(), "mcp failed: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8(o.stdout).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

fn mcp_session(dir: &Path, extra: &[&str], calls: &[(&str, Value)]) -> Vec<Value> {
    mcp_session_env(dir, extra, calls, None, &[])
}

#[test]
fn print_argument_rules() {
    let d = tmp("print-args");
    let f = fixture(&d);
    let out = d.join("out.pdf");
    // Missing destination.
    let o = run(&["print", s(&f)]);
    assert_eq!(o.status.code(), Some(2), "{}", String::from_utf8_lossy(&o.stderr));
    // Conflicting flags.
    for args in [
        vec!["print", s(&f), "--printer", "X", "-o", s(&out)],
        vec!["print", s(&f), "--printer", "X", "--default-printer"],
        vec!["print", s(&f), "--default-printer", "--monochrome", "--color"],
        vec!["print", s(&f), "--copies", "2", "-o", s(&out)],
        vec!["print", s(&f), "--duplex", "long", "-o", s(&out)],
        vec!["print", s(&f), "--tray", "1", "-o", s(&out)],
    ] {
        let o = run(&args);
        assert!(!o.status.success(), "{args:?} should have failed");
        assert_eq!(o.status.code(), Some(2), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
    }
    // -o takes one file, and paper options without --paper are refused.
    let a = d.join("a.pdf");
    let b = d.join("b.pdf");
    std::fs::copy(&f, &a).unwrap();
    std::fs::copy(&f, &b).unwrap();
    let o = run(&["print", s(&a), s(&b), "-o", s(&out)]);
    assert_eq!(o.status.code(), Some(2));
    let o = run(&["print", s(&f), "-o", s(&out), "--scale", "fit"]);
    assert_eq!(o.status.code(), Some(2));
    // -o still writes reader.write/1 and a PDF.
    let v = json(&["print", s(&f), "-o", s(&out)]);
    assert_eq!(v["schema"], "reader.write/1");
    assert_eq!(v["outputs"][0]["pages"], 3);
    let bytes = std::fs::read(&out).unwrap();
    assert!(bytes.starts_with(b"%PDF-"));
    // Copies are validated before any printer is touched.
    for copies in ["0", "10000"] {
        let o = run(&["print", s(&f), "--printer", "Office", "--copies", copies, "--json"]);
        assert_eq!(o.status.code(), Some(2), "{}", String::from_utf8_lossy(&o.stderr));
        let err = fail_json(&o);
        assert_eq!(err["error"]["code"], "invalid_argument", "{err}");
    }
}

#[test]
fn print_schemas_and_commands() {
    let job = json(&["schema", "print-job"]);
    assert!(job["properties"]["schema"].is_object());
    assert!(job["properties"]["printer"].is_object());
    assert!(job["properties"]["job_id"].is_object());
    assert!(job["properties"]["jobs"].is_object());
    let printers = json(&["schema", "printers"]);
    assert!(printers["properties"]["default"].is_object());
    assert!(printers["properties"]["printers"].is_object());
    let both = json(&["schema", "print"]);
    assert!(both["reader.write/1"].is_object());
    assert!(both["reader.print-job/1"].is_object());
    let cmds = json(&["commands"]);
    let list = cmds["commands"].as_array().unwrap();
    let print = list.iter().find(|c| c["name"] == "print").unwrap();
    assert!(print["outputs"].as_array().unwrap().contains(&json!("reader.print-job/1")));
    let printers = list.iter().find(|c| c["name"] == "printers").unwrap();
    assert!(printers["outputs"].as_array().unwrap().contains(&json!("reader.printers/1")));
    let exit6 = cmds["exit_codes"].as_array().unwrap().iter().find(|e| e["exit"] == 6).unwrap();
    let codes = exit6["codes"].as_array().unwrap();
    for code in ["printer_not_found", "no_default_printer", "print_unavailable", "print_failed"] {
        assert!(codes.contains(&json!(code)), "{code} missing from exit 6");
    }
}

#[test]
fn mcp_print_gate() {
    let d = tmp("print-mcp-gate");
    let f = fixture(&d);
    let out = d.join("out.pdf");
    let calls = vec![
        ("printers", json!({})),
        ("print", json!({"file": s(&f), "printer": "Office"})),
        ("print", json!({"file": s(&f), "default_printer": true})),
        ("print", json!({"file": s(&f), "output": s(&out)})),
    ];
    let replies = mcp_session(&d, &[], &calls);
    let tools = replies.iter().find(|r| r["id"] == 2).unwrap()["result"]["tools"].as_array().unwrap().clone();
    assert!(tools.iter().all(|t| t["name"] != "printers"), "printers exposed without --allow-printing");
    let print = tools.iter().find(|t| t["name"] == "print").unwrap();
    let props = print["inputSchema"]["properties"].as_object().unwrap();
    for arg in ["printer", "default_printer", "copies", "duplex", "tray", "monochrome", "color"] {
        assert!(!props.contains_key(arg), "{arg} exposed without --allow-printing");
    }
    let required = print["inputSchema"]["required"].as_array().unwrap();
    assert!(required.contains(&json!("output")), "{required:?}");
    assert_eq!(print["inputSchema"]["additionalProperties"], false);
    let call = |i: usize| replies.iter().find(|r| r["id"] == 100 + i as i64).unwrap()["result"].clone();
    let printers = call(0);
    assert_eq!(printers["isError"], true, "{printers}");
    assert!(printers.to_string().contains("--allow-printing"), "{printers}");
    let named = call(1);
    assert_eq!(named["isError"], true, "{named}");
    assert!(named.to_string().contains("--allow-printing"), "{named}");
    let def = call(2);
    assert_eq!(def["isError"], true, "{def}");
    let wrote = call(3);
    assert_eq!(wrote["isError"], false, "{wrote}");
    assert_eq!(wrote["structuredContent"]["schema"], "reader.write/1");
    assert!(std::fs::read(&out).unwrap().starts_with(b"%PDF-"));

    // With --allow-printing both are exposed, with the printer arguments.
    let replies = mcp_session(&d, &["--allow-printing"], &[]);
    let tools = replies.iter().find(|r| r["id"] == 2).unwrap()["result"]["tools"].as_array().unwrap().clone();
    assert!(tools.iter().any(|t| t["name"] == "printers"));
    let print = tools.iter().find(|t| t["name"] == "print").unwrap();
    let props = print["inputSchema"]["properties"].as_object().unwrap();
    for arg in ["printer", "default_printer", "copies", "duplex", "tray", "monochrome", "color"] {
        assert!(props.contains_key(arg), "{arg} missing with --allow-printing");
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
struct Cups {
    state: PathBuf,
    path: String,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn script(dir: &Path, name: &str, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let p = dir.join(name);
    std::fs::write(&p, format!("#!/bin/sh\n{body}")).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn cups(dir: &Path) -> Cups {
    let bin = dir.join("fakebin");
    let state = dir.join("cups");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    script(&bin, "lpstat", r#"
case "$1" in
  -d)
    if [ "$FAKE_NO_DEFAULT" = "1" ]; then
      echo "lpstat: No destinations added." >&2
      exit 1
    fi
    echo "system default destination: Office_Laser"
    ;;
  -p)
    if [ -n "$2" ]; then
      case "$2" in
        Office_Laser|FailPrinter)
          echo "printer $2 is idle.  enabled since Mon 01 Jan 2026 10:00:00 AM UTC"
          ;;
        *)
          echo "lpstat: Invalid destination name in list \"$2\"." >&2
          exit 1
          ;;
      esac
    else
      if [ "$FAKE_NO_PRINTERS" = "1" ]; then
        echo "lpstat: No destinations added." >&2
        exit 1
      fi
      echo "printer Office_Laser is idle.  enabled since Mon 01 Jan 2026 10:00:00 AM UTC"
      echo "printer FailPrinter is idle.  enabled since Mon 01 Jan 2026 10:00:00 AM UTC"
    fi
    ;;
esac
exit 0
"#);
    script(&bin, "lpoptions", r#"
name="$2"
case "$name" in
  Office_Laser|FailPrinter)
    cat <<'EOF'
PageSize/Media Size: *A4 Letter A5
InputSlot/Media Source: *Tray1 Tray2
Duplex/Duplex: *None DuplexNoTumble DuplexTumble
print-color-mode/Color Mode: *monochrome color
EOF
    ;;
  *) exit 1 ;;
esac
"#);
    script(&bin, "lp", r#"
dir="$FAKE_CUPS_DIR"
if [ -f "$dir/lp_count" ]; then n=$(cat "$dir/lp_count"); else n=0; fi
n=$((n + 1))
printf '%s' "$n" > "$dir/lp_count"
: > "$dir/lp_argv"
for a in "$@"; do printf '%s\n' "$a" >> "$dir/lp_argv"; done
printer=""
prev=""
for a in "$@"; do
  if [ "$prev" = "-d" ]; then printer="$a"; fi
  prev="$a"
done
last=""
for a in "$@"; do last="$a"; done
if [ ! -f "$last" ]; then echo "lp: $last: No such file or directory" >&2; exit 1; fi
head -c 5 "$last" | grep -q '%PDF-' || { echo "lp: $last: not a PDF" >&2; exit 1; }
if [ "$printer" = "FailPrinter" ]; then echo "lp: device busy" >&2; exit 1; fi
echo "request id is $printer-$n (1 file(s))"
"#);
    let old = std::env::var("PATH").unwrap_or_default();
    let path = format!("{}:{old}", bin.display());
    Cups { state, path }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Cups {
    fn env(&self) -> [(&str, &str); 1] {
        [("FAKE_CUPS_DIR", self.state.to_str().unwrap())]
    }
    fn run(&self, args: &[&str]) -> Output {
        run_with(args, Some(&self.path), &self.env())
    }
    fn run_env(&self, args: &[&str], extra: &[(&str, &str)]) -> Output {
        let mut envs = self.env().to_vec();
        envs.extend_from_slice(extra);
        run_with(args, Some(&self.path), &envs)
    }
    fn json(&self, args: &[&str]) -> Value {
        let mut a = args.to_vec();
        a.push("--json");
        let o = self.run(&a);
        assert!(o.status.success(), "{args:?} failed: {}", String::from_utf8_lossy(&o.stderr));
        serde_json::from_str(String::from_utf8(o.stdout).unwrap().trim()).unwrap()
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn printers_lists_fake_cups() {
    let d = tmp("print-printers");
    let cups = cups(&d);
    let v = cups.json(&["printers"]);
    assert_eq!(v["schema"], "reader.printers/1");
    assert_eq!(v["default"], "Office_Laser");
    let list = v["printers"].as_array().unwrap();
    let office = list.iter().find(|p| p["name"] == "Office_Laser").unwrap();
    assert_eq!(office["is_default"], true);
    assert!(office["papers"].as_array().unwrap().iter().any(|p| p["name"] == "A4"));
    assert_eq!(office["trays"][0]["name"], "Tray1");
    let fail = list.iter().find(|p| p["name"] == "FailPrinter").unwrap();
    assert_eq!(fail["is_default"], false);
    // Human table.
    let text = String::from_utf8(cups.run(&["printers"]).stdout).unwrap();
    let header = text.lines().next().unwrap();
    assert!(header.starts_with("DEFAULT") && header.contains("PRINTER") && header.contains("PAPERS") && header.contains("TRAYS"), "{text}");
    let office_line = text.lines().find(|l| l.contains("Office_Laser")).unwrap();
    assert!(office_line.starts_with('*'), "{text}");
    assert!(office_line.contains("A4, Letter, A5") && office_line.contains("Tray1, Tray2"), "{text}");
    let fail_line = text.lines().find(|l| l.contains("FailPrinter")).unwrap();
    assert!(fail_line.starts_with(' '), "{text}");
    // No printers.
    let o = cups.run_env(&["printers"], &[("FAKE_NO_PRINTERS", "1"), ("FAKE_NO_DEFAULT", "1")]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(String::from_utf8(o.stdout).unwrap().trim(), "No printers found.");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn print_sends_options_to_lp() {
    let d = tmp("print-lp-options");
    let f = fixture(&d);
    let cups = cups(&d);
    let v = cups.json(&["print", s(&f), "--printer", "Office_Laser", "-p", "1-2", "--copies", "3", "--duplex", "long", "--tray", "Tray2", "--monochrome", "--paper", "a4", "--scale", "fit"]);
    assert_eq!(v["schema"], "reader.print-job/1");
    assert_eq!(v["printer"], "Office_Laser");
    assert!(v["job_id"].is_string(), "{v}");
    assert_eq!(v["pages"], 2);
    assert_eq!(v["copies"], 3);
    assert_eq!(v["duplex"], "long");
    assert_eq!(v["tray"], "Tray2");
    assert_eq!(v["color"], "monochrome");
    assert_eq!(v["paper"], "A4");
    assert_eq!(v["jobs"].as_array().unwrap().len(), 1);
    assert_eq!(v["jobs"][0]["file"], s(&f));
    assert_eq!(v["jobs"][0]["job_id"], v["job_id"]);
    let recorded = std::fs::read_to_string(cups.state.join("lp_argv")).unwrap();
    let argv: Vec<&str> = recorded.lines().collect();
    let has_pair = |a: &str, b: &str| argv.windows(2).any(|w| w[0] == a && w[1] == b);
    assert!(has_pair("-d", "Office_Laser"), "{argv:?}");
    assert!(has_pair("-n", "3"), "{argv:?}");
    for want in ["sides=two-sided-long-edge", "print-color-mode=monochrome", "media=A4", "InputSlot=Tray2"] {
        assert!(argv.contains(&want), "{want} missing: {argv:?}");
    }
    assert_eq!(argv[argv.len() - 2], "--", "{argv:?}");
    assert!(argv.last().unwrap().ends_with(".pdf"), "{argv:?}");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn print_default_printer_and_errors() {
    let d = tmp("print-lp-errors");
    let f = fixture(&d);
    let cups = cups(&d);
    let v = cups.json(&["print", s(&f), "--default-printer", "--color", "--duplex", "short"]);
    assert_eq!(v["printer"], "Office_Laser");
    assert_eq!(v["color"], "color");
    assert_eq!(v["duplex"], "short");
    assert!(v["job_id"].is_string());
    // Missing printer.
    let o = cups.run(&["print", s(&f), "--printer", "Missing", "--json"]);
    assert_eq!(o.status.code(), Some(6));
    assert_eq!(fail_json(&o)["error"]["code"], "printer_not_found");
    // No default printer.
    let o = cups.run_env(&["print", s(&f), "--default-printer", "--json"], &[("FAKE_NO_DEFAULT", "1"), ("FAKE_NO_PRINTERS", "1")]);
    assert_eq!(o.status.code(), Some(6));
    assert_eq!(fail_json(&o)["error"]["code"], "no_default_printer");
    // lp fails.
    let o = cups.run(&["print", s(&f), "--printer", "FailPrinter", "--json"]);
    assert_eq!(o.status.code(), Some(6));
    assert_eq!(fail_json(&o)["error"]["code"], "print_failed");
    // An option value that could become another lp option is refused before lp runs.
    let _ = std::fs::remove_file(cups.state.join("lp_count"));
    let o = cups.run(&["print", s(&f), "--printer", "Office_Laser", "--tray", "Tray1 copies=99", "--json"]);
    assert_eq!(o.status.code(), Some(2), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(!cups.state.join("lp_count").exists(), "lp was called for a bad tray");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn print_batch_and_partial_failure() {
    let d = tmp("print-batch");
    let f = fixture(&d);
    let a = d.join("a.pdf");
    let b = d.join("b.pdf");
    std::fs::copy(&f, &a).unwrap();
    std::fs::copy(&f, &b).unwrap();
    let cups = cups(&d);
    let v = cups.json(&["print", s(&a), s(&b), "--printer", "Office_Laser"]);
    assert_eq!(v["schema"], "reader.print-job/1");
    assert_eq!(v["pages"], 6);
    let jobs = v["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 2);
    let ids: Vec<&str> = jobs.iter().map(|j| j["job_id"].as_str().unwrap()).collect();
    assert_ne!(ids[0], ids[1], "{v}");
    assert!(v.get("job_id").is_none(), "a batch has no single job_id: {v}");
    // Human lines: one per file.
    let text = String::from_utf8(cups.run(&["print", s(&a), s(&b), "--printer", "Office_Laser"]).stdout).unwrap();
    assert_eq!(text.lines().count(), 2, "{text}");
    assert!(text.contains("submitted") && text.contains("Office_Laser") && text.contains("3 pages") && text.contains("1 copy"), "{text}");
    // Partial failure: the queue's job ids still come out, and the run exits 6.
    let bad = d.join("corrupt.pdf");
    std::fs::write(&bad, b"%PDF-1.7 broken").unwrap();
    let o = cups.run(&["print", s(&a), s(&bad), s(&b), "--printer", "Office_Laser", "--json"]);
    assert_eq!(o.status.code(), Some(6), "stderr: {}", String::from_utf8_lossy(&o.stderr));
    let body: Value = serde_json::from_str(String::from_utf8(o.stdout).unwrap().trim()).unwrap();
    let jobs = body["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 3, "{body}");
    assert!(jobs[0]["job_id"].is_string(), "{body}");
    assert!(jobs[1]["job_id"].is_null() && jobs[1]["error"].is_string(), "{body}");
    assert!(jobs[2]["job_id"].is_string(), "{body}");
    assert_eq!(body["pages"], 6);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn mcp_print_with_allow_printing() {
    let d = tmp("print-mcp-spool");
    let f = fixture(&d);
    let cups = cups(&d);
    let envs = cups.env();
    let replies = mcp_session_env(
        &d,
        &["--allow-printing"],
        &[
            ("printers", json!({})),
            ("print", json!({"file": s(&f), "printer": "Office_Laser", "copies": 2})),
        ],
        Some(&cups.path),
        &envs,
    );
    let call = |i: usize| replies.iter().find(|r| r["id"] == 100 + i as i64).unwrap()["result"].clone();
    let printers = call(0);
    assert_eq!(printers["isError"], false, "{printers}");
    let listed = &printers["structuredContent"];
    assert_eq!(listed["schema"], "reader.printers/1", "{printers}");
    assert!(listed["printers"].as_array().unwrap().iter().any(|p| p["name"] == "Office_Laser"));
    let printed = call(1);
    assert_eq!(printed["isError"], false, "{printed}");
    let body = &printed["structuredContent"];
    assert_eq!(body["schema"], "reader.print-job/1", "{printed}");
    assert!(body["job_id"].is_string(), "{body}");
    assert_eq!(body["copies"], 2);
}
