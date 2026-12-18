//! The updater's state under one lock (`Core`, Hex's), and what a check's decision does with it
//! (`plan`): no I/O and nothing else of the app's, so the tear tests drive them headless
//! (`tear/src/updates.rs`). `mod.rs` does the fetching, downloading and staging around them.

use super::platform;
use super::protocol::{self, Decision, Target};
use std::collections::BTreeMap;

/// The default channel for every install (including `0.0.0-dev-*`) when `updates.channel` is unset.
pub const DEFAULT_CHANNEL: &str = "stable";
pub const CHANNELS: [&str; 2] = ["stable", "dev"];

/// The channel a build was published on: `dev` for a dev build (`0.0.0-dev-<run>`, as the Release
/// workflow numbers them), else `stable`. Determines which channel's sequence space
/// `READER_RELEASE_SEQUENCE` belongs to and what channel `User-Agent` reports.
pub fn build_channel(version: &str) -> &'static str {
    if version.starts_with("0.0.0-dev-") { "dev" } else { "stable" }
}

/// The value to persist for `updates.channel` when the user picks `picked` in Settings:
/// `None` for the universal default (`"stable"`), `Some("dev")` for `"dev"`.
pub fn channel_setting_value(picked: &str) -> Option<String> {
    (picked != DEFAULT_CHANNEL && CHANNELS.contains(&picked)).then(|| picked.to_owned())
}

/// Resolves the channel to check from an optional `updates.channel` setting: all builds (including
/// `0.0.0-dev-*`) default to `stable` when unset so launch-day dev installs graduate onto `stable`
/// automatically, while explicit `updates.channel = "dev"` stays on `dev`.
pub fn resolve_channel(setting: Option<&str>) -> &'static str {
    setting
        .and_then(|c| CHANNELS.iter().copied().find(|&known| known == c))
        .unwrap_or(DEFAULT_CHANNEL)
}

/// The channel this install follows without requiring a switch confirmation:
/// - `stable` builds always anchor to `stable` (switching to `dev` requires confirmation).
/// - `dev` builds (`0.0.0-dev-*`) anchor to `dev` only when `updates.channel` is explicitly
///   `"dev"`; when unset (or `"stable"`), they anchor to `stable` so launch-day installs graduate
///   automatically instead of stalling on `Status::Switch`.
pub fn follow_channel(version: &str, setting: Option<&str>) -> &'static str {
    if build_channel(version) == "dev" && setting == Some("dev") {
        "dev"
    } else {
        DEFAULT_CHANNEL
    }
}

/// Why this copy never checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Off {
    /// Built from a checkout, or a test build.
    Source,
    /// `READER_DISABLE_UPDATES=1` for this launch (benchmarks, test runs).
    Disabled,
    /// An administrator turned updates off (`DisableUpdates`).
    Managed,
}

/// Why this install can't replace itself, so an update links to its download instead. Each
/// platform names its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum Why {
    /// macOS: the app is somewhere it can't replace itself (read-only, or translocated).
    ReadOnly,
    /// Linux: not installed by the installer (no receipt), or by a package; Windows: not the
    /// setup's install (the portable app, a copy elsewhere).
    NotInstalled,
}

/// What the window shows of the updater.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Off(Off),
    Checking,
    /// Nothing to do: `checked` once a check finished this launch.
    Current { checked: bool },
    Failed(String),
    /// A release this install can apply, not downloaded (automatic downloads are off).
    Available { version: String },
    Downloading { version: String, percent: Option<u32> },
    Ready { version: String },
    /// A release this install can't apply itself: Download update.
    Download { version: String, why: Why },
    /// The channel setting names another channel, whose release waits for the person to confirm.
    Switch { channel: String, version: String },
}

#[derive(Clone, Debug)]
pub(super) enum Phase {
    Off(Off),
    Idle,
    /// Checking the channel's manifest. `confirmed` holds the SHA-256 of a release the person just
    /// asked for (another channel's, or one not downloaded yet), for this one check.
    Checking { confirmed: Option<String> },
    Available(Available),
    Downloading { version: String },
    /// `Core::staged` waits for a restart.
    Staged,
    /// Installed at quit; terminal, so no later check can undo it.
    Applied,
    Error(String),
}

#[derive(Clone, Debug)]
pub(super) enum Available {
    /// Not downloaded until the person picks Update now.
    Update { version: String, sha256: String },
    Download { version: String, url: String, why: Why },
    Switch { channel: String, version: String, sha256: String },
}

/// A staged update and the SHA-256 of the target it came from, which tells a later check whether
/// the channel still offers that release.
#[derive(Clone, Debug)]
pub(super) struct StagedUpdate {
    pub(super) staged: platform::Staged,
    pub(super) sha256: String,
    pub(super) version: String,
    /// The manifest `sequence` it came from: staging it sets this install's floor.
    pub(super) sequence: u64,
    /// The channel checked when it was staged.
    pub(super) channel: String,
}

/// What Update now does at this stage.
#[derive(Debug, PartialEq, Eq)]
pub enum UpdateNow {
    /// It downloads (or is downloading), then installs: `take_install` says when.
    Wait,
    /// It's staged: restart into it (the quit asks about unsaved changes first).
    Restart,
    /// This install can't update itself: open its download.
    Open(String),
    Nothing,
}

#[derive(Debug, Default)]
pub(super) enum Restart {
    #[default]
    Idle,
    /// Restart to update was pressed: the worker checks once more, then says the app may quit.
    Requested,
    Done(Result<(), String>),
}

/// All mutable updater state under one lock, so phase changes, staging, switch confirmation and
/// restarts are atomic (Hex's `Core`).
pub(super) struct Core {
    pub(super) phase: Phase,
    pub(super) staged: Option<StagedUpdate>,
    /// The channel the latest check looked at.
    pub(super) last_channel: Option<String>,
    pub(super) checked: bool,
    pub(super) restart: Restart,
    /// Update now was picked before the update was staged: install it once it is.
    pub(super) install_requested: bool,
    /// Check for updates, a switch confirmed, or a check asked for mid-download; cleared when the
    /// worker wakes.
    pub(super) check_requested: bool,
    pub(super) stop: bool,
    /// Each channel's highest manifest `sequence` this install has taken; a manifest under its
    /// channel's floor is a rollback. Channels count independently (`dev` runs ahead of `stable`).
    pub(super) floors: BTreeMap<String, u64>,
}

impl Core {
    /// State that starts with the floors a previous launch persisted.
    pub(super) fn with_floors(phase: Phase, floors: BTreeMap<String, u64>) -> Core {
        Core { phase, staged: None, last_channel: None, checked: false, restart: Restart::Idle, install_requested: false, check_requested: false, stop: false, floors }
    }

    pub(super) fn restarting(&self) -> bool {
        matches!(self.restart, Restart::Requested)
    }

    /// The floor the channel being checked may not go under.
    pub(super) fn floor(&self, channel: &str) -> Option<u64> {
        self.floors.get(channel).copied()
    }

    /// Raises `channel`'s rollback floor to at least `sequence`, never lowering an existing one.
    pub(super) fn raise_floor(&mut self, channel: &str, sequence: u64) {
        let floor = self.floors.entry(channel.to_owned()).or_default();
        *floor = (*floor).max(sequence);
    }

    /// T07-001: if an unstamped fresh install has no floor on its home channel yet and a check
    /// confirms the channel's manifest matches this running build (`up_to_date`), anchor the
    /// home-channel floor at that manifest's sequence so later replayed manifests are rejected as
    /// rollbacks. Never overrides an already-established (build-stamped or adopted) floor.
    pub(super) fn anchor_home_floor(&mut self, channel: &str, home: &str, decision: &Decision, sequence: u64) -> bool {
        if channel == home
            && self.floor(channel).is_none()
            && matches!(decision, Decision::None { reason: "up_to_date" })
        {
            self.raise_floor(channel, sequence);
            true
        } else {
            false
        }
    }

    pub(super) fn status(&self, progress: (u64, u64)) -> Status {
        let ready = || Status::Ready { version: self.staged.as_ref().map(|s| s.version.clone()).unwrap_or_default() };
        match &self.phase {
            Phase::Off(off) => Status::Off(*off),
            Phase::Applied | Phase::Staged => ready(),
            // A staged update stays offered while a check or download looks for a newer one, and
            // through Restart to update's final check (the window shows it restarting).
            Phase::Checking { .. } | Phase::Downloading { .. } if self.staged.is_some() => ready(),
            Phase::Checking { .. } => Status::Checking,
            Phase::Idle => Status::Current { checked: self.checked },
            Phase::Error(why) => Status::Failed(why.clone()),
            Phase::Downloading { version } => {
                let (done, total) = progress;
                Status::Downloading { version: version.clone(), percent: (total > 0).then(|| (done * 100 / total).min(99) as u32) }
            }
            Phase::Available(Available::Update { version, .. }) => Status::Available { version: version.clone() },
            Phase::Available(Available::Download { version, why, .. }) => Status::Download { version: version.clone(), why: *why },
            Phase::Available(Available::Switch { channel, version, .. }) => Status::Switch { channel: channel.clone(), version: version.clone() },
        }
    }

    /// Asks for a check now. Mid-download it's queued without leaving `Downloading`.
    pub(super) fn request_check(&mut self) -> bool {
        match &self.phase {
            Phase::Off(_) | Phase::Applied => return false,
            Phase::Staged | Phase::Downloading { .. } | Phase::Checking { .. } => {}
            Phase::Idle | Phase::Error(_) | Phase::Available(_) => self.phase = Phase::Checking { confirmed: None },
        }
        self.check_requested = true;
        true
    }

    pub(super) fn confirm_switch(&mut self) -> bool {
        let Phase::Available(Available::Switch { sha256, .. }) = &self.phase else { return false };
        self.phase = Phase::Checking { confirmed: Some(sha256.clone()) };
        self.check_requested = true;
        true
    }

    /// Update now: what it does at this stage.
    pub(super) fn update_now(&mut self) -> UpdateNow {
        if self.staged.is_some() && !matches!(self.phase, Phase::Available(_)) {
            return UpdateNow::Restart;
        }
        match &self.phase {
            Phase::Available(Available::Update { sha256, .. } | Available::Switch { sha256, .. }) => {
                self.phase = Phase::Checking { confirmed: Some(sha256.clone()) };
                self.install_requested = true;
                self.check_requested = true;
                UpdateNow::Wait
            }
            Phase::Downloading { .. } | Phase::Checking { .. } => {
                self.install_requested = true;
                UpdateNow::Wait
            }
            Phase::Available(Available::Download { url, .. }) => UpdateNow::Open(url.clone()),
            Phase::Off(_) | Phase::Idle | Phase::Error(_) | Phase::Staged | Phase::Applied => UpdateNow::Nothing,
        }
    }

    /// Update now was picked and the update is now staged: once, true.
    pub(super) fn take_install(&mut self) -> bool {
        let ready = self.install_requested && self.staged.is_some() && matches!(self.phase, Phase::Staged);
        if ready {
            self.install_requested = false;
        }
        ready
    }

    pub(super) fn request_restart(&mut self) -> bool {
        if self.restarting() || matches!(self.phase, Phase::Applied) {
            return false;
        }
        let ready = matches!(self.phase, Phase::Staged) || (self.staged.is_some() && matches!(self.phase, Phase::Checking { .. } | Phase::Downloading { .. }));
        if !ready {
            return false;
        }
        self.restart = Restart::Requested;
        self.install_requested = false;
        if matches!(self.phase, Phase::Staged) {
            self.phase = Phase::Checking { confirmed: None };
        }
        self.check_requested = true;
        true
    }

    /// Restart to update's outcome, once: `Ok` when the app should quit now, into the update.
    pub(super) fn take_restart(&mut self) -> Option<Result<(), String>> {
        if !matches!(self.restart, Restart::Done(_)) {
            return None;
        }
        match std::mem::take(&mut self.restart) {
            Restart::Done(r) => Some(r),
            _ => None,
        }
    }

    pub(super) fn begin_check(&mut self) -> (bool, Option<StagedUpdate>, Option<String>) {
        let confirmed = match &mut self.phase {
            Phase::Checking { confirmed } => confirmed.take(),
            Phase::Off(_) | Phase::Applied => None,
            _ => {
                self.phase = Phase::Checking { confirmed: None };
                None
            }
        };
        (self.restarting(), self.staged.clone(), confirmed)
    }

    /// Drops the staged update when it's of neither `channel`, the one a check looks at, nor `home`,
    /// this build's own: another channel's release the person switched to, then went back on.
    /// Installed at quit, it would put them on the channel they left (the setting unset, as their
    /// build's own). Returned, to be removed.
    pub(super) fn drop_abandoned_switch(&mut self, channel: &str, home: &str) -> Option<StagedUpdate> {
        if matches!(self.phase, Phase::Applied | Phase::Off(_)) {
            return None;
        }
        self.staged.take_if(|s| s.channel != channel && s.channel != home)
    }

    /// A check found the channel's current release is the running build again (a bad release
    /// pulled) or a version the service withdrew: the staged update is dropped, so neither a quit
    /// nor Restart to update installs it. One a quit already installed stays (the quit holds the
    /// lock until it's done). Returned, to be removed.
    pub(super) fn drop_rolled_back(&mut self, decision: &Decision) -> Option<StagedUpdate> {
        if matches!(self.phase, Phase::Applied | Phase::Off(_)) || !matches!(decision, Decision::None { reason: "up_to_date" | "revoked" }) {
            return None;
        }
        self.staged.take()
    }

    /// The check's download begins (unless a quit already installed what was staged).
    pub(super) fn start_download(&mut self, version: &str) {
        if !matches!(self.phase, Phase::Applied | Phase::Off(_)) {
            self.phase = Phase::Downloading { version: version.to_owned() };
        }
    }

    /// Adopts a newly staged release unless a quit already installed another.
    pub(super) fn adopt(&mut self, update: StagedUpdate) -> bool {
        if matches!(self.phase, Phase::Applied | Phase::Off(_)) {
            return false;
        }
        // Taking a release raises its channel's floor: a later manifest below it is a rollback.
        let floor = self.floors.entry(update.channel.clone()).or_default();
        *floor = (*floor).max(update.sequence);
        self.staged = Some(update);
        true
    }

    /// A check ended with the phase it found, or failed: a staged update stays offered.
    pub(super) fn finish(&mut self, result: Result<Phase, String>, restarting: bool) {
        let next = match result {
            Ok(next) => next,
            Err(why) if self.staged.is_none() => Phase::Error(why),
            Err(_) => Phase::Staged,
        };
        if restarting { self.finish_restart(next) } else { self.finish_check(next) }
    }

    fn finish_check(&mut self, next: Phase) {
        self.checked = true;
        // Restart to update was pressed during this check: the next check, which starts at once,
        // is its final one.
        if self.restarting() || matches!(self.phase, Phase::Applied | Phase::Off(_)) {
            return;
        }
        self.phase = next;
    }

    /// Restart to update's final check ran, whatever it found: the app may quit into the newest
    /// staged update (`on_quit` installs it).
    fn finish_restart(&mut self, next: Phase) {
        self.checked = true;
        self.restart = Restart::Done(if self.staged.is_some() { Ok(()) } else { Err("no update is ready".into()) });
        if !matches!(self.phase, Phase::Applied) {
            self.phase = if self.staged.is_some() { Phase::Staged } else { next };
        }
    }

    /// The app is quitting: the staged update to install now, unless `install` is false (Install
    /// updates is Ask me and this isn't Restart to update). Once installed, nothing replaces it.
    pub(super) fn quit(&mut self, install: bool) -> Option<StagedUpdate> {
        if matches!(self.phase, Phase::Applied | Phase::Off(_)) || !install {
            return None;
        }
        let update = self.staged.clone()?;
        self.phase = Phase::Applied;
        Some(update)
    }
}

/// What a check does with the protocol's decision.
#[derive(Debug)]
pub(super) enum Plan {
    /// Nothing to download: the phase the check ends in (`Idle` prunes old downloads).
    Phase(Phase),
    /// A release for another distribution than direct, which this app never names: the website.
    Website { version: String, why: Why },
    /// A release this install can't apply itself: Update now opens its download.
    Link { version: String, why: Why },
    /// Download the target, check it and stage it.
    Download { version: String, target: Target },
}

/// The check's decision, given what's staged, the channel checked, whether this install can only
/// link to its download, the automatic downloads setting, whether it's Restart to update's final
/// check, and the release the person just asked for.
pub(super) fn plan(decision: Decision, staged: Option<&StagedUpdate>, channel: &str, download_only: Option<Why>, auto_download: bool, restarting: bool, confirmed: Option<&str>) -> Result<Plan, String> {
    Ok(match decision {
        Decision::Reject { reason } => return Err(format!("the update manifest was rejected: {reason}")),
        Decision::None { .. } | Decision::Install { .. } if staged.is_some_and(|s| !replaces_staged(&decision, &s.sha256)) => Plan::Phase(Phase::Staged),
        Decision::None { .. } => Plan::Phase(Phase::Idle),
        // Only for another distribution than direct, which this app never names.
        Decision::Notify { version, .. } => Plan::Website { version, why: download_only.unwrap_or(Why::NotInstalled) },
        Decision::Install { reason: protocol::Reason::Switch, version, target } if download_only.is_none() && confirmed != Some(target.sha256.as_str()) => {
            Plan::Phase(Phase::Available(Available::Switch { channel: channel.to_owned(), version, sha256: target.sha256 }))
        }
        // Automatic downloads off: offered until the person picks Update now (Restart to update's
        // final check takes it, since they asked to update).
        Decision::Install { version, target, .. } if download_only.is_none() && !auto_download && !restarting && confirmed != Some(target.sha256.as_str()) => {
            Plan::Phase(Phase::Available(Available::Update { version, sha256: target.sha256 }))
        }
        Decision::Install { version, target, .. } => match download_only {
            Some(why) => Plan::Link { version, why },
            None => Plan::Download { version, target },
        },
    })
}

/// Whether `decision` replaces the staged update: only a different release this install takes by
/// itself does. A rollout that hasn't reached it, an unconfirmed switch or the same release keeps it;
/// the running build again drops it first (`Core::drop_rolled_back`).
pub(super) fn replaces_staged(decision: &Decision, staged_sha256: &str) -> bool {
    matches!(decision, Decision::Install { reason: protocol::Reason::Update | protocol::Reason::Required, target, .. } if target.sha256 != staged_sha256)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn staged(version: &str, sequence: u64, channel: &str) -> StagedUpdate {
        StagedUpdate { staged: platform::Staged::dummy(), sha256: "a".repeat(64), version: version.into(), sequence, channel: channel.into() }
    }

    fn manifest(channel: &str, version: &str, sequence: u64) -> String {
        serde_json::json!({
            "schema": 1, "app": "app", "artifact": "desktop", "channel": channel, "sequence": sequence,
            "published_at": "2026-12-04T00:00:00Z",
            "release": {
                "version": version, "rollout_percent": 100, "distributions": [{ "kind": "direct" }],
                "targets": { "linux-x64": { "url": "/release/app/files/a/app.zip", "sha256": "a".repeat(64), "size": 1 } }
            }
        })
        .to_string()
    }

    /// T10-F1: floors are per channel, so a dev build at 50 can still switch to stable at 10.
    /// A later dev 49 is under dev's own floor and stays a rollback, never downloaded.
    #[test]
    fn sequence_floors_are_per_channel_and_only_rise() {
        let mut c = Core::with_floors(Phase::Idle, BTreeMap::new());
        assert_eq!(c.floor("dev"), None);
        assert!(c.adopt(staged("0.0.0-dev-50", 50, "dev")));
        assert_eq!(c.floor("dev"), Some(50));
        assert_eq!(c.floor("stable"), None);

        let install = |home: &str, checked: &str, version: &str| protocol::Install {
            version: version.into(), target: "linux-x64".into(), distribution: "direct".into(),
            rollout_bucket: 0, sha256: None, channel: Some(home.into()),
            highest_sequence: c.floor(checked),
        };

        // stable counts from zero: its sequence 10 is a switch a dev build may take.
        let stable = manifest("stable", "0.1.0", 10);
        assert!(matches!(
            protocol::decide("app", "desktop", "stable", &stable, &install("dev", "stable", "0.0.0-dev-50")),
            Decision::Install { reason: protocol::Reason::Switch, .. }
        ));

        // dev 49 is below dev's floor: a rollback, never downloaded.
        let dev = manifest("dev", "0.0.0-dev-49", 49);
        assert!(matches!(
            protocol::decide("app", "desktop", "dev", &dev, &install("dev", "dev", "0.0.0-dev-50")),
            Decision::None { reason: "rollback" }
        ));

        // The floor never falls.
        assert!(c.adopt(staged("0.0.0-dev-49", 49, "dev")));
        assert_eq!(c.floor("dev"), Some(50));
    }
}
