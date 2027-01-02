//! Passwords, never on the command line or in the environment (`ps` shows the one, children and
//! crash reports carry the other): read from standard input (`--password-stdin`, for
//! `deadbolt get … | darkline … --password-stdin`) or from a file (`--password-file`), once,
//! kept in memory that's wiped when dropped (the security audit's M-4), never printed or logged.

use crate::out::Fail;
use clap::Args;
use std::io::{BufRead, Read};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use zeroize::Zeroizing;

pub type Secret = Zeroizing<String>;

/// The password of encrypted inputs.
#[derive(Args, Clone, Debug, Default)]
pub struct PasswordArgs {
    /// Read the password of encrypted inputs from standard input: its first line (for a password
    /// manager: `deadbolt get … | darkline … --password-stdin`).
    #[arg(long, conflicts_with = "password_file")]
    pub password_stdin: bool,
    /// Read the password of encrypted inputs from this file: its first line. Keep it this user's
    /// only (0600).
    #[arg(long, value_name = "PATH")]
    pub password_file: Option<String>,
    #[arg(skip)]
    read: Read1,
}

/// The password once read; shown as nothing.
#[derive(Clone, Default)]
struct Read1(OnceLock<Option<Secret>>);

impl std::fmt::Debug for Read1 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("…")
    }
}

impl PasswordArgs {
    /// The password: from standard input or the file, else the server's (`mcp --password-file`).
    pub fn get(&self) -> Result<Option<&str>, Fail> {
        if self.read.0.get().is_none() {
            let v = match (&self.password_file, self.password_stdin) {
                (Some(p), _) => Some(from_file(p)?),
                (None, true) => Some(from_stdin()?),
                (None, false) => DEFAULT.get().cloned(),
            };
            let _ = self.read.0.set(v);
        }
        Ok(self.read.0.get().and_then(|v| v.as_deref()).map(String::as_str))
    }
}

/// `mcp --password-file`'s: what a call that names none uses.
static DEFAULT: OnceLock<Secret> = OnceLock::new();
/// Standard input carries something else in this run (batch jobs, MCP's messages).
static STDIN_TAKEN: AtomicBool = AtomicBool::new(false);
static STDIN: OnceLock<Secret> = OnceLock::new();

pub fn set_default(p: Secret) {
    let _ = DEFAULT.set(p);
}

pub fn default() -> Option<Secret> {
    DEFAULT.get().cloned()
}

pub fn stdin_taken() {
    STDIN_TAKEN.store(true, Ordering::Relaxed);
}

/// The password came from standard input, so the PDF can't (`-`).
pub fn stdin_is_password() -> bool {
    STDIN.get().is_some()
}

pub(crate) fn from_stdin() -> Result<Secret, Fail> {
    if STDIN_TAKEN.load(Ordering::Relaxed) {
        return Err(Fail::usage("standard input carries other data here: give the password with --password-file"));
    }
    if let Some(p) = STDIN.get() {
        return Ok(p.clone());
    }
    let mut line = Zeroizing::new(String::new());
    std::io::stdin().lock().take(64 << 10).read_line(&mut line).map_err(|e| Fail::io(format!("standard input: {}", e.kind())))?;
    let p = first_line(&line);
    if p.is_empty() {
        return Err(Fail::usage("no password on standard input"));
    }
    Ok(STDIN.get_or_init(|| p).clone())
}

/// A password file's first line. Inside an agent's roots; this user's own; a line on stderr when
/// others may read it.
pub fn from_file(path: &str) -> Result<Secret, Fail> {
    from_file_named(path, "password")
}

/// A secret file's first line, named in warnings and errors by what it holds (a token, PIN, code).
/// Refuses special files and other users' files; warns once on stderr when others may read it.
pub fn from_file_named(path: &str, what: &str) -> Result<Secret, Fail> {
    crate::confine::read(path)?;
    let f = crate::input::open_regular(path)?;
    let meta = f.metadata().map_err(|e| Fail::io(format!("the {what} file {path}: {}", e.kind())))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        use std::sync::Mutex;
        // SAFETY: geteuid has no preconditions and can't fail.
        if meta.uid() != unsafe { libc::geteuid() } {
            let code = if what == "password" { "password_file" } else { "secret_file" };
            return Err(Fail::new(code, 2, format!("the {what} file {path} isn't this user's")).hint("use a file of your own, readable by you only (chmod 600)"));
        }
        static WARNED: Mutex<Vec<String>> = Mutex::new(Vec::new());
        let mut warned = WARNED.lock().unwrap_or_else(|e| e.into_inner());
        if meta.mode() & 0o077 != 0 && !warned.iter().any(|w| w == path) {
            eprintln!("warning: others can read the {what} file {path} (mode {:o}); chmod 600 it", meta.mode() & 0o777);
            warned.push(path.to_string());
        }
    }
    #[cfg(not(unix))]
    let _ = meta;
    let mut buf = Zeroizing::new(Vec::new());
    f.take(64 << 10).read_to_end(&mut buf).map_err(|e| Fail::io(format!("the {what} file {path}: {}", e.kind())))?;
    let text = std::str::from_utf8(&buf).map_err(|_| Fail::usage(format!("the {what} file {path} isn't text")))?;
    let p = first_line(text);
    if p.is_empty() {
        return Err(Fail::usage(format!("the {what} file {path} is empty")));
    }
    Ok(p)
}

/// A secret from an environment variable (never argv: process listings show it): non-empty value,
/// trailing CR/LF removed, capped at 64 KiB, wiped on drop, never printed.
pub fn from_env(var: &str, what: &str) -> Result<Secret, Fail> {
    let name = var.trim();
    if name.is_empty() {
        return Err(Fail::usage(format!("the {what} environment variable name is empty")));
    }
    let raw = Zeroizing::new(std::env::var(name).map_err(|_| Fail::usage(format!("the {what} environment variable {name} isn't set")))?);
    if raw.len() > 64 << 10 {
        return Err(Fail::usage(format!("the {what} environment variable {name} exceeds 64 KiB")));
    }
    let trimmed = raw.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        return Err(Fail::usage(format!("the {what} environment variable {name} is empty")));
    }
    Ok(Zeroizing::new(trimmed.to_string()))
}

/// A secret line from standard input, capped at 64 KiB and wiped on drop.
pub fn from_stdin_line(what: &str) -> Result<Secret, Fail> {
    if STDIN_TAKEN.load(Ordering::Relaxed) {
        return Err(Fail::usage("standard input carries other data here: give the secret with a file or environment variable"));
    }
    let mut line = Zeroizing::new(String::new());
    std::io::stdin().lock().take(64 << 10).read_line(&mut line).map_err(|e| Fail::io(format!("standard input: {}", e.kind())))?;
    let p = first_line(&line);
    if p.is_empty() {
        return Err(Fail::usage(format!("no {what} on standard input")));
    }
    Ok(p)
}

fn first_line(s: &str) -> Secret {
    Zeroizing::new(s.split('\n').next().unwrap_or("").trim_end_matches('\r').to_string())
}
