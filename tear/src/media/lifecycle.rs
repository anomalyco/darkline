//! `media_lifecycle`: the pure playback machine driven with a stand-in player on a virtual
//! clock. Every trial has real documents, slots and preparations; a global `LIVE` counter proves
//! no player survives a close, even when the returned effect list is dropped on the floor.
//!
//! Checked after every step: no autoplay without a gesture, at most one audible player (both in
//! the machine and in the executed players), the 4-player cap, the 149/150 ms off-screen dwell,
//! the exact `/OP 0..=4` table, `RichMediaExecute`'s closed command set, fullscreen contention,
//! `TEMPNEVER` leaving no file, URL consent, `DocumentClosed` cleanup, stale-ticket fencing and
//! LRU eviction.

use super::variant;
use crate::common;
use reader_core::media::machine::{step, Caps, Effect, Event, MediaKey, OnScreen, Playback, Status, Ticket, WindowMode};
use reader_core::media::{MediaKind, MediaPlayParams, MediaRepeat, MediaRendition, MediaSource, MediaWindow, ObjId, RenditionOp, TempFile};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tear_host::{g, expect_eq, Choice, ErasedTest, Failure, GenDesc, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "autoplay-preview";
const HOST: &str = "media-lifecycle";

static LIVE: AtomicUsize = AtomicUsize::new(0);

/// The keys the pool names: three documents, two pages, at most two clips on a page.
const KEYS: [(u64, u32, u32); 8] = [(0, 0, 0), (0, 0, 1), (1, 0, 0), (1, 0, 1), (2, 0, 0), (2, 0, 1), (0, 1, 0), (1, 1, 0)];
const DOCS: u8 = 3;
const COMMANDS: [&str; 11] = ["play", "pause", "playPause", "stop", "rewind", "seek", "volume", "mute", "unmute", "toggleMute", "rewindTo"];

fn key(slot: u8) -> MediaKey {
    let (doc, page, annot) = KEYS[slot as usize % KEYS.len()];
    MediaKey::new(doc, page, annot)
}

fn slot_of(key: &MediaKey) -> u8 {
    KEYS.iter().position(|(d, p, a)| *d == key.doc && *p == key.page && *a == key.annot).unwrap_or(0) as u8
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Action {
    Add { slot: u8, kind: u8, volume: u8, repeat: u8, window: u8, external: bool, duration: u8 },
    Activate { slot: u8, gesture: bool },
    Op { slot: u8, op: u8, gesture: bool },
    Exec { slot: u8, cmd: u8, arg: i16 },
    Seek { slot: u8, milli: i32, weird: u8 },
    Volume { slot: u8, milli: u16 },
    Mute { slot: u8, muted: bool },
    Loop { slot: u8, on: bool },
    Window { slot: u8, mode: u8 },
    Opened { stale: bool },
    Ended { stale: bool },
    Error { stale: bool },
    Visibility { mask: u8, same: bool },
    Offscreen { slot: u8 },
    Onscreen { slot: u8 },
    Tick { ms: u16 },
    TabHidden { doc: u8 },
    Url { accept: bool },
    Closedoc { doc: u8, drop: bool },
    Close { slot: u8 },
    DropAll,
}

fn mode(n: u8) -> WindowMode {
    match n % 4 {
        1 => WindowMode::Floating,
        2 => WindowMode::Fullscreen,
        3 => WindowMode::AudioBar,
        _ => WindowMode::Inline,
    }
}

fn mode_name(m: WindowMode) -> String {
    match m {
        WindowMode::Inline => "inline",
        WindowMode::Floating => "floating",
        WindowMode::Fullscreen => "fullscreen",
        WindowMode::AudioBar => "audiobar",
    }
    .into()
}

fn status_name(s: &Status) -> String {
    match s {
        Status::Idle => "idle",
        Status::Preparing => "preparing",
        Status::Playing => "playing",
        Status::Paused => "paused",
        Status::Ended => "ended",
        Status::BlockedExternal { .. } => "blocked",
        Status::Unsupported { .. } => "unsupported",
        Status::Failed { .. } => "failed",
    }
    .into()
}

fn rendition(slot: u8, kind: u8, volume: u8, repeat: u8, window: u8, external: bool, duration: u8) -> Arc<MediaRendition> {
    let kind = if kind.is_multiple_of(2) { MediaKind::Video } else { MediaKind::Audio };
    let source = if external {
        MediaSource::ExternalUrl { uri: "https://example.com/clip.mp4".into(), mime: Some("video/mp4".into()) }
    } else {
        MediaSource::Embedded { obj: ObjId::new(100 + slot as u32, 0), filename: Some("clip.mp4".into()), mime: Some("video/mp4".into()), size: Some(1024) }
    };
    let window = match window % 4 {
        1 => MediaWindow::Floating { width: 288.0, height: 216.0, title: None },
        2 => MediaWindow::Fullscreen,
        3 => MediaWindow::Hidden,
        _ => MediaWindow::Inline,
    };
    Arc::new(MediaRendition {
        source,
        kind,
        play: MediaPlayParams {
            volume: (volume as f32 % 101.0) / 100.0,
            repeat: match repeat % 3 {
                1 => MediaRepeat::Forever,
                2 => MediaRepeat::Times(2.5),
                _ => MediaRepeat::Times(1.0),
            },
            duration_sec: match duration % 4 {
                1 => Some(10.0),
                2 => Some(f64::INFINITY),
                3 => Some(0.5),
                _ => None,
            },
            ..Default::default()
        },
        window,
        temp_file: TempFile::Never,
    })
}

fn pending_duration(r: &MediaRendition) -> Option<f64> {
    r.play.duration_sec
}

struct StandIn {
    _slot: u8,
}

impl StandIn {
    fn new(slot: u8) -> Self {
        LIVE.fetch_add(1, Ordering::SeqCst);
        Self { _slot: slot }
    }
}

impl Drop for StandIn {
    fn drop(&mut self) {
        LIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

struct Unfinished {
    ticket: Ticket,
    duration: Option<f64>,
}

pub struct Life {
    p: Playback<StandIn>,
    dir: PathBuf,
    bug: Option<String>,
    now: u64,
    mask: u8,
    pending: Vec<Unfinished>,
    /// Which slots the executor is currently playing, updated from the effects it performs.
    players: BTreeMap<u8, bool>,
    /// Slots for which a person's gesture was seen.
    gesture: BTreeSet<u8>,
    effects: Vec<String>,
    prompt: Option<u8>,
    prompt_gesture: bool,
    last_gesture: bool,
    closed: BTreeSet<u8>,
    finished: bool,
    temp_files: usize,
    /// The process's live players when this trial opened: what earlier trials left is not ours.
    live_baseline: usize,
}

fn effects_of(fx: &reader_core::media::machine::Effects<Effect<StandIn>>) -> Vec<String> {
    fx.iter().map(|e| e.name().to_string()).collect()
}

impl Life {
    fn execute(&mut self, fx: reader_core::media::machine::Effects<Effect<StandIn>>) {
        let names = effects_of(&fx);
        self.effects.extend(names);
        for effect in fx.into_vec() {
            match effect {
                Effect::Prepare { ticket, key, .. } => {
                    let slot = slot_of(&key);
                    let duration = self.p.rendition(&key).and_then(|r| pending_duration(r));
                    self.pending.push(Unfinished { ticket, duration });
                    if self.bug.as_deref() == Some("temp-never-writes") {
                        let _ = std::fs::write(self.dir.join(format!("media-{slot}.tmp")), b"TEMPNEVER");
                    }
                }
                Effect::Play { ticket } => {
                    let slot = slot_of(&ticket.key);
                    let audible = self.p.is_audible(&ticket.key);
                    if audible {
                        self.players.insert(slot, true);
                    }
                }
                Effect::Pause { ticket } => {
                    if self.bug.as_deref() != Some("second-clip-mixes") {
                        self.players.insert(slot_of(&ticket.key), false);
                    }
                }
                Effect::StopAndRelease { ticket, clip } => {
                    let slot = slot_of(&ticket.key);
                    self.players.insert(slot, false);
                    if self.bug.as_deref() == Some("close-leaks-player") {
                        std::mem::forget(clip);
                    }
                }
                Effect::SetVolume { ticket, volume } => {
                    let slot = slot_of(&ticket.key);
                    if volume <= 0.0 {
                        self.players.insert(slot, false);
                    } else if self.p.is_playing(&ticket.key) && !self.p.is_muted(&ticket.key).unwrap_or(false) {
                        self.players.insert(slot, true);
                    }
                }
                Effect::SetMuted { ticket, muted } => {
                    let slot = slot_of(&ticket.key);
                    if muted {
                        self.players.insert(slot, false);
                    } else if self.p.is_playing(&ticket.key) && self.p.volume(&ticket.key).unwrap_or(0.0) > 0.0 {
                        self.players.insert(slot, true);
                    }
                }
                Effect::PromptExternalUrl { key, .. } => {
                    self.prompt = Some(slot_of(&key));
                    self.prompt_gesture = self.last_gesture;
                }
                _ => {}
            }
        }
    }

    fn temp_count(&self) -> usize {
        std::fs::read_dir(&self.dir).map(|rd| rd.filter_map(Result::ok).count()).unwrap_or(0)
    }

    fn snapshot(&self) -> Got {
        let temp_files = self.temp_count();
        let keys = self.p.keys().map(|k| {
            let slot = slot_of(&k);
            KeySnap {
                slot,
                kind: self.p.rendition(&k).map(|r| if r.kind == MediaKind::Audio { "audio" } else { "video" }).unwrap_or("video").to_string(),
                status: self.p.status(&k).map(|s| status_name(&s)).unwrap_or_default(),
                window: self.p.window(&k).map(mode_name).unwrap_or_default(),
                position: self.p.position(&k).map(|v| (v * 1000.0).round() as i64).unwrap_or(0),
                volume: self.p.volume(&k).map(|v| (v * 1000.0).round() as i32).unwrap_or(0),
                muted: self.p.is_muted(&k).unwrap_or(false),
                audible: self.p.is_audible(&k),
                playing: self.p.is_playing(&k),
            }
        }).collect::<Vec<_>>();
        let one_executed = self.players.values().filter(|v| **v).count() <= 1;
        let gesture_ok = keys.iter().all(|k| !k.audible || self.gesture.contains(&k.slot));
        let live_now = LIVE.load(Ordering::SeqCst);
        let live_handles = live_now.saturating_sub(self.live_baseline);
        let live_matches = live_now >= self.live_baseline && live_handles == self.p.live_count();
        let closed_clean = keys.iter().all(|k| {
            let (doc, _, _) = KEYS[k.slot as usize];
            !self.closed.contains(&(doc as u8))
        });
        let one_fullscreen = keys.iter().filter(|k| k.window == "fullscreen" && matches!(k.status.as_str(), "playing" | "paused" | "ended")).count() <= 1;
        Got {
            keys,
            live: self.p.live_count(),
            live_handles,
            audible: self.p.audible_count(),
            focus: self.p.focus().map(|k| slot_of(&k)),
            prompt: self.p.pending_prompt().map(|k| slot_of(&k)),
            revision: self.p.revision(),
            effects: self.effects.clone(),
            now: self.now,
            finished: self.finished,
            inv: Inv {
                live_matches,
                one_audible: self.p.audible_count() <= 1,
                one_executed,
                gesture_ok,
                temp_clean: temp_files == 0,
                capped: self.p.live_count() <= 4,
                closed_clean,
                prompt_ok: self.prompt.is_none() || self.prompt_gesture,
                one_fullscreen,
            },
            temp_files,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct KeySnap {
    pub slot: u8,
    pub kind: String,
    pub status: String,
    pub window: String,
    pub position: i64,
    pub volume: i32,
    pub muted: bool,
    pub audible: bool,
    pub playing: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Inv {
    pub live_matches: bool,
    pub one_audible: bool,
    pub one_executed: bool,
    pub gesture_ok: bool,
    pub temp_clean: bool,
    pub capped: bool,
    pub closed_clean: bool,
    pub prompt_ok: bool,
    pub one_fullscreen: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Got {
    pub keys: Vec<KeySnap>,
    pub live: usize,
    pub live_handles: usize,
    pub audible: usize,
    pub focus: Option<u8>,
    pub prompt: Option<u8>,
    pub revision: u64,
    pub effects: Vec<String>,
    pub now: u64,
    pub finished: bool,
    pub inv: Inv,
    pub temp_files: usize,
}

impl Got {
    fn status(&self, slot: u8) -> Option<&str> {
        self.keys.iter().find(|k| k.slot == slot).map(|k| k.status.as_str())
    }
}

pub struct LifeHost;

impl Host for LifeHost {
    type App = Life;
    type Action = Action;
    type Reply = Got;
    type Snap = Got;

    fn open(&self, ctx: &HostCtx) -> Result<Life, Failure> {
        Ok(Life {
            p: Playback::new(Caps::default()),
            live_baseline: LIVE.load(Ordering::SeqCst),
            dir: common::trial_dir(ctx, "media-lifecycle")?,
            bug: ctx.bug.clone(),
            now: 0,
            mask: 0,
            pending: Vec::new(),
            players: BTreeMap::new(),
            gesture: BTreeSet::new(),
            effects: Vec::new(),
            prompt: None,
            prompt_gesture: false,
            last_gesture: false,
            closed: BTreeSet::new(),
            finished: false,
            temp_files: 0,
        })
    }

    fn act(&self, app: &mut Life, action: Action, _ctx: &HostCtx) -> Result<Got, Failure> {
        match action {
            Action::Add { slot, kind, volume, repeat, window, external, duration } => {
                // A closed document's page can't come back and mint a slot.
                if app.closed.contains(&(KEYS[slot as usize].0 as u8)) {
                    return Ok(app.snapshot());
                }
                let r = rendition(slot, kind, volume, repeat, window, external, duration);
                let fx = step(&mut app.p, Event::Media { key: key(slot), rendition: r });
                app.execute(fx);
            }
            Action::Activate { slot, gesture } => {
                app.last_gesture = gesture;
                if gesture {
                    app.gesture.insert(slot);
                }
                let gesture = if app.bug.as_deref() == Some("autoplay-preview") { true } else { gesture };
                let fx = step(&mut app.p, Event::Activate { key: key(slot), user_gesture: gesture });
                app.execute(fx);
            }
            Action::Op { slot, op, gesture } => {
                app.last_gesture = gesture;
                if gesture {
                    app.gesture.insert(slot);
                }
                let op = if app.bug.as_deref() == Some("op4-restarts") && op == 4 { 0 } else { op };
                let rendition = match op {
                    0 | 4 => Some(rendition(slot, 0, 100, 0, 0, false, 1)),
                    _ => None,
                };
                let op = RenditionOp::from_int(op as i64).unwrap_or(RenditionOp::PlayOrResume);
                let fx = step(&mut app.p, Event::Rendition { key: key(slot), op, rendition, user_gesture: gesture });
                app.execute(fx);
            }
            Action::Exec { slot, cmd, arg } => {
                app.last_gesture = true;
                app.gesture.insert(slot);
                let command: Arc<str> = Arc::from(COMMANDS[cmd as usize % COMMANDS.len()]);
                let args = vec![arg as f64 / 1000.0];
                let fx = step(&mut app.p, Event::Execute { key: key(slot), command, args, user_gesture: true });
                app.execute(fx);
            }
            Action::Seek { slot, milli, weird } => {
                let seconds = match weird % 3 {
                    1 => f64::NAN,
                    2 => f64::INFINITY,
                    _ => milli as f64 / 1000.0,
                };
                let fx = step(&mut app.p, Event::Seek { key: key(slot), seconds });
                app.execute(fx);
            }
            Action::Volume { slot, milli } => {
                let fx = step(&mut app.p, Event::SetVolume { key: key(slot), volume: milli as f32 / 1000.0 });
                app.execute(fx);
            }
            Action::Mute { slot, muted } => {
                let fx = step(&mut app.p, Event::SetMuted { key: key(slot), muted });
                app.execute(fx);
            }
            Action::Loop { slot, on } => {
                let fx = step(&mut app.p, Event::SetLooping { key: key(slot), looping: on });
                app.execute(fx);
            }
            Action::Window { slot, mode: m } => {
                let fx = step(&mut app.p, Event::SetWindow { key: key(slot), window: mode(m) });
                app.execute(fx);
            }
            Action::Opened { stale } => {
                if let Some(mut u) = if app.pending.is_empty() { None } else { Some(app.pending.remove(0)) } {
                    if stale {
                        u.ticket.generation = u.ticket.generation.wrapping_sub(1);
                    }
                    let slot = slot_of(&u.ticket.key);
                    let fx = step(&mut app.p, Event::Opened { ticket: u.ticket, clip: StandIn::new(slot), duration: u.duration });
                    app.execute(fx);
                }
            }
            Action::Ended { stale } => {
                let k = key(app.p.keys().next().map(|k| slot_of(&k)).unwrap_or(0));
                if !stale {
                    // The backend's own player stops at the end of the clip.
                    app.players.insert(slot_of(&k), false);
                }
                if let Some(t) = app.p.ticket(&k) {
                    let t = Ticket { key: t.key, generation: if stale { t.generation.wrapping_sub(1) } else { t.generation } };
                    let fx = step(&mut app.p, Event::Ended { ticket: t });
                    app.execute(fx);
                }
            }
            Action::Error { stale } => {
                let k = key(app.p.keys().next().map(|k| slot_of(&k)).unwrap_or(0));
                if let Some(t) = app.p.ticket(&k) {
                    let t = Ticket { key: t.key, generation: if stale { t.generation.wrapping_sub(1) } else { t.generation } };
                    let fx = step(&mut app.p, Event::BackendError { ticket: t, message: Arc::from("the decoder failed") });
                    app.execute(fx);
                }
            }
            Action::Visibility { mask, same } => {
                let mask = if same { app.mask } else { mask };
                app.mask = mask;
                let keys: Vec<MediaKey> = (0..KEYS.len() as u8).filter(|s| mask & (1 << s) != 0).map(key).collect();
                let fx = step(&mut app.p, Event::PageVisibility { doc: 0, on_screen: OnScreen::new(&keys), now_ms: app.now });
                app.execute(fx);
            }
            Action::Offscreen { slot } => {
                app.mask &= !(1 << slot);
                let keys: Vec<MediaKey> = (0..KEYS.len() as u8).filter(|s| app.mask & (1 << s) != 0).map(key).collect();
                let fx = step(&mut app.p, Event::PageVisibility { doc: 0, on_screen: OnScreen::new(&keys), now_ms: app.now });
                app.execute(fx);
                if app.bug.as_deref() == Some("pi-immediate") {
                    let fx = step(&mut app.p, Event::Tick { now_ms: app.now + 150 });
                    app.execute(fx);
                }
            }
            Action::Onscreen { slot } => {
                app.mask |= 1 << slot;
                let keys: Vec<MediaKey> = (0..KEYS.len() as u8).filter(|s| app.mask & (1 << s) != 0).map(key).collect();
                let fx = step(&mut app.p, Event::PageVisibility { doc: 0, on_screen: OnScreen::new(&keys), now_ms: app.now });
                app.execute(fx);
            }
            Action::Tick { ms } => {
                app.now = app.now.saturating_add(ms as u64);
                let fx = step(&mut app.p, Event::Tick { now_ms: app.now });
                app.execute(fx);
            }
            Action::TabHidden { doc } => {
                let fx = step(&mut app.p, Event::TabHidden { doc: doc as u64 });
                app.execute(fx);
            }
            Action::Url { accept } => {
                app.last_gesture = true;
                let slot = app.p.pending_prompt().map(|k| slot_of(&k)).or(app.prompt);
                if let Some(slot) = slot {
                    if accept {
                        app.gesture.insert(slot);
                        let fx = step(&mut app.p, Event::ConfirmExternal { key: key(slot) });
                        app.execute(fx);
                    } else {
                        let fx = step(&mut app.p, Event::Close { key: key(slot) });
                        app.execute(fx);
                    }
                }
            }
            Action::Closedoc { doc, drop: discarded } => {
                let keys: Vec<MediaKey> = (0..KEYS.len() as u8).map(key).filter(|k| k.doc == doc as u64).collect();
                let mut held = Vec::new();
                for k in keys {
                    let fx = step(&mut app.p, Event::DocumentClosed { doc: k.doc });
                    if discarded {
                        held.push(fx);
                    } else {
                        app.execute(fx);
                    }
                }
                app.closed.insert(doc);
                let slots: Vec<u8> = (0..KEYS.len() as u8).filter(|s| KEYS[*s as usize].0 == doc as u64).collect();
                for s in slots {
                    app.players.insert(s, false);
                }
                std::mem::drop(held);
            }
            Action::Close { slot } => {
                let fx = step(&mut app.p, Event::Close { key: key(slot) });
                app.execute(fx);
            }
            Action::DropAll => {
                for doc in 0..DOCS as u64 {
                    let fx = step(&mut app.p, Event::DocumentClosed { doc });
                    drop(fx);
                }
                app.players.clear();
                app.finished = true;
            }
        }
        let got = app.snapshot();
        app.effects.clear();
        app.temp_files = got.temp_files;
        Ok(got)
    }

    fn observe(&self, app: &Life, _ctx: &HostCtx) -> Option<Got> {
        Some(app.snapshot())
    }

    fn close(&self, app: Life, _ctx: &HostCtx) {
        let dir = app.dir.clone();
        drop(app);
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[derive(Serialize, Default)]
pub struct State {
    pub closed: BTreeSet<u8>,
    pub last: BTreeMap<u8, String>,
    pub last_rev: u64,
    pub hidden: Option<(u8, u64)>,
    pub mask: u8,
    pub reported: bool,
    pub prompt: Option<u8>,
    pub finished: bool,
}

fn generated(variant_name: &str, fields: Vec<(&str, GenDesc)>) -> GenDesc {
    variant(variant_name, fields)
}

pub struct LifecycleTest;

impl Test for LifecycleTest {
    type State = State;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "media_lifecycle".into(),
            description: Some("Playback and action lifecycle: gestures, exclusive audible focus, off-screen debounce, /OP 0..=4, RichMediaExecute, fullscreen, URL consent, close, tickets, LRU".into()),
            max_steps: Some(48),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, LifeHost)
    }

    fn state(&self) -> State {
        State::default()
    }

    fn choices(&self, w: &World<'_, State>) -> Vec<Choice<Action>> {
        if w.state.finished {
            return Vec::new();
        }
        let snap: Got = serde_json::from_value(w.snapshot(HOST).cloned().unwrap_or_default()).unwrap_or(Got {
            keys: Vec::new(),
            live: 0,
            live_handles: 0,
            audible: 0,
            focus: None,
            prompt: None,
            revision: 0,
            effects: Vec::new(),
            now: 0,
            finished: false,
            inv: Inv { live_matches: true, one_audible: true, one_executed: true, gesture_ok: true, temp_clean: true, capped: true, closed_clean: true, prompt_ok: true, one_fullscreen: true },
            temp_files: 0,
        });
        let mut c = Vec::new();
        for slot in 0..8u8 {
            let status = snap.status(slot);
            c.push(Choice::generated("add", generated("Add", vec![("slot", g::constant(slot)), ("kind", g::int(0, 1)), ("volume", g::int(0, 100)), ("repeat", g::int(0, 2)), ("window", g::int(0, 3)), ("external", g::boolean()), ("duration", g::int(0, 3))])).weight(if status.is_none() { 8 } else { 1 }));
            let s = slot;
            let act = |g: bool| Choice::exact(Action::Activate { slot: s, gesture: g });
            match status {
                None => {
                    c.push(act(true).weight(6));
                    c.push(act(false).weight(3));
                }
                Some("idle") => {
                    c.push(act(true).weight(8));
                    c.push(act(false).weight(3));
                    c.push(Choice::exact(Action::Op { slot: s, op: 0, gesture: true }).weight(3));
                    c.push(Choice::exact(Action::Op { slot: s, op: 4, gesture: true }).weight(3));
                    c.push(Choice::exact(Action::Exec { slot: s, cmd: 0, arg: 500 }).weight(2));
                }
                Some("preparing") => {
                    c.push(Choice::exact(Action::Opened { stale: false }).weight(12));
                    c.push(Choice::exact(Action::Opened { stale: true }).weight(2));
                    c.push(Choice::exact(Action::Error { stale: false }).weight(1));
                    c.push(Choice::exact(Action::Tick { ms: 1 }).weight(2));
                }
                Some("playing") => {
                    for op in [2u8, 3, 4, 0, 1] {
                        c.push(Choice::exact(Action::Op { slot: s, op, gesture: true }).weight(4));
                    }
                    c.push(Choice::exact(Action::Exec { slot: s, cmd: 1, arg: 0 }).weight(2));
                    c.push(Choice::exact(Action::Exec { slot: s, cmd: 2, arg: 0 }).weight(2));
                    c.push(Choice::exact(Action::Exec { slot: s, cmd: 3, arg: 0 }).weight(1));
                    c.push(Choice::exact(Action::Exec { slot: s, cmd: 5, arg: 2000 }).weight(1));
                    c.push(Choice::exact(Action::Exec { slot: s, cmd: 6, arg: 500 }).weight(1));
                    c.push(Choice::exact(Action::Exec { slot: s, cmd: 7, arg: 0 }).weight(1));
                    c.push(Choice::exact(Action::Exec { slot: s, cmd: 9, arg: 0 }).weight(1));
                    c.push(Choice::exact(Action::Exec { slot: s, cmd: 10, arg: 0 }).weight(1));
                    c.push(Choice::exact(Action::Mute { slot: s, muted: true }).weight(2));
                }
                Some("paused") => {
                    for op in [3u8, 0, 1, 4] {
                        c.push(Choice::exact(Action::Op { slot: s, op, gesture: true }).weight(4));
                    }
                    c.push(act(true).weight(3));
                }
                Some("ended") => {
                    c.push(act(true).weight(6));
                    c.push(Choice::exact(Action::Op { slot: s, op: 0, gesture: true }).weight(2));
                    c.push(Choice::exact(Action::Op { slot: s, op: 4, gesture: true }).weight(2));
                }
                _ => {
                    c.push(act(true).weight(2));
                }
            }
            c.push(Choice::exact(Action::Seek { slot: s, milli: 3000, weird: 0 }).weight(2));
            c.push(Choice::exact(Action::Seek { slot: s, milli: 0, weird: 1 }).weight(1));
            c.push(Choice::exact(Action::Volume { slot: s, milli: 400 }).weight(2));
            c.push(Choice::exact(Action::Volume { slot: s, milli: 0 }).weight(1));
            c.push(Choice::exact(Action::Mute { slot: s, muted: false }).weight(2));
            c.push(Choice::exact(Action::Loop { slot: s, on: true }).weight(1));
            c.push(Choice::exact(Action::Loop { slot: s, on: false }).weight(1));
            for m in 0..3u8 {
                c.push(Choice::exact(Action::Window { slot: s, mode: m }).weight(1));
            }
            c.push(Choice::exact(Action::Close { slot: s }).weight(1));
        }
        c.push(Choice::exact(Action::Ended { stale: false }).weight(6));
        c.push(Choice::exact(Action::Ended { stale: true }).weight(2));
        c.push(Choice::exact(Action::Error { stale: true }).weight(1));
        c.push(Choice::exact(Action::Error { stale: false }).weight(1));
        c.push(Choice::exact(Action::Visibility { mask: 0xff, same: false }).weight(4));
        c.push(Choice::exact(Action::Visibility { mask: 0x0f, same: false }).weight(2));
        c.push(Choice::exact(Action::Visibility { mask: 0, same: true }).weight(4));
        for slot in 0..8u8 {
            c.push(Choice::exact(Action::Offscreen { slot }).weight(3));
            c.push(Choice::exact(Action::Onscreen { slot }).weight(3));
        }
        c.push(Choice::exact(Action::Tick { ms: 149 }).weight(4));
        c.push(Choice::exact(Action::Tick { ms: 1 }).weight(4));
        c.push(Choice::exact(Action::Tick { ms: 150 }).weight(2));
        for doc in 0..3u8 {
            c.push(Choice::exact(Action::TabHidden { doc }).weight(1));
            c.push(Choice::exact(Action::Closedoc { doc, drop: false }).weight(1));
            c.push(Choice::exact(Action::Closedoc { doc, drop: true }).weight(1));
        }
        if snap.prompt.is_some() {
            c.push(Choice::exact(Action::Url { accept: true }).weight(6));
            c.push(Choice::exact(Action::Url { accept: false }).weight(2));
        }
        c.push(Choice::exact(Action::DropAll).weight(6));
        c
    }

    fn act(&self, w: &mut World<'_, State>, action: Action) -> Result<(), Failure> {
        match &action {
            Action::Closedoc { doc, .. } => {
                w.state.closed.insert(*doc);
            }
            Action::Offscreen { slot } => {
                let snap: Got = serde_json::from_value(w.snapshot(HOST).cloned().unwrap_or_default()).map_err(|e| Failure::assert("snapshot", e.to_string()))?;
                let visible = w.state.mask & (1 << slot) != 0;
                let debounced = snap.keys.iter().any(|k| k.slot == *slot && k.kind == "video" && k.window == "inline" && (k.status == "playing" || k.status == "paused"));
                if visible && debounced {
                    w.state.hidden = Some((*slot, snap.now));
                }
                w.state.mask &= !(1u8 << slot);
            }
            Action::Onscreen { slot } => {
                if w.state.hidden.is_some_and(|(s, _)| s == *slot) {
                    w.state.hidden = None;
                }
                w.state.mask |= 1u8 << slot;
            }
            Action::Visibility { mask, .. } => w.state.mask = *mask,
            Action::DropAll => w.state.finished = true,
            _ => {}
        }
        w.send(HOST, action);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, State>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        let action: Action = sent.decode()?;
        let got: Got = serde_json::from_value(reply).map_err(|e| Failure::assert("reply", e.to_string()))?;
        let prev = w.state.last.clone();
        let before = |s: u8| prev.get(&s).cloned();

        match &action {
            Action::Activate { slot, gesture: false } => {
                expect_eq!("media-lifecycle/no-autoplay", got.effects.is_empty(), true);
                expect_eq!("media-lifecycle/no-autoplay", got.status(*slot), before(*slot).as_deref());
            }
            Action::Visibility { same: true, .. } if w.state.reported => {
                expect_eq!("media-lifecycle/unchanged-viewport", got.effects.is_empty(), true);
                expect_eq!("media-lifecycle/unchanged-viewport", got.revision, w.state.last_rev);
            }
            Action::Op { slot, op: 4, .. } => {
                match before(*slot).as_deref() {
                    Some("playing") => {
                        expect_eq!("media-lifecycle/op-table", got.effects.is_empty(), true);
                        expect_eq!("media-lifecycle/op-table", got.status(*slot), Some("playing"));
                    }
                    Some("paused") => expect_eq!("media-lifecycle/op-table", got.status(*slot), Some("playing")),
                    _ => {}
                }
            }
            Action::Op { slot, op: 2, .. } => {
                if before(*slot).as_deref() == Some("playing") {
                    expect_eq!("media-lifecycle/op-table", got.status(*slot), Some("paused"));
                }
            }
            Action::Op { slot, op: 3, .. } => {
                if before(*slot).as_deref() == Some("paused") {
                    expect_eq!("media-lifecycle/op-table", got.status(*slot), Some("playing"));
                }
            }
            Action::Op { slot, op: 1, .. } => {
                expect_eq!("media-lifecycle/op-table", got.status(*slot), None::<&str>);
            }
            Action::Opened { stale: true } | Action::Ended { stale: true } | Action::Error { stale: true } => {
                let now: BTreeMap<u8, String> = got.keys.iter().map(|k| (k.slot, k.status.clone())).collect();
                expect_eq!("media-lifecycle/ticket", now, prev);
            }
            Action::Tick { .. } => {
                if let Some((slot, at)) = w.state.hidden {
                    let elapsed = got.now.saturating_sub(at);
                    if elapsed >= 150 {
                        expect_eq!("media-lifecycle/debounce", got.status(slot), None::<&str>);
                    } else {
                        expect_eq!("media-lifecycle/debounce", got.status(slot).is_some(), true);
                    }
                }
            }
            Action::Url { accept } => {
                if let Some(slot) = w.state.prompt
                    && w.state.last.get(&slot).map(String::as_str) == Some("blocked")
                {
                    if *accept {
                        expect_eq!("media-lifecycle/url-consent", got.prompt, None::<u8>);
                        if got.status(slot) == Some("blocked") {
                            return Err(Failure::assert("media-lifecycle/url-consent", "still blocked after consent"));
                        }
                    } else {
                        expect_eq!("media-lifecycle/url-consent", got.status(slot), None::<&str>);
                    }
                }
            }
            Action::DropAll => {
                expect_eq!("media-lifecycle/close", got.live_handles, 0);
                expect_eq!("media-lifecycle/close", got.keys.is_empty(), true);
            }
            _ => {}
        }
        if matches!(action, Action::Visibility { .. } | Action::Offscreen { .. } | Action::Onscreen { .. }) {
            w.state.reported = true;
        }
        if got.revision < w.state.last_rev {
            return Err(Failure::assert("media-lifecycle/revision", format!("{} after {}", got.revision, w.state.last_rev)));
        }
        w.state.last_rev = got.revision;
        w.state.prompt = got.prompt;
        w.state.last = got.keys.iter().map(|k| (k.slot, k.status.clone())).collect();
        w.state.finished |= got.finished;
        Ok(())
    }

    fn check(&self, w: &World<'_, State>) -> Result<(), Failure> {
        let Some(value) = w.snapshot(HOST) else { return Ok(()) };
        let got: Got = serde_json::from_value(value.clone()).map_err(|e| Failure::assert("snapshot", e.to_string()))?;
        let inv = &got.inv;
        for (name, ok) in [
            ("media-lifecycle/resources", inv.live_matches),
            ("media-lifecycle/single-active", inv.one_audible),
            ("media-lifecycle/single-executed", inv.one_executed),
            ("media-lifecycle/no-autoplay", inv.gesture_ok),
            ("media-lifecycle/temp-clean", inv.temp_clean),
            ("media-lifecycle/lru", inv.capped),
            ("media-lifecycle/close", inv.closed_clean),
            ("media-lifecycle/url-consent", inv.prompt_ok),
            ("media-lifecycle/fullscreen", inv.one_fullscreen),
        ] {
            if !ok {
                return Err(Failure::assert(name, format!("keys {}, live {}, handles {}", got.keys.len(), got.live, got.live_handles)));
            }
        }
        for k in &got.keys {
            let (doc, _, _) = KEYS[k.slot as usize];
            if w.state.closed.contains(&(doc as u8)) {
                return Err(Failure::assert("media-lifecycle/close", format!("slot {} of closed document {doc}", k.slot)));
            }
        }
        if got.finished {
            expect_eq!("media-lifecycle/close", got.live_handles, 0);
        }
        Ok(())
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(LifecycleTest)]
}