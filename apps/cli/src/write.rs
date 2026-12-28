//! Writing PDFs safely: never over an input unless `--in-place`, always atomically (a temporary
//! file in the target directory, synced, then renamed), checked by re-opening the result, and
//! not at all with `--dry-run`.

use crate::out::{Fail, emit, line, print_json, schema};
use clap::Args;
use schemars::JsonSchema;
use serde::Serialize;
use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Args, Clone, Debug, Default)]
pub struct WriteOpts {
    /// Output file; `-` writes the PDF to stdout.
    #[arg(short, long, value_name = "PATH")]
    pub output: Option<String>,
    /// Replace the input file (atomically). Without it, an output path naming an input is refused.
    #[arg(long, conflicts_with = "output")]
    pub in_place: bool,
    /// Do all the work and report what would be written, but write nothing.
    #[arg(long)]
    pub dry_run: bool,
    /// Rewrite the whole file (compact) instead of appending an incremental update.
    #[arg(long, conflicts_with = "incremental")]
    pub rewrite: bool,
    /// Append an incremental update even when writing a new file (a copy of the input plus the
    /// changes); refused where an update would leave removed data behind.
    #[arg(long)]
    pub incremental: bool,
}

/// One file written (or that would be).
#[derive(Serialize, JsonSchema, Clone, Debug)]
pub struct Written {
    pub path: String,
    pub bytes: u64,
    pub pages: usize,
    /// 1-based pages of the inputs it holds, when it holds a selection of them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_pages: Option<Vec<usize>>,
    /// `incremental` (changes appended) or `rewrite` (every object written again).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Why that mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Signatures in the document (kept valid by incremental saves).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signatures: Option<usize>,
}

/// The result of a writing command.
#[derive(Serialize, JsonSchema)]
pub struct WriteReport {
    pub schema: String,
    pub command: String,
    pub inputs: Vec<String>,
    pub outputs: Vec<Written>,
    /// Nothing was written (`--dry-run`).
    pub dry_run: bool,
    /// Command-specific details (savings for `compress`, the fields set by `metadata set`...).
    #[serde(skip_serializing_if = "serde_json::Value::is_null")]
    pub details: serde_json::Value,
    /// Notes worth reading: what was dropped or couldn't be kept.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// What the command did, in counts, for people: plain output prints it under the outputs.
    /// (Not in the documented schema; JSON carries the same facts in `details`. Kept in the JSON
    /// here so a PDF written to stdout, whose report goes to stderr, doesn't lose it.)
    #[schemars(skip)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

impl WriteOpts {
    /// Where the single output goes: `--output`, the input with `--in-place`, or an error.
    pub fn target(&self, input: &str, inputs: &[String]) -> Result<String, Fail> {
        if self.in_place {
            if input == "-" {
                return Err(Fail::usage("--in-place needs a file, not stdin"));
            }
            crate::confine::write(input)?;
            return Ok(input.to_string());
        }
        let out = self.output.clone().ok_or_else(|| Fail::usage("say where to write: -o OUT.pdf (or -o - for stdout, or --in-place)"))?;
        check_not_input(&out, inputs)?;
        Ok(out)
    }
}

pub fn check_not_input(out: &str, inputs: &[String]) -> Result<(), Fail> {
    InputPaths::new(inputs).check(out, "write somewhere else, or pass --in-place to replace the input")
}

/// Resolve the inputs once, even when a template names an output for every page.
pub struct InputPaths(HashSet<PathBuf>);

impl InputPaths {
    pub fn new(inputs: &[String]) -> Self {
        Self(inputs.iter().filter(|i| *i != "-").filter_map(|i| std::fs::canonicalize(i).ok()).collect())
    }

    pub fn paths(&self) -> &HashSet<PathBuf> {
        &self.0
    }

    pub fn check_export(&self, out: &str) -> Result<(), Fail> {
        self.check(out, "choose a different output path")
    }

    fn check(&self, out: &str, hint: &str) -> Result<(), Fail> {
        if out == "-" {
            return Ok(());
        }
        crate::confine::write(out)?;
        if Path::new(out).canonicalize().is_ok_and(|path| self.0.contains(&path)) {
            return Err(Fail::new("would_overwrite_input", 2, format!("{out} is an input file")).hint(hint));
        }
        Ok(())
    }
}

/// A command can replace an existing output, but not another result of the same command.
#[derive(Default)]
pub struct OutputPaths(HashSet<PathBuf>);

impl OutputPaths {
    fn insert(&mut self, path: PathBuf) -> bool {
        // Be conservative on the default case-insensitive filesystems.
        #[cfg(windows)]
        let path = PathBuf::from(path.to_string_lossy().to_uppercase());
        #[cfg(target_os = "macos")]
        let path = {
            use unicode_normalization::UnicodeNormalization;
            PathBuf::from(path.to_string_lossy().to_lowercase().nfd().collect::<String>())
        };
        self.0.insert(path)
    }

    /// Page and image numbers start over in each document. Check the shared
    /// prefix before opening the first input, even when the counts are unknown.
    pub fn check_stems(files: &[String], stem: fn(&str) -> String) -> Result<(), Fail> {
        if files.len() > 1 {
            let mut seen = Self::default();
            for file in files {
                let name = stem(file);
                if !seen.insert(PathBuf::from(&name)) {
                    return Err(Fail::usage(format!("{file}: several inputs have the output stem `{name}`")).hint("give the inputs distinct names or write them to separate folders"));
                }
            }
        }
        Ok(())
    }

    pub fn reserve(&mut self, out: &str) -> Result<(), Fail> {
        // Atomic writes replace the directory entry, so resolve the parent only.
        let path = Path::new(out);
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let key = match (parent.canonicalize(), path.file_name()) {
            (Ok(dir), Some(name)) if out != "-" => dir.join(name),
            _ => path.to_owned(),
        };
        if !self.insert(key) {
            return Err(Fail::usage(format!("{out}: several outputs name the same file")).hint("choose distinct output paths"));
        }
        Ok(())
    }
}

/// Write `bytes` to `path` atomically (or to stdout for `-`).
pub fn write_file(path: &str, bytes: &[u8]) -> Result<(), Fail> {
    if path == "-" {
        return emit(bytes);
    }
    write_atomic(path, bytes, reader_ops::pdf::durable::replace)
}

/// Removes the temporary output file when dropped unless disarmed, including during unwinding.
struct RemoveOnDrop(Option<PathBuf>);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        if let Some(p) = &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Write `path` atomically in one pass (`f` writes the bytes as they are produced). Stdout (`-`)
/// is still held in memory so `emit` can capture or limit it as usual.
pub fn write_stream<T>(path: &str, f: impl FnOnce(&mut dyn Write) -> Result<T, Fail>) -> Result<T, Fail> {
    if path == "-" {
        let mut buf = Vec::new();
        let r = f(&mut buf)?;
        emit(&buf)?;
        return Ok(r);
    }
    crate::confine::write(path)?;
    let target = PathBuf::from(path);
    let dir = target.parent().filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
    if !dir.is_dir() {
        return Err(Fail::io(format!("{}: the directory doesn't exist", dir.display())).hint("create it first"));
    }
    // Bound before `file` so on unwind `guard` runs after `file` is dropped (closed); Windows
    // cannot unlink an open file.
    let mut guard = RemoveOnDrop(None);
    let (tmp, mut file) = reader_ops::pdf::durable::create_beside(&target, "w").map_err(|e| Fail::io(format!("{path}: {e}")))?;
    guard.0 = Some(tmp);
    let r = f(&mut file)?;
    reader_ops::pdf::durable::sync_file(&file).map_err(|e| Fail::io(format!("{path}: {e}")))?;
    drop(file);
    let Some(tmp) = guard.0.as_deref() else { unreachable!() };
    reader_ops::pdf::durable::replace(tmp, &target).map_err(|e| Fail::io(format!("{path}: {e}")))?;
    guard.0 = None;
    Ok(r)
}

/// Publish alongside a report on stdout. Never replace an existing destination.
pub fn write_new_file(path: &str, bytes: &[u8]) -> Result<(), Fail> {
    if path == "-" {
        return Err(Fail::usage("choose a new output file, stdout carries the report"));
    }
    write_atomic(path, bytes, reader_ops::pdf::durable::publish_new)
}

fn write_atomic(path: &str, bytes: &[u8], publish: fn(&Path, &Path) -> std::io::Result<()>) -> Result<(), Fail> {
    crate::confine::write(path)?;
    let target = PathBuf::from(path);
    let dir = target.parent().filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
    if !dir.is_dir() {
        return Err(Fail::io(format!("{}: the directory doesn't exist", dir.display())).hint("create it first"));
    }
    // Made new (0600, a random name: nothing planted is written through), then given the
    // replaced file's permissions, or a new file's, as it's renamed into place.
    let (tmp, mut f) = reader_ops::pdf::durable::create_beside(&target, "w").map_err(|e| Fail::io(format!("{path}: {e}")))?;
    let res = (|| -> std::io::Result<()> {
        f.write_all(bytes)?;
        reader_ops::pdf::durable::sync_file(&f)?;
        drop(f);
        publish(&tmp, &target)
    })();
    if let Err(e) = res {
        let _ = std::fs::remove_file(&tmp);
        return Err(Fail::io(format!("{path}: {e}")));
    }
    Ok(())
}

/// Print a write report: JSON, or a line per output.
pub fn report(r: WriteReport, json: bool) -> Result<(), Fail> {
    if r.outputs.iter().any(|o| o.path == "-") && !r.dry_run {
        // The PDF went to stdout; the report goes to stderr so it doesn't corrupt it.
        crate::out::note(serde_json::to_string(&r).unwrap_or_default());
        return Ok(());
    }
    if json {
        return print_json(&r);
    }
    for o in &r.outputs {
        let verb = if r.dry_run { "would write" } else { "wrote" };
        line(format!("{verb} {} ({} pages, {} bytes)", o.path, o.pages, o.bytes))?;
    }
    if let Some(s) = &r.summary {
        line(s)?;
    }
    for w in &r.warnings {
        crate::out::note(format!("warning: {w}"));
    }
    Ok(())
}

impl WriteReport {
    pub fn new(command: &str, inputs: Vec<String>, dry_run: bool) -> Self {
        Self { schema: schema("write"), command: command.into(), inputs, outputs: vec![], dry_run, details: serde_json::Value::Null, warnings: vec![], summary: None }
    }
}

#[cfg(test)]
mod tests {
    /// H-6 (security audit): the temporary file beside the output is never reached
    /// through a symlink planted at a name it could take (this process's id and a counter).
    #[cfg(unix)]
    #[test]
    fn write_file_never_writes_through_a_planted_symlink() {
        let d = std::env::temp_dir().join(format!("reader-cli-write-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let victim = d.join("victim");
        std::fs::write(&victim, b"the victim's file").unwrap();
        let pid = std::process::id();
        for n in 0..1000 {
            std::os::unix::fs::symlink(&victim, d.join(format!(".out.pdf.{pid}-{n}.tmp"))).unwrap();
        }
        let out = d.join("out.pdf");
        super::write_file(&out.to_string_lossy(), b"new bytes").unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"new bytes");
        assert!(std::fs::read(&victim).unwrap() == b"the victim's file", "wrote through a planted symlink");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn write_stream_cleans_up_temp_on_error_and_panic() {
        let d = std::env::temp_dir().join(format!("reader-cli-write-stream-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let names = |dir: &std::path::Path| -> Vec<String> {
            std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect()
        };

        let out = d.join("err.pdf");
        let out_s = out.to_string_lossy().into_owned();
        let res = super::write_stream(&out_s, |w| -> Result<(), super::Fail> {
            w.write_all(b"partial").unwrap();
            Err(super::Fail::usage("boom"))
        });
        assert!(res.is_err());
        assert!(!out.exists());
        assert!(names(&d).is_empty());

        let existing = d.join("existing.pdf");
        std::fs::write(&existing, b"prior").unwrap();
        let existing_s = existing.to_string_lossy().into_owned();
        let res = super::write_stream(&existing_s, |w| -> Result<(), super::Fail> {
            w.write_all(b"partial").unwrap();
            Err(super::Fail::usage("boom"))
        });
        assert!(res.is_err());
        assert_eq!(std::fs::read(&existing).unwrap(), b"prior");
        assert_eq!(names(&d), vec!["existing.pdf".to_string()]);
        std::fs::remove_file(&existing).unwrap();

        let panicked = d.join("panic.pdf");
        let panicked_s = panicked.to_string_lossy().into_owned();
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            super::write_stream(&panicked_s, |w| -> Result<(), super::Fail> {
                w.write_all(b"partial").unwrap();
                panic!("boom");
            })
        }));
        assert!(res.is_err());
        assert!(!panicked.exists());
        assert!(names(&d).is_empty());

        let ok = d.join("ok.pdf");
        let ok_s = ok.to_string_lossy().into_owned();
        let returned = super::write_stream(&ok_s, |w| {
            w.write_all(b"hello").unwrap();
            Ok::<u32, super::Fail>(7)
        });
        assert_eq!(returned.ok(), Some(7));
        assert_eq!(std::fs::read(&ok).unwrap(), b"hello");
        assert_eq!(names(&d), vec!["ok.pdf".to_string()]);

        let _ = std::fs::remove_dir_all(&d);
    }
}
