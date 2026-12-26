//! Property-based tests for the Windows shell extension crate (reader-win-shell):
//! - win-shell-registry: installs, upgrades, foreign handler takeovers, repeated uninstalls and
//!   preservation of unrelated registry values against an independent reference model.
//! - win-shell-render: bounded stream reads, thumbnails (orientation, bounds, top-down BGRA32
//!   colors), preview session navigation/zoom/DPI/scroll/toolbar/render cache, and expected
//!   page colors from synthetic PDFs.
//!
//! Planted bugs:
//! - win-shell-registry: win-shell-clobber-foreign-handler (uninstall deletes a foreign preview
//!   handler instead of preserving it or restoring the saved backup).
//! - win-shell-render: win-shell-rgba-not-bgra (BGRA and RGBA channel order swapped).

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use reader_win_shell::limits::{MAX_DPI, MIN_DPI, MAX_ZOOM, MIN_ZOOM};
use reader_win_shell::registry::{
    APPID_PREVHOST_64, CLSID_PREVIEW_HANDLER, CLSID_THUMBNAIL_PROVIDER, IID_PREVIEW_HANDLER,
    IID_THUMBNAIL_PROVIDER, MemoryRegistry, PREVIEW_HANDLERS_KEY, RegistryStore,
    ShellRegistration, clsid_key, pdf_shellex_key, progid_shellex_key,
    register_shell_handlers, unregister_shell_handlers,
};
use reader_win_shell::{
    AlphaKind, BgraBitmap, CancelToken, PreviewOptions, PreviewSession, PreviewStatus, ShellError,
    ThumbnailOptions, ToolbarButton, ZoomMode, read_bounded, render_thumbnail,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tear_host::{
    Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World, expect_eq,
};

const REG_HOST: &str = "win-shell-registry";
const REG_BUG: &str = "win-shell-clobber-foreign-handler";
const RENDER_HOST: &str = "win-shell-render";
const RENDER_BUG: &str = "win-shell-rgba-not-bgra";

const APP_NAME: &str = "Reader";
const BUNDLE_ID: &str = "example.reader";
const PROGID: &str = "example.reader.pdf";

const THUMB_DESC: &str = "Reader PDF Thumbnail Provider";
const PREVIEW_DESC: &str = "Reader PDF Preview Handler";
const EXTRA_VALUE_NAME: &str = "KeepMe";
const EXTRA_VALUE: &str = "keep-me";

const FOREIGN_GUIDS: [&str; 3] = [
    "{11111111-1111-1111-1111-111111111111}",
    "{22222222-2222-2222-2222-222222222222}",
    "{33333333-3333-3333-3333-333333333333}",
];

fn foreign_desc(which: u8) -> String {
    format!("Other Preview Handler {}", which % 3)
}

fn foreign_guid(which: u8, lowercase: bool) -> String {
    let g = FOREIGN_GUIDS[(which as usize) % FOREIGN_GUIDS.len()];
    if lowercase { g.to_ascii_lowercase() } else { g.to_string() }
}

fn dll_path(version: u8) -> String {
    format!(r"C:\Users\u\AppData\Local\Programs\Reader\v{version}\reader-shell.dll")
}

fn guid_eq(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

fn cfg_for<'a>(dll: &'a str) -> ShellRegistration<'a> {
    ShellRegistration { app_name: APP_NAME, bundle_id: BUNDLE_ID, progid: PROGID, dll_path: dll }
}

// ---------------------------------------------------------------------------------------------
// Registry test
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
enum RegAction {
    Install { version: u8 },
    Uninstall,
    SetForeignThumb { which: u8, lowercase: bool },
    SetForeignPreview { which: u8, lowercase: bool },
    ClearThumb { as_empty: bool },
    ClearPreview { as_empty: bool },
    AddForeignPreviewHandler { which: u8 },
    AddExtraShellExValue,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct RegSnap {
    installed_thumb_key: bool,
    installed_prev_key: bool,
    thumb_default: Option<String>,
    thumb_inproc_default: Option<String>,
    thumb_threading: Option<String>,
    thumb_disable_isolation: Option<u32>,
    prev_default: Option<String>,
    prev_display_name: Option<String>,
    prev_appid: Option<String>,
    prev_disable_isolation: Option<u32>,
    prev_disable_lowil: Option<u32>,
    prev_inproc_default: Option<String>,
    prev_threading: Option<String>,
    preview_allowlist_ours: Option<String>,
    preview_allowlist_foreign: [Option<String>; 3],
    progid_thumb: Option<String>,
    progid_prev: Option<String>,
    pdf_thumb_default: Option<String>,
    pdf_prev_default: Option<String>,
    backup_thumb: Option<String>,
    backup_prev: Option<String>,
    backup_key_exists: bool,
    extra_shellex: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
struct RegModel {
    steps: u32,
    installed_version: Option<u8>,
    installed_dll: Option<String>,
    active_thumb: Option<String>,
    active_prev: Option<String>,
    backup_thumb: Option<String>,
    backup_prev: Option<String>,
    foreign_preview_handlers: BTreeMap<String, String>,
    extra_shellex_value: bool,
}

impl RegModel {
    fn initial() -> Self {
        let mut foreign_preview_handlers = BTreeMap::new();
        foreign_preview_handlers.insert(FOREIGN_GUIDS[0].to_string(), foreign_desc(0));
        Self {
            steps: 0,
            installed_version: None,
            installed_dll: None,
            active_thumb: None,
            active_prev: Some(FOREIGN_GUIDS[0].to_string()),
            backup_thumb: None,
            backup_prev: None,
            foreign_preview_handlers,
            extra_shellex_value: false,
        }
    }

    fn apply(&mut self, action: &RegAction) {
        match action {
            RegAction::Install { version } => {
                let dll = dll_path(*version);
                let is_upgrade = self.installed_dll.is_some();
                let step_slot = |active: &mut Option<String>, backup: &mut Option<String>, ours: &str| {
                    match active.clone() {
                        Some(existing) if !existing.trim().is_empty() => {
                            let t = existing.trim();
                            if guid_eq(t, ours) {
                                *active = Some(ours.to_string());
                            } else if is_upgrade {
                                // Respect user's switch to a foreign handler across upgrades.
                                *backup = None;
                            } else {
                                *backup = Some(t.to_string());
                                *active = Some(ours.to_string());
                            }
                        }
                        _ => {
                            // Missing or empty: clear any stale backup before claiming.
                            *backup = None;
                            *active = Some(ours.to_string());
                        }
                    }
                };
                step_slot(&mut self.active_thumb, &mut self.backup_thumb, CLSID_THUMBNAIL_PROVIDER);
                step_slot(&mut self.active_prev, &mut self.backup_prev, CLSID_PREVIEW_HANDLER);
                self.installed_version = Some(*version);
                self.installed_dll = Some(dll);
            }
            RegAction::Uninstall => {
                // Restore a saved foreign backup only when our CLSID is currently active; never
                // clobber another app's takeover. ShellExBackup is removed unconditionally.
                let thumb_clsid = CLSID_THUMBNAIL_PROVIDER;
                if let Some(current) = self.active_thumb.clone() {
                    if guid_eq(&current, thumb_clsid) {
                        let backup = self
                            .backup_thumb
                            .take()
                            .filter(|b| !b.trim().is_empty() && !guid_eq(b, thumb_clsid));
                        self.active_thumb = backup.map(|b| b.trim().to_string());
                    }
                }
                let prev_clsid = CLSID_PREVIEW_HANDLER;
                if let Some(current) = self.active_prev.clone() {
                    if guid_eq(&current, prev_clsid) {
                        let backup = self
                            .backup_prev
                            .take()
                            .filter(|b| !b.trim().is_empty() && !guid_eq(b, prev_clsid));
                        self.active_prev = backup.map(|b| b.trim().to_string());
                    }
                }
                self.backup_thumb = None;
                self.backup_prev = None;
                self.installed_version = None;
                self.installed_dll = None;
            }
            RegAction::SetForeignThumb { which, lowercase } => {
                self.active_thumb = Some(foreign_guid(*which, *lowercase));
            }
            RegAction::SetForeignPreview { which, lowercase } => {
                self.active_prev = Some(foreign_guid(*which, *lowercase));
            }
            RegAction::ClearThumb { as_empty } => {
                self.active_thumb = if *as_empty { Some(String::new()) } else { None };
            }
            RegAction::ClearPreview { as_empty } => {
                self.active_prev = if *as_empty { Some(String::new()) } else { None };
            }
            RegAction::AddForeignPreviewHandler { which } => {
                let idx = (*which as usize) % FOREIGN_GUIDS.len();
                self.foreign_preview_handlers
                    .insert(FOREIGN_GUIDS[idx].to_string(), foreign_desc(*which));
            }
            RegAction::AddExtraShellExValue => {
                self.extra_shellex_value = true;
            }
        }
    }
}

struct RegistryApp {
    reg: MemoryRegistry,
    dll_path: String,
    bug: bool,
}

fn registry_snap(app: &RegistryApp) -> RegSnap {
    let cfg = cfg_for(&app.dll_path);
    let tk = clsid_key(CLSID_THUMBNAIL_PROVIDER);
    let pk = clsid_key(CLSID_PREVIEW_HANDLER);
    let thumb_inproc = format!(r"{tk}\InprocServer32");
    let prev_inproc = format!(r"{pk}\InprocServer32");
    let get = |key: &str, name: &str| app.reg.get_string(key, name).unwrap_or(None);
    RegSnap {
        installed_thumb_key: app.reg.has_key(&tk),
        installed_prev_key: app.reg.has_key(&pk),
        thumb_default: get(&tk, ""),
        thumb_inproc_default: get(&thumb_inproc, ""),
        thumb_threading: get(&thumb_inproc, "ThreadingModel"),
        thumb_disable_isolation: app.reg.get_u32(&tk, "DisableProcessIsolation"),
        prev_default: get(&pk, ""),
        prev_display_name: get(&pk, "DisplayName"),
        prev_appid: get(&pk, "AppID"),
        prev_disable_isolation: app.reg.get_u32(&pk, "DisableProcessIsolation"),
        prev_disable_lowil: app.reg.get_u32(&pk, "DisableLowILProcessIsolation"),
        prev_inproc_default: get(&prev_inproc, ""),
        prev_threading: get(&prev_inproc, "ThreadingModel"),
        preview_allowlist_ours: get(PREVIEW_HANDLERS_KEY, CLSID_PREVIEW_HANDLER),
        preview_allowlist_foreign: [
            get(PREVIEW_HANDLERS_KEY, FOREIGN_GUIDS[0]),
            get(PREVIEW_HANDLERS_KEY, FOREIGN_GUIDS[1]),
            get(PREVIEW_HANDLERS_KEY, FOREIGN_GUIDS[2]),
        ],
        progid_thumb: get(&progid_shellex_key(PROGID, IID_THUMBNAIL_PROVIDER), ""),
        progid_prev: get(&progid_shellex_key(PROGID, IID_PREVIEW_HANDLER), ""),
        pdf_thumb_default: get(&pdf_shellex_key(IID_THUMBNAIL_PROVIDER), ""),
        pdf_prev_default: get(&pdf_shellex_key(IID_PREVIEW_HANDLER), ""),
        backup_thumb: get(&cfg.backup_key(), IID_THUMBNAIL_PROVIDER),
        backup_prev: get(&cfg.backup_key(), IID_PREVIEW_HANDLER),
        backup_key_exists: app.reg.has_key(&cfg.backup_key()),
        extra_shellex: get(&pdf_shellex_key(IID_THUMBNAIL_PROVIDER), EXTRA_VALUE_NAME),
    }
}

fn check_registry(snap: &RegSnap, model: &RegModel) -> Result<(), Failure> {
    let installed = model.installed_dll.is_some();
    let desc_thumb = THUMB_DESC.to_string();
    let desc_prev = PREVIEW_DESC.to_string();
    let dll = model.installed_dll.clone();

    if installed {
        expect_eq!("thumb-key-exists", snap.installed_thumb_key, true);
        expect_eq!("prev-key-exists", snap.installed_prev_key, true);
        expect_eq!("thumb-default", snap.thumb_default, Some(desc_thumb.clone()));
        expect_eq!("thumb-inproc", snap.thumb_inproc_default, dll.clone());
        expect_eq!("thumb-threading", snap.thumb_threading, Some("Both".to_string()));
        expect_eq!("thumb-disable-isolation", snap.thumb_disable_isolation, Some(0));
        expect_eq!("prev-default", snap.prev_default, Some(desc_prev.clone()));
        expect_eq!("prev-display-name", snap.prev_display_name, Some(desc_prev.clone()));
        expect_eq!("prev-appid", snap.prev_appid, Some(APPID_PREVHOST_64.to_string()));
        expect_eq!("prev-disable-isolation", snap.prev_disable_isolation, Some(0));
        expect_eq!("prev-disable-lowil", snap.prev_disable_lowil, Some(0));
        expect_eq!("prev-inproc", snap.prev_inproc_default, dll.clone());
        expect_eq!("prev-threading", snap.prev_threading, Some("Apartment".to_string()));
        expect_eq!("preview-allowlist-ours", snap.preview_allowlist_ours, Some(desc_prev.clone()));
        expect_eq!(
            "progid-thumb",
            snap.progid_thumb,
            Some(CLSID_THUMBNAIL_PROVIDER.to_string())
        );
        expect_eq!(
            "progid-prev",
            snap.progid_prev,
            Some(CLSID_PREVIEW_HANDLER.to_string())
        );
    } else {
        expect_eq!("thumb-key-gone", snap.installed_thumb_key, false);
        expect_eq!("prev-key-gone", snap.installed_prev_key, false);
        expect_eq!("thumb-default-gone", snap.thumb_default, None::<String>);
        expect_eq!("thumb-inproc-gone", snap.thumb_inproc_default, None::<String>);
        expect_eq!("thumb-threading-gone", snap.thumb_threading, None::<String>);
        expect_eq!("thumb-disable-isolation-gone", snap.thumb_disable_isolation, None::<u32>);
        expect_eq!("prev-default-gone", snap.prev_default, None::<String>);
        expect_eq!("prev-display-name-gone", snap.prev_display_name, None::<String>);
        expect_eq!("prev-appid-gone", snap.prev_appid, None::<String>);
        expect_eq!("prev-disable-isolation-gone", snap.prev_disable_isolation, None::<u32>);
        expect_eq!("prev-disable-lowil-gone", snap.prev_disable_lowil, None::<u32>);
        expect_eq!("prev-inproc-gone", snap.prev_inproc_default, None::<String>);
        expect_eq!("prev-threading-gone", snap.prev_threading, None::<String>);
        expect_eq!("preview-allowlist-ours-gone", snap.preview_allowlist_ours, None::<String>);
        expect_eq!("progid-thumb-gone", snap.progid_thumb, None::<String>);
        expect_eq!("progid-prev-gone", snap.progid_prev, None::<String>);
        expect_eq!("backup-key-gone", snap.backup_key_exists, false);
    }
    expect_eq!(
        "pdf-thumb-default",
        snap.pdf_thumb_default,
        model.active_thumb.clone()
    );
    expect_eq!(
        "pdf-prev-default",
        snap.pdf_prev_default,
        model.active_prev.clone()
    );
    expect_eq!("backup-thumb", snap.backup_thumb, model.backup_thumb.clone());
    expect_eq!("backup-prev", snap.backup_prev, model.backup_prev.clone());
    expect_eq!(
        "backup-key-exists",
        snap.backup_key_exists,
        model.backup_thumb.is_some() || model.backup_prev.is_some()
    );
    for (i, entry) in snap.preview_allowlist_foreign.iter().enumerate() {
        let expected = model.foreign_preview_handlers.get(FOREIGN_GUIDS[i]).cloned();
        expect_eq!(&format!("foreign-allowlist-{i}"), entry, &expected);
    }
    let extra_expected = model.extra_shellex_value.then(|| EXTRA_VALUE.to_string());
    expect_eq!("keep-extra-shellex", snap.extra_shellex, extra_expected);
    Ok(())
}

struct RegistryTest;

impl Test for RegistryTest {
    type State = RegModel;
    type Action = RegAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: REG_HOST.into(),
            description: Some(
                "Windows shell registration: installs, upgrades, foreign handler takeovers and safe unregistration"
                    .into(),
            ),
            max_steps: Some(16),
            bug: Some(REG_BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(REG_HOST, RegistryHost)
    }

    fn state(&self) -> RegModel {
        RegModel::initial()
    }

    fn choices(&self, w: &World<'_, RegModel>) -> Vec<Choice<RegAction>> {
        if w.state.steps >= 16 {
            return Vec::new();
        }
        let mut c = Vec::new();
        c.push(Choice::exact(RegAction::Install { version: 1 }).weight(4));
        c.push(Choice::exact(RegAction::Install { version: 2 }).weight(3));
        c.push(Choice::exact(RegAction::Install { version: 3 }).weight(2));
        c.push(Choice::exact(RegAction::Uninstall).weight(5));
        for which in 0..3u8 {
            c.push(Choice::exact(RegAction::SetForeignThumb { which, lowercase: false }).weight(2));
            c.push(Choice::exact(RegAction::SetForeignThumb { which, lowercase: true }).weight(1));
            c.push(Choice::exact(RegAction::SetForeignPreview { which, lowercase: false }).weight(3));
            c.push(Choice::exact(RegAction::SetForeignPreview { which, lowercase: true }).weight(2));
            c.push(Choice::exact(RegAction::AddForeignPreviewHandler { which }).weight(2));
        }
        c.push(Choice::exact(RegAction::ClearThumb { as_empty: false }).weight(1));
        c.push(Choice::exact(RegAction::ClearThumb { as_empty: true }).weight(1));
        c.push(Choice::exact(RegAction::ClearPreview { as_empty: false }).weight(2));
        c.push(Choice::exact(RegAction::ClearPreview { as_empty: true }).weight(2));
        c.push(Choice::exact(RegAction::AddExtraShellExValue).weight(2));
        c
    }

    fn act(&self, w: &mut World<'_, RegModel>, action: RegAction) -> Result<(), Failure> {
        w.state.steps = w.state.steps.wrapping_add(1);
        w.state.apply(&action);
        w.send(REG_HOST, action);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, RegModel>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        let _action: RegAction = sent.decode()?;
        let snap: RegSnap =
            serde_json::from_value(reply).map_err(|e| Failure::assert("registry-decode", e.to_string()))?;
        check_registry(&snap, &w.state)
    }

    fn check(&self, w: &World<'_, RegModel>) -> Result<(), Failure> {
        let live = w
            .snapshot(REG_HOST)
            .ok_or_else(|| Failure::assert("registry-snapshot", "missing snapshot"))?;
        let snap: RegSnap = serde_json::from_value(live.clone())
            .map_err(|e| Failure::assert("registry-decode", e.to_string()))?;
        check_registry(&snap, &w.state)
    }
}

struct RegistryHost;

impl Host for RegistryHost {
    type App = RegistryApp;
    type Action = RegAction;
    type Reply = RegSnap;
    type Snap = RegSnap;

    fn open(&self, ctx: &HostCtx) -> Result<RegistryApp, Failure> {
        let mut reg = MemoryRegistry::new();
        reg.set_string(PREVIEW_HANDLERS_KEY, FOREIGN_GUIDS[0], &foreign_desc(0))
            .map_err(|e| Failure::assert("seed-foreign-allowlist", e))?;
        reg.set_string(&pdf_shellex_key(IID_PREVIEW_HANDLER), "", FOREIGN_GUIDS[0])
            .map_err(|e| Failure::assert("seed-foreign-shellex", e))?;
        Ok(RegistryApp {
            reg,
            dll_path: dll_path(1),
            bug: ctx.bug.as_deref() == Some(REG_BUG),
        })
    }

    fn act(
        &self,
        app: &mut RegistryApp,
        action: RegAction,
        ctx: &HostCtx,
    ) -> Result<RegSnap, Failure> {
        let bug = app.bug || ctx.bug.as_deref() == Some(REG_BUG);
        match action {
            RegAction::Install { version } => {
                let dll = dll_path(version);
                let cfg = cfg_for(&dll);
                register_shell_handlers(&mut app.reg, &cfg)
                    .map_err(|e| Failure::assert("register", e))?;
                app.dll_path = dll;
            }
            RegAction::Uninstall => {
                let dll = app.dll_path.clone();
                let cfg = cfg_for(&dll);
                let errors = unregister_shell_handlers(&mut app.reg, &cfg);
                if !errors.is_empty() {
                    return Err(Failure::assert("unregister", errors.join("; ")));
                }
                if bug {
                    // Planted bug: a broken uninstaller removes the .pdf preview ShellEx default
                    // value unconditionally, clobbering a foreign handler or a restored backup.
                    app.reg
                        .remove_value(&pdf_shellex_key(IID_PREVIEW_HANDLER), "")
                        .map_err(|e| Failure::assert("bug-remove-presence", e))?;
                }
            }
            RegAction::SetForeignThumb { which, lowercase } => {
                let guid = foreign_guid(which, lowercase);
                app.reg
                    .set_string(&pdf_shellex_key(IID_THUMBNAIL_PROVIDER), "", &guid)
                    .map_err(|e| Failure::assert("set-foreign-thumb", e))?;
            }
            RegAction::SetForeignPreview { which, lowercase } => {
                let guid = foreign_guid(which, lowercase);
                app.reg
                    .set_string(&pdf_shellex_key(IID_PREVIEW_HANDLER), "", &guid)
                    .map_err(|e| Failure::assert("set-foreign-preview", e))?;
            }
            RegAction::ClearThumb { as_empty } => {
                let key = pdf_shellex_key(IID_THUMBNAIL_PROVIDER);
                if as_empty {
                    app.reg
                        .set_string(&key, "", "")
                        .map_err(|e| Failure::assert("clear-thumb-empty", e))?;
                } else {
                    app.reg
                        .remove_value(&key, "")
                        .map_err(|e| Failure::assert("clear-thumb", e))?;
                }
            }
            RegAction::ClearPreview { as_empty } => {
                let key = pdf_shellex_key(IID_PREVIEW_HANDLER);
                if as_empty {
                    app.reg
                        .set_string(&key, "", "")
                        .map_err(|e| Failure::assert("clear-preview-empty", e))?;
                } else {
                    app.reg
                        .remove_value(&key, "")
                        .map_err(|e| Failure::assert("clear-preview", e))?;
                }
            }
            RegAction::AddForeignPreviewHandler { which } => {
                let idx = (which as usize) % FOREIGN_GUIDS.len();
                app.reg
                    .set_string(PREVIEW_HANDLERS_KEY, FOREIGN_GUIDS[idx], &foreign_desc(which))
                    .map_err(|e| Failure::assert("add-foreign-allowlist", e))?;
            }
            RegAction::AddExtraShellExValue => {
                app.reg
                    .set_string(
                        &pdf_shellex_key(IID_THUMBNAIL_PROVIDER),
                        EXTRA_VALUE_NAME,
                        EXTRA_VALUE,
                    )
                    .map_err(|e| Failure::assert("add-extra-value", e))?;
            }
        }
        Ok(registry_snap(app))
    }

    fn observe(&self, app: &RegistryApp, _ctx: &HostCtx) -> Option<RegSnap> {
        Some(registry_snap(app))
    }
}

// ---------------------------------------------------------------------------------------------
// Render test
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum PdfKind {
    Portrait,
    Landscape,
    Rotated90,
    Rotated180,
    Rotated270,
    Cropped,
    ThreePage,
    ZeroPage,
    Encrypted,
    Empty,
    Corrupt,
    Garbage,
    Extreme,
}

const ALL_KINDS: [PdfKind; 13] = [
    PdfKind::Portrait,
    PdfKind::Landscape,
    PdfKind::Rotated90,
    PdfKind::Rotated180,
    PdfKind::Rotated270,
    PdfKind::Cropped,
    PdfKind::ThreePage,
    PdfKind::ZeroPage,
    PdfKind::Encrypted,
    PdfKind::Empty,
    PdfKind::Corrupt,
    PdfKind::Garbage,
    PdfKind::Extreme,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum HintMode {
    None,
    Exact,
    Oversized,
    LyingLargeWithinLimit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum NavOp {
    Next,
    Prev,
    First,
    Last,
    Goto(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
enum ZoomOp {
    In,
    Out,
    FitPage,
    FitWidth,
    Factor(i32),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum Action {
    ReadStream {
        kind: PdfKind,
        max_bytes: usize,
        hint_mode: HintMode,
        cancel_before: bool,
        chunk_cap: usize,
    },
    Thumbnail {
        kind: PdfKind,
        cx: u32,
        cancel_before: bool,
    },
    LoadPreview {
        kind: PdfKind,
        cancel_before: bool,
    },
    UnloadPreview,
    Resize {
        w: u32,
        h: u32,
    },
    SetDpi {
        dpi: u32,
    },
    Navigate {
        op: NavOp,
    },
    Zoom {
        op: ZoomOp,
    },
    Scroll {
        dx: i32,
        dy: i32,
    },
    Wheel {
        delta: i32,
        ctrl: bool,
    },
    RenderPreview {
        cancel_before: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum ErrorTag {
    Empty,
    TooLarge(usize),
    OutOfMemory,
    Io,
    InvalidPdf,
    Encrypted,
    NoPages,
    InvalidArgument,
    Cancelled,
    TimedOut,
    Render,
    NotInitialized,
    AlreadyInitialized,
    Panicked,
}

fn error_tag(e: ShellError) -> ErrorTag {
    match e {
        ShellError::Empty => ErrorTag::Empty,
        ShellError::TooLarge { limit } => ErrorTag::TooLarge(limit),
        ShellError::OutOfMemory => ErrorTag::OutOfMemory,
        ShellError::Io(_) => ErrorTag::Io,
        ShellError::InvalidPdf(_) => ErrorTag::InvalidPdf,
        ShellError::Encrypted => ErrorTag::Encrypted,
        ShellError::NoPages => ErrorTag::NoPages,
        ShellError::InvalidArgument(_) => ErrorTag::InvalidArgument,
        ShellError::Cancelled => ErrorTag::Cancelled,
        ShellError::TimedOut => ErrorTag::TimedOut,
        ShellError::Render(_) => ErrorTag::Render,
        ShellError::NotInitialized => ErrorTag::NotInitialized,
        ShellError::AlreadyInitialized => ErrorTag::AlreadyInitialized,
        ShellError::Panicked => ErrorTag::Panicked,
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ReadReply {
    result: Result<Vec<u8>, ErrorTag>,
    calls: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct BitmapSnap {
    width: u32,
    height: u32,
    stride: usize,
    data_len: usize,
    dib_bi_height: i32,
    opaque: bool,
    channels_le_alpha: bool,
    top_center: [u8; 4],
    bottom_center: [u8; 4],
    left_center: [u8; 4],
    right_center: [u8; 4],
    center: [u8; 4],
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ThumbReply {
    outcome: Result<BitmapSnap, ErrorTag>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct RenderReply {
    cached_before: bool,
    same_key: bool,
    same_arc: bool,
    outcome: Result<BitmapSnap, ErrorTag>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum StatusSnap {
    Empty,
    Ready,
    Error(ErrorTag),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
enum ZoomSnap {
    FitPage,
    FitWidth,
    Factor(f64),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct LayoutSnap {
    toolbar_height: u32,
    content_w: u32,
    content_h: u32,
    render_w: u32,
    render_h: u32,
    dest_x: i32,
    dest_y: i32,
    max_scroll_x: i32,
    max_scroll_y: i32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ButtonSnap {
    button: u8,
    rect: [i32; 4],
    center_hit: Option<u8>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PreviewSnap {
    status: StatusSnap,
    error_message: Option<String>,
    page: usize,
    page_count: usize,
    viewport: (u32, u32),
    dpi: u32,
    zoom_mode: ZoomSnap,
    effective_zoom: f64,
    scroll: (i32, i32),
    layout: Option<LayoutSnap>,
    cached: bool,
    toolbar: Vec<ButtonSnap>,
    label: Option<[i32; 4]>,
    page_label: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Reply {
    read: Option<ReadReply>,
    thumb: Option<ThumbReply>,
    load: Option<Result<usize, ErrorTag>>,
    render: Option<RenderReply>,
    preview: PreviewSnap,
}

type Snap = PreviewSnap;

// ---- Synthetic PDFs --------------------------------------------------------------------------

fn build_pdf(objs: &[String]) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::with_capacity(objs.len());
    for (i, body) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for off in offsets {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objs.len() + 1
        )
        .as_bytes(),
    );
    out
}

/// Single page with top half top_rgb and bottom half bot_rgb (PDF y up; visual top is red).
fn two_tone_pdf(
    w: u32,
    h: u32,
    extra_page_dict: &str,
    top_rgb: (f32, f32, f32),
    bot_rgb: (f32, f32, f32),
) -> Vec<u8> {
    let half = h / 2;
    let stream = format!(
        "{} {} {} rg 0 0 {w} {half} re f\n{} {} {} rg 0 {half} {w} {} re f\n",
        bot_rgb.0, bot_rgb.1, bot_rgb.2, top_rgb.0, top_rgb.1, top_rgb.2, h - half
    );
    build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] {extra_page_dict} /Contents 4 0 R >>"
        ),
        format!("<< /Length {} >>\nstream\n{stream}endstream", stream.len()),
    ])
}

fn multi_page_pdf(pages: &[(u32, u32, (f32, f32, f32))]) -> Vec<u8> {
    let mut objs = vec!["<< /Type /Catalog /Pages 2 0 R >>".to_string(), String::new()];
    let mut kids = Vec::new();
    for &(w, h, (r, g, b)) in pages {
        let page_id = objs.len() + 1;
        let content_id = page_id + 1;
        kids.push(format!("{page_id} 0 R"));
        let stream = format!("{r} {g} {b} rg 0 0 {w} {h} re f\n");
        objs.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Contents {content_id} 0 R >>"
        ));
        objs.push(format!("<< /Length {} >>\nstream\n{stream}endstream", stream.len()));
    }
    objs[1] = format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), kids.len());
    build_pdf(&objs)
}

fn cropped_pdf() -> Vec<u8> {
    // MediaBox 600x600, CropBox [50 60 450 360] -> visible 400x300 landscape page. The crop
    // shows red on top and blue on bottom.
    let stream = "1 0 0 rg 50 210 400 150 re f\n0 0 1 rg 50 60 400 150 re f\n";
    build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 600] /CropBox [50 60 450 360] /Contents 4 0 R >>".into(),
        format!("<< /Length {} >>\nstream\n{stream}endstream", stream.len()),
    ])
}

fn encrypted_pdf() -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] >>",
        "<< /Filter /Standard /V 1 /R 2 /O <000102030405060708090A0B0C0D0E0F101112131415161718191A1B1C1D1E1F> /U <FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF> /P -4 >>",
    ];
    let mut offsets = Vec::new();
    for (i, body) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(b"xref\n0 5\n0000000000 65535 f \n");
    for off in offsets {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size 5 /Root 1 0 R /Encrypt 4 0 R /ID [<0102030405060708090A0B0C0D0E0F10> <0102030405060708090A0B0C0D0E0F10>] >>\nstartxref\n{xref}\n%%EOF\n"
        )
        .as_bytes(),
    );
    out
}

fn build_kind(kind: PdfKind) -> Vec<u8> {
    match kind {
        PdfKind::Portrait => two_tone_pdf(200, 400, "", (1.0, 0.0, 0.0), (0.0, 0.0, 1.0)),
        PdfKind::Landscape => two_tone_pdf(400, 200, "", (0.0, 1.0, 0.0), (1.0, 0.0, 0.0)),
        PdfKind::Rotated90 => {
            two_tone_pdf(200, 400, "/Rotate 90", (1.0, 0.0, 0.0), (0.0, 0.0, 1.0))
        }
        PdfKind::Rotated180 => {
            two_tone_pdf(200, 400, "/Rotate 180", (1.0, 0.0, 0.0), (0.0, 0.0, 1.0))
        }
        PdfKind::Rotated270 => {
            two_tone_pdf(200, 400, "/Rotate 270", (1.0, 0.0, 0.0), (0.0, 0.0, 1.0))
        }
        PdfKind::Cropped => cropped_pdf(),
        PdfKind::ThreePage => multi_page_pdf(&[
            (200, 300, (1.0, 0.0, 0.0)),
            (300, 200, (0.0, 1.0, 0.0)),
            (200, 200, (0.0, 0.0, 1.0)),
        ]),
        PdfKind::ZeroPage => build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            "<< /Type /Pages /Kids [] /Count 0 >>".into(),
        ]),
        PdfKind::Encrypted => encrypted_pdf(),
        PdfKind::Empty => Vec::new(),
        PdfKind::Corrupt => b"%PDF-1.7\ntruncated".to_vec(),
        PdfKind::Garbage => b"not a pdf at all".to_vec(),
        PdfKind::Extreme => two_tone_pdf(2000, 2, "", (1.0, 0.0, 0.0), (0.0, 0.0, 1.0)),
    }
}

fn pdfs() -> &'static Vec<Vec<u8>> {
    static PDFS: OnceLock<Vec<Vec<u8>>> = OnceLock::new();
    PDFS.get_or_init(|| ALL_KINDS.iter().map(|&k| build_kind(k)).collect())
}

fn pdf(kind: PdfKind) -> &'static [u8] {
    let idx = ALL_KINDS.iter().position(|&k| k == kind).unwrap();
    &pdfs()[idx]
}

fn pdf_len(kind: PdfKind) -> usize {
    pdf(kind).len()
}

// ---- Bitmap and preview observation ----------------------------------------------------------

fn swap_red_blue(bmp: &BgraBitmap) -> BgraBitmap {
    let mut data = bmp.data.clone();
    for px in data.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    BgraBitmap {
        width: bmp.width,
        height: bmp.height,
        stride: bmp.stride,
        data,
        alpha: bmp.alpha,
        truncated: bmp.truncated,
    }
}

fn bitmap_snap(bmp: &BgraBitmap, bug: bool) -> BitmapSnap {
    if bug {
        let swapped = swap_red_blue(bmp);
        return bitmap_snap_inner(&swapped);
    }
    bitmap_snap_inner(bmp)
}

fn bitmap_snap_inner(bmp: &BgraBitmap) -> BitmapSnap {
    let (w, h) = (bmp.width, bmp.height);
    let px = |x: u32, y: u32| bmp.pixel(x, y).unwrap_or([0; 4]);
    let channels_le_alpha = bmp
        .data
        .chunks_exact(4)
        .all(|p| p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3]);
    let x25 = if w > 1 { (w / 4).min(w - 1) } else { 0 };
    let x75 = if w > 1 { ((3 * w) / 4).min(w - 1) } else { 0 };
    let y25 = if h > 1 { (h / 4).min(h - 1) } else { 0 };
    let y75 = if h > 1 { ((3 * h) / 4).min(h - 1) } else { 0 };
    BitmapSnap {
        width: w,
        height: h,
        stride: bmp.stride,
        data_len: bmp.data.len(),
        dib_bi_height: bmp.dib_bi_height(),
        opaque: bmp.alpha == AlphaKind::Opaque,
        channels_le_alpha,
        top_center: px(w / 2, y25),
        bottom_center: px(w / 2, y75),
        left_center: px(x25, h / 2),
        right_center: px(x75, h / 2),
        center: px(w / 2, h / 2),
    }
}

fn button_code(b: ToolbarButton) -> u8 {
    match b {
        ToolbarButton::PrevPage => 0,
        ToolbarButton::NextPage => 1,
        ToolbarButton::ZoomOut => 2,
        ToolbarButton::ZoomIn => 3,
        ToolbarButton::FitPage => 4,
    }
}

fn preview_snap(session: &PreviewSession) -> PreviewSnap {
    let status = match session.status() {
        PreviewStatus::Empty => StatusSnap::Empty,
        PreviewStatus::Ready => StatusSnap::Ready,
        PreviewStatus::Error(e) => StatusSnap::Error(error_tag(e.clone())),
    };
    let zoom_mode = match session.zoom_mode() {
        ZoomMode::FitPage => ZoomSnap::FitPage,
        ZoomMode::FitWidth => ZoomSnap::FitWidth,
        ZoomMode::Factor(f) => ZoomSnap::Factor(f),
    };
    let layout = session.layout().map(|l| LayoutSnap {
        toolbar_height: l.toolbar_height,
        content_w: l.content_w,
        content_h: l.content_h,
        render_w: l.render_w,
        render_h: l.render_h,
        dest_x: l.dest_x,
        dest_y: l.dest_y,
        max_scroll_x: l.max_scroll_x,
        max_scroll_y: l.max_scroll_y,
    });
    let cached = session.cached_bitmap().is_some();
    let (buttons, label) = session.toolbar_buttons();
    let toolbar = buttons
        .into_iter()
        .map(|(b, r)| {
            let cx = (r.left + r.right) / 2;
            let cy = (r.top + r.bottom) / 2;
            let hit = session.toolbar_hit_test(cx, cy).map(button_code);
            ButtonSnap {
                button: button_code(b),
                rect: [r.left, r.top, r.right, r.bottom],
                center_hit: hit,
            }
        })
        .collect();
    let label = label.map(|l| [l.left, l.top, l.right, l.bottom]);
    PreviewSnap {
        status,
        error_message: session.error_message().map(str::to_string),
        page: session.page(),
        page_count: session.page_count(),
        viewport: session.viewport(),
        dpi: session.dpi(),
        zoom_mode,
        effective_zoom: session.effective_zoom(),
        scroll: session.scroll(),
        layout,
        cached,
        toolbar,
        label,
        page_label: session.page_label(),
    }
}

struct RenderApp {
    session: PreviewSession,
    bug: bool,
    last_render: Option<(usize, u32, u32, Arc<BgraBitmap>)>,
}

const RENDER_MAX_SIDE: u32 = 256;
const RENDER_MAX_PIXELS: u64 = 256 * 256;
const INITIAL_VIEWPORT: (u32, u32) = (320, 320);
const INITIAL_DPI: u32 = 96;
const FRAME_TIMEOUT: Duration = Duration::from_secs(2);

fn render_opts() -> PreviewOptions {
    PreviewOptions {
        max_side: RENDER_MAX_SIDE,
        max_pixels: RENDER_MAX_PIXELS,
        timeout: FRAME_TIMEOUT,
    }
}

fn thumb_opts() -> ThumbnailOptions {
    ThumbnailOptions {
        max_side: RENDER_MAX_SIDE,
        max_pixels: RENDER_MAX_PIXELS,
        timeout: FRAME_TIMEOUT,
    }
}

// ---- Model and checks ------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize)]
enum ZoomExpect {
    FitPage,
    FitWidth,
    Factor(f64),
    AnyFactor,
}

#[derive(Clone, Debug, Serialize)]
struct RenderModel {
    steps: u32,
    status: StatusSnap,
    loaded_kind: Option<PdfKind>,
    page_count: usize,
    page: usize,
    viewport: (u32, u32),
    dpi: u32,
    zoom_expect: ZoomExpect,
    prev_scroll: (i32, i32),
    prev_has_layout: bool,
}

impl RenderModel {
    fn initial() -> Self {
        Self {
            steps: 0,
            status: StatusSnap::Empty,
            loaded_kind: None,
            page_count: 0,
            page: 0,
            viewport: INITIAL_VIEWPORT,
            dpi: INITIAL_DPI,
            zoom_expect: ZoomExpect::FitPage,
            prev_scroll: (0, 0),
            prev_has_layout: false,
        }
    }
}

fn kind_pages(kind: PdfKind) -> Option<usize> {
    match kind {
        PdfKind::ThreePage => Some(3),
        PdfKind::Portrait
        | PdfKind::Landscape
        | PdfKind::Rotated90
        | PdfKind::Rotated180
        | PdfKind::Rotated270
        | PdfKind::Cropped
        | PdfKind::Extreme => Some(1),
        PdfKind::ZeroPage
        | PdfKind::Encrypted
        | PdfKind::Empty
        | PdfKind::Corrupt
        | PdfKind::Garbage => None,
    }
}

fn kind_error(kind: PdfKind) -> Option<ErrorTag> {
    match kind {
        PdfKind::ZeroPage | PdfKind::Corrupt | PdfKind::Garbage => Some(ErrorTag::InvalidPdf),
        PdfKind::Encrypted => Some(ErrorTag::Encrypted),
        PdfKind::Empty => Some(ErrorTag::Empty),
        _ => None,
    }
}

fn require(cond: bool, name: impl Into<String>, msg: impl Into<String>) -> Result<(), Failure> {
    if cond { Ok(()) } else { Err(Failure::assert(name, msg)) }
}

fn check_bitmap_shape(
    tag: &str,
    bm: &BitmapSnap,
    max_side: u32,
    max_pixels: u64,
) -> Result<(), Failure> {
    require(
        bm.width >= 1 && bm.height >= 1,
        format!("{tag}-nonzero"),
        format!("{}x{}", bm.width, bm.height),
    )?;
    require(
        bm.width <= max_side && bm.height <= max_side,
        format!("{tag}-max-side"),
        format!("{}x{} > {max_side}", bm.width, bm.height),
    )?;
    require(
        u64::from(bm.width) * u64::from(bm.height) <= max_pixels,
        format!("{tag}-max-pixels"),
        format!("{}x{} > {max_pixels}", bm.width, bm.height),
    )?;
    expect_eq!(&format!("{tag}-stride"), bm.stride, bm.width as usize * 4);
    expect_eq!(
        &format!("{tag}-data-len"),
        bm.data_len,
        bm.stride * bm.height as usize
    );
    expect_eq!(&format!("{tag}-bi-height"), bm.dib_bi_height, -(bm.height as i32));
    expect_eq!(&format!("{tag}-opaque"), bm.opaque, true);
    expect_eq!(&format!("{tag}-channels-le-alpha"), bm.channels_le_alpha, true);
    for (name, px) in [
        ("top", bm.top_center),
        ("bottom", bm.bottom_center),
        ("left", bm.left_center),
        ("right", bm.right_center),
        ("center", bm.center),
    ] {
        expect_eq!(&format!("{tag}-{name}-alpha"), px[3], 255);
    }
    Ok(())
}

fn check_rgb(tag: &str, px: [u8; 4], rgb: (u8, u8, u8)) -> Result<(), Failure> {
    let (r, g, _b) = rgb;
    let ok = if r > 0 {
        px[2] > 200 && px[0] < 30 && px[1] < 30
    } else if g > 0 {
        px[1] > 200 && px[0] < 30 && px[2] < 30
    } else {
        px[0] > 200 && px[1] < 30 && px[2] < 30
    };
    require(
        ok && px[3] == 255,
        tag,
        format!("pixel BGRA {px:?}, expected RGB {rgb:?} (bytes [B,G,R,A])"),
    )
}

fn check_thumb_semantics(
    kind: PdfKind,
    cx: u32,
    bm: &BitmapSnap,
    tag: &str,
) -> Result<(), Failure> {
    if cx < 32 {
        return Ok(());
    }
    match kind {
        PdfKind::Portrait => {
            require(bm.height > bm.width, format!("{tag}-portrait-aspect"), format!("{}x{}", bm.width, bm.height))?;
            check_rgb(&format!("{tag}-top-red"), bm.top_center, (255, 0, 0))?;
            check_rgb(&format!("{tag}-bottom-blue"), bm.bottom_center, (0, 0, 255))?;
        }
        PdfKind::Landscape => {
            require(bm.width > bm.height, format!("{tag}-landscape-aspect"), format!("{}x{}", bm.width, bm.height))?;
            check_rgb(&format!("{tag}-top-green"), bm.top_center, (0, 255, 0))?;
            check_rgb(&format!("{tag}-bottom-red"), bm.bottom_center, (255, 0, 0))?;
        }
        PdfKind::Rotated90 => {
            require(bm.width > bm.height, format!("{tag}-rot90-aspect"), format!("{}x{}", bm.width, bm.height))?;
            check_rgb(&format!("{tag}-left-blue"), bm.left_center, (0, 0, 255))?;
            check_rgb(&format!("{tag}-right-red"), bm.right_center, (255, 0, 0))?;
        }
        PdfKind::Rotated180 => {
            require(bm.height > bm.width, format!("{tag}-rot180-aspect"), format!("{}x{}", bm.width, bm.height))?;
            check_rgb(&format!("{tag}-top-blue"), bm.top_center, (0, 0, 255))?;
            check_rgb(&format!("{tag}-bottom-red"), bm.bottom_center, (255, 0, 0))?;
        }
        PdfKind::Rotated270 => {
            require(bm.width > bm.height, format!("{tag}-rot270-aspect"), format!("{}x{}", bm.width, bm.height))?;
            check_rgb(&format!("{tag}-left-red"), bm.left_center, (255, 0, 0))?;
            check_rgb(&format!("{tag}-right-blue"), bm.right_center, (0, 0, 255))?;
        }
        PdfKind::Cropped => {
            require(bm.width > bm.height, format!("{tag}-crop-aspect"), format!("{}x{}", bm.width, bm.height))?;
            check_rgb(&format!("{tag}-crop-top-red"), bm.top_center, (255, 0, 0))?;
            check_rgb(&format!("{tag}-crop-bottom-blue"), bm.bottom_center, (0, 0, 255))?;
        }
        PdfKind::ThreePage => {
            require(bm.height > bm.width, format!("{tag}-three-aspect"), format!("{}x{}", bm.width, bm.height))?;
            check_rgb(&format!("{tag}-three-red"), bm.center, (255, 0, 0))?;
        }
        PdfKind::Extreme => {
            require(bm.width > bm.height, format!("{tag}-extreme-aspect"), format!("{}x{}", bm.width, bm.height))?;
        }
        _ => {}
    }
    Ok(())
}

fn check_preview_color(
    kind: PdfKind,
    page: usize,
    bm: &BitmapSnap,
    tag: &str,
) -> Result<(), Failure> {
    // Very small renders collapse the sampled quarters onto a single pixel; solid pages still
    // carry their fill, but two-tone orientation needs enough pixels to sample each half.
    if bm.width < 4 || bm.height < 4 {
        return Ok(());
    }
    match kind {
        PdfKind::Portrait => {
            check_rgb(&format!("{tag}-portrait-top-red"), bm.top_center, (255, 0, 0))?;
            check_rgb(&format!("{tag}-portrait-bottom-blue"), bm.bottom_center, (0, 0, 255))?;
        }
        PdfKind::Landscape => {
            check_rgb(&format!("{tag}-landscape-top-green"), bm.top_center, (0, 255, 0))?;
            check_rgb(&format!("{tag}-landscape-bottom-red"), bm.bottom_center, (255, 0, 0))?;
        }
        PdfKind::Rotated90 => {
            check_rgb(&format!("{tag}-rot90-left-blue"), bm.left_center, (0, 0, 255))?;
            check_rgb(&format!("{tag}-rot90-right-red"), bm.right_center, (255, 0, 0))?;
        }
        PdfKind::Rotated180 => {
            check_rgb(&format!("{tag}-rot180-top-blue"), bm.top_center, (0, 0, 255))?;
            check_rgb(&format!("{tag}-rot180-bottom-red"), bm.bottom_center, (255, 0, 0))?;
        }
        PdfKind::Rotated270 => {
            check_rgb(&format!("{tag}-rot270-left-red"), bm.left_center, (255, 0, 0))?;
            check_rgb(&format!("{tag}-rot270-right-blue"), bm.right_center, (0, 0, 255))?;
        }
        PdfKind::Cropped => {
            check_rgb(&format!("{tag}-crop-top-red"), bm.top_center, (255, 0, 0))?;
            check_rgb(&format!("{tag}-crop-bottom-blue"), bm.bottom_center, (0, 0, 255))?;
        }
        PdfKind::ThreePage => {
            let expected = match page {
                0 => (255, 0, 0),
                1 => (0, 255, 0),
                2 => (0, 0, 255),
                _ => return Err(Failure::assert(format!("{tag}-page"), format!("unexpected page {page}"))),
            };
            check_rgb(&format!("{tag}-three-page-{page}"), bm.center, expected)?;
        }
        PdfKind::Extreme => {}
        _ => {}
    }
    Ok(())
}

fn check_preview_common(tag: &str, p: &PreviewSnap, model: &RenderModel) -> Result<(), Failure> {
    expect_eq!(&format!("{tag}-status"), p.status, model.status);
    expect_eq!(&format!("{tag}-page-count"), p.page_count, model.page_count);
    if p.page_count > 0 {
        require(
            p.page < p.page_count,
            format!("{tag}-page-in-range"),
            format!("page {} count {}", p.page, p.page_count),
        )?;
        require(
            p.page_label.starts_with(&format!("{} / {}  (", p.page + 1, p.page_count)),
            format!("{tag}-page-label"),
            p.page_label.clone(),
        )?;
    } else {
        expect_eq!(&format!("{tag}-page-zero"), p.page, 0);
        expect_eq!(&format!("{tag}-label-empty"), p.page_label, String::new());
    }
    expect_eq!(&format!("{tag}-viewport"), p.viewport, model.viewport);
    expect_eq!(&format!("{tag}-dpi"), p.dpi, model.dpi);
    require(
        p.dpi >= MIN_DPI && p.dpi <= MAX_DPI,
        format!("{tag}-dpi-range"),
        p.dpi.to_string(),
    )?;
    require(
        p.effective_zoom.is_finite()
            && p.effective_zoom >= MIN_ZOOM
            && p.effective_zoom <= MAX_ZOOM,
        format!("{tag}-zoom-range"),
        format!("{:?}", p.effective_zoom),
    )?;
    match &model.zoom_expect {
        ZoomExpect::FitPage => expect_eq!(&format!("{tag}-zoom-mode"), p.zoom_mode, ZoomSnap::FitPage),
        ZoomExpect::FitWidth => expect_eq!(&format!("{tag}-zoom-mode"), p.zoom_mode, ZoomSnap::FitWidth),
        ZoomExpect::Factor(f) => match &p.zoom_mode {
            ZoomSnap::Factor(actual) => {
                require(
                    (actual - f).abs() < 1e-9,
                    format!("{tag}-zoom-factor"),
                    format!("{actual} != {f}"),
                )?;
            }
            other => {
                return Err(Failure::assert(
                    format!("{tag}-zoom-factor-mode"),
                    format!("{other:?} != Factor({f})"),
                ));
            }
        },
        ZoomExpect::AnyFactor => match &p.zoom_mode {
            ZoomSnap::Factor(f) => {
                require(
                    f.is_finite() && *f >= MIN_ZOOM && *f <= MAX_ZOOM,
                    format!("{tag}-zoom-factor-bounds"),
                    format!("{f}"),
                )?;
            }
            other => {
                return Err(Failure::assert(
                    format!("{tag}-zoom-any-factor"),
                    format!("{other:?}"),
                ));
            }
        },
    }
    let has_error = matches!(p.status, StatusSnap::Error(_));
    expect_eq!(
        &format!("{tag}-error-message"),
        p.error_message.is_some(),
        has_error
    );
    match &p.layout {
        Some(l) => {
            require(
                l.content_w > 0 && l.content_h > 0,
                format!("{tag}-content-nonzero"),
                format!("{}x{}", l.content_w, l.content_h),
            )?;
            require(
                l.render_w >= 1 && l.render_h >= 1,
                format!("{tag}-render-nonzero"),
                format!("{}x{}", l.render_w, l.render_h),
            )?;
            require(
                l.render_w <= RENDER_MAX_SIDE && l.render_h <= RENDER_MAX_SIDE,
                format!("{tag}-render-max-side"),
                format!("{}x{}", l.render_w, l.render_h),
            )?;
            require(
                u64::from(l.render_w) * u64::from(l.render_h) <= RENDER_MAX_PIXELS,
                format!("{tag}-render-max-pixels"),
                format!("{}x{}", l.render_w, l.render_h),
            )?;
            require(
                p.scroll.0 >= 0 && p.scroll.0 <= l.max_scroll_x,
                format!("{tag}-scroll-x"),
                format!("scroll {:?} max_x {}", p.scroll, l.max_scroll_x),
            )?;
            require(
                p.scroll.1 >= 0 && p.scroll.1 <= l.max_scroll_y,
                format!("{tag}-scroll-y"),
                format!("scroll {:?} max_y {}", p.scroll, l.max_scroll_y),
            )?;
        }
        None => expect_eq!(&format!("{tag}-scroll-zero"), p.scroll, (0, 0)),
    }
    if p.cached {
        require(
            p.layout.is_some(),
            format!("{tag}-cached-needs-layout"),
            "cached bitmap without layout",
        )?;
    }
    if p.page_count == 0 {
        expect_eq!(&format!("{tag}-no-buttons-empty"), p.toolbar.len(), 0);
    }
    for (i, b) in p.toolbar.iter().enumerate() {
        let [l, t, r, bot] = b.rect;
        require(
            l < r && t < bot,
            format!("{tag}-button-rect"),
            format!("{:?}", b.rect),
        )?;
        expect_eq!(
            &format!("{tag}-button-hit"),
            b.center_hit,
            Some(b.button)
        );
        for other in &p.toolbar[i + 1..] {
            let [l2, t2, r2, b2] = other.rect;
            let separated = r <= l2 || r2 <= l || bot <= t2 || b2 <= t;
            require(
                separated,
                format!("{tag}-button-overlap"),
                format!("{:?} overlaps {:?}", b.rect, other.rect),
            )?;
        }
    }
    Ok(())
}

struct RenderTest;

impl Test for RenderTest {
    type State = RenderModel;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: RENDER_HOST.into(),
            description: Some(
                "Shell thumbnail/preview engine: bounded streams, BGRA32 thumbnails, preview navigation, zoom, DPI, scrolling and render cache"
                    .into(),
            ),
            max_steps: Some(14),
            bug: Some(RENDER_BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(RENDER_HOST, RenderHost)
    }

    fn state(&self) -> RenderModel {
        RenderModel::initial()
    }

    fn choices(&self, w: &World<'_, RenderModel>) -> Vec<Choice<Action>> {
        if w.state.steps >= 14 {
            return Vec::new();
        }
        let mut c = Vec::new();
        // Bounded stream reads across every PDF kind and boundary/hint mode.
        for kind in ALL_KINDS {
            let len = pdf_len(kind);
            c.push(
                Choice::exact(Action::ReadStream {
                    kind,
                    max_bytes: len,
                    hint_mode: HintMode::Exact,
                    cancel_before: false,
                    chunk_cap: 3,
                })
                .weight(1),
            );
            c.push(
                Choice::exact(Action::ReadStream {
                    kind,
                    max_bytes: len.saturating_sub(1),
                    hint_mode: HintMode::None,
                    cancel_before: false,
                    chunk_cap: 2,
                })
                .weight(1),
            );
            c.push(
                Choice::exact(Action::ReadStream {
                    kind,
                    max_bytes: len.saturating_add(1),
                    hint_mode: HintMode::Oversized,
                    cancel_before: false,
                    chunk_cap: 1,
                })
                .weight(1),
            );
            c.push(
                Choice::exact(Action::ReadStream {
                    kind,
                    max_bytes: len.max(1).saturating_mul(2),
                    hint_mode: HintMode::LyingLargeWithinLimit,
                    cancel_before: false,
                    chunk_cap: 5,
                })
                .weight(1),
            );
        }
        c.push(
            Choice::exact(Action::ReadStream {
                kind: PdfKind::Portrait,
                max_bytes: 4096,
                hint_mode: HintMode::None,
                cancel_before: true,
                chunk_cap: 1,
            })
            .weight(2),
        );
        c.push(
            Choice::exact(Action::ReadStream {
                kind: PdfKind::ThreePage,
                max_bytes: 0,
                hint_mode: HintMode::None,
                cancel_before: false,
                chunk_cap: 1,
            })
            .weight(2),
        );
        c.push(
            Choice::exact(Action::ReadStream {
                kind: PdfKind::Empty,
                max_bytes: 16,
                hint_mode: HintMode::Exact,
                cancel_before: true,
                chunk_cap: 1,
            })
            .weight(1),
        );
        // Thumbnails: colored pages at several sizes, orientation/color checks, cancellation and
        // every invalid document kind.
        let colored = [
            PdfKind::Portrait,
            PdfKind::Landscape,
            PdfKind::Rotated90,
            PdfKind::Rotated180,
            PdfKind::Rotated270,
            PdfKind::Cropped,
            PdfKind::ThreePage,
        ];
        for kind in colored {
            c.push(
                Choice::exact(Action::Thumbnail { kind, cx: 64, cancel_before: false }).weight(5),
            );
            c.push(
                Choice::exact(Action::Thumbnail { kind, cx: 32, cancel_before: false }).weight(3),
            );
            c.push(
                Choice::exact(Action::Thumbnail { kind, cx: 256, cancel_before: false }).weight(2),
            );
        }
        c.push(
            Choice::exact(Action::Thumbnail { kind: PdfKind::Portrait, cx: 16, cancel_before: false })
                .weight(1),
        );
        c.push(
            Choice::exact(Action::Thumbnail { kind: PdfKind::Portrait, cx: 1, cancel_before: false })
                .weight(1),
        );
        c.push(
            Choice::exact(Action::Thumbnail { kind: PdfKind::Portrait, cx: 5000, cancel_before: false })
                .weight(1),
        );
        c.push(
            Choice::exact(Action::Thumbnail { kind: PdfKind::Landscape, cx: 5000, cancel_before: false })
                .weight(1),
        );
        c.push(
            Choice::exact(Action::Thumbnail { kind: PdfKind::Portrait, cx: 0, cancel_before: false })
                .weight(3),
        );
        c.push(
            Choice::exact(Action::Thumbnail { kind: PdfKind::Empty, cx: 64, cancel_before: false })
                .weight(2),
        );
        c.push(
            Choice::exact(Action::Thumbnail { kind: PdfKind::Empty, cx: 0, cancel_before: false })
                .weight(1),
        );
        for kind in [PdfKind::Extreme, PdfKind::ZeroPage, PdfKind::Encrypted, PdfKind::Corrupt, PdfKind::Garbage] {
            c.push(
                Choice::exact(Action::Thumbnail { kind, cx: 64, cancel_before: false }).weight(2),
            );
        }
        c.push(
            Choice::exact(Action::Thumbnail { kind: PdfKind::Portrait, cx: 64, cancel_before: true })
                .weight(2),
        );
        c.push(
            Choice::exact(Action::Thumbnail { kind: PdfKind::Encrypted, cx: 64, cancel_before: true })
                .weight(1),
        );
        // Preview lifecycle.
        for kind in ALL_KINDS {
            c.push(
                Choice::exact(Action::LoadPreview { kind, cancel_before: false }).weight(2),
            );
        }
        c.push(
            Choice::exact(Action::LoadPreview { kind: PdfKind::Portrait, cancel_before: true })
                .weight(2),
        );
        c.push(
            Choice::exact(Action::LoadPreview { kind: PdfKind::Empty, cancel_before: true })
                .weight(1),
        );
        c.push(
            Choice::exact(Action::LoadPreview { kind: PdfKind::ThreePage, cancel_before: true })
                .weight(1),
        );
        c.push(Choice::exact(Action::UnloadPreview).weight(3));
        for (w, h) in [(0, 0), (1, 1), (16, 16), (120, 90), (320, 320), (480, 400), (1600, 1200)] {
            let weight = if (w, h) == (480, 400) || (w, h) == (320, 320) { 3 } else { 1 };
            c.push(Choice::exact(Action::Resize { w, h }).weight(weight));
        }
        for dpi in [10u32, 48, 96, 144, 192, 480, 999] {
            c.push(Choice::exact(Action::SetDpi { dpi }).weight(1));
        }
        for op in [
            NavOp::Next,
            NavOp::Prev,
            NavOp::First,
            NavOp::Last,
            NavOp::Goto(0),
            NavOp::Goto(1),
            NavOp::Goto(2),
            NavOp::Goto(999),
        ] {
            let weight = if matches!(op, NavOp::Next | NavOp::Prev) { 3 } else { 1 };
            c.push(Choice::exact(Action::Navigate { op }).weight(weight));
        }
        c.push(Choice::exact(Action::Zoom { op: ZoomOp::In }).weight(2));
        c.push(Choice::exact(Action::Zoom { op: ZoomOp::Out }).weight(2));
        c.push(Choice::exact(Action::Zoom { op: ZoomOp::FitPage }).weight(3));
        c.push(Choice::exact(Action::Zoom { op: ZoomOp::FitWidth }).weight(3));
        for permille in [-100i32, 0, 100, 1000, 2500, 9000] {
            c.push(Choice::exact(Action::Zoom { op: ZoomOp::Factor(permille) }).weight(1));
        }
        for (dx, dy) in [
            (0, 0),
            (-10, -10),
            (-500, 100),
            (0, 50),
            (100, 0),
            (100000, 100000),
            (-100000, 100000),
        ] {
            c.push(Choice::exact(Action::Scroll { dx, dy }).weight(1));
        }
        for delta in [-1920i32, -240, -120, 0, 120, 240, 1920] {
            for ctrl in [false, true] {
                c.push(Choice::exact(Action::Wheel { delta, ctrl }).weight(1));
            }
        }
        c.push(Choice::exact(Action::RenderPreview { cancel_before: false }).weight(8));
        c.push(Choice::exact(Action::RenderPreview { cancel_before: true }).weight(3));
        c
    }

    fn act(&self, w: &mut World<'_, RenderModel>, action: Action) -> Result<(), Failure> {
        let model = &mut *w.state;
        model.steps = model.steps.wrapping_add(1);
        match &action {
            Action::LoadPreview { kind, cancel_before } => {
                model.page = 0;
                model.prev_scroll = (0, 0);
                model.prev_has_layout = false;
                model.zoom_expect = ZoomExpect::FitPage;
                if *cancel_before {
                    model.status = StatusSnap::Error(ErrorTag::Cancelled);
                    model.page_count = 0;
                    model.loaded_kind = None;
                } else if let Some(pages) = kind_pages(*kind) {
                    model.status = StatusSnap::Ready;
                    model.page_count = pages;
                    model.loaded_kind = Some(*kind);
                } else {
                    model.status =
                        StatusSnap::Error(kind_error(*kind).unwrap_or(ErrorTag::InvalidPdf));
                    model.page_count = 0;
                    model.loaded_kind = None;
                }
            }
            Action::UnloadPreview => {
                model.status = StatusSnap::Empty;
                model.page_count = 0;
                model.page = 0;
                model.loaded_kind = None;
                model.zoom_expect = ZoomExpect::FitPage;
                model.prev_scroll = (0, 0);
                model.prev_has_layout = false;
            }
            Action::Resize { w: width, h: height } => {
                model.viewport = (*width, *height);
            }
            Action::SetDpi { dpi } => {
                model.dpi = (*dpi).clamp(MIN_DPI, MAX_DPI);
            }
            Action::Navigate { op } => {
                let count = model.page_count;
                if count > 0 {
                    model.page = match *op {
                        NavOp::Next => (model.page + 1).min(count - 1),
                        NavOp::Prev => model.page.saturating_sub(1),
                        NavOp::First => 0,
                        NavOp::Last => count - 1,
                        NavOp::Goto(p) => p.min(count - 1),
                    };
                } else {
                    model.page = 0;
                }
            }
            Action::Zoom { op } => match *op {
                ZoomOp::In | ZoomOp::Out => model.zoom_expect = ZoomExpect::AnyFactor,
                ZoomOp::FitPage => model.zoom_expect = ZoomExpect::FitPage,
                ZoomOp::FitWidth => model.zoom_expect = ZoomExpect::FitWidth,
                ZoomOp::Factor(permille) => {
                    if permille > 0 {
                        let f = (f64::from(permille) / 1000.0).clamp(MIN_ZOOM, MAX_ZOOM);
                        model.zoom_expect = ZoomExpect::Factor(f);
                    }
                }
            },
            Action::Wheel { delta, ctrl } => {
                if *ctrl && *delta != 0 && model.page_count > 0 {
                    model.zoom_expect = ZoomExpect::AnyFactor;
                }
            }
            Action::ReadStream { .. }
            | Action::Thumbnail { .. }
            | Action::Scroll { .. }
            | Action::RenderPreview { .. } => {}
        }
        w.send(RENDER_HOST, action);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, RenderModel>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        let action: Action = sent.decode()?;
        let reply: Reply =
            serde_json::from_value(reply).map_err(|e| Failure::assert("render-decode", e.to_string()))?;
        let p = &reply.preview;
        let model = &mut *w.state;
        check_preview_common("preview", p, model)?;

        match &action {
            Action::ReadStream {
                kind,
                max_bytes,
                hint_mode,
                cancel_before,
                chunk_cap: _,
            } => {
                let r = reply
                    .read
                    .as_ref()
                    .ok_or_else(|| Failure::assert("read-missing", "expected stream reply"))?;
                let data = pdf(*kind);
                let expected: Result<Vec<u8>, ErrorTag> = if *cancel_before {
                    Err(ErrorTag::Cancelled)
                } else if *max_bytes == 0 {
                    Err(ErrorTag::TooLarge(0))
                } else if *hint_mode == HintMode::Oversized {
                    Err(ErrorTag::TooLarge(*max_bytes))
                } else if data.is_empty() {
                    Err(ErrorTag::Empty)
                } else if data.len() > *max_bytes {
                    Err(ErrorTag::TooLarge(*max_bytes))
                } else {
                    Ok(data.to_vec())
                };
                expect_eq!("stream-result", r.result, expected);
                let early = *cancel_before
                    || *max_bytes == 0
                    || *hint_mode == HintMode::Oversized;
                if early {
                    expect_eq!("stream-no-reads", r.calls, 0);
                } else {
                    require(
                        r.calls >= 1,
                        "stream-reads",
                        "expected at least one read call",
                    )?;
                }
            }
            Action::Thumbnail {
                kind,
                cx,
                cancel_before,
            } => {
                let r = reply
                    .thumb
                    .as_ref()
                    .ok_or_else(|| Failure::assert("thumb-missing", "expected thumbnail reply"))?;
                let data = pdf(*kind);
                let expected: Result<(), ErrorTag> = if data.is_empty() {
                    Err(ErrorTag::Empty)
                } else if *cx == 0 {
                    Err(ErrorTag::InvalidArgument)
                } else if *cancel_before {
                    Err(ErrorTag::Cancelled)
                } else if let Some(err) = kind_error(*kind) {
                    Err(err)
                } else {
                    Ok(())
                };
                match (expected, &r.outcome) {
                    (Ok(()), Ok(bm)) => {
                        check_bitmap_shape("thumb", bm, RENDER_MAX_SIDE, RENDER_MAX_PIXELS)?;
                        require(
                            bm.width <= (*cx).min(RENDER_MAX_SIDE)
                                && bm.height <= (*cx).min(RENDER_MAX_SIDE),
                            "thumb-cx-bound",
                            format!("cx {} -> {}x{}", cx, bm.width, bm.height),
                        )?;
                        check_thumb_semantics(*kind, *cx, bm, "thumb")?;
                    }
                    (Ok(()), Err(e)) => {
                        return Err(Failure::assert(
                            "thumb-succeeded",
                            format!("{kind:?} cx={cx} failed with {e:?}"),
                        ));
                    }
                    (Err(expected), Err(actual)) => {
                        expect_eq!("thumb-error", actual, expected);
                    }
                    (Err(expected), Ok(_)) => {
                        return Err(Failure::assert(
                            "thumb-error-expected",
                            format!("{kind:?} cx={cx} expected {expected:?}"),
                        ));
                    }
                }
            }
            Action::LoadPreview { kind, cancel_before } => {
                let load = reply
                    .load
                    .as_ref()
                    .ok_or_else(|| Failure::assert("load-missing", "expected load reply"))?;
                let expected: Result<usize, ErrorTag> = if *cancel_before {
                    Err(ErrorTag::Cancelled)
                } else if let Some(pages) = kind_pages(*kind) {
                    Ok(pages)
                } else {
                    Err(kind_error(*kind).unwrap_or(ErrorTag::InvalidPdf))
                };
                expect_eq!("load-result", load, &expected);
                expect_eq!("load-page-zero", p.page, 0);
                if let Ok(pages) = expected {
                    expect_eq!("load-page-count", p.page_count, pages);
                } else {
                    expect_eq!("load-failed-page-count", p.page_count, 0);
                }
            }
            Action::UnloadPreview => {
                expect_eq!("unload-status", p.status, StatusSnap::Empty);
                expect_eq!("unload-page-count", p.page_count, 0);
                expect_eq!("unload-page", p.page, 0);
                expect_eq!("unload-zoom", p.zoom_mode, ZoomSnap::FitPage);
                expect_eq!("unload-scroll", p.scroll, (0, 0));
            }
            Action::Resize { w, h } => {
                expect_eq!("resize-viewport", p.viewport, (*w, *h));
            }
            Action::SetDpi { dpi } => {
                expect_eq!("dpi-clamped", p.dpi, (*dpi).clamp(MIN_DPI, MAX_DPI));
            }
            Action::Navigate { .. } => {
                expect_eq!("navigate-page", p.page, model.page);
            }
            Action::Zoom { op } => match op {
                ZoomOp::FitPage => {
                    expect_eq!("fit-page-scroll", p.scroll, (0, 0));
                }
                ZoomOp::FitWidth => {
                    expect_eq!("fit-width-scroll-x", p.scroll.0, 0);
                }
                _ => {}
            },
            Action::Scroll { dx, dy } => {
                if let Some(l) = &p.layout {
                    require(
                        model.prev_has_layout,
                        "scroll-layout-changed",
                        "scroll action changed layout presence",
                    )?;
                    let expected_x = model.prev_scroll.0.saturating_add(*dx).clamp(0, l.max_scroll_x);
                    let expected_y = model.prev_scroll.1.saturating_add(*dy).clamp(0, l.max_scroll_y);
                    expect_eq!("scroll-result-x", p.scroll.0, expected_x);
                    expect_eq!("scroll-result-y", p.scroll.1, expected_y);
                } else {
                    expect_eq!("scroll-no-layout", p.scroll, (0, 0));
                }
            }
            Action::Wheel { .. } | Action::RenderPreview { .. } => {}
        }

        match &action {
            Action::Wheel { delta, ctrl } if !ctrl && *delta != 0 => {
                // Non-ctrl wheel either accumulates/scrolls (same page) or steps by at most one
                // page in the wheel's direction (delta > 0 => prev, delta < 0 => next).
                let allowed = if model.page_count == 0 {
                    p.page == 0
                } else if *delta > 0 {
                    p.page == model.page || p.page + 1 == model.page
                } else {
                    p.page == model.page || p.page == model.page + 1
                };
                if !allowed {
                    return Err(Failure::assert(
                        "wheel-page-direction",
                        format!("delta={delta} moved page {} -> {} (count={})", model.page, p.page, model.page_count),
                    ));
                }
                model.page = p.page;
            }
            _ => {
                expect_eq!("page", p.page, model.page);
            }
        }

        if let Action::RenderPreview { cancel_before } = &action {
            let r = reply
                .render
                .as_ref()
                .ok_or_else(|| Failure::assert("render-missing", "expected render reply"))?;
            let expected: Result<(), ErrorTag> = match &model.status {
                StatusSnap::Ready => {
                    if model.viewport.0 == 0 || model.viewport.1 == 0 {
                        Err(ErrorTag::InvalidArgument)
                    } else if *cancel_before && !r.cached_before {
                        Err(ErrorTag::Cancelled)
                    } else {
                        Ok(())
                    }
                }
                StatusSnap::Empty => Err(ErrorTag::NotInitialized),
                StatusSnap::Error(tag) => Err(tag.clone()),
            };
            match (expected, &r.outcome) {
                (Ok(()), Ok(bm)) => {
                    check_bitmap_shape("preview", bm, RENDER_MAX_SIDE, RENDER_MAX_PIXELS)?;
                    let layout = p
                        .layout
                        .as_ref()
                        .ok_or_else(|| Failure::assert("render-layout", "missing layout for render"))?;
                    expect_eq!("render-width", bm.width, layout.render_w);
                    expect_eq!("render-height", bm.height, layout.render_h);
                    if let Some(kind) = model.loaded_kind {
                        check_preview_color(kind, p.page, bm, "render")?;
                    }
                    if r.cached_before {
                        require(r.same_key, "render-cache-key", "cached render key changed")?;
                        require(r.same_arc, "render-cache-arc", "cache hit returned a new Arc")?;
                    }
                    if r.same_key {
                        require(
                            r.same_arc,
                            "render-cache-same-key-arc",
                            "same (page,w,h) returned a different Arc",
                        )?;
                    }
                }
                (Ok(()), Err(e)) => {
                    return Err(Failure::assert(
                        "render-succeeded",
                        format!("expected render success, got {e:?}"),
                    ));
                }
                (Err(expected), Err(actual)) => {
                    expect_eq!("render-error", actual, expected);
                }
                (Err(expected), Ok(_)) => {
                    return Err(Failure::assert(
                        "render-error-expected",
                        format!("expected {expected:?}"),
                    ));
                }
            }
        }

        model.prev_scroll = p.scroll;
        model.prev_has_layout = p.layout.is_some();
        Ok(())
    }

    fn check(&self, w: &World<'_, RenderModel>) -> Result<(), Failure> {
        let live = w
            .snapshot(RENDER_HOST)
            .ok_or_else(|| Failure::assert("render-snapshot", "missing snapshot"))?;
        let snap: Snap = serde_json::from_value(live.clone())
            .map_err(|e| Failure::assert("render-decode", e.to_string()))?;
        check_preview_common("final", &snap, &w.state)?;
        expect_eq!("final-page", snap.page, w.state.page);
        Ok(())
    }
}

struct RenderHost;

impl Host for RenderHost {
    type App = RenderApp;
    type Action = Action;
    type Reply = Reply;
    type Snap = Snap;

    fn open(&self, ctx: &HostCtx) -> Result<RenderApp, Failure> {
        let mut session = PreviewSession::new(render_opts());
        session.set_viewport(INITIAL_VIEWPORT.0, INITIAL_VIEWPORT.1);
        Ok(RenderApp {
            session,
            bug: ctx.bug.as_deref() == Some(RENDER_BUG),
            last_render: None,
        })
    }

    fn act(
        &self,
        app: &mut RenderApp,
        action: Action,
        ctx: &HostCtx,
    ) -> Result<Reply, Failure> {
        let bug = app.bug || ctx.bug.as_deref() == Some(RENDER_BUG);
        let mut reply = Reply {
            read: None,
            thumb: None,
            load: None,
            render: None,
            preview: preview_snap(&app.session),
        };
        match action {
            Action::ReadStream {
                kind,
                max_bytes,
                hint_mode,
                cancel_before,
                chunk_cap,
            } => {
                let data = pdf(kind);
                let cap = chunk_cap.max(1);
                let mut pos = 0usize;
                let mut calls = 0usize;
                let hint = match hint_mode {
                    HintMode::None => None,
                    HintMode::Exact => Some(data.len() as u64),
                    HintMode::Oversized => Some((max_bytes as u64).saturating_add(1)),
                    HintMode::LyingLargeWithinLimit => Some(max_bytes as u64),
                };
                let cancel = CancelToken::new();
                if cancel_before {
                    cancel.cancel();
                }
                let result = read_bounded(
                    |buf| {
                        calls += 1;
                        let n = cap.min(data.len().saturating_sub(pos)).min(buf.len());
                        if n == 0 {
                            return Ok(0);
                        }
                        buf[..n].copy_from_slice(&data[pos..pos + n]);
                        pos += n;
                        Ok(n)
                    },
                    hint,
                    max_bytes,
                    &cancel,
                )
                .map_err(error_tag);
                reply.read = Some(ReadReply { result, calls });
            }
            Action::Thumbnail {
                kind,
                cx,
                cancel_before,
            } => {
                let cancel = CancelToken::new();
                if cancel_before {
                    cancel.cancel();
                }
                let opts = thumb_opts();
                let outcome = render_thumbnail(pdf(kind).to_vec(), cx, &opts, &cancel)
                    .map(|b| bitmap_snap(&b, bug))
                    .map_err(error_tag);
                reply.thumb = Some(ThumbReply { outcome });
            }
            Action::LoadPreview { kind, cancel_before } => {
                let cancel = CancelToken::new();
                if cancel_before {
                    cancel.cancel();
                }
                app.last_render = None;
                let res = app
                    .session
                    .load_bytes(pdf(kind).to_vec(), &cancel)
                    .map_err(error_tag);
                reply.load = Some(res);
            }
            Action::UnloadPreview => {
                app.session.unload();
                app.last_render = None;
            }
            Action::Resize { w, h } => {
                app.session.set_viewport(w, h);
            }
            Action::SetDpi { dpi } => {
                app.session.set_dpi(dpi);
            }
            Action::Navigate { op } => match op {
                NavOp::Next => {
                    app.session.next_page();
                }
                NavOp::Prev => {
                    app.session.prev_page();
                }
                NavOp::First => {
                    app.session.first_page();
                }
                NavOp::Last => {
                    app.session.last_page();
                }
                NavOp::Goto(page) => {
                    app.session.go_to_page(page);
                }
            },
            Action::Zoom { op } => match op {
                ZoomOp::In => {
                    app.session.zoom_in();
                }
                ZoomOp::Out => {
                    app.session.zoom_out();
                }
                ZoomOp::FitPage => {
                    app.session.fit_page();
                }
                ZoomOp::FitWidth => {
                    app.session.fit_width();
                }
                ZoomOp::Factor(permille) => {
                    app.session.set_zoom_factor(f64::from(permille) / 1000.0);
                }
            },
            Action::Scroll { dx, dy } => {
                app.session.scroll_by(dx, dy);
            }
            Action::Wheel { delta, ctrl } => {
                app.session.wheel_scroll(delta, ctrl);
            }
            Action::RenderPreview { cancel_before } => {
                let cancel = CancelToken::new();
                if cancel_before {
                    cancel.cancel();
                }
                let cached_before = app.session.cached_bitmap().is_some();
                let mut same_key = false;
                let mut same_arc = false;
                let outcome = match app.session.render_current_shared(&cancel) {
                    Ok(arc) => {
                        let page = app.session.page();
                        let key = (page, arc.width, arc.height);
                        if let Some((p, w, h, prev)) = &app.last_render {
                            same_key = *p == key.0 && *w == key.1 && *h == key.2;
                            same_arc = same_key && Arc::ptr_eq(prev, &arc);
                        }
                        app.last_render = Some((key.0, key.1, key.2, Arc::clone(&arc)));
                        Ok(bitmap_snap(&arc, bug))
                    }
                    Err(e) => Err(error_tag(e)),
                };
                reply.render = Some(RenderReply {
                    cached_before,
                    same_key,
                    same_arc,
                    outcome,
                });
            }
        }
        reply.preview = preview_snap(&app.session);
        Ok(reply)
    }

    fn observe(&self, app: &RenderApp, _ctx: &HostCtx) -> Option<Snap> {
        Some(preview_snap(&app.session))
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(RegistryTest), Box::new(RenderTest)]
}
