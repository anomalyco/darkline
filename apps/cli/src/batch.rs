//! `batch`: many commands in one process. Jobs arrive as JSON Lines on stdin, run on a pool of
//! workers (documents opened once and shared between jobs), and results stream out as JSON
//! Lines, in input order by default.

use crate::out::{Fail, base64, emit, schema};
use crate::{Global, run_captured};
use clap::Args;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::value::RawValue;
use std::io::{BufRead, Write};

#[derive(Args, Debug)]
pub struct BatchArgs {
    /// Jobs running at once (0: one per core).
    #[arg(long, default_value_t = 0)]
    pub jobs: usize,
    /// Print each result as soon as it is done instead of in input order.
    #[arg(long)]
    pub unordered: bool,
    /// Stop at the first failing job (results of jobs already running still print).
    #[arg(long)]
    pub fail_fast: bool,
}

/// `reader.batch/1`: one per job.
#[derive(Serialize, JsonSchema)]
pub struct BatchResult {
    schema: String,
    /// The job's `id`, as given (its line number from 1 when it has none).
    id: serde_json::Value,
    /// The exit status the command would have had.
    exit: u8,
    ok: bool,
    /// The command's stdout, one parsed JSON value per line (when every line is JSON).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<Vec<serde_json::Value>>")]
    records: Option<Vec<Box<RawValue>>>,
    /// The command's stdout as text (when it isn't JSON Lines).
    #[serde(skip_serializing_if = "Option::is_none")]
    stdout: Option<String>,
    /// The command's stdout as base64 (when it is binary, such as a PDF written to `-o -`).
    #[serde(skip_serializing_if = "Option::is_none")]
    stdout_base64: Option<String>,
    /// The `reader.error/1` document of a failed job.
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<serde_json::Value>,
    /// Notes and warnings the command printed.
    #[serde(skip_serializing_if = "Option::is_none")]
    stderr: Option<String>,
    ms: f32,
}

/// A job line: `{"id": .., "args": ["info", "a.pdf"]}`, or `{"command": "info", "args": ["a.pdf"]}`,
/// or a bare array of arguments. `--json` is added unless `"json": false`.
fn parse_job(line: &str, n: usize) -> Result<(serde_json::Value, Vec<String>), (serde_json::Value, String)> {
    let v: serde_json::Value = serde_json::from_str(line).map_err(|e| (serde_json::json!(n), format!("line {n} is not JSON: {e}")))?;
    let strs = |a: &serde_json::Value| -> Option<Vec<String>> { a.as_array()?.iter().map(|x| x.as_str().map(String::from).or_else(|| (x.is_number() || x.is_boolean()).then(|| x.to_string()))).collect() };
    let (id, mut args, json) = match &v {
        serde_json::Value::Array(_) => (serde_json::json!(n), strs(&v).ok_or_else(|| (serde_json::json!(n), "arguments must be strings".to_string()))?, true),
        serde_json::Value::Object(o) => {
            let id = o.get("id").cloned().unwrap_or(serde_json::json!(n));
            let mut args = o.get("args").or_else(|| o.get("argv")).map(|a| strs(a).ok_or_else(|| (id.clone(), "\"args\" must be an array of strings".to_string()))).transpose()?.unwrap_or_default();
            if let Some(c) = o.get("command").and_then(|c| c.as_str()) {
                args.insert(0, c.to_string());
            }
            (id.clone(), args, o.get("json").and_then(|j| j.as_bool()).unwrap_or(true))
        }
        _ => return Err((serde_json::json!(n), "a job is an object or an array".into())),
    };
    if args.is_empty() {
        return Err((id, "the job has no command".into()));
    }
    if json && !args.iter().any(|a| a == "--json") {
        args.push("--json".into());
    }
    Ok((id, args))
}

pub fn result_of(id: serde_json::Value, code: u8, cap: crate::out::Captured, ms: f32) -> BatchResult {
    let mut r = BatchResult { schema: schema("batch"), id, exit: code, ok: code == 0, records: None, stdout: None, stdout_base64: None, error: None, stderr: None, ms: (ms * 100.0).round() / 100.0 };
    match String::from_utf8(cap.stdout) {
        Ok(s) => {
            // Keep each JSON line as a validated RawValue instead of a Value tree: output can be
            // tens of megabytes and is written back byte-for-byte.
            let mut records = Vec::new();
            let mut all_json = true;
            for l in s.lines() {
                if l.trim().is_empty() {
                    continue;
                }
                // Only JSON whitespace: other whitespace around a value was never JSON to serde_json.
                let t = l.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\r' | '\n'));
                match RawValue::from_string(t.to_owned()) {
                    Ok(raw) => records.push(raw),
                    Err(_) => {
                        all_json = false;
                        break;
                    }
                }
            }
            if all_json && !records.is_empty() {
                r.records = Some(records);
            } else if !s.is_empty() {
                r.stdout = Some(s);
            }
        }
        Err(e) => r.stdout_base64 = Some(base64(e.as_bytes())),
    }
    let err = String::from_utf8_lossy(&cap.stderr).into_owned();
    let mut rest = Vec::new();
    for l in err.lines() {
        match serde_json::from_str::<serde_json::Value>(l) {
            Ok(v) if v.get("schema").and_then(|s| s.as_str()).is_some_and(|s| s.starts_with("reader.error/")) && r.error.is_none() => r.error = Some(v),
            _ => rest.push(l),
        }
    }
    if !rest.is_empty() {
        r.stderr = Some(rest.join("\n"));
    }
    r
}

/// Buffers serde_json's small writes and hands large raw fragments straight to `emit`, so a
/// multi-megabyte result streams out instead of being copied into one output buffer.
struct EmitWriter {
    buf: Vec<u8>,
}

impl EmitWriter {
    const CHUNK: usize = 256 * 1024;

    fn send(bytes: &[u8]) -> std::io::Result<()> {
        emit(bytes).map_err(|e| std::io::Error::other(e.message))
    }

    fn drain(&mut self) -> std::io::Result<()> {
        if !self.buf.is_empty() {
            Self::send(&self.buf)?;
            self.buf.clear();
        }
        Ok(())
    }
}

impl Write for EmitWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() >= Self::CHUNK {
            self.drain()?;
            Self::send(bytes)?;
        } else {
            if self.buf.len() + bytes.len() > Self::CHUNK {
                self.drain()?;
            }
            self.buf.extend_from_slice(bytes);
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.drain()
    }
}

pub fn run(a: &BatchArgs, g: &Global) -> Result<(), Fail> {
    crate::input::enable_cache();
    crate::secret::stdin_taken();
    let stdin = std::io::stdin();
    let lines: Vec<String> = stdin.lock().lines().collect::<Result<_, _>>().map_err(|e| Fail::io(format!("reading stdin: {e}")))?;
    let jobs: Vec<(usize, String)> = lines.into_iter().enumerate().filter(|(_, l)| !l.trim().is_empty() && !l.trim_start().starts_with('#')).map(|(i, l)| (i + 1, l)).collect();
    let workers = if a.jobs > 0 { a.jobs } else if g.threads > 0 { g.threads } else { std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4) };
    // Each job gets one thread unless the batch runs one job at a time.
    let defaults = Global { json: false, quiet: g.quiet, threads: if workers > 1 { 1 } else { g.threads } };
    let failed = std::sync::atomic::AtomicBool::new(false);
    let run_one = |(n, l): &(usize, String)| -> BatchResult {
        if a.fail_fast && failed.load(std::sync::atomic::Ordering::Relaxed) {
            return BatchResult { schema: schema("batch"), id: serde_json::json!(n), exit: 6, ok: false, records: None, stdout: None, stdout_base64: None, error: Some(Fail::new("cancelled", 6, "skipped after an earlier job failed (--fail-fast)").json()), stderr: None, ms: 0.0 };
        }
        let t0 = std::time::Instant::now();
        let r = match parse_job(l, *n) {
            Ok((id, args)) => {
                let (code, cap) = run_captured(&args, &defaults);
                result_of(id, code, cap, t0.elapsed().as_secs_f32() * 1000.0)
            }
            Err((id, msg)) => BatchResult { schema: schema("batch"), id, exit: 2, ok: false, records: None, stdout: None, stdout_base64: None, error: Some(Fail::usage(msg).json()), stderr: None, ms: 0.0 },
        };
        if r.exit != 0 && r.exit != 1 {
            failed.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        r
    };
    let print = |r: &BatchResult| -> bool {
        let mut w = EmitWriter { buf: Vec::new() };
        if serde_json::to_writer(&mut w, r).is_err() || w.write_all(b"\n").is_err() {
            return false;
        }
        w.flush().is_ok()
    };
    if a.unordered {
        let next = std::sync::atomic::AtomicUsize::new(0);
        let out = std::sync::Mutex::new(());
        std::thread::scope(|s| {
            for _ in 0..workers.min(jobs.len()).max(1) {
                s.spawn(|| {
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if i >= jobs.len() {
                            break;
                        }
                        let r = run_one(&jobs[i]);
                        let _g = out.lock().unwrap();
                        if !print(&r) {
                            break;
                        }
                    }
                });
            }
        });
    } else {
        crate::out::par_stream(&jobs, workers, run_one, |_, r| print(&r));
    }
    Ok(())
}
