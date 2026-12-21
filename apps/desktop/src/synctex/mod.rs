//! SyncTeX desktop integration: cached index, same-user IPC listener, forward jump highlight,
//! `Cmd/Ctrl+Shift+Click` & context-menu inverse search, unified PDF reloader hooks, and Settings UI.

pub mod editor;
pub mod ipc;
pub mod wire;

use crate::app::App;
use crate::edit::reload::Reload;
use crate::files::watch::Stamp;
use crate::tab::Tab;
use reader_core::Rect;
use reader_core::synctex::{self, ForwardMatch};
use reader_i18n::t;
use rune::time::Instant;
use rune::{El, TextEdit, Tx, el};
use rune_kit::{Kit, Switch, TextInput};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::mpsc::SyncSender;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

const HIGHLIGHT_HOLD: Duration = Duration::from_millis(2000);
const HIGHLIGHT_FADE: Duration = Duration::from_millis(200);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileStamp { pub mtime: Option<SystemTime>, pub len: u64 }

pub fn file_stamp(path: &Path) -> FileStamp {
    std::fs::metadata(path).map_or_else(|_| FileStamp::default(), |m| FileStamp { mtime: m.modified().ok(), len: m.len() })
}

#[derive(Default)]
pub struct State {
    pub editor_edit: TextEdit, pub args_edit: TextEdit,
    last_editor: String, last_args: String, initialized_edits: bool,
    pub notice: Option<(String, bool)>,
}

#[derive(Default)]
pub struct TabState {
    pub has_index: bool,
    pub highlight: Option<(usize, Vec<Rect>, Instant)>,
    pub pending_forward: Option<(ForwardMatch, bool)>,
}

struct PendingCli { pdf: PathBuf, source: PathBuf, line: u32, column: Option<u32>, background: bool, reload: bool }
static PENDING_CLI: Mutex<Option<PendingCli>> = Mutex::new(None);

pub(crate) enum UiCommand {
    IndexReady { tab_id: u64, has_index: bool },
    Forward {
        pdf: PathBuf,
        matched: ForwardMatch,
        prepared: Option<(Reload, Stamp)>,
        background: bool,
        highlight: bool,
        reply: Option<SyncSender<Result<bool, String>>>,
    },
    Reload {
        pdf: PathBuf,
        reload: Reload,
        stamp: Stamp,
        has_index: bool,
        reply: Option<SyncSender<Result<bool, String>>>,
    },
}

fn ui_queue() -> &'static Mutex<Vec<UiCommand>> {
    static Q: OnceLock<Mutex<Vec<UiCommand>>> = OnceLock::new();
    Q.get_or_init(|| Mutex::new(Vec::new()))
}

pub(crate) fn submit_ui(cmd: UiCommand) {
    ui_queue().lock().unwrap_or_else(|e| e.into_inner()).push(cmd);
    crate::boot::wake();
}

pub fn enabled() -> bool { crate::config::switch("synctex.enabled").unwrap_or(true) }
pub fn has_index(tab: &Tab) -> bool { tab.synctex.has_index }
pub fn set_enabled(on: bool) { crate::config::set("synctex.enabled", (!on).then_some(false)); if on { ipc::start(); } else { ipc::stop(); } }
pub fn start() { if enabled() { ipc::start(); } }
pub fn stop() { ipc::stop(); }
pub fn reread(s: &mut App) { if enabled() { ipc::start(); } else { ipc::stop(); } settings_opened(s); }

pub fn settings_opened(s: &mut App) {
    let ed = crate::config::string("synctex.editor").unwrap_or_default();
    let args = crate::config::list("synctex.editor-args").map(|v| editor::format_args_input(&v)).unwrap_or_default();
    (s.synctex.editor_edit, s.synctex.args_edit) = (TextEdit::new(ed.clone()), TextEdit::new(args.clone()));
    (s.synctex.last_editor, s.synctex.last_args, s.synctex.initialized_edits) = (ed, args, true);
}

/// Parse `<LINE>[:<COL>]:<SOURCE>` from an `OsStr` without requiring the source path to be UTF-8.
pub fn parse_forward_spec_os(spec: &OsStr) -> Option<(u32, Option<u32>, PathBuf)> {
    let bytes = spec.as_encoded_bytes();
    let c1 = bytes.iter().position(|&b| b == b':')?;
    let line: u32 = std::str::from_utf8(&bytes[..c1]).ok()?.parse().ok().filter(|&l| l >= 1)?;
    let rest = &bytes[c1 + 1..];
    if rest.is_empty() { return None; }
    let (col, path_bytes) = if let Some(c2) = rest.iter().position(|&b| b == b':')
        && c2 > 0
        && rest[..c2].iter().all(u8::is_ascii_digit)
        && c2 + 1 < rest.len()
    {
        let col: u32 = std::str::from_utf8(&rest[..c2]).ok()?.parse().ok()?;
        ((col > 0).then_some(col), &rest[c2 + 1..])
    } else {
        (None, rest)
    };
    // SAFETY: `path_bytes` is a suffix of `spec.as_encoded_bytes()` split right after an ASCII `:`
    // byte (`0x3A`), which is always a valid UTF-8 / WTF-8 boundary.
    let path_os = unsafe { OsStr::from_encoded_bytes_unchecked(path_bytes) };
    Some((line, col, PathBuf::from(path_os)))
}

pub fn handle_cli_early() -> bool {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let Some(req) = extract_cli_forward(&args, None) else { return false };
    if ipc::try_forward_existing(&req.pdf, &req.source, req.line, req.column, req.reload, req.background) {
        return true;
    }
    *PENDING_CLI.lock().unwrap_or_else(|e| e.into_inner()) = Some(req);
    false
}

#[cfg(any(windows, target_os = "linux"))]
pub fn handle_launch_args(args: &[OsString], cwd: &Path) -> bool {
    let Some(req) = extract_cli_forward(args, Some(cwd)) else { return false };
    let pdf = req.pdf;
    let _ = crate::background::spawn("synctex-cli-fwd", move || {
        let (prepared, idx_res) = if req.reload { ipc::preload_both(&pdf) } else { (None, ipc::get_or_load(&pdf, false)) };
        if let Ok(Some(idx)) = idx_res && let Some(matched) = idx.forward(&req.source, req.line, req.column) {
            submit_ui(UiCommand::Forward { pdf, matched, prepared, background: req.background, highlight: true, reply: None });
        }
    });
    true
}

fn extract_cli_forward(args: &[OsString], cwd: Option<&Path>) -> Option<PendingCli> {
    let (mut spec, mut background, mut reload, mut pdf, mut after_dd, mut i) = (None::<OsString>, false, false, None::<PathBuf>, false, 0);
    while i < args.len() {
        let raw = &args[i];
        let bytes = raw.as_encoded_bytes();
        if !after_dd && bytes == b"--" { after_dd = true; }
        else if !after_dd && bytes == b"--synctex-forward" { spec = args.get(i + 1).cloned(); i += 1; }
        else if !after_dd && let Some(rest) = bytes.strip_prefix(b"--synctex-forward=") {
            // SAFETY: split right after ASCII `=` (`0x3D`), always a valid UTF-8 / WTF-8 boundary.
            spec = Some(unsafe { OsStr::from_encoded_bytes_unchecked(rest) }.to_os_string());
        }
        else if !after_dd && bytes == b"--synctex-background" { background = true; }
        else if !after_dd && bytes == b"--synctex-reload" { reload = true; }
        else if !after_dd && bytes.starts_with(b"--") {}
        else if !after_dd && bytes.len() >= 2 && bytes[0] == b'-' && bytes[1].is_ascii_uppercase() { i += 1; }
        else { pdf = Some(PathBuf::from(raw)); }
        i += 1;
    }
    let (line, column, mut source) = parse_forward_spec_os(spec.as_deref()?)?;
    let mut pdf = pdf?;
    if let Some(dir) = cwd {
        if pdf.is_relative() { pdf = dir.join(&pdf); }
        if source.is_relative() { source = dir.join(&source); }
    }
    Some(PendingCli { pdf: ipc::canonical_pdf(&pdf), source, line, column, background, reload })
}

pub fn on_doc_opened(s: &mut App, tab_id: u64) {
    let Some(i) = s.tabs.iter().position(|t| t.id == tab_id) else { return };
    let path = ipc::canonical_pdf(&s.tabs[i].path);
    let untitled = s.tabs[i].edit.untitled;
    if let Some((matched, hl)) = s.tabs[i].synctex.pending_forward.take() { apply_forward_jump(s, i, &matched, hl); }
    let cli = PENDING_CLI.lock().unwrap_or_else(|e| e.into_inner()).take_if(|p| p.pdf == path);
    if !untitled {
        let _ = crate::background::spawn("synctex-load", move || {
            let idx = ipc::get_or_load(&path, false).ok().flatten();
            submit_ui(UiCommand::IndexReady { tab_id, has_index: idx.is_some() });
            if let (Some(cli), Some(idx)) = (cli, idx) && let Some(matched) = idx.forward(&cli.source, cli.line, cli.column) {
                submit_ui(UiCommand::Forward { pdf: path, matched, prepared: None, background: cli.background, highlight: true, reply: None });
            }
        });
    }
}

/// Hook called by the unified PDF reloader (`edit::reload::Reload::apply`) after replacing a tab's
/// document from disk: clears stale highlight boxes and refreshes the cached SyncTeX index off-thread.
pub fn on_doc_reloaded(s: &mut App, tab_id: u64) {
    let Some(tab) = s.tabs.iter_mut().find(|t| t.id == tab_id) else { return };
    tab.synctex.highlight = None;
    if tab.edit.untitled { return; }
    let path = ipc::canonical_pdf(&tab.path);
    let _ = crate::background::spawn("synctex-load", move || {
        let idx = ipc::get_or_load(&path, false).ok().flatten();
        if idx.is_some() || !synctex::is_busy(&path) {
            submit_ui(UiCommand::IndexReady { tab_id, has_index: idx.is_some() });
        }
    });
}

pub fn on_tab_closed(path: &Path, still_open: bool) {
    if !still_open { ipc::evict(path); }
}

pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let mut changed = false;
    if s.synctex.initialized_edits {
        if s.synctex.editor_edit.text != s.synctex.last_editor {
            s.synctex.last_editor = s.synctex.editor_edit.text.clone();
            let v = s.synctex.last_editor.trim().to_string();
            crate::config::set("synctex.editor", (!v.is_empty()).then_some(v));
        }
        if s.synctex.args_edit.text != s.synctex.last_args {
            s.synctex.last_args = s.synctex.args_edit.text.clone();
            let toks = editor::split_args_input(&s.synctex.last_args);
            let refs: Vec<&str> = toks.iter().map(String::as_str).collect();
            crate::config::set("synctex.editor-args", (!refs.is_empty()).then(|| crate::config::array(refs)));
        }
    }
    for cmd in std::mem::take(&mut *ui_queue().lock().unwrap_or_else(|e| e.into_inner())) {
        changed = true;
        match cmd {
            UiCommand::IndexReady { tab_id, has_index } => if let Some(t) = s.tabs.iter_mut().find(|t| t.id == tab_id) { t.synctex.has_index = has_index; },
            UiCommand::Forward { pdf, matched, prepared, background, highlight, reply } => {
                let res = handle_ui_forward(s, tx, pdf, matched, prepared, background, highlight);
                if let Some(r) = reply { let _ = r.send(res); }
            }
            UiCommand::Reload { pdf, reload, stamp, has_index, reply } => {
                let ok = find_tab(s, &pdf).is_some_and(|i| {
                    let applied = crate::files::watch::apply_external(s, tx, i, reload, stamp);
                    if let Some(tab) = s.tabs.get_mut(i) { tab.synctex.has_index |= has_index; }
                    applied
                });
                if let Some(r) = reply { let _ = r.send(Ok(ok)); }
            }
        }
    }
    let total = HIGHLIGHT_HOLD + HIGHLIGHT_FADE;
    for tab in &mut s.tabs {
        if let Some((_, _, at)) = &tab.synctex.highlight {
            let elapsed = at.elapsed();
            if elapsed >= total { tab.synctex.highlight = None; changed = true; }
            else if elapsed >= HIGHLIGHT_HOLD { tx.wake_after(Duration::from_millis(16)); changed = true; }
            else { tx.wake_after(HIGHLIGHT_HOLD.saturating_sub(elapsed)); }
        }
    }
    changed
}

fn find_tab(s: &App, pdf: &Path) -> Option<usize> {
    s.tabs.iter().position(|t| t.path == pdf || ipc::canonical_pdf(&t.path) == pdf)
}

#[allow(clippy::too_many_arguments)]
fn handle_ui_forward(
    s: &mut App,
    tx: &mut Tx,
    pdf: PathBuf,
    matched: ForwardMatch,
    prepared: Option<(Reload, Stamp)>,
    background: bool,
    highlight: bool,
) -> Result<bool, String> {
    if crate::present::is_active(s) { crate::present::exit(s, tx); }
    let mut reloaded = false;
    let idx = if let Some(i) = find_tab(s, &pdf) {
        s.activate(i);
        reloaded = match prepared {
            Some((reload, stamp)) => crate::files::watch::apply_external(s, tx, i, reload, stamp),
            None => crate::files::watch::drain_ready(s, tx, i),
        };
        Some(i)
    } else {
        if !pdf.is_file() { return Err(format!("no file at {}", pdf.display())); }
        s.open_path(pdf.clone());
        find_tab(s, &pdf)
    };
    if let Some(i) = idx {
        s.tabs[i].synctex.has_index = true;
        if s.tabs[i].doc.is_some() { apply_forward_jump(s, i, &matched, highlight); }
        else { s.tabs[i].synctex.pending_forward = Some((matched, highlight)); }
    }
    if !background { tx.focus_window("main"); }
    Ok(reloaded)
}

fn apply_forward_jump(s: &mut App, i: usize, matched: &ForwardMatch, highlight: bool) {
    let Some(doc) = s.tabs.get(i).and_then(|t| t.doc.as_ref()) else { return };
    let page = matched.page.min(doc.page_count().saturating_sub(1));
    let top_y = matched.rects.iter().map(|r| r.y0).reduce(f32::min).unwrap_or(matched.point.y);
    crate::nav::jump(s, |s| s.go_to_page(page, Some((top_y - 72.0).max(0.0))));
    if let Some(tab) = s.tabs.get_mut(i) {
        tab.synctex.highlight = highlight.then(|| {
            let rects = if !matched.rects.is_empty() { matched.rects.clone() } else { vec![Rect::from_xywh(matched.point.x - 4.0, matched.point.y - 10.0, 24.0, 14.0)] };
            (page, rects, Instant::now())
        });
    }
    s.synctex.notice = None;
}

pub fn inverse_click(s: &mut App, page: usize, x: f32, y: f32) -> bool {
    if !enabled() { return false; }
    let Some(tab) = s.tab().filter(|t| t.synctex.has_index) else { return false };
    let pdf = tab.path.clone();
    let Some(idx) = ipc::get_or_load(&pdf, false).ok().flatten() else { return false };
    let Some(m) = idx.inverse(page, x, y) else {
        s.synctex.notice = Some((t::synctex_no_match().to_string(), false));
        return true;
    };
    let ed = crate::config::string("synctex.editor").unwrap_or_default();
    if ed.trim().is_empty() {
        s.synctex.notice = Some((t::synctex_no_editor().to_string(), true));
        return true;
    }
    s.synctex.notice = editor::launch(&ed, crate::config::list("synctex.editor-args").as_deref(), &pdf, &m.raw_file, &m.file, m.line, m.column)
        .err().map(|why| (t::synctex_editor_failed(&why), true));
    true
}

pub fn overlay(s: &App, page: usize, z: f32, k: &Kit, mut e: El) -> El {
    let Some((hl_page, rects, at)) = s.tab().and_then(|t| t.synctex.highlight.as_ref()) else { return e };
    if *hl_page != page { return e; }
    let elapsed = at.elapsed();
    let alpha = if elapsed < HIGHLIGHT_HOLD { 1.0 } else { (1.0 - elapsed.saturating_sub(HIGHLIGHT_HOLD).as_secs_f32() / HIGHLIGHT_FADE.as_secs_f32()).clamp(0.0, 1.0) };
    if alpha <= 0.0 { return e; }
    let accent = k.c.bg_accent;
    for (n, r) in rects.iter().enumerate() {
        e = e.child(
            el().key(format!("synctex-hl-{n}")).absolute(r.x0 * z - 3.0, r.y0 * z - 2.0)
                .size((r.width() * z).max(8.0) + 6.0, (r.height() * z).max(10.0) + 4.0)
                .radius(k.radius.sm).fill(accent.alpha(0.18 * alpha)).border(1.5, accent.alpha(0.75 * alpha)),
        );
    }
    e
}

pub fn error_pill(s: &App, k: &Kit) -> Option<El> {
    let (msg, open_settings) = s.synctex.notice.as_ref()?;
    let fix = open_settings.then(|| crate::chrome::fix("synctex-open-settings", t::agents_open_settings(), |s, tx| {
        s.synctex.notice = None;
        crate::settings::open_at(s, "general", tx);
    }, k));
    Some(crate::chrome::error_pill(crate::chrome::Failed { key: "synctex-error", title: msg.clone(), about: None, fix, details: None, close: |s| s.synctex.notice = None }, k))
}

pub fn settings(s: &App, k: &Kit) -> Option<El> {
    use crate::settings::{section, setting};
    let on = enabled();
    let sw = Switch::new(on).label(t::synctex_enabled()).hide_label().on_toggle(move |_: &mut App| set_enabled(!on)).build(crate::chrome::switch_kit(k.dark)).key("synctex-enabled-switch");
    let inp = |ed: &TextEdit, ph: &str, label: &str, key: &'static str, f: fn(&mut App) -> &mut TextEdit| {
        TextInput::new(ed).placeholder(ph).label(label).width(Some(220.0)).on_edit(f).build(k).key(key)
    };
    Some(section(k, "synctex", Some(t::synctex_section()), vec![
        setting(k, "synctex-enabled", t::synctex_enabled(), Some(t::synctex_enabled_about()), Some(sw)),
        setting(k, "synctex-editor", t::synctex_editor(), Some(t::synctex_editor_about()), Some(inp(&s.synctex.editor_edit, t::synctex_editor_placeholder(), t::synctex_editor(), "synctex-editor-input", |s| &mut s.synctex.editor_edit))),
        setting(k, "synctex-editor-args", t::synctex_editor_args(), Some(t::synctex_editor_args_about()), Some(inp(&s.synctex.args_edit, t::synctex_editor_args_placeholder(), t::synctex_editor_args(), "synctex-editor-args-input", |s| &mut s.synctex.args_edit))),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_forward_spec_handles_line_col_windows_drive_and_non_utf8() {
        assert_eq!(parse_forward_spec_os(OsStr::new("42:/proj/main.tex")), Some((42, None, PathBuf::from("/proj/main.tex"))));
        assert_eq!(parse_forward_spec_os(OsStr::new("42:0:/proj/main.tex")), Some((42, None, PathBuf::from("/proj/main.tex"))));
        assert_eq!(parse_forward_spec_os(OsStr::new("42:15:/proj/main.tex")), Some((42, Some(15), PathBuf::from("/proj/main.tex"))));
        assert_eq!(parse_forward_spec_os(OsStr::new(r"42:C:\proj\main.tex")), Some((42, None, PathBuf::from(r"C:\proj\main.tex"))));
        assert_eq!(parse_forward_spec_os(OsStr::new(r"42:7:C:\proj\main.tex")), Some((42, Some(7), PathBuf::from(r"C:\proj\main.tex"))));
        assert_eq!(parse_forward_spec_os(OsStr::new("0:/proj/main.tex")), None);

        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let raw = OsStr::from_bytes(b"12:3:/tmp/\xffbad.tex");
            let (line, col, path) = parse_forward_spec_os(raw).unwrap();
            assert_eq!((line, col), (12, Some(3)));
            assert_eq!(path.as_os_str().as_bytes(), b"/tmp/\xffbad.tex");
            // Non-UTF-8 positional PDF path in CLI args must not panic.
            let args = vec![OsString::from(OsStr::from_bytes(b"/tmp/\xffdoc.pdf"))];
            assert!(extract_cli_forward(&args, None).is_none());
        }
    }
}
