//! `repair`: what reading a damaged file needed (`--check`: only that), and a whole new file
//! written from the repaired reading (a repaired document is always rewritten, never appended
//! to: an update would carry the damage forward).

use crate::Global;
use crate::input::Input;
use crate::out::{Fail, line, print_json, schema};
use clap::Args;
use reader_ops::edit::repair::{self, Damage};
use schemars::JsonSchema;
use serde::Serialize;

#[derive(Args, Debug)]
pub struct RepairArgs {
    /// The PDF to check or repair.
    #[arg(value_name = "FILE")]
    pub file: String,
    /// Report only: write nothing, and exit 1 when the file needed repairing (as `qpdf --check`).
    #[arg(long, conflicts_with_all = ["output", "in_place"])]
    pub check: bool,
    #[command(flatten)]
    pub password: crate::secret::PasswordArgs,
    /// Where the repaired file goes (`-`: stdout).
    #[arg(short, long, value_name = "PATH")]
    pub output: Option<String>,
    /// Replace the input with the repaired file, atomically (a file that needed nothing is left
    /// as it is).
    #[arg(long, conflicts_with = "output")]
    pub in_place: bool,
}

/// The repaired file.
#[derive(Serialize, JsonSchema)]
pub struct Repaired {
    pub path: String,
    pub bytes: u64,
    /// Pages in the repaired file.
    pub pages: usize,
}

/// `reader.repair/1`
#[derive(Serialize, JsonSchema)]
pub struct RepairDoc {
    schema: String,
    file: String,
    #[serde(flatten)]
    damage: Damage,
    /// The file written, when one was (not with `--check`, nor `--in-place` on a sound file).
    #[serde(skip_serializing_if = "Option::is_none")]
    output: Option<Repaired>,
}

pub fn run(a: &RepairArgs, g: &Global) -> Result<(), Fail> {
    let target = match (&a.output, a.in_place) {
        _ if a.check => None,
        (Some(o), _) => Some(o.clone()),
        (None, true) => Some(a.file.clone()),
        (None, false) => return Err(Fail::usage("repair writes a new file: give -o PATH or --in-place, or --check to report only")),
    };
    let input = Input::open(&a.file, a.password.get()?)?;
    let doc = super::edit::open(&input, a.password.get()?)?;
    let damage = repair::check(&doc);
    let mut output = None;
    if let Some(out) = target
        && !(a.in_place && !damage.damaged)
    {
        if a.in_place {
            crate::confine::write(&out)?;
        } else {
            crate::write::check_not_input(&out, std::slice::from_ref(&a.file))?;
        }
        struct RemoveOnDrop(Option<std::path::PathBuf>);
        impl Drop for RemoveOnDrop {
            fn drop(&mut self) {
                if let Some(p) = &self.0 {
                    let _ = std::fs::remove_file(p);
                }
            }
        }
        // Written beside its destination and checked against the repaired reading before it
        // replaces anything (`repair::write`); stdout gets it through a temporary file.
        let dest = if out == "-" { reader_core::private::create_in(&std::env::temp_dir(), "reader-repair-", ".pdf").map_err(Fail::write)?.0 } else { std::path::PathBuf::from(&out) };
        let mut stdout_guard = RemoveOnDrop((out == "-").then(|| dest.clone()));
        let rep = repair::write(&doc, &dest, a.in_place).map_err(|e| Fail::from(e).file(&a.file))?;
        // An encrypted input's copy is encrypted as it is: it opens with the same password.
        // Scoped so any memory mapping of `dest` is dropped before `stdout_guard` unlinks it
        // (Windows cannot unlink a mapped file).
        let pages = {
            let again_in = Input::open_unconfined(&dest.to_string_lossy(), a.password.get()?)?;
            let again_doc = super::edit::open(&again_in, a.password.get()?)?;
            let left = repair::check(&again_doc);
            if left.damaged {
                return Err(Fail::new("write_failed", 6, format!("the repaired file still needs repairing: {}", left.repairs.iter().map(|f| f.description.as_str()).collect::<Vec<_>>().join("; "))).hint("this is a bug; please report it with the input file"));
            }
            again_doc.source(0).engine_pages()
        };
        if out == "-" {
            let bytes = std::fs::read(&dest).map_err(|e| Fail::new("io", 3, e.to_string()));
            let _ = std::fs::remove_file(&dest);
            stdout_guard.0 = None;
            crate::out::emit(&bytes?)?;
        }
        output = Some(Repaired { path: out, bytes: rep.bytes, pages });
    }
    let damaged = damage.damaged;
    let doc = RepairDoc { schema: schema("repair"), file: input.name.clone(), damage, output };
    if doc.output.as_ref().is_some_and(|o| o.path == "-") {
        // The PDF went to stdout; the report goes to stderr so it doesn't corrupt it.
        crate::out::note(serde_json::to_string(&doc).unwrap_or_default());
    } else if g.json {
        print_json(&doc)?;
    } else {
        line(format!("file:      {}", doc.file))?;
        line(format!("damaged:   {}", if damaged { "yes" } else { "no" }))?;
        for f in &doc.damage.repairs {
            line(format!("  - {}", f.description))?;
        }
        if doc.damage.objects_lost > 0 {
            line(format!("lost:      {} object(s) referred to but not readable", doc.damage.objects_lost))?;
        }
        let claimed = doc.damage.pages_claimed.map(|c| format!(" (the page tree says {c})")).unwrap_or_default();
        line(format!("pages:     {}{}", doc.damage.pages_found, if doc.damage.pages_claimed != Some(doc.damage.pages_found) { claimed } else { String::new() }))?;
        if let Some(o) = &doc.output {
            line(format!("written:   {} ({} pages, {} bytes)", o.path, o.pages, o.bytes))?;
        } else if a.in_place && !damaged {
            line("written:   nothing (it needed no repair)")?;
        }
    }
    if a.check && damaged { Err(Fail { reported: true, ..Fail::new("damaged", 1, "") }) } else { Ok(()) }
}
