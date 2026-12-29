//! Plugin persistence across relaunches: bundled switches in `settings.toml`, imported packages
//! in `plugins.json` and third-party consent pinned by SHA-256 and capabilities in private app
//! state (`plugin-grants.json`). A restart restores enabled tools without opening Settings,
//! refuses a tampered package or a symlinked grant, and starts no store when nothing is enabled.
//!
//! --plant-bug (plugins-persistence-accept-tamper) re-pins consent to tampered bytes before a
//! relaunch. By --bug-name: `plugins-persistence-drop-enabled` leaves enabled plugins disabled
//! after a relaunch; `plugins-persistence-eager-start` starts the store at startup with nothing
//! enabled.

use super::{FRAME, WINDOW};
use crate::common;
use reader_desktop::app::App;
use reader_desktop::plugins as hp;
use reader_desktop::rune::{Env, Runtime};
use reader_plugins::Package;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "plugins-persistence";
const BUG: &str = "plugins-persistence-accept-tamper";
const BUG_DROP_ENABLED: &str = "plugins-persistence-drop-enabled";
const BUG_EAGER_START: &str = "plugins-persistence-eager-start";
const BUGS: [&str; 2] = [BUG_DROP_ENABLED, BUG_EAGER_START];
const BUNDLED_ID: &str = "inspector";
const TP_ID: &str = "tear-persist";
const MAX_STEPS: u32 = 10;
const TIMEOUT: Duration = Duration::from_secs(5);

const TP_MANIFEST: &str = r#"api_version = 1
id = "tear-persist"
name = "Tear persist"
version = "1.0.0"
entry = "main.js"
capabilities = ["ui.surface"]
"#;

const TP_SOURCE: &str = r#"const label = event.action || "open";
return { controls: [{ kind: "label", text: "Tear persist " + label }] };
"#;

const TAMPER_CAPS: [&str; 4] = ["document.read", "outline.read", "annotations.read", "document.edit"];

fn tp_package() -> Package {
    Package::new(TP_MANIFEST, TP_SOURCE, None).expect("third-party persistence fixture is valid")
}

fn normalize_bug(ctx: &HostCtx) -> Option<String> {
    ctx.bug
        .as_deref()
        .filter(|bug| *bug == BUG || BUGS.contains(bug))
        .map(str::to_string)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) enum Action {
    EnableBundled,
    DisableBundled,
    InstallThirdParty,
    EnableThirdParty,
    DisableThirdParty,
    RemoveThirdParty,
    OpenSettings,
    Relaunch,
    TamperSourceAndRelaunch,
    TamperManifestAndRelaunch,
    TamperCapabilityAndRelaunch,
    TamperGrantSymlinkAndRelaunch,
    ReloadThirdParty,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Model {
    bundled: bool,
    tp_installed: bool,
    tp_loaded: bool,
    tp_enabled: bool,
    tp_revoked: bool,
    caps_added: u8,
    symlink_grant: bool,
    grant_exists: bool,
    settings_open: bool,
    started: bool,
    launch_check: bool,
    launch_store_needed: bool,
}

impl Default for Model {
    fn default() -> Self {
        Self {
            bundled: false,
            tp_installed: false,
            tp_loaded: false,
            tp_enabled: false,
            tp_revoked: false,
            caps_added: 0,
            symlink_grant: false,
            grant_exists: false,
            settings_open: false,
            started: false,
            launch_check: false,
            launch_store_needed: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Snap {
    started: bool,
    settings_open: bool,
    bundled_present: bool,
    bundled_enabled: bool,
    bundled_fault: bool,
    configured_bundled: bool,
    tp_present: bool,
    tp_enabled: bool,
    tp_has_worker: bool,
    tp_consent_revoked: bool,
    tp_fault: bool,
    faults: usize,
    workers: usize,
    grant_exists: bool,
    grant_symlink: bool,
    settings_has_tp: bool,
    config_problems: Vec<String>,
    store_busy: bool,
    dirty: bool,
}

type Rt = Runtime<App>;
type Job = Box<dyn FnOnce(&mut Trial) -> Result<Snap, String> + Send>;

enum Cmd {
    Run(Job, Sender<Result<Snap, String>>),
    Close(Sender<()>),
}

struct Trial {
    dir: PathBuf,
    rt: Option<Rt>,
    bug: Option<String>,
}

impl Trial {
    fn runtime(&mut self) -> Result<&mut Rt, String> {
        self.rt.as_mut().ok_or_else(|| "no app running".to_string())
    }

    fn cleanup(&mut self) {
        if let Some(mut rt) = self.rt.take() {
            rt.state.plugins.entries.clear();
            drop(rt);
        }
    }
}

pub(super) struct PersistApp {
    tx: Sender<Cmd>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl PersistApp {
    fn start(dir: PathBuf, bug: Option<String>) -> Result<Self, Failure> {
        let (tx, rx) = channel();
        let (ready, built) = channel();
        let join = std::thread::Builder::new()
            .name(HOST.into())
            .spawn(move || owner(dir, bug, rx, ready))
            .map_err(|e| Failure::assert("plugins-persistence/thread", e.to_string()))?;
        built
            .recv()
            .map_err(|_| Failure::assert("plugins-persistence/start", "the app's thread stopped while starting"))??;
        Ok(Self {
            tx,
            join: Some(join),
        })
    }

    fn run<F>(&self, f: F) -> Result<Snap, String>
    where
        F: FnOnce(&mut Trial) -> Result<Snap, String> + Send + 'static,
    {
        let (out, reply) = channel();
        self.tx
            .send(Cmd::Run(Box::new(f), out))
            .map_err(|_| "the app's thread is gone".to_string())?;
        reply.recv().map_err(|_| "the app's thread stopped".to_string())?
    }
}

impl Drop for PersistApp {
    fn drop(&mut self) {
        if let Some(join) = self.join.take() {
            let (out, ack) = channel();
            let _ = self.tx.send(Cmd::Close(out));
            let _ = ack.recv();
            let _ = join.join();
        }
    }
}

/// Puts every bundled plugin switch back off when a trial ends, however it ends, so the
/// process-global config never leaks into another trial or suite.
struct Restore;

impl Drop for Restore {
    fn drop(&mut self) {
        for package in reader_plugins::bundled() {
            reader_desktop::config::set_plugin_enabled(&package.manifest.id, false);
        }
    }
}

fn owner(dir: PathBuf, bug: Option<String>, rx: Receiver<Cmd>, ready: Sender<Result<(), Failure>>) {
    // SAFETY: tear runs one trial at a time in this host process, and this thread is it.
    unsafe {
        std::env::set_var("RUNE_DIRS_ROOT", dir.join("dirs"));
        std::env::set_var("READER_GPU", "0");
    }
    let _restore = Restore;
    reader_desktop::init_headless_process();
    let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<Rt, String> {
        load_config_from_disk()?;
        launch_fresh(&dir, bug.as_deref())
    }))
    .unwrap_or_else(|_| Err("a panic starting the app".into()));
    let rt = match built {
        Ok(rt) => rt,
        Err(error) => {
            let _ = ready.send(Err(Failure::assert("plugins-persistence/start", error)));
            return;
        }
    };
    let mut trial = Trial {
        dir,
        rt: Some(rt),
        bug,
    };
    if ready.send(Ok(())).is_err() {
        trial.cleanup();
        return;
    }
    while let Ok(cmd) = rx.recv() {
        match cmd {
            Cmd::Run(job, out) => {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(&mut trial)))
                    .unwrap_or_else(|_| Err("a panic in the app".into()));
                let _ = out.send(res);
            }
            Cmd::Close(out) => {
                trial.cleanup();
                let _ = out.send(());
                return;
            }
        }
    }
    trial.cleanup();
}

fn load_config_from_disk() -> Result<(), String> {
    let dirs = reader_desktop::app::app_dirs().ok_or_else(|| "no app folders".to_string())?;
    let path = dirs.config().join(reader_desktop::config::FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => "version = 1\n".to_string(),
        Err(error) => return Err(format!("read {}: {error}", path.display())),
    };
    reader_desktop::config::import(&text).map_err(|error| format!("import settings.toml: {error}"))?;
    let on_disk = std::fs::read_to_string(&path).map_err(|error| format!("read {}: {error}", path.display()))?;
    if on_disk != text {
        return Err(format!("settings.toml changed while importing: {on_disk:?} vs {text:?}"));
    }
    if reader_desktop::config::export().trim_end() != on_disk.trim_end() {
        return Err(format!(
            "settings in memory differ from disk: {:?} vs {on_disk:?}",
            reader_desktop::config::export()
        ));
    }
    Ok(())
}

fn settle_plugins(rt: &mut Rt) -> Result<(), String> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        rt.invalidate();
        rt.frame(FRAME);
        let busy = rt.state.plugins.entries.iter().any(|entry| entry.busy());
        let store = rt.state.plugins.store_busy();
        let dirty = rt.state.plugins.dirty();
        if !busy && !store && !dirty {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "plugins did not settle (busy={busy}, store={store}, dirty={dirty})"
            ));
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn flush_store(rt: &mut Rt) -> Result<(), String> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        rt.invalidate();
        rt.frame(FRAME);
        if !rt.state.plugins.dirty() && !rt.state.plugins.store_busy() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("plugin store did not settle".into());
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn launch_fresh(dir: &Path, bug: Option<&str>) -> Result<Rt, String> {
    let dirs = reader_desktop::app::app_dirs().ok_or_else(|| "no app folders".to_string())?;
    let root = dir.join("dirs");
    if !dirs.data().starts_with(&root) {
        return Err(format!("app folders {:?} are outside {}", dirs.data(), root.display()));
    }
    let app = reader_desktop::build_headless_app(WINDOW);
    let mut rt = app.headless_runtime(WINDOW, Env::new(false, 1.0));
    rt.state.headless = false;
    rt.state.settings.open = false;
    rt.state.dirs = Some(dirs.clone());
    let idle = !reader_desktop::config::any_bundled_plugin_enabled() && !hp::has_grants(Some(&dirs));
    if bug == Some(BUG_EAGER_START) && idle {
        rt.update(|s, tx| reader_desktop::settings::open_at(s, "plugins", tx));
    }
    settle_plugins(&mut rt)?;
    if bug == Some(BUG_EAGER_START) && idle {
        rt.update(|s, _| reader_desktop::settings::close(s));
        settle_plugins(&mut rt)?;
    }
    if bug == Some(BUG_DROP_ENABLED) {
        let ids: Vec<String> = rt
            .state
            .plugins
            .entries
            .iter()
            .filter(|entry| entry.enabled)
            .map(|entry| entry.package.manifest.id.clone())
            .collect();
        for id in ids {
            if let Some(i) = rt
                .state
                .plugins
                .entries
                .iter()
                .position(|entry| entry.package.manifest.id == id)
            {
                hp::disable(&mut rt.state, i);
            }
        }
        settle_plugins(&mut rt)?;
    }
    Ok(rt)
}

#[derive(Clone, Copy, Debug)]
enum Tamper {
    Source,
    Manifest,
    Capability,
    GrantSymlink,
}

fn apply_tamper(kind: Tamper) -> Result<(), String> {
    let dirs = reader_desktop::app::app_dirs().ok_or_else(|| "no app folders".to_string())?;
    match kind {
        Tamper::Source | Tamper::Manifest | Tamper::Capability => mutate_plugins(kind),
        Tamper::GrantSymlink => swap_grant_symlink(dirs.state()),
    }
}

fn mutate_plugins(kind: Tamper) -> Result<(), String> {
    let dirs = reader_desktop::app::app_dirs().ok_or_else(|| "no app folders".to_string())?;
    let path = dirs.data().join("plugins.json");
    let text = std::fs::read_to_string(&path).map_err(|error| format!("read plugins.json: {error}"))?;
    let mut root: Value = serde_json::from_str(&text).map_err(|error| format!("parse plugins.json: {error}"))?;
    let records = root
        .get_mut("plugins")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| "plugins.json has no plugins list".to_string())?;
    let mut found = None;
    for record in records.iter_mut() {
        if record.pointer("/package/manifest/id").and_then(Value::as_str) == Some(TP_ID) {
            found = record.get_mut("package");
            break;
        }
    }
    let package = found.ok_or_else(|| "third-party package is not in plugins.json".to_string())?;
    match kind {
        Tamper::Source => {
            let source = package
                .get("source")
                .and_then(Value::as_str)
                .ok_or_else(|| "package source is missing".to_string())?;
            let mut changed = source.to_owned();
            changed.push(' ');
            package["source"] = Value::String(changed);
        }
        Tamper::Manifest => {
            let version = package
                .pointer_mut("/manifest/version")
                .ok_or_else(|| "manifest version is missing".to_string())?;
            let current = version.as_str().ok_or_else(|| "manifest version is not text".to_string())?;
            let next = if current == "1.0.0" { "1.0.1" } else { "1.0.0" };
            *version = Value::String(next.into());
        }
        Tamper::Capability => {
            let caps = package
                .pointer_mut("/manifest/capabilities")
                .and_then(Value::as_array_mut)
                .ok_or_else(|| "manifest capabilities are missing".to_string())?;
            let mut add: Option<&'static str> = None;
            for cap in TAMPER_CAPS {
                if !caps.iter().any(|value| value.as_str() == Some(cap)) {
                    add = Some(cap);
                    break;
                }
            }
            let add = add.ok_or_else(|| "no capability left to tamper".to_string())?;
            caps.push(Value::String(add.into()));
        }
        Tamper::GrantSymlink => return Err("grant symlink is not a plugins.json mutation".into()),
    }
    let bytes = serde_json::to_vec(&root).map_err(|error| format!("serialize plugins.json: {error}"))?;
    std::fs::write(&path, bytes).map_err(|error| format!("write plugins.json: {error}"))
}

#[cfg(unix)]
fn swap_grant_symlink(state: &Path) -> Result<(), String> {
    let grant = state.join(hp::GRANTS_FILE);
    let copy = state.join("plugin-grants.copy.json");
    let bytes = std::fs::read(&grant).map_err(|error| format!("read grant file: {error}"))?;
    std::fs::write(&copy, bytes).map_err(|error| format!("write grant copy: {error}"))?;
    std::fs::remove_file(&grant).map_err(|error| format!("remove grant file: {error}"))?;
    std::os::unix::fs::symlink("plugin-grants.copy.json", &grant)
        .map_err(|error| format!("create grant symlink: {error}"))
}

#[cfg(not(unix))]
fn swap_grant_symlink(_state: &Path) -> Result<(), String> {
    Err("a grant symlink needs a unix host".into())
}

fn read_tp_package() -> Result<Option<Package>, String> {
    let dirs = reader_desktop::app::app_dirs().ok_or_else(|| "no app folders".to_string())?;
    let path = dirs.data().join("plugins.json");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("read plugins.json: {error}")),
    };
    let root: Value = serde_json::from_str(&text).map_err(|error| format!("parse plugins.json: {error}"))?;
    let Some(records) = root.get("plugins").and_then(Value::as_array) else {
        return Ok(None);
    };
    for record in records {
        if record.pointer("/package/manifest/id").and_then(Value::as_str) == Some(TP_ID) {
            let value = record
                .get("package")
                .cloned()
                .ok_or_else(|| "package record is missing its package".to_string())?;
            let package: Package =
                serde_json::from_value(value).map_err(|error| format!("parse saved package: {error}"))?;
            return Ok(Some(package));
        }
    }
    Ok(None)
}

/// The planted accept-tamper bug trusts tampered bytes: it re-pins consent to the saved package
/// before a post-tamper launch, as if the SHA-256 and capability check were skipped.
fn repin_grant_to_saved_package() -> Result<(), String> {
    let Some(package) = read_tp_package()? else {
        return Ok(());
    };
    let dirs = reader_desktop::app::app_dirs();
    hp::set_grant(dirs.as_ref(), TP_ID, Some(hp::Grant::for_package(&package)));
    Ok(())
}

fn relaunch(t: &mut Trial, tamper: Option<Tamper>) -> Result<(), String> {
    if let Some(rt) = t.rt.as_mut() {
        settle_plugins(rt)?;
        flush_store(rt)?;
    }
    load_config_from_disk()?;
    t.cleanup();
    if let Some(kind) = tamper {
        apply_tamper(kind)?;
        if t.bug.as_deref() == Some(BUG) {
            repin_grant_to_saved_package()?;
        }
    }
    let rt = launch_fresh(&t.dir, t.bug.as_deref())?;
    t.rt = Some(rt);
    Ok(())
}

fn index_of(rt: &Rt, id: &str) -> Option<usize> {
    rt.state
        .plugins
        .entries
        .iter()
        .position(|entry| entry.package.manifest.id == id)
}

fn apply(t: &mut Trial, action: Action) -> Result<(), String> {
    match action {
        Action::EnableBundled => {
            let rt = t.runtime()?;
            let i = index_of(rt, BUNDLED_ID).ok_or_else(|| "bundled inspector entry is missing".to_string())?;
            hp::enable(&mut rt.state, i);
            settle_plugins(rt)
        }
        Action::DisableBundled => {
            let rt = t.runtime()?;
            let i = index_of(rt, BUNDLED_ID).ok_or_else(|| "bundled inspector entry is missing".to_string())?;
            hp::disable(&mut rt.state, i);
            settle_plugins(rt)
        }
        Action::InstallThirdParty => {
            let rt = t.runtime()?;
            hp::install(&mut rt.state, Ok(tp_package()));
            if let Some(error) = &rt.state.plugins.error {
                return Err(format!("third-party install was rejected: {error}"));
            }
            settle_plugins(rt)
        }
        Action::EnableThirdParty => {
            let rt = t.runtime()?;
            let i = index_of(rt, TP_ID).ok_or_else(|| "third-party entry is missing".to_string())?;
            hp::enable(&mut rt.state, i);
            settle_plugins(rt)
        }
        Action::DisableThirdParty => {
            let rt = t.runtime()?;
            let i = index_of(rt, TP_ID).ok_or_else(|| "third-party entry is missing".to_string())?;
            hp::disable(&mut rt.state, i);
            settle_plugins(rt)
        }
        Action::RemoveThirdParty => {
            let rt = t.runtime()?;
            let i = index_of(rt, TP_ID).ok_or_else(|| "third-party entry is missing".to_string())?;
            hp::remove(&mut rt.state, i);
            settle_plugins(rt)
        }
        Action::OpenSettings => {
            let rt = t.runtime()?;
            rt.update(|s, tx| reader_desktop::settings::open_at(s, "plugins", tx));
            settle_plugins(rt)?;
            let rt = t.runtime()?;
            if !rt.state.settings.open {
                return Err("Settings did not stay open on the plugins page".into());
            }
            if rt.find("plugins-page").is_none() {
                return Err("the plugins Settings page did not render".into());
            }
            Ok(())
        }
        Action::Relaunch => relaunch(t, None),
        Action::TamperSourceAndRelaunch => relaunch(t, Some(Tamper::Source)),
        Action::TamperManifestAndRelaunch => relaunch(t, Some(Tamper::Manifest)),
        Action::TamperCapabilityAndRelaunch => relaunch(t, Some(Tamper::Capability)),
        Action::TamperGrantSymlinkAndRelaunch => relaunch(t, Some(Tamper::GrantSymlink)),
        Action::ReloadThirdParty => {
            let rt = t.runtime()?;
            let i = index_of(rt, TP_ID).ok_or_else(|| "third-party entry is missing".to_string())?;
            let was_enabled = rt.state.plugins.entries[i].enabled;
            hp::reload(&mut rt.state, i);
            settle_plugins(rt)?;
            let rt = t.runtime()?;
            if !was_enabled && rt.state.plugins.entries.get(i).is_some_and(|entry| entry.enabled) {
                return Err("reload re-enabled a plugin whose consent was revoked".into());
            }
            Ok(())
        }
    }
}

fn snap_of(t: &mut Trial) -> Result<Snap, String> {
    let rt = t.runtime()?;
    let dirs = reader_desktop::app::app_dirs().ok_or_else(|| "no app folders".to_string())?;
    let grant_path = dirs.state().join(hp::GRANTS_FILE);
    let grant_meta = std::fs::symlink_metadata(&grant_path).ok();
    let grant_exists = grant_meta.as_ref().is_some_and(|meta| meta.is_file());
    let grant_symlink = grant_meta.as_ref().is_some_and(|meta| meta.file_type().is_symlink());
    let settings_path = dirs.config().join(reader_desktop::config::FILE);
    let settings_has_tp = std::fs::read(&settings_path)
        .map(|bytes| bytes.windows(TP_ID.len()).any(|window| window == TP_ID.as_bytes()))
        .unwrap_or(false);
    let store_busy = rt.state.plugins.store_busy();
    let dirty = rt.state.plugins.dirty();
    let started = rt.state.plugins.started();
    let settings_open = rt.state.settings.open;
    let configured_bundled = reader_desktop::config::plugin_enabled(BUNDLED_ID);
    let entries = &rt.state.plugins.entries;
    let bundled = entries.iter().find(|entry| entry.package.manifest.id == BUNDLED_ID);
    let tp = entries.iter().find(|entry| entry.package.manifest.id == TP_ID);
    let tp_index = entries.iter().position(|entry| entry.package.manifest.id == TP_ID);
    let workers = (0..entries.len()).filter(|i| rt.state.plugins.has_worker(*i)).count();
    let faults = entries.iter().filter(|entry| entry.fault.is_some()).count();
    Ok(Snap {
        started,
        settings_open,
        bundled_present: bundled.is_some(),
        bundled_enabled: bundled.is_some_and(|entry| entry.enabled),
        bundled_fault: bundled.is_some_and(|entry| entry.fault.is_some()),
        configured_bundled,
        tp_present: tp.is_some(),
        tp_enabled: tp.is_some_and(|entry| entry.enabled),
        tp_has_worker: tp_index.is_some_and(|i| rt.state.plugins.has_worker(i)),
        tp_consent_revoked: tp.is_some_and(|entry| entry.consent_revoked),
        tp_fault: tp.is_some_and(|entry| entry.fault.is_some()),
        faults,
        workers,
        grant_exists,
        grant_symlink,
        settings_has_tp,
        config_problems: reader_desktop::config::problems(),
        store_busy,
        dirty,
    })
}

pub(super) struct PersistHost;

impl Host for PersistHost {
    type App = PersistApp;
    type Action = Action;
    type Reply = Snap;
    type Snap = Snap;

    fn open(&self, ctx: &HostCtx) -> Result<PersistApp, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        PersistApp::start(dir, normalize_bug(ctx))
    }

    fn act(&self, app: &mut PersistApp, action: Action, _ctx: &HostCtx) -> Result<Snap, Failure> {
        app.run(move |trial| {
            apply(trial, action)?;
            snap_of(trial)
        })
        .map_err(|error| Failure::assert(HOST, error))
    }

    fn observe(&self, app: &PersistApp, _ctx: &HostCtx) -> Option<Snap> {
        app.run(snap_of).ok()
    }
}

pub(super) struct PluginsPersistence;

impl Test for PluginsPersistence {
    type State = Model;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some(
                "Plugin persistence across relaunches: bundled switches in settings.toml, imports in plugins.json, SHA-256 and capability pinned third-party consent in private state, tamper refusal and zero-overhead startup"
                    .into(),
            ),
            max_steps: Some(MAX_STEPS),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, PersistHost)
    }

    fn state(&self) -> Model {
        Model::default()
    }

    fn choices(&self, w: &World<'_, Model>) -> Vec<Choice<Action>> {
        let m = &*w.state;
        let mut out = Vec::new();
        if m.bundled {
            out.push(Choice::exact(Action::DisableBundled).weight(2));
        } else {
            out.push(Choice::exact(Action::EnableBundled).weight(if m.tp_installed { 1 } else { 2 }));
        }
        if !m.tp_installed {
            out.push(Choice::exact(Action::InstallThirdParty).weight(6));
        }
        if m.tp_loaded {
            if m.tp_enabled {
                out.push(Choice::exact(Action::DisableThirdParty).weight(1));
            } else {
                out.push(Choice::exact(Action::EnableThirdParty).weight(6));
            }
            if m.tp_installed {
                out.push(Choice::exact(Action::RemoveThirdParty).weight(1));
            }
            if m.tp_revoked && !m.tp_enabled {
                out.push(Choice::exact(Action::ReloadThirdParty).weight(4));
            }
        }
        if m.tp_enabled && m.grant_exists && !m.symlink_grant {
            out.push(Choice::exact(Action::TamperSourceAndRelaunch).weight(6));
            out.push(Choice::exact(Action::TamperManifestAndRelaunch).weight(3));
            if m.caps_added < TAMPER_CAPS.len() as u8 {
                out.push(Choice::exact(Action::TamperCapabilityAndRelaunch).weight(3));
            }
            #[cfg(unix)]
            out.push(Choice::exact(Action::TamperGrantSymlinkAndRelaunch).weight(2));
        }
        if !m.settings_open {
            let weight = if m.tp_installed && !m.tp_loaded { 5 } else { 1 };
            out.push(Choice::exact(Action::OpenSettings).weight(weight));
        }
        out.push(Choice::exact(Action::Relaunch).weight(if m.bundled || m.tp_enabled { 4 } else { 3 }));
        out
    }

    fn act(&self, w: &mut World<'_, Model>, action: Action) -> Result<(), Failure> {
        let m = &mut *w.state;
        match &action {
            Action::EnableBundled => {
                m.bundled = true;
                m.launch_check = false;
            }
            Action::DisableBundled => {
                m.bundled = false;
                m.launch_check = false;
            }
            Action::InstallThirdParty => {
                m.tp_installed = true;
                m.tp_loaded = true;
                m.tp_enabled = false;
                m.tp_revoked = false;
                m.grant_exists = false;
                m.caps_added = 0;
                m.started = true;
                m.launch_check = false;
            }
            Action::EnableThirdParty => {
                m.tp_enabled = true;
                m.tp_revoked = false;
                m.grant_exists = true;
                m.symlink_grant = false;
                m.started = true;
                m.launch_check = false;
            }
            Action::DisableThirdParty => {
                m.tp_enabled = false;
                m.tp_revoked = false;
                m.grant_exists = false;
                m.launch_check = false;
            }
            Action::RemoveThirdParty => {
                m.tp_installed = false;
                m.tp_loaded = false;
                m.tp_enabled = false;
                m.tp_revoked = false;
                m.grant_exists = false;
                m.caps_added = 0;
                m.launch_check = false;
            }
            Action::OpenSettings => {
                m.settings_open = true;
                m.started = true;
                if m.tp_installed {
                    m.tp_loaded = true;
                }
                m.launch_check = false;
            }
            Action::Relaunch => {
                let grant = m.grant_exists;
                let was_enabled = m.tp_enabled;
                m.settings_open = false;
                m.launch_check = true;
                m.launch_store_needed = m.bundled || grant;
                m.started = m.bundled || grant;
                m.tp_loaded = m.started && m.tp_installed;
                m.tp_revoked = false;
                m.tp_enabled = m.tp_loaded && was_enabled && grant;
                m.grant_exists = m.tp_enabled;
            }
            Action::TamperSourceAndRelaunch
            | Action::TamperManifestAndRelaunch
            | Action::TamperCapabilityAndRelaunch => {
                let grant = m.grant_exists;
                let started = m.bundled || grant;
                m.settings_open = false;
                m.launch_check = true;
                m.launch_store_needed = started;
                m.started = started;
                m.tp_loaded = started && m.tp_installed;
                m.tp_enabled = false;
                m.tp_revoked = true;
                m.grant_exists = false;
                m.symlink_grant = false;
                if matches!(action, Action::TamperCapabilityAndRelaunch) {
                    m.caps_added = m.caps_added.saturating_add(1);
                }
            }
            Action::TamperGrantSymlinkAndRelaunch => {
                m.settings_open = false;
                m.launch_check = true;
                m.launch_store_needed = m.bundled;
                m.started = m.bundled;
                m.tp_loaded = m.bundled && m.tp_installed;
                m.tp_enabled = false;
                m.tp_revoked = false;
                m.grant_exists = false;
                m.symlink_grant = true;
            }
            Action::ReloadThirdParty => {
                m.launch_check = false;
            }
        }
        w.send(HOST, action);
        Ok(())
    }

    fn check(&self, w: &World<'_, Model>) -> Result<(), Failure> {
        let snap: Snap = serde_json::from_value(w.snapshot(HOST).cloned().unwrap_or(Value::Null))
            .map_err(|error| Failure::assert("plugins-persistence-snapshot", error.to_string()))?;
        let m = &*w.state;
        let fail = |name: &str, what: String| -> Result<(), Failure> {
            Err(Failure::assert(name, format!("{what}; app: {snap:?}; model: {m:?}")))
        };
        if snap.store_busy || snap.dirty {
            return fail(
                "plugins-persistence-settled",
                format!("plugin store is not settled (busy {}, dirty {})", snap.store_busy, snap.dirty),
            );
        }
        if !snap.config_problems.is_empty() {
            return fail(
                "plugins-persistence-settings",
                format!("settings.toml has problems: {:?}", snap.config_problems),
            );
        }
        if snap.settings_has_tp {
            return fail(
                "plugins-persistence-settings-leak",
                format!("third-party id {TP_ID} was written into settings.toml"),
            );
        }
        if snap.settings_open != m.settings_open {
            return fail(
                "plugins-persistence-settings-open",
                format!("Settings open is {}, expected {}", snap.settings_open, m.settings_open),
            );
        }
        if m.launch_check && !m.launch_store_needed
            && (snap.started
                || snap.bundled_enabled
                || snap.tp_enabled
                || snap.tp_has_worker
                || snap.workers != 0
                || snap.settings_open)
        {
            return fail(
                "plugins-persistence-zero-overhead",
                "a launch with nothing enabled started the store or a worker".into(),
            );
        }
        if snap.started != m.started {
            return fail(
                "plugins-persistence-store-started",
                format!("store started is {}, expected {}", snap.started, m.started),
            );
        }
        if !snap.bundled_present {
            return fail("plugins-persistence-bundled", "the bundled inspector entry is missing".into());
        }
        if snap.bundled_enabled != m.bundled {
            return fail(
                "plugins-persistence-bundled",
                format!("bundled inspector enabled is {}, expected {}", snap.bundled_enabled, m.bundled),
            );
        }
        if snap.configured_bundled != m.bundled {
            return fail(
                "plugins-persistence-config-enabled",
                format!("config says bundled inspector is {}, expected {}", snap.configured_bundled, m.bundled),
            );
        }
        if m.launch_check && m.bundled && (!snap.started || !snap.bundled_enabled || snap.settings_open) {
            return fail(
                "plugins-persistence-bundled-restore",
                "an enabled bundled plugin did not come back on relaunch".into(),
            );
        }
        if snap.tp_present != m.tp_loaded {
            return fail(
                "plugins-persistence-present",
                format!("third-party present is {}, expected {}", snap.tp_present, m.tp_loaded),
            );
        }
        if m.tp_revoked && m.tp_loaded {
            if snap.tp_enabled || snap.tp_has_worker {
                return fail(
                    "plugins-persistence-tamper-enabled",
                    "a tampered plugin was re-enabled or kept a worker".into(),
                );
            }
            if !snap.tp_consent_revoked {
                return fail(
                    "plugins-persistence-tamper-consent",
                    "the tampered plugin did not carry revoked consent".into(),
                );
            }
            if snap.grant_exists {
                return fail(
                    "plugins-persistence-tamper-grant",
                    "the stale grant for a tampered plugin was not removed".into(),
                );
            }
        }
        if m.symlink_grant && (snap.tp_enabled || snap.tp_has_worker) {
            return fail(
                "plugins-persistence-grant-symlink",
                "a symlinked grant auto-enabled the plugin".into(),
            );
        }
        if snap.grant_exists != m.grant_exists {
            return fail(
                "plugins-persistence-grant",
                format!("grant file exists is {}, expected {}", snap.grant_exists, m.grant_exists),
            );
        }
        if snap.grant_symlink != m.symlink_grant {
            return fail(
                "plugins-persistence-grant-symlink-state",
                format!("grant symlink is {}, expected {}", snap.grant_symlink, m.symlink_grant),
            );
        }
        if m.tp_loaded {
            if snap.tp_enabled != m.tp_enabled {
                return fail(
                    "plugins-persistence-third-party",
                    format!("third-party enabled is {}, expected {}", snap.tp_enabled, m.tp_enabled),
                );
            }
            if snap.tp_consent_revoked != m.tp_revoked {
                return fail(
                    "plugins-persistence-consent",
                    format!(
                        "third-party consent revoked is {}, expected {}",
                        snap.tp_consent_revoked, m.tp_revoked
                    ),
                );
            }
            if snap.tp_has_worker != m.tp_enabled {
                return fail(
                    "plugins-persistence-worker",
                    format!(
                        "third-party worker is {}, expected {}",
                        snap.tp_has_worker, m.tp_enabled
                    ),
                );
            }
        } else if snap.tp_enabled || snap.tp_has_worker || snap.tp_consent_revoked {
            return fail(
                "plugins-persistence-absent",
                "an absent third-party entry still reports enabled, worker or revoked consent".into(),
            );
        }
        if snap.faults != 0 || snap.bundled_fault || snap.tp_fault {
            return fail(
                "plugins-persistence-fault",
                format!("a plugin faulted (faults {}, bundled {}, third-party {})", snap.faults, snap.bundled_fault, snap.tp_fault),
            );
        }
        let expected_workers = usize::from(m.bundled) + usize::from(m.tp_enabled);
        if snap.workers != expected_workers {
            return fail(
                "plugins-persistence-workers",
                format!("worker count is {}, expected {expected_workers}", snap.workers),
            );
        }
        Ok(())
    }
}
