//! The window's media: one playback machine for every open document, and the platform player
//! behind each clip it decides to play.
//!
//! [`Playback`] is the pure decision (PR 2's `reader_core::media::machine`): it owns what plays
//! where and why, takes one event at a time and answers with [`Effect`]s. This module is its
//! executor: it opens the bytes a `Prepare` names, creates the platform player, carries `Play`,
//! `Pause`, `Seek`, volume, mute and looping to it, and feeds `Opened`, `Ended` and
//! `BackendError` back in. Everything the window draws or asks for goes through the methods
//! below; the UI never touches a player.
//!
//! What this host keeps that the machine doesn't:
//!
//! * **A handle to each live player.** The machine holds one inside its `Live` phase, but its
//!   effects name only a ticket, so `Play` and `Pause` need the host's own clone.
//! * **The documents.** `Prepare` names a source, not a `Document`; opening it is the host's
//!   work, and it happens off the window's thread on native (between frames on the web, which
//!   has no threads: it decodes there or nowhere).
//! * **The person's answers.** A host a person accepted this session (never written anywhere)
//!   isn't asked about again, and a dismissed prompt stays dismissed until the clip is clicked.
//! * **When to wake.** `WakeAt` becomes [`MediaHost::next_wake`], which the window turns into its
//!   own timer.
//!
//! Nothing here performs a network request. A clip a document carries plays from its bytes; a
//! clip on the web is never fetched: the consent dialog names its host, and "Open in browser"
//! hands the link to the system's browser (a later clip from the same host goes there without
//! asking again). That is the policy stated plainly in the security model: document content
//! never causes a request.

use super::backend::{ActiveClip, ClipBackend, ClipSource, ClipState, MediaFit};
#[cfg(not(target_arch = "wasm32"))]
use crate::background;
use reader_core::media::machine::{Effect, Effects, Event, MediaKey, OnScreen, Playback, Status, Ticket, WindowMode};
use reader_core::media::{DocRights, MediaAction, MediaKind, MediaRepeat, MediaRendition, MediaSource, TempFile};
use reader_core::Document;
use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

/// The consent prompt a window is showing: which clip asked, the URI (never drawn raw) and the
/// host it names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ask {
    pub key: MediaKey,
    pub uri: String,
    /// `open_url::display_host`'s punycode host, when the URI is one this app may ask about.
    pub host: Option<String>,
}

/// One clip the host is driving: the machine's ticket (which fences stale answers) and the
/// player.
struct Live {
    ticket: Ticket,
    clip: ActiveClip,
    /// Whether `Opened` was reported: `Ended` means nothing before it.
    opened: bool,
}

/// What a `Prepare` hands back from the thread that opened it.
struct Prepared {
    ticket: Ticket,
    key: MediaKey,
    result: Result<ActiveClip, String>,
}

/// A window's media: the playback machine, the documents it reads clips from, and the players.
pub struct MediaHost {
    playback: Playback<ActiveClip>,
    docs: BTreeMap<u64, Document>,
    /// Hosts a person accepted this session. Never written to disk: closing the app asks again.
    allowed_hosts: HashSet<String>,
    live: BTreeMap<MediaKey, Live>,
    /// `Prepare` results, filled off the window's thread and drained on it.
    prepared: Arc<Mutex<Vec<Prepared>>>,
    /// The prompt a window shows, and the clips whose prompt it dismissed.
    ask: Option<Ask>,
    dismissed: HashSet<MediaKey>,
    /// A remote clip the person agreed to open (now or earlier this session), for the window to
    /// hand to the system's browser: never fetched here.
    open: Option<String>,
    waker: Option<rune::Waker>,
    /// The earliest instant the machine asked to be woken at (`WakeAt`), in milliseconds.
    wake_at: Option<u64>,
    /// Global mute across every embedded audio/video clip (not per sound).
    global_muted: bool,
    /// In-flight `Prepare` rekeys across document overlay swaps (old key -> current key).
    rekeys: BTreeMap<MediaKey, MediaKey>,
}

impl Default for MediaHost {
    fn default() -> Self {
        Self::new()
    }
}

impl MediaHost {
    pub fn new() -> Self {
        Self {
            playback: Playback::new(reader_core::media::machine::Caps::default()),
            docs: BTreeMap::new(),
            allowed_hosts: HashSet::new(),
            live: BTreeMap::new(),
            prepared: Arc::new(Mutex::new(Vec::new())),
            ask: None,
            dismissed: HashSet::new(),
            open: None,
            waker: None,
            wake_at: None,
            global_muted: false,
            rekeys: BTreeMap::new(),
        }
    }

    // ---- what the window owns ------------------------------------------------

    /// A document is open: its media can be prepared from now on. Called on open, and again
    /// after a save replaces the document.
    pub fn add_document(&mut self, doc: Document) {
        self.docs.insert(doc.id(), doc);
    }

    /// The window's waker, so a player's state change arrives without the UI polling for it.
    pub fn set_waker(&mut self, waker: rune::Waker) {
        self.waker = Some(waker.clone());
        for live in self.live.values() {
            live.clip.set_waker(waker.clone());
        }
    }

    /// The start of a frame. The web build revokes the object URL of a clip the last frame
    /// unmounted here, one frame after the tree stopped drawing it; everywhere else this is a
    /// no-op.
    pub fn begin_frame(&mut self) {
        #[cfg(target_arch = "wasm32")]
        super::web_source::drain_retired();
    }

    // ---- reading the machine -------------------------------------------------

    pub fn playback(&self) -> &Playback<ActiveClip> {
        &self.playback
    }

    pub fn status(&self, key: &MediaKey) -> Option<Status> {
        self.playback.status(key)
    }

    pub fn window(&self, key: &MediaKey) -> Option<WindowMode> {
        self.playback.window(key)
    }

    pub fn is_playing(&self, key: &MediaKey) -> bool {
        self.playback.is_playing(key)
    }

    pub fn is_muted(&self, key: &MediaKey) -> bool {
        self.global_muted || self.playback.is_muted(key).unwrap_or(false)
    }

    pub fn global_muted(&self) -> bool {
        self.global_muted
    }

    /// True while any clip across any open document is actively playing.
    pub fn any_playing(&self) -> bool {
        self.playback.keys().any(|k| self.playback.status(&k) == Some(Status::Playing))
    }

    /// Mute or unmute all embedded media globally (live clips and any clip opened afterwards).
    pub fn set_global_muted(&mut self, muted: bool) {
        self.global_muted = muted;
        let keys: Vec<MediaKey> = self.playback.keys().collect();
        for key in keys {
            self.run(Event::SetMuted { key, muted });
        }
        for live in self.live.values_mut() {
            live.clip.set_muted(muted);
        }
    }

    pub fn toggle_global_mute(&mut self) {
        self.set_global_muted(!self.global_muted);
    }

    #[cfg(test)]
    pub(crate) fn drive_test_open(&mut self, key: MediaKey, rendition: Arc<MediaRendition>, clip: ActiveClip) -> Ticket {
        let _ = reader_core::media::machine::step(&mut self.playback, Event::Media { key, rendition });
        let fx = reader_core::media::machine::step(&mut self.playback, Event::Activate { key, user_gesture: true });
        let ticket = fx
            .into_iter()
            .find_map(|e| match e {
                Effect::Prepare { ticket, .. } => Some(ticket),
                _ => None,
            })
            .expect("Prepare ticket");
        self.live.insert(key, Live { ticket, clip: clip.clone(), opened: true });
        self.run(Event::Opened { ticket, clip, duration: Some(6.0) });
        ticket
    }

    #[cfg(test)]
    pub(crate) fn drive_test_ended(&mut self, ticket: Ticket) {
        self.run(Event::Ended { ticket });
    }

    /// The live player, for a view to draw its surface. `None` before `Opened`: the poster stays.
    pub fn clip(&self, key: &MediaKey) -> Option<&ActiveClip> {
        self.live.get(key).map(|live| &live.clip)
    }

    /// The frames of a playing video, if it has any (audio clips return `None`).
    pub fn surface(&self, key: &MediaKey) -> Option<rune::NativeSurface> {
        self.clip(key).and_then(ClipBackend::surface)
    }

    /// The picture's own size once known: the element's aspect ratio comes from here.
    pub fn natural_size(&self, key: &MediaKey) -> Option<(u32, u32)> {
        self.clip(key).and_then(ClipBackend::natural_size)
    }

    /// How `/F` says the picture fills its box.
    pub fn fit(&self, key: &MediaKey) -> MediaFit {
        self.playback.rendition(key).map(|r| MediaFit::from_core(r.play.fit)).unwrap_or_default()
    }

    /// The position to draw in the transport: the player's own while it is live (what is heard,
    /// not what was asked for), the machine's otherwise.
    pub fn position(&self, key: &MediaKey) -> f64 {
        self.clip(key).map(ClipBackend::time).or_else(|| self.playback.position(key)).unwrap_or(0.0)
    }

    pub fn duration(&self, key: &MediaKey) -> Option<f64> {
        self.clip(key).and_then(ClipBackend::duration).or_else(|| self.playback.rendition(key).and_then(|r| r.play.duration_sec))
    }

    /// The remote-media prompt a window shows, if one is waiting for the person.
    pub fn ask(&self) -> Option<&Ask> {
        self.ask.as_ref()
    }

    /// The instant the machine wants to be woken at (an inline video's off-screen dwell), in
    /// milliseconds on the window's clock. The window arms one timer from it.
    pub fn next_wake(&self) -> Option<u64> {
        self.wake_at
    }

    // ---- what the page and the person ask for --------------------------------

    /// A page's media was read (or an edit added some): the machine learns it once, cheaply.
    pub fn announce(&mut self, key: MediaKey, rendition: Arc<MediaRendition>) {
        self.run(Event::Media { key, rendition });
    }

    /// The person clicked the clip (or pressed Space on it): prepare it, or resume, or ask about
    /// its host first if the clip is on the web.
    pub fn activate(&mut self, key: MediaKey) {
        self.dismissed.remove(&key);
        if let Some(Status::BlockedExternal { uri }) = self.playback.status(&key) {
            let host = crate::open_url::display_host(&uri);
            // A host the person accepted this session is not asked about again: the clip goes
            // to the browser as the first one from it did.
            if host.as_ref().is_some_and(|h| self.allowed_hosts.contains(h)) {
                self.ask = None;
                self.open = Some(uri.to_string());
                return;
            }
            self.ask = Some(Ask { key, uri: uri.to_string(), host });
            self.run(Event::Activate { key, user_gesture: true });
            return;
        }
        self.run(Event::Activate { key, user_gesture: true });
    }

    /// Play/pause, as Space and the transport bar's main button do. An idle or blocked clip is
    /// activated (which prepares it); a playing, paused or ended one is toggled.
    pub fn toggle_play(&mut self, key: MediaKey) {
        match self.playback.status(&key) {
            Some(Status::Playing | Status::Paused | Status::Ended) => {
                self.run(Event::Execute { key, command: Arc::from("playPause"), args: Vec::new(), user_gesture: true });
            }
            _ => self.activate(key),
        }
    }

    /// Move to `seconds`.
    pub fn seek(&mut self, key: MediaKey, seconds: f64) {
        self.run(Event::Seek { key, seconds });
    }

    /// While a scrub is dragged: the player jumps without telling the machine, which keeps a
    /// pointer sample from writing the machine's position 60 times a second. The release calls
    /// [`seek`](Self::seek).
    pub fn seek_fast(&mut self, key: MediaKey, seconds: f64) {
        if let Some(live) = self.live.get_mut(&key) {
            live.clip.seek(seconds, false);
        }
    }

    pub fn toggle_mute(&mut self, key: MediaKey) {
        // Mute is global across all embedded sounds: toggling any clip toggles global mute.
        let _ = key;
        self.toggle_global_mute();
    }

    pub fn set_window_mode(&mut self, key: MediaKey, window: WindowMode) {
        self.run(Event::SetWindow { key, window });
    }

    /// The inline close: stop, release the player, and leave the poster. The page's media must be
    /// announced again (which a tab does when it next reads the page) before the clip is playable.
    pub fn close_clip(&mut self, key: MediaKey) {
        self.ask = None;
        self.dismissed.remove(&key);
        self.run(Event::Close { key });
    }

    /// Stop and release every active clip across all open documents (when Audio and video is
    /// switched off in Settings). Keeps the open document map so re-enabling works at once.
    pub fn stop_all(&mut self) {
        self.ask = None;
        self.open = None;
        self.dismissed.clear();
        let keys: Vec<MediaKey> = self.playback.keys().collect();
        for key in keys {
            self.run(Event::Close { key });
        }
    }

    /// The person accepted the remote-media prompt ("Open in browser"): the host is remembered
    /// for this session and the URI handed back for the system's browser. The clip stays
    /// blocked in the machine: this app never streams it.
    pub fn open_external(&mut self, key: MediaKey) -> Option<String> {
        let ask = self.ask.take().filter(|a| a.key == key)?;
        self.allowed_hosts.insert(ask.host?);
        Some(ask.uri)
    }

    /// A remote clip from a host accepted earlier this session, for the system's browser.
    pub fn take_open(&mut self) -> Option<String> {
        self.open.take()
    }

    /// The person closed the prompt: nothing is fetched, and it doesn't come back until the clip
    /// is clicked again.
    pub fn dismiss_prompt(&mut self, key: MediaKey) {
        self.ask = None;
        self.dismissed.insert(key);
    }

    /// The keys the viewport shows, for the machine's inline-video off-screen dwell.
    pub fn on_page_visibility(&mut self, doc: u64, keys: &[MediaKey], now_ms: u64) {
        self.run(Event::PageVisibility { doc, on_screen: OnScreen::new(keys), now_ms });
    }

    /// Virtual time advanced (a clock, a tick or a test's step).
    pub fn on_tick(&mut self, now_ms: u64) {
        self.wake_at = None;
        self.run(Event::Tick { now_ms });
    }

    /// A tab or window with this document went to the background.
    pub fn on_tab_hidden(&mut self, doc: u64) {
        self.run(Event::TabHidden { doc });
    }

    /// A document was closed: its slots stop and their players are released.
    pub fn on_document_closed(&mut self, doc: u64) {
        self.run(Event::DocumentClosed { doc });
        self.docs.remove(&doc);
        self.rekeys.retain(|old_k, new_k| old_k.doc != doc && new_k.doc != doc);
    }

    /// Replace `old`'s document handle with `new` after an edit/overlay swap: surviving clips in
    /// `remap` keep playing under their new keys, while removed or replaced clips stop cleanly.
    pub fn on_document_replaced(&mut self, old: &Document, new: &Document, remap: &[(MediaKey, MediaKey)]) {
        self.docs.insert(new.id(), new.clone());
        let map: BTreeMap<MediaKey, MediaKey> = remap.iter().copied().collect();
        self.run(Event::DocumentReplaced { old_doc: old.id(), new_doc: new.id(), remap: remap.to_vec() });
        let mut moved = Vec::new();
        for (&old_key, &new_key) in &map {
            if let Some(mut live) = self.live.remove(&old_key) {
                live.ticket = Ticket { key: new_key, generation: live.ticket.generation };
                moved.push((new_key, live));
            }
            self.rekeys.insert(old_key, new_key);
        }
        for (new_key, live) in moved {
            self.live.insert(new_key, live);
        }
        if let Ok(mut prepared) = self.prepared.lock() {
            for p in prepared.iter_mut() {
                if let Some(&new_key) = map.get(&p.key) {
                    p.key = new_key;
                    p.ticket.key = new_key;
                }
            }
        }
        self.docs.remove(&old.id());
    }

    /// A click action the core decoded for this clip (`/S /Rendition`, `/S /Movie`, `/S /Sound`,
    /// `/S /RichMediaExecute`). `user_gesture` is false for a page open or a hover, which never
    /// starts playback.
    pub fn dispatch_action(&mut self, key: MediaKey, action: &MediaAction, user_gesture: bool) {
        match action {
            MediaAction::Rendition { op: Some(op), rendition, .. } => {
                self.run(Event::Rendition { key, op: *op, rendition: rendition.as_ref().map(|r| Arc::new((**r).clone())), user_gesture });
            }
            // `/OP` absent is a scripted path: reported by the inspector, never played.
            MediaAction::Rendition { op: None, .. } => {}
            MediaAction::Movie { op, .. } => {
                use reader_core::media::{MovieOp, RenditionOp};
                let op = match op {
                    MovieOp::Play => RenditionOp::Play,
                    MovieOp::Stop => RenditionOp::Stop,
                    MovieOp::Pause => RenditionOp::Pause,
                    MovieOp::Resume => RenditionOp::Resume,
                };
                self.run(Event::Rendition { key, op, rendition: None, user_gesture });
            }
            MediaAction::Sound { sound, params, volume, repeat, .. } => {
                // A sound action names a `/Sound` object outside the annotation: it plays as that
                // object's audio rendition, at the action's volume and repetition.
                let rendition = MediaRendition {
                    source: MediaSource::LegacySound { obj: *sound, params: *params },
                    kind: MediaKind::Audio,
                    play: reader_core::media::MediaPlayParams { volume: *volume, repeat: if *repeat { MediaRepeat::Forever } else { MediaRepeat::Times(1.0) }, ..Default::default() },
                    window: reader_core::media::MediaWindow::Hidden,
                    temp_file: TempFile::Never,
                };
                self.run(Event::Rendition { key, op: reader_core::media::RenditionOp::Play, rendition: Some(Arc::new(rendition)), user_gesture });
            }
            MediaAction::RichMediaExecute { command, args, .. } => {
                let args = args
                    .iter()
                    .map(|a| match a {
                        reader_core::media::RichMediaArg::Number(n) => *n,
                        reader_core::media::RichMediaArg::Bool(b) => f64::from(u8::from(*b)),
                        reader_core::media::RichMediaArg::String(_) => 0.0,
                    })
                    .collect();
                self.run(Event::Execute { key, command: Arc::from(command.as_str()), args, user_gesture });
            }
        }
    }

    // ---- the frame's work ----------------------------------------------------

    /// Drain the answers `Prepare` produced, carry players' transitions into the machine, and run
    /// what the machine asks for. `true` when what the window draws changed.
    pub fn poll(&mut self) -> bool {
        let before = self.playback.revision();
        self.drain_prepared();
        let mut events = Vec::new();
        for live in self.live.values_mut() {
            if !live.clip.poll() {
                continue;
            }
            let ticket = live.ticket;
            if live.clip.take_autoplay_blocked() && live.opened {
                events.push(Event::AutoplayBlocked { ticket });
                continue;
            }
            match live.clip.state() {
                // The first picture (or the preroll) landed: the machine can play it.
                ClipState::Ready | ClipState::Playing if !live.opened => {
                    live.opened = true;
                    events.push(Event::Opened { ticket, clip: live.clip.clone(), duration: live.clip.duration() });
                }
                ClipState::Ended if live.opened => events.push(Event::Ended { ticket }),
                ClipState::Failed(message) => events.push(Event::BackendError { ticket, message: Arc::from(message.as_str()) }),
                _ => {}
            }
        }
        for event in events {
            self.run(event);
        }
        self.playback.revision() != before
    }

    fn drain_prepared(&mut self) {
        let mut prepared = {
            let mut prepared = self.prepared.lock().unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut *prepared)
        };
        for prepared in prepared.drain(..) {
            self.accept(prepared);
        }
    }

    /// Take one `Prepare`'s answer: a player to keep, or a sentence for the clip's card.
    fn accept(&mut self, mut prepared: Prepared) {
        // Resolve any overlay rekeys that landed while this clip was preparing off-thread.
        while let Some(&next) = self.rekeys.get(&prepared.key) {
            prepared.key = next;
            prepared.ticket.key = next;
        }
        // A generation that moved on (a second click, a close, or clip removal) makes this answer
        // stale: the player drops here and releases its stream.
        if self.playback.ticket(&prepared.key) != Some(prepared.ticket) {
            return;
        }
        match prepared.result {
            Ok(mut clip) => {
                // Rune's video player starts muted; the machine's `Opened` only says so when the
                // slot is muted, so the player takes the global + slot mute state here, before it plays.
                let muted = self.is_muted(&prepared.key);
                if self.global_muted {
                    self.run(Event::SetMuted { key: prepared.key, muted: true });
                }
                clip.set_muted(muted);
                if let Some(waker) = &self.waker {
                    clip.set_waker(waker.clone());
                }
                self.live.insert(prepared.key, Live { ticket: prepared.ticket, clip, opened: false });
            }
            Err(message) => self.run(Event::BackendError { ticket: prepared.ticket, message: Arc::from(message.as_str()) }),
        }
    }

    /// One event in, its effects performed.
    fn run(&mut self, event: Event<ActiveClip>) {
        let fx = reader_core::media::machine::step(&mut self.playback, event);
        self.execute(fx);
    }

    fn execute(&mut self, fx: Effects<Effect<ActiveClip>>) {
        for effect in fx {
            match effect {
                Effect::Prepare { ticket, key, source } => self.prepare(ticket, key, source),
                Effect::Play { ticket } => self.with(ticket, |clip| clip.play()),
                Effect::Pause { ticket } => self.with(ticket, |clip| clip.pause()),
                Effect::Seek { ticket, seconds } => self.with(ticket, |clip| clip.seek(seconds, true)),
                Effect::SetVolume { ticket, volume } => self.with(ticket, |clip| clip.set_volume(volume)),
                Effect::SetMuted { ticket, muted } => self.with(ticket, |clip| clip.set_muted(muted)),
                Effect::SetLooping { ticket, looping } => {
                    // A player loops by itself only over a whole clip: a `/S` section or a
                    // `start`/`duration` is the machine's to repeat (it seeks to the section's
                    // start), and a player looping to 0 would play outside it.
                    let whole = self.playback.rendition(&ticket.key).is_some_and(|r| {
                        matches!(r.play.repeat, MediaRepeat::Forever) && r.play.start_sec.unwrap_or(0.0) <= 0.0 && r.play.end_sec.is_none()
                    });
                    self.with(ticket, |clip| clip.set_looping(looping && whole));
                }
                Effect::StopAndRelease { ticket, clip } => {
                    self.live.remove(&ticket.key);
                    // Both handles go now: the machine's (here) and the host's (above), which is
                    // what runs the player's own teardown (stop, close, unlink, revoke).
                    drop(clip);
                }
                Effect::PromptExternalUrl { key, uri } => {
                    let host = crate::open_url::display_host(&uri);
                    if host.as_ref().is_some_and(|h| self.allowed_hosts.contains(h)) {
                        self.ask = None;
                        self.open = Some(uri.to_string());
                    } else if !self.dismissed.contains(&key) {
                        self.ask = Some(Ask { key, uri: uri.to_string(), host });
                    }
                }
                // The clip's own status says it (`Status::Unsupported`, `Status::Failed`), and its
                // card reads it there: one card per clip, not the last one's alone.
                Effect::ShowUnsupported { .. } | Effect::ShowError { .. } => {}
                Effect::WakeAt { ms } => {
                    self.wake_at = Some(self.wake_at.map_or(ms, |at| at.min(ms)));
                }
            }
        }
    }

    fn with(&mut self, ticket: Ticket, f: impl FnOnce(&mut ActiveClip)) {
        if let Some(live) = self.live.get_mut(&ticket.key)
            && live.ticket == ticket
        {
            f(&mut live.clip);
        }
    }

    /// Open the bytes a `Prepare` names, off the window's thread, and hand the player back
    /// through [`MediaHost::poll`].
    fn prepare(&mut self, ticket: Ticket, key: MediaKey, source: MediaSource) {
        let Some(rendition) = self.playback.rendition(&key).cloned() else { return };
        let refusal = match &source {
            // A clip on the web is never fetched: the consent dialog names its host and the card
            // says where the media is. The phones stream these through their own players.
            MediaSource::ExternalUrl { .. } => Some("this clip is on the web, which this app doesn't stream: open it from its link".to_string()),
            MediaSource::ExternalFile { .. } => Some("this clip is a separate file, which isn't opened".to_string()),
            MediaSource::Unsupported { reason } => Some(reason.clone()),
            MediaSource::Embedded { .. } | MediaSource::LegacySound { .. } => None,
        };
        if let Some(message) = refusal {
            self.run(Event::BackendError { ticket, message: Arc::from(message.as_str()) });
            return;
        }
        let Some(doc) = self.docs.get(&key.doc).cloned() else {
            self.run(Event::BackendError { ticket, message: Arc::from("the document was closed") });
            return;
        };
        let rights: DocRights = doc.rights();
        let temp = rendition.temp_file;
        let kind = rendition.kind;

        // The web has no threads: the work runs here, in this frame, which is the same place
        // Rune's task queue would have run it a moment later.
        #[cfg(target_arch = "wasm32")]
        {
            let result = open(&doc, &source, rights, temp, kind);
            self.accept(Prepared { ticket, key, result });
        }

        #[cfg(not(target_arch = "wasm32"))]
        {
            let prepared = self.prepared.clone();
            let waker = self.waker.clone();
            // Decoding a clip is milliseconds, but a 200 MiB stream read through a filter is not:
            // of the window's thread.
            let _ = background::spawn("media-open", move || {
                let result = open(&doc, &source, rights, temp, kind);
                prepared.lock().unwrap_or_else(PoisonError::into_inner).push(Prepared { ticket, key, result });
                if let Some(waker) = waker {
                    waker();
                }
            });
        }
    }
}

/// The document's bytes as a player, or the sentence that says why not.
fn open(doc: &Document, source: &MediaSource, rights: DocRights, temp: TempFile, kind: MediaKind) -> Result<ActiveClip, String> {
    let stream = doc.open_media_stream(source, rights, temp).map_err(|e| e.to_string())?;
    let source = ClipSource::new(kind, Arc::new(stream), temp.allows_temp_file(rights));
    ActiveClip::open(source)
}