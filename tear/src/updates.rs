//! The desktop updater's decisions, driven headless: the release protocol's client rules and the
//! updater's state (apps/desktop/src/updater's protocol.rs and state.rs, included as they are),
//! called as its worker, the window and the quit call them, against releases published on the
//! stable and dev channels (and a channel rolled back to the running build, a bad release pulled). Checks fetch, decide, download (or fail to) and stage; the person picks
//! the channel, automatic downloads and when to install, picks Update now, Restart to update or
//! confirms a switch, and quits, relaunching into what was installed (or into a launch that never
//! checks). The test keeps what was published, what the person chose and agreed to, and checks
//! that the app takes nothing more: another channel's release only once the person confirms it, a
//! download with automatic downloads off only once they ask for it, and what Update now asked for
//! installed once it's staged, and a release pulled (the channel rolled back to the running build)
//! dropped at the next check, installed neither at a quit nor by Restart to update.

#[path = "../../apps/desktop/src/updater/protocol.rs"]
#[allow(dead_code)]
mod protocol;
#[path = "../../apps/desktop/src/updater/state.rs"]
#[allow(dead_code)]
mod state;

/// The app's platform module, as the state sees it: a staged update is a handle the test needn't
/// open.
mod platform {
    #[derive(Clone, Debug)]
    pub struct Staged;
}

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use state::{Available, Core, Off, Phase, Plan, Restart, StagedUpdate, Status, UpdateNow};
use std::collections::{BTreeMap, BTreeSet};
use crate::common::{self, AppTest, Ctx};
use tear_host::{Choice, ErasedTest, Failure, TestInfo, expect_eq};

/// Planted in this host, not in the app: a switch offered is taken as if confirmed. Proves the
/// consent checks can fail.
const BUG: &str = "unconfirmed-switch";
/// The service's name for the app, as the manifests carry it (the app's is its product name).
const APP: &str = "app";
const TARGET: &str = "macos-arm64";
/// This install's rollout bucket: a release rolled out to 0 % defers it, to 100 % reaches it.
const BUCKET: u64 = 50;
const CHANNELS: [&str; 2] = ["stable", "dev"];

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub channel: String,
    pub version: String,
    pub sha: String,
    pub required: bool,
    pub rollout: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    /// Install updates when quitting or restarting (the default).
    #[default]
    Quit,
    Ask,
    Now,
}

/// Where the worker's check is.
#[derive(Clone, Debug, Default, Serialize)]
pub enum Worker {
    /// Waiting for its interval or a request.
    #[default]
    Waiting,
    /// Fetching `channel`'s manifest (the channel read as the check began).
    Fetching { restarting: bool, confirmed: Option<String>, channel: String },
    /// Downloading a release, from a check of `channel`.
    Downloading { restarting: bool, channel: String, release: Release },
}

#[derive(Default, Serialize)]
pub struct State {
    /// The build running (a dev build's version is 0.0.0-dev-<n>, as the Release workflow has it).
    pub running: Release,
    /// The channel setting; none follows the build's own.
    pub setting: Option<String>,
    pub auto: bool,
    pub mode: Mode,
    /// A document has unsaved changes.
    pub unsaved: bool,
    /// Each channel's releases, the current one last.
    pub published: BTreeMap<String, Vec<Release>>,
    pub down: bool,
    pub worker: Worker,
    /// This launch never checks.
    pub off: bool,
    /// Other channels' releases the person agreed to switch to.
    pub consented: BTreeSet<String>,
    /// The release Update now asked for, until the app restarts into it.
    pub asked: Option<String>,
    /// The app quit, and what it installed.
    pub quit: Option<Option<Release>>,
    pub releases: u32,
}

impl State {
    fn home(&self) -> &'static str {
        home_of(&self.running.version)
    }
    /// The channel checked: the setting, else the build's own.
    fn chosen(&self) -> String {
        self.setting.clone().unwrap_or_else(|| self.home().to_owned())
    }
    fn release(&self, sha: &str) -> Option<Release> {
        self.published.values().flatten().find(|r| r.sha == sha).cloned()
    }
    /// Whether the app may take `r` on a check of `channel`: a release of this build's own
    /// channel, or of the channel checked when the person agreed to switch to it.
    fn allowed(&self, r: &Release, channel: &str) -> bool {
        r.channel == self.home() || (r.channel == channel && self.consented.contains(&r.sha))
    }
    fn publish(&mut self, channel: &str, required: bool, rollout: u64) -> Release {
        self.releases += 1;
        let n = self.published.get(channel).map_or(0, Vec::len) as u32 + 1;
        let version = if channel == "dev" { format!("0.0.0-dev-{}", 39 + n) } else { format!("0.{n}.0") };
        let r = Release { channel: channel.into(), version, sha: format!("{:064x}", self.releases), required, rollout };
        self.published.entry(channel.into()).or_default().push(r.clone());
        r
    }
}

/// The channel a build belongs to, by its version (the app's `home_channel`).
fn home_of(version: &str) -> &'static str {
    if version.starts_with("0.0.0-dev-") { "dev" } else { "stable" }
}

/// The channel's manifest as the release service writes it.
fn manifest(channel: &str, r: &Release) -> String {
    let mut targets = serde_json::Map::new();
    targets.insert(TARGET.into(), json!({ "url": format!("/release/{APP}/files/{}/app.zip", r.sha), "sha256": r.sha, "size": 1 }));
    json!({
        "schema": 1, "app": APP, "artifact": "desktop", "channel": channel, "sequence": 1, "published_at": "2026-12-04T00:00:00Z",
        "release": { "version": r.version, "rollout_percent": r.rollout, "required": r.required, "distributions": [{ "kind": "direct" }], "targets": targets }
    })
    .to_string()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Action {
    /// The service publishes a release.
    Publish { channel: String, required: bool, rollout: u64 },
    /// The service rolls the build's own channel back to the running build (a bad release pulled).
    Rollback { channel: String },
    /// The service stops answering, or answers again.
    Down { down: bool },
    /// The worker wakes (its interval, or a request) and starts a check.
    Wake,
    /// The manifest arrives and the check decides.
    Fetched,
    /// The download ends, checked and staged, or failing.
    Downloaded { ok: bool },
    /// Settings: the channel (the build's own is left unset, as the menu does), automatic
    /// downloads, when to install.
    Channel { channel: String },
    AutoDownload { on: bool },
    InstallWhen { mode: Mode },
    CheckNow,
    ConfirmSwitch,
    /// Update now, wherever it's picked (Restart to update once it's staged).
    UpdateNow,
    /// A document gets unsaved changes, or is saved.
    Edit { unsaved: bool },
    /// The window's poll: Restart to update's outcome, Update now's install, Install right away.
    Poll,
    Quit,
    /// The app is opened again, into what the quit installed; `off`: a launch that never checks.
    Launch { off: bool },
}

pub struct Updater {
    core: Core,
    /// What the check saw staged when it began, as the worker holds it.
    staged: Option<StagedUpdate>,
    bug: bool,
}

/// The quit: installs what's staged unless Install updates is Ask me (Restart to update installs
/// anyway); what it installed must be what the person agreed to.
fn quit(app: &mut Updater, s: &mut State, relaunch: bool) -> Result<Value, Failure> {
    let install = relaunch || s.mode != Mode::Ask;
    // As `on_quit` goes: a switch gone back on isn't installed.
    app.core.drop_abandoned_switch(&s.chosen(), s.home());
    let installed = app.core.quit(install).map(|u| s.release(&u.sha256).ok_or_else(|| Failure::assert("installed-was-published", u.sha256.clone()))).transpose()?;
    if let Some(r) = &installed {
        if !install {
            return Err(Failure::assert("ask-installs-nothing-at-quit", r.version.clone()));
        }
        if !s.allowed(r, &s.chosen()) {
            return Err(Failure::assert("installs-only-what-was-agreed", format!("{} {} with {} chosen, {} running", r.channel, r.version, s.chosen(), s.running.version)));
        }
    }
    let reply = json!({ "installed": installed.as_ref().map(|r| &r.version), "relaunch": relaunch });
    s.quit = Some(installed);
    s.asked = None;
    // A check still fetching ends with the process; a download may still finish (and be refused).
    if !matches!(s.worker, Worker::Downloading { .. }) {
        s.worker = Worker::Waiting;
    }
    Ok(reply)
}

/// A check ended: the staged update, if any, is one the person agreed to.
fn finished(app: &mut Updater, s: &State, result: Result<Phase, String>, restarting: bool, channel: &str) -> Result<(), Failure> {
    app.core.finish(result, restarting);
    app.staged = None;
    if let Some(u) = &app.core.staged {
        let r = s.release(&u.sha256).ok_or_else(|| Failure::assert("staged-was-published", u.sha256.clone()))?;
        if s.quit.is_none() && !s.allowed(&r, channel) {
            return Err(Failure::assert("stages-only-what-was-agreed", format!("{} {} staged after a check of {channel}, {} running", r.channel, r.version, s.running.version)));
        }
    }
    Ok(())
}

pub struct UpdatesTest;

impl AppTest for UpdatesTest {
    type App = Updater;
    type Action = Action;
    type Reply = Value;
    type State = State;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "updates".into(),
            description: Some("The desktop updater's decisions: releases on two channels, checks, downloads, settings, Update now, switches, restarts and quits".into()),
            max_steps: Some(32),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn open(&self, ctx: &mut Ctx<State>) -> Result<Updater, Failure> {
        let mut s = State { auto: true, ..State::default() };
        s.running = s.publish("dev", false, 100);
        s.publish("stable", false, 100);
        ctx.state = s;
        Ok(Updater { core: Core::new(Phase::Idle), staged: None, bug: ctx.bug.as_deref() == Some(BUG) })
    }

    fn choices(&self, _app: &Updater, ctx: &Ctx<State>) -> Vec<Choice<Action>> {
        let s = &ctx.state;
        let mut c = Vec::new();
        for ch in CHANNELS {
            c.push(Choice::exact(Action::Publish { channel: ch.into(), required: false, rollout: 100 }).weight(3));
            c.push(Choice::exact(Action::Publish { channel: ch.into(), required: false, rollout: 0 }));
            c.push(Choice::exact(Action::Publish { channel: ch.into(), required: true, rollout: 0 }));
        }
        let home = s.home();
        if s.published.get(home).and_then(|r| r.last()).is_some_and(|r| r.sha != s.running.sha) {
            c.push(Choice::exact(Action::Rollback { channel: home.into() }).weight(3));
        }
        c.push(Choice::exact(Action::Down { down: !s.down }));
        if s.quit.is_some() {
            if let Worker::Downloading { .. } = s.worker {
                c.push(Choice::exact(Action::Downloaded { ok: true }).weight(2));
            }
            c.push(Choice::exact(Action::Launch { off: false }).weight(6));
            c.push(Choice::exact(Action::Launch { off: true }));
            return c;
        }
        match s.worker {
            Worker::Waiting if !s.off => c.push(Choice::exact(Action::Wake).weight(8)),
            Worker::Fetching { .. } => c.push(Choice::exact(Action::Fetched).weight(10)),
            Worker::Downloading { .. } => {
                c.push(Choice::exact(Action::Downloaded { ok: true }).weight(8));
                c.push(Choice::exact(Action::Downloaded { ok: false }).weight(2));
            }
            Worker::Waiting => {}
        }
        for ch in CHANNELS {
            c.push(Choice::exact(Action::Channel { channel: ch.into() }).weight(3));
        }
        c.push(Choice::exact(Action::AutoDownload { on: !s.auto }).weight(2));
        for mode in [Mode::Quit, Mode::Ask, Mode::Now] {
            if mode != s.mode {
                c.push(Choice::exact(Action::InstallWhen { mode }));
            }
        }
        c.push(Choice::exact(Action::CheckNow).weight(2));
        c.push(Choice::exact(Action::ConfirmSwitch).weight(4));
        c.push(Choice::exact(Action::UpdateNow).weight(4));
        c.push(Choice::exact(Action::Edit { unsaved: !s.unsaved }));
        c.push(Choice::exact(Action::Poll).weight(6));
        c.push(Choice::exact(Action::Quit).weight(2));
        c
    }

    fn act(&self, app: &mut Updater, action: Action, ctx: &mut Ctx<State>) -> Result<Value, Failure> {
        let s = &mut ctx.state;
        let off = s.off;
        let core = &mut app.core;
        let reply = match action {
            Action::Publish { channel, required, rollout } => json!(s.publish(&channel, required, rollout).version),
            Action::Rollback { channel } => {
                let running = s.running.clone();
                s.published.entry(channel).or_default().push(running);
                json!(s.running.version)
            }
            Action::Down { down } => {
                s.down = down;
                json!(down)
            }
            Action::Wake => {
                // As `check` begins: what's staged, unless it's another channel's the person went
                // back on, and the channel to fetch.
                let (restarting, staged, confirmed) = core.begin_check();
                let channel = s.chosen();
                let dropped = core.drop_abandoned_switch(&channel, s.home());
                app.staged = if dropped.is_some() { None } else { staged };
                let reply = json!({ "channel": channel, "restarting": restarting, "confirmed": confirmed.is_some(), "dropped": dropped.map(|u| u.version) });
                s.worker = Worker::Fetching { restarting, confirmed, channel };
                reply
            }
            Action::Fetched => {
                let Worker::Fetching { restarting, confirmed, channel } = std::mem::take(&mut s.worker) else { return Err(Failure::assert("fetched-while-fetching", "no check")) };
                let current = s.published.get(&channel).and_then(|r| r.last()).cloned();
                let mut rolled_back = false;
                let decided = match (&current, s.down) {
                    (_, true) => Err("the service didn't answer".to_string()),
                    (None, _) => Err(format!("there's no {channel} release yet")),
                    (Some(r), false) => {
                        let install = protocol::Install { version: s.running.version.clone(), target: TARGET.into(), distribution: "direct".into(), rollout_bucket: BUCKET, sha256: None, channel: Some(s.home().into()) };
                        let decision = protocol::decide(APP, "desktop", &channel, &manifest(&channel, r), &install);
                        // As `check` goes: the channel back on this build drops what's staged.
                        rolled_back = r.sha == s.running.sha;
                        if app.core.drop_rolled_back(&decision).is_some() {
                            app.staged = None;
                        }
                        let mut plan = state::plan(decision.clone(), app.staged.as_ref(), &channel, None, s.auto, restarting, confirmed.as_deref());
                        if app.bug && matches!(plan, Ok(Plan::Phase(Phase::Available(Available::Switch { .. })))) {
                            plan = state::plan(decision, app.staged.as_ref(), &channel, None, s.auto, restarting, Some(&r.sha));
                        }
                        plan
                    }
                };
                let reply = json!({ "channel": channel, "plan": format!("{decided:?}") });
                match decided {
                    Ok(Plan::Download { version, target }) => {
                        let r = current.unwrap_or_default();
                        expect_eq!("downloads-the-current-release", (&version, &target.sha256), (&r.version, &r.sha));
                        if !(s.auto || restarting || confirmed.as_deref() == Some(r.sha.as_str())) {
                            return Err(Failure::assert("downloads-only-when-asked", format!("{version} with automatic downloads off")));
                        }
                        if r.channel != s.home() && !s.consented.contains(&r.sha) {
                            return Err(Failure::assert("switches-only-when-confirmed", format!("{} {version}, {} running", r.channel, s.running.version)));
                        }
                        app.core.start_download(&version);
                        s.worker = Worker::Downloading { restarting, channel, release: r };
                    }
                    Ok(Plan::Phase(phase)) => {
                        finished(app, s, Ok(phase), restarting, &channel)?;
                        if rolled_back && s.quit.is_none() {
                            if let Some(u) = &app.core.staged {
                                return Err(Failure::assert("rolled-back-drops-the-staged-update", u.version.clone()));
                            }
                            // Restart to update pressed mid-check: its final check comes next.
                            if !app.core.restarting() {
                                expect_eq!("rolled-back-is-up-to-date", format!("{:?}", app.core.status((0, 0))), format!("{:?}", Status::Current { checked: true }));
                            }
                        }
                    }
                    Ok(other) => return Err(Failure::assert("direct-install-plans", format!("{other:?}"))),
                    Err(why) => finished(app, s, Err(why), restarting, &channel)?,
                }
                reply
            }
            Action::Downloaded { ok } => {
                let Worker::Downloading { restarting, channel, release } = std::mem::take(&mut s.worker) else { return Err(Failure::assert("downloaded-while-downloading", "no download")) };
                let result = if !ok {
                    Err("the download failed".to_string())
                } else if app.core.adopt(StagedUpdate { staged: platform::Staged, sha256: release.sha.clone(), version: release.version.clone(), channel: channel.clone() }) {
                    Ok(Phase::Staged)
                } else {
                    if s.quit.is_none() {
                        return Err(Failure::assert("adopts-until-installed", release.version));
                    }
                    Ok(Phase::Applied)
                };
                finished(app, s, result, restarting, &channel)?;
                json!({ "staged": ok.then_some(release.version) })
            }
            Action::Channel { channel } => {
                s.setting = (channel != s.home()).then_some(channel);
                expect_eq!("channel-change-checks", core.request_check(), !off);
                json!(s.chosen())
            }
            Action::AutoDownload { on } => {
                s.auto = on;
                expect_eq!("setting-checks", core.request_check(), !off);
                json!(on)
            }
            Action::InstallWhen { mode } => {
                s.mode = mode;
                json!(mode)
            }
            Action::CheckNow => {
                expect_eq!("check-now-checks", core.request_check(), !off);
                json!("ok")
            }
            Action::ConfirmSwitch => {
                let offered = match &core.phase {
                    Phase::Available(Available::Switch { sha256, .. }) => Some(sha256.clone()),
                    _ => None,
                };
                expect_eq!("confirms-only-an-offered-switch", core.confirm_switch(), offered.is_some());
                s.consented.extend(offered.clone());
                json!({ "confirmed": offered.and_then(|sha| s.release(&sha)).map(|r| r.version) })
            }
            Action::UpdateNow => {
                let asked = match &core.phase {
                    Phase::Available(Available::Update { sha256, .. } | Available::Switch { sha256, .. }) => Some(sha256.clone()),
                    _ => None,
                };
                let switch = matches!(core.phase, Phase::Available(Available::Switch { .. }));
                let now = core.update_now();
                if off && now != UpdateNow::Nothing {
                    return Err(Failure::assert("off-updates-nothing", format!("{now:?}")));
                }
                if now == UpdateNow::Restart {
                    core.request_restart();
                }
                if let Some(sha) = asked {
                    if switch {
                        s.consented.insert(sha.clone());
                    }
                    s.asked = Some(sha);
                }
                json!(format!("{now:?}"))
            }
            Action::Edit { unsaved } => {
                s.unsaved = unsaved;
                json!(unsaved)
            }
            Action::Poll => {
                // As the window polls (updater/view.rs): Restart to update's final check done quits
                // (the person saves or discards what's unsaved); an update Update now asked for, once
                // staged, restarts; with Install right away, a staged update restarts when nothing's
                // unsaved.
                match core.take_restart() {
                    Some(Ok(())) => return quit(app, s, true),
                    Some(Err(why)) => return Ok(json!({ "restart": why })),
                    None => {}
                }
                let due = matches!(core.phase, Phase::Staged) && matches!(core.restart, Restart::Idle) && core.staged.as_ref().is_some_and(|u| s.asked.as_deref() == Some(u.sha256.as_str()));
                let took = core.take_install();
                if due && !took {
                    return Err(Failure::assert("update-now-installs-once-staged", format!("{:?}", s.asked)));
                }
                let ready = matches!(core.status((0, 0)), Status::Ready { .. });
                let restart = if took {
                    s.asked = None;
                    core.request_restart()
                } else if ready && s.mode == Mode::Now && !s.unsaved && !core.restarting() {
                    core.request_restart()
                } else {
                    false
                };
                json!({ "restart": restart })
            }
            Action::Quit => quit(app, s, false)?,
            Action::Launch { off } => {
                if let Some(Some(r)) = s.quit.take() {
                    s.running = r;
                }
                s.quit = None;
                s.off = off;
                s.worker = Worker::Waiting;
                s.asked = None;
                app.core = Core::new(if off { Phase::Off(Off::Disabled) } else { Phase::Idle });
                app.staged = None;
                json!({ "running": s.running.version, "off": off })
            }
        };
        Ok(reply)
    }

    fn check(&self, app: &Updater, ctx: &Ctx<State>) -> Result<(), Failure> {
        let s = &ctx.state;
        if s.quit.is_some() {
            return Ok(());
        }
        let core = &app.core;
        let status = core.status((0, 0));
        if s.off {
            expect_eq!("off-never-checks", format!("{status:?}"), format!("{:?}", Status::Off(Off::Disabled)));
            expect_eq!("off-stages-nothing", core.staged.is_some(), false);
        }
        match &status {
            Status::Switch { channel, .. } if *channel == s.home() => return Err(Failure::assert("switch-to-another-channel", channel.clone())),
            Status::Downloading { .. } if !matches!(s.worker, Worker::Downloading { .. }) => return Err(Failure::assert("downloading-while-it-downloads", format!("{:?}", s.worker))),
            Status::Ready { version } => expect_eq!("ready-is-staged", Some(version), core.staged.as_ref().map(|u| &u.version)),
            Status::Failed(why) if core.staged.is_some() => return Err(Failure::assert("failed-keeps-the-staged-update", why.clone())),
            _ => {}
        }
        Ok(())
    }

    fn observe(&self, app: &Updater) -> Value {
        json!({ "status": format!("{:?}", app.core.status((0, 0))), "staged": app.core.staged.as_ref().map(|u| &u.version), "restarting": app.core.restarting(), "install_requested": app.core.install_requested })
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![common::test(UpdatesTest)]
}
