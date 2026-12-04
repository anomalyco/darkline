//! What the tests share: small PDFs written by hand, and each trial's own folder.

use std::path::PathBuf;
use tear_host::{Ctx, Failure};

/// A PDF of `objs` (the first the catalog), with its cross-reference table.
pub fn pdf(objs: &[String]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let x = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", objs.len() + 1).as_bytes());
    for o in offs {
        out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

/// Blank pages told apart by their widths (each 500 points high).
pub fn pages_by_width(widths: &[u32]) -> Vec<u8> {
    let mut objs = vec!["<< /Type /Catalog /Pages 2 0 R >>".to_string()];
    let kids: Vec<String> = (0..widths.len()).map(|i| format!("{} 0 R", i + 3)).collect();
    objs.push(format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), widths.len()));
    let content = widths.len() + 3;
    for w in widths {
        objs.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} 500] /Contents {content} 0 R >>"));
    }
    objs.push("<< /Length 0 >>\nstream\n\nendstream".to_string());
    pdf(&objs)
}

/// A new, empty folder for one trial, under tear's data folder for it.
pub fn trial_dir<S>(ctx: &Ctx<S>, name: &str) -> Result<PathBuf, Failure> {
    let base = if ctx.data_dir.is_empty() { std::env::temp_dir().join(format!("reader-tear-{}", std::process::id())) } else { PathBuf::from(&ctx.data_dir) };
    let dir = base.join(format!("{name}-{}", ctx.seed));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| Failure::assert("trial-dir", e.to_string()))?;
    Ok(dir)
}

/// A core bug a test recognises where it shows: a failure like any other, named apart from the
/// general check that also sees it, until the core is fixed.
pub fn bug(name: &str) -> Failure {
    Failure::assert(name, name.replace('-', " "))
}

/// Fails a step with `name` when a call into the core returns an error.
pub fn ok<T, E: std::fmt::Display>(name: &str, r: Result<T, E>) -> Result<T, Failure> {
    r.map_err(|e| Failure::assert(name, e.to_string()))
}
