//! Safe shell-free, argv-array TeX editor launcher for SyncTeX inverse search.
//!
//! Untrusted `Input:` paths from `.synctex` files are validated and confined to the open PDF's
//! canonical directory before spawning, every preset and custom argv template places `--` before
//! positional file arguments, `%file` is never interpolated into shell/command strings, and shell
//! or batch wrappers (including Windows `.cmd`/`.bat`) are refused.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const MAX_SOURCE_PATH_BYTES: usize = 4096;

const FORBIDDEN_PROGRAMS: &[&str] = &[
    "sh", "bash", "zsh", "fish", "dash", "ash", "ksh", "csh", "tcsh",
    "cmd", "powershell", "pwsh", "env", "osascript", "wscript", "cscript", "mshta", "rundll32",
];

const FORBIDDEN_EXTENSIONS: &[&str] = &["cmd", "bat", "ps1", "vbs", "vbe", "js", "jse", "wsf", "wsh", "sh"];

const FORBIDDEN_VALUE_FLAGS: &[&str] = &["c", "e", "cmd", "eval", "command", "remote-send", "remote-expr"];

fn is_control(c: char) -> bool {
    (c as u32) < 0x20 || c == '\u{7F}'
}

fn is_bidi(c: char) -> bool {
    matches!(
        c as u32,
        0x061C | 0x180E | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060 | 0x2066..=0x2069 | 0xFEFF
    )
}

fn has_unsafe_chars(s: &str) -> bool {
    s.chars().any(|c| c == '\0' || is_control(c) || is_bidi(c))
}

fn is_reserved_name(component: &str) -> bool {
    let stem = component.split('.').next().unwrap_or(component).to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    let bytes = stem.as_bytes();
    bytes.len() == 4
        && (stem.starts_with("COM") || stem.starts_with("LPT"))
        && bytes[3].is_ascii_digit()
        && bytes[3] != b'0'
}

/// Validate an untrusted SyncTeX `Input:` path lexically (without touching the filesystem) and
/// then confine the resolved path to a regular file inside `pdf_path`'s canonical directory.
pub fn validate_source_path(raw_file: &str, resolved_file: &Path, pdf_path: &Path) -> Result<PathBuf, String> {
    if raw_file.is_empty() || raw_file.len() > MAX_SOURCE_PATH_BYTES {
        return Err("source path is empty or too long".into());
    }
    if has_unsafe_chars(raw_file) {
        return Err("source path contains control or bidi characters".into());
    }
    // Allow Windows TeX verbatim local drive prefix `\\?\C:\...`, but reject UNC and device paths.
    let stripped = if let Some(rest) = raw_file.strip_prefix(r"\\?\") {
        let b = rest.as_bytes();
        if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/') {
            rest
        } else {
            return Err("device and UNC paths are not allowed".into());
        }
    } else {
        raw_file
    };
    let norm = stripped.replace('\\', "/");
    if norm.starts_with("//?/") || norm.starts_with("//./") || norm.starts_with("//") {
        return Err("device and UNC paths are not allowed".into());
    }
    if norm.starts_with('-') || norm.starts_with('+') {
        return Err("source path must not begin with an option prefix".into());
    }
    if let Some(colon) = norm.find(':') {
        let prefix = &norm[..colon];
        let is_drive = prefix.len() == 1 && prefix.as_bytes()[0].is_ascii_alphabetic();
        if is_drive {
            if !norm[colon + 1..].starts_with('/') {
                return Err("drive-relative paths are not allowed".into());
            }
        } else {
            let is_scheme = prefix.len() >= 2
                && prefix.as_bytes()[0].is_ascii_alphabetic()
                && prefix.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
            if is_scheme {
                return Err("URL schemes are not allowed in source paths".into());
            }
            return Err("colons are not allowed in source path components".into());
        }
    }
    let body = if norm.as_bytes().get(1) == Some(&b':') { &norm[3..] } else { norm.trim_start_matches('/') };
    for part in body.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            continue;
        }
        if part.contains(':') || is_reserved_name(part) {
            return Err("unsupported filename in source path".into());
        }
    }
    if has_unsafe_chars(&resolved_file.to_string_lossy()) {
        return Err("resolved source path contains unsafe characters".into());
    }
    let pdf_dir = pdf_path.parent().filter(|p| !p.as_os_str().is_empty()).ok_or_else(|| "PDF has no parent directory".to_string())?;
    let canon_dir = std::fs::canonicalize(pdf_dir).map_err(|_| "cannot resolve PDF directory".to_string())?;
    let canon_file = std::fs::canonicalize(resolved_file).map_err(|_| format!("source file not found: {}", resolved_file.display()))?;
    if !canon_file.is_absolute() || !canon_file.starts_with(&canon_dir) {
        return Err("source file is outside the PDF's folder".into());
    }
    if !std::fs::metadata(&canon_file).is_ok_and(|m| m.is_file()) {
        return Err("source path is not a regular file".into());
    }
    #[cfg(windows)]
    let canon_file = if let Some(rest) = canon_file.to_str().and_then(|s| s.strip_prefix(r"\\?\"))
        && rest.as_bytes().get(1) == Some(&b':')
    {
        PathBuf::from(rest)
    } else {
        canon_file
    };
    let canon_lossy = canon_file.to_string_lossy();
    if has_unsafe_chars(&canon_lossy) || canon_lossy.starts_with('-') || canon_lossy.starts_with('+') {
        return Err("resolved source path is unsafe".into());
    }
    Ok(canon_file)
}

fn validate_program(program: &Path) -> Result<(), String> {
    let raw = program.to_string_lossy();
    if raw.trim().is_empty() || has_unsafe_chars(&raw) {
        return Err("invalid editor executable".into());
    }
    if let Some(ext) = program.extension().and_then(OsStr::to_str)
        && FORBIDDEN_EXTENSIONS.iter().any(|e| ext.eq_ignore_ascii_case(e))
    {
        return Err("shell scripts and batch files cannot be used as TeX editors".into());
    }
    let name = program.file_name().and_then(OsStr::to_str).unwrap_or(raw.as_ref());
    let stem = name.strip_suffix(".exe").or_else(|| name.strip_suffix(".EXE")).unwrap_or(name);
    if FORBIDDEN_PROGRAMS.iter().any(|s| stem.eq_ignore_ascii_case(s)) {
        return Err("shells cannot be used as TeX editors".into());
    }
    Ok(())
}

fn append_suffix(file: &Path, suffix: &str) -> OsString {
    let mut out = OsString::from(file.as_os_str());
    out.push(suffix);
    out
}

/// Expand an explicit argv array template (`synctex.editor-args`).
/// `%file` may appear only as a standalone positional argument (`%file`, `%file:%line`,
/// `%file:%line:%column`) or as `--flag=%file`, never interpolated inside a command string, and
/// `--` is always placed before the first positional file argument.
pub fn build_template_args(template: &[String], file: &Path, line: u32, column: Option<u32>) -> Result<Vec<OsString>, String> {
    let file_lossy = file.to_string_lossy();
    if file_lossy.is_empty() || has_unsafe_chars(&file_lossy) || file_lossy.starts_with('-') || file_lossy.starts_with('+') {
        return Err("unsafe source file path".into());
    }
    let line_s = line.to_string();
    let col_s = column.unwrap_or(1).to_string();
    let mut out = Vec::with_capacity(template.len() + 1);
    let mut saw_double_dash = false;
    let mut saw_file = false;
    for tok in template {
        if has_unsafe_chars(tok) {
            return Err("editor argument contains control characters".into());
        }
        if tok == "--" {
            saw_double_dash = true;
            out.push(OsString::from("--"));
            continue;
        }
        if tok.contains("%file") {
            saw_file = true;
            match tok.as_str() {
                "%file" => {
                    if !saw_double_dash {
                        out.push(OsString::from("--"));
                        saw_double_dash = true;
                    }
                    out.push(OsString::from(file.as_os_str()));
                }
                "%file:%line" => {
                    if !saw_double_dash {
                        out.push(OsString::from("--"));
                        saw_double_dash = true;
                    }
                    out.push(append_suffix(file, &format!(":{line_s}")));
                }
                "%file:%line:%column" => {
                    if !saw_double_dash {
                        out.push(OsString::from("--"));
                        saw_double_dash = true;
                    }
                    out.push(append_suffix(file, &format!(":{line_s}:{col_s}")));
                }
                other => {
                    let Some((prefix, val)) = other.split_once('=') else {
                        return Err("%file must be its own argument, not interpolated into a command string".into());
                    };
                    let flag_name = prefix.strip_prefix("--").or_else(|| prefix.strip_prefix('-')).unwrap_or("");
                    let safe_flag = !flag_name.is_empty()
                        && flag_name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                        && !FORBIDDEN_VALUE_FLAGS.iter().any(|f| flag_name.eq_ignore_ascii_case(f));
                    if !safe_flag {
                        return Err("unsupported option flag for %file".into());
                    }
                    let expanded = match val {
                        "%file" => {
                            let mut s = OsString::from(prefix);
                            s.push("=");
                            s.push(file.as_os_str());
                            s
                        }
                        "%file:%line" => {
                            let mut s = OsString::from(prefix);
                            s.push("=");
                            s.push(file.as_os_str());
                            s.push(format!(":{line_s}"));
                            s
                        }
                        "%file:%line:%column" => {
                            let mut s = OsString::from(prefix);
                            s.push("=");
                            s.push(file.as_os_str());
                            s.push(format!(":{line_s}:{col_s}"));
                            s
                        }
                        _ => return Err("%file must be its own argument, not interpolated into a command string".into()),
                    };
                    out.push(expanded);
                }
            }
        } else {
            out.push(OsString::from(tok.replace("%line", &line_s).replace("%column", &col_s)));
        }
    }
    if !saw_file {
        return Err("editor arguments must include %file".into());
    }
    Ok(out)
}

/// Split Settings UI input into an argv token list for storing in `synctex.editor-args` (`Kind::List`).
pub fn split_args_input(input: &str) -> Vec<String> {
    let (mut args, mut cur, mut active, mut quote, mut i) = (Vec::new(), String::new(), false, 0u8, 0);
    while i < input.len() {
        let ch = input[i..].chars().next().unwrap();
        i += ch.len_utf8();
        match (quote, ch) {
            (b'\'', '\'') | (b'"', '"') => { quote = 0; active = true; }
            (0, '\'') => { quote = b'\''; active = true; }
            (0, '"') => { quote = b'"'; active = true; }
            (0 | b'"', '\\') if i < input.len() => {
                let next = input[i..].chars().next().unwrap();
                if quote == 0 || matches!(next, '"' | '\\') { cur.push(next); i += next.len_utf8(); } else { cur.push('\\'); }
                active = true;
            }
            (0, c) if c.is_whitespace() => if active { args.push(std::mem::take(&mut cur)); active = false; },
            _ => { cur.push(ch); active = true; }
        }
    }
    if active { args.push(cur); }
    args
}

/// Format an argv list for display in the Settings UI text input.
pub fn format_args_input(args: &[String]) -> String {
    args.iter()
        .map(|a| {
            if a.is_empty() || a.chars().any(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '\\')) {
                format!("\"{}\"", a.replace('\\', r"\\").replace('"', r#"\""#))
            } else {
                a.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn resolve_command(editor: &str, args_template: Option<&[String]>, file: &Path, line: u32, column: Option<u32>) -> Result<(PathBuf, Vec<OsString>), String> {
    let editor = editor.trim();
    if editor.is_empty() {
        return Err("no editor configured".into());
    }
    let file_lossy = file.to_string_lossy();
    if file_lossy.is_empty() || has_unsafe_chars(&file_lossy) || file_lossy.starts_with('-') || file_lossy.starts_with('+') {
        return Err("unsafe source file path".into());
    }
    let loc = column.map_or_else(|| append_suffix(file, &format!(":{line}")), |c| append_suffix(file, &format!(":{line}:{c}")));
    let (program, defaults): (PathBuf, Vec<OsString>) = match editor.to_ascii_lowercase().as_str() {
        "vscode" | "code" => (
            find_program("code", "/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code", Some(("Microsoft VS Code", "Code.exe"))),
            vec![OsString::from("--goto"), OsString::from("--"), loc],
        ),
        "cursor" => (
            find_program("cursor", "/Applications/Cursor.app/Contents/Resources/app/bin/cursor", Some(("cursor", "Cursor.exe"))),
            vec![OsString::from("--goto"), OsString::from("--"), loc],
        ),
        "zed" => (
            find_program("zed", "/Applications/Zed.app/Contents/MacOS/cli", None),
            vec![OsString::from("--"), loc],
        ),
        "sublime" | "subl" => (
            find_program("subl", "/Applications/Sublime Text.app/Contents/SharedSupport/bin/subl", None),
            vec![OsString::from("--"), loc],
        ),
        "emacs" | "emacsclient" => (
            PathBuf::from("emacsclient"),
            vec![
                OsString::from("--no-wait"),
                OsString::from(column.map_or_else(|| format!("+{line}"), |c| format!("+{line}:{c}"))),
                OsString::from("--"),
                OsString::from(file.as_os_str()),
            ],
        ),
        "nvim" | "neovim" => (
            PathBuf::from("nvim"),
            vec![OsString::from(format!("+{line}")), OsString::from("--"), OsString::from(file.as_os_str())],
        ),
        _ => (
            PathBuf::from(editor),
            vec![OsString::from(format!("+{line}")), OsString::from("--"), OsString::from(file.as_os_str())],
        ),
    };
    validate_program(&program)?;
    let argv = match args_template.filter(|t| !t.is_empty()) {
        Some(tpl) => build_template_args(tpl, file, line, column)?,
        None => defaults,
    };
    Ok((program, argv))
}

fn find_program(name: &str, mac_fallback: &str, win_localapp: Option<(&str, &str)>) -> PathBuf {
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            #[cfg(not(windows))]
            if dir.join(name).is_file() {
                return dir.join(name);
            }
            // On Windows, never select `.cmd`/`.bat` wrappers (which invoke `cmd.exe` and
            // interpret shell metacharacters). Prefer the native `.exe` directly.
            #[cfg(windows)]
            {
                let exe = dir.join(format!("{name}.exe"));
                if exe.is_file() {
                    return exe;
                }
                if let Some((_, win_exe)) = win_localapp
                    && let Some(parent) = dir.parent()
                {
                    let up = parent.join(win_exe);
                    if up.is_file() {
                        return up;
                    }
                }
            }
        }
    }
    #[cfg(windows)]
    if let Some((folder, win_exe)) = win_localapp
        && let Some(local) = std::env::var_os("LOCALAPPDATA")
    {
        let p = PathBuf::from(local).join("Programs").join(folder).join(win_exe);
        if p.is_file() {
            return p;
        }
    }
    #[cfg(target_os = "macos")]
    if Path::new(mac_fallback).is_file() {
        return PathBuf::from(mac_fallback);
    }
    let _ = (mac_fallback, win_localapp);
    PathBuf::from(name)
}

pub fn launch(editor: &str, args_template: Option<&[String]>, pdf: &Path, raw_file: &str, file: &Path, line: u32, column: Option<u32>) -> Result<(), String> {
    let safe_file = validate_source_path(raw_file, file, pdf)?;
    let (program, argv) = resolve_command(editor, args_template, &safe_file, line, column)?;
    Command::new(&program)
        .args(&argv)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("{}: {e}", program.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn presets_and_argv_templates_always_guard_filenames_and_reject_injection() {
        let f = Path::new("/proj/my paper/main.tex");
        assert_eq!(resolve_command("vscode", None, f, 42, Some(7)).unwrap().1, os(&["--goto", "--", "/proj/my paper/main.tex:42:7"]));
        assert_eq!(resolve_command("zed", None, f, 42, None).unwrap().1, os(&["--", "/proj/my paper/main.tex:42"]));
        assert_eq!(resolve_command("nvim", None, f, 12, None).unwrap(), (PathBuf::from("nvim"), os(&["+12", "--", "/proj/my paper/main.tex"])));
        assert_eq!(resolve_command("emacs", None, f, 5, Some(3)).unwrap(), (PathBuf::from("emacsclient"), os(&["--no-wait", "+5:3", "--", "/proj/my paper/main.tex"])));

        // Custom argv array auto-inserts `--` before positional `%file` and preserves explicit `--`.
        assert_eq!(build_template_args(&["+%line".into(), "%file".into()], f, 9, None).unwrap(), os(&["+9", "--", "/proj/my paper/main.tex"]));
        assert_eq!(build_template_args(&["--goto".into(), "--".into(), "%file:%line:%column".into()], f, 9, Some(3)).unwrap(), os(&["--goto", "--", "/proj/my paper/main.tex:9:3"]));

        // Interpolating `%file` inside a command/script string must be rejected.
        assert!(build_template_args(&["-c".into(), "VimtexInverseSearch %line '%file'".into()], f, 20, Some(4)).is_err());
        assert!(build_template_args(&["--eval=%file".into()], f, 20, None).is_err());
        assert!(build_template_args(&["+%line".into()], f, 20, None).is_err());

        // Shells and batch scripts must be rejected as editors.
        for bad in ["sh", "/bin/bash", "zsh", "cmd", "cmd.exe", "powershell", r"C:\bin\code.cmd", "run.bat"] {
            assert!(resolve_command(bad, None, f, 1, None).is_err(), "must reject editor {bad}");
        }
        // Option-prefixed paths must be rejected directly as well.
        assert!(resolve_command("nvim", None, Path::new("-c!id"), 1, None).is_err());
    }

    #[test]
    fn source_path_confinement_rejects_traversal_symlinks_unc_and_option_names() {
        let root = std::env::temp_dir().join(format!("reader-synctex-confine-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let proj = root.join("proj");
        let sub = proj.join("chapters");
        let sibling = root.join("proj-evil");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();
        let pdf = proj.join("doc.pdf");
        let main_tex = proj.join("main.tex");
        let ch1_tex = sub.join("ch01.tex");
        let outside = sibling.join("secret.tex");
        std::fs::write(&pdf, b"%PDF-1.4\n%%EOF\n").unwrap();
        std::fs::write(&main_tex, "% main\n").unwrap();
        std::fs::write(&ch1_tex, "% ch1\n").unwrap();
        std::fs::write(&outside, "% secret\n").unwrap();

        // Legitimate files inside the PDF's folder succeed.
        assert!(validate_source_path("./main.tex", &main_tex, &pdf).is_ok());
        assert!(validate_source_path(&ch1_tex.to_string_lossy(), &ch1_tex, &pdf).is_ok());

        // Traversal, sibling prefix, UNC, device, scheme, control chars, ADS, reserved, option prefix rejected.
        assert!(validate_source_path("../proj-evil/secret.tex", &outside, &pdf).is_err());
        assert!(validate_source_path(&outside.to_string_lossy(), &outside, &pdf).is_err());
        assert!(validate_source_path(r"\\evil.host\share\a.tex", &main_tex, &pdf).is_err());
        assert!(validate_source_path(r"\\.\pipe\evil", &main_tex, &pdf).is_err());
        assert!(validate_source_path("file:///etc/passwd", &main_tex, &pdf).is_err());
        assert!(validate_source_path("-e(shell-command)", &main_tex, &pdf).is_err());
        assert!(validate_source_path("main.tex\n--cmd=!id", &main_tex, &pdf).is_err());
        assert!(validate_source_path("CON.tex", &main_tex, &pdf).is_err());
        assert!(validate_source_path("main.tex:evil", &main_tex, &pdf).is_err());
        assert!(validate_source_path(".", &proj, &pdf).is_err());

        #[cfg(unix)]
        {
            let link = proj.join("escape.tex");
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            assert!(validate_source_path("./escape.tex", &link, &pdf).is_err());
        }

        let _ = std::fs::remove_dir_all(&root);
    }
}
