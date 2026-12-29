//! Media playback: the document's videos and sounds, and the window's controls for them.
//!
//! The decision of what plays where is `reader_core::media::machine` (pure, `tear`-tested);
//! [`host::MediaHost`] is its executor for a window, and each platform gets one player:
//!
//! | Module | Targets | What it plays |
//! |---|---|---|
//! | [`audio_clip`] | native (macOS, Windows, Linux) | audio decoded in memory (`AudioClipPlayer`) |
//! | [`gst`] | Linux | video and long audio (GStreamer, `dlopen`ed, `appsrc`) |
//! | [`rune_player`] | macOS, Windows | video and long audio (Rune's `Player`) |
//! | [`web_source`] | the browser | video and audio (a Blob in the page's media element) |
//!
//! [`backend`] is the common shape all four answer to. This file draws (top level, so
//! `scripts/guardrails.sh`'s English-literal scan reads every word it shows):
//!
//! * on a page at rest, the poster the renderer already drew, untouched, and a 28 pt play pill
//!   just outside its bottom-leading corner (a framed card where the PDF has no poster);
//! * a playing video's frames over its `/Rect`, its 32 pt transport bar along the foot;
//! * a sound (or a clip with no window of its own) in a 44 pt capsule at the bottom of the pane,
//!   so the pages stay readable while it plays;
//! * the floating panel and the in-window full screen;
//! * the remote-media question, and what a clip that won't play says under its rect.
//!
//! Nothing here exists on a page without media: `Document::has_media_on_page` answers from a
//! cache, and the page builders return before they allocate or add an element.

pub mod backend;
pub mod host;

#[cfg(not(target_arch = "wasm32"))]
pub mod audio_clip;
#[cfg(target_os = "linux")]
pub mod gst;
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub mod rune_player;
#[cfg(target_arch = "wasm32")]
pub mod web_source;

use crate::app::App;
use crate::tab::{Tab, View};
use host::MediaHost;
use reader_core::Document;
use reader_core::media::machine::{MediaKey, Status, WindowMode};
use reader_core::media::{MediaAction, MediaKind, MediaOrigin, MediaRendition, MediaSource, MediaTarget, PageMedia};
use reader_i18n::t;
use rune::{Color, Cursor, Direction, Drag, El, Icon, Live, Phase, Tx, col, el, icon, row, text};
use rune_kit::Kit;
use rune_theme_opencode::icons as ic;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

pub(crate) static PLAY: Icon = Icon { name: "media-play", view: 16.0, body: r#"<path d="M5 3.25L12.75 8L5 12.75Z" fill="currentColor" stroke="currentColor" stroke-linejoin="round"/>"# };
pub(crate) static PAUSE: Icon = Icon { name: "media-pause", view: 16.0, body: r#"<rect x="4" y="3.5" width="2.5" height="9" rx="0.75" fill="currentColor"/><rect x="9.5" y="3.5" width="2.5" height="9" rx="0.75" fill="currentColor"/>"# };
pub(crate) static SPEAKER: Icon = Icon {
    name: "media-speaker",
    view: 16.0,
    body: r#"<path d="M2.5 6H5L8.5 3V13L5 10H2.5Z" stroke="currentColor" stroke-linejoin="round"/><path d="M11 5.5C11.75 6.2 12.15 7.05 12.15 8C12.15 8.95 11.75 9.8 11 10.5" stroke="currentColor" stroke-linecap="round"/>"#,
};
pub(crate) static MUTED: Icon = Icon { name: "media-muted", view: 16.0, body: r#"<path d="M2.5 6H5L8.5 3V13L5 10H2.5Z" stroke="currentColor" stroke-linejoin="round"/><path d="M11 6.25L14 9.25M14 6.25L11 9.25" stroke="currentColor" stroke-linecap="round"/>"# };
static POP_OUT: Icon = Icon { name: "media-pop-out", view: 16.0, body: r#"<rect x="2.5" y="3.5" width="11" height="9" rx="1" stroke="currentColor"/><rect x="8" y="8" width="4" height="3" rx="0.5" fill="currentColor"/>"# };
static PUT_BACK: Icon = Icon { name: "media-put-back", view: 16.0, body: r#"<rect x="2.5" y="3.5" width="11" height="9" rx="1" stroke="currentColor"/><path d="M5 6.5V9.5H8M5 9.5L9.5 5.5" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round"/>"# };
static LEAVE_FULL: Icon = Icon { name: "media-leave-full", view: 16.0, body: r#"<path d="M6 2.5V6H2.5M10 2.5V6H13.5M13.5 10H10V13.5M6 13.5V10H2.5" stroke="currentColor" stroke-linecap="square"/>"# };

/// The pill at rest, the transport bar and the audio capsule: each a capsule (radius half its
/// height) with its items one inset (4) in, every shape inside concentric (DESIGN.md: bars).
const PILL: f32 = 28.0;
const BAR: f32 = 32.0;
const CAPSULE: f32 = 44.0;
const INSET: f32 = 4.0;
/// The play disc over a poster the pointer is on, and the poster-less card's play capsule.
const DISC: f32 = 44.0;
const CARD_PILL: f32 = 32.0;
/// The card's foot kept for its play capsule: the capsule and its 12 pt off the edge.
const CARD_FOOT: f32 = CARD_PILL + 12.0 + 4.0;
/// A titled pill's row: its glyph, its name (cut at 160) and their insets.
const TITLED_W: f32 = 200.0;
/// The audio capsule's widest.
const CAPSULE_MAX_W: f32 = 420.0;
/// The floating panel's picture: 320 wide, 180 high until the clip says its own shape, then as
/// high as that makes it, within 140–240.
const PANEL: [f32; 2] = [320.0, 180.0];
/// Narrower transport bars drop pop-out and full screen first, then mute (never greyed out).
const BAR_POP: f32 = 420.0;
const BAR_MUTE: f32 = 340.0;
/// The scrub's track and the seek step of ← and →.
const TRACK_H: f32 = 4.0;
const SEEK_STEP: f64 = 5.0;
/// A clip whose player isn't ready within this keeps its pill and shows a spinner in it
/// (DESIGN.md: keep the current view up to 150 ms, then show progress).
const BUSY_AFTER: f64 = 0.15;
/// The bar's time and fill move while a clip plays: the fill 10 times a second through a live
/// value (no layout), the time once a second (one rebuild).
const TICK: Duration = Duration::from_millis(100);
/// Places a flip's marks are kept at, beside the notes' (`edit::notes::layer`).
const MARK: usize = 1 << 30;
/// A sound action names a `/Sound` object, not an annotation: its slot's key is the object's
/// number above every annotation index a page can have.
const SOUND_SLOT: u32 = 1 << 31;

/// Where focus must be for the media keys (`keymap::Layer::Media`): the page's media, the audio
/// capsule, the floating panel or full screen.
pub const REGIONS: [&str; 4] = ["media", "media-bar", "media-panel", "media-full"];

/// The window's media: the playback machine's executor and what its controls show.
pub struct Media {
    pub host: MediaHost,
    /// The clip the pointer is over in the focused pane: its play disc shows, its bar stays up.
    hover: Option<MediaKey>,
    /// The clip the person last pressed: what the media keys act on.
    picked: Option<MediaKey>,
    /// The clip whose pill, picture or capsule has the keyboard: the keys act on it first.
    focused: Option<MediaKey>,
    /// The scrub being dragged: its position wins over the player's, whose 10 Hz tick would
    /// fight the pointer.
    seeking: Option<(MediaKey, f64)>,
    /// Each shown scrub's fill and track width, placed through a live value.
    tracks: Mutex<Vec<Track>>,
    /// The whole second each playing clip's time shows: the bar rebuilds when it changes.
    seconds: Vec<(MediaKey, u64)>,
    /// A clip preparing, since when (on the window's clock), and whether its spinner shows.
    busy: Option<(MediaKey, f64, bool)>,
    /// Where full screen goes back to.
    before_full: Option<WindowMode>,
    /// The floating panel's offset from its corner, dragged 1:1, and where the last drag left it.
    panel_at: Live<[f32; 2]>,
    panel_rest: [f32; 2],
    /// A clip whose link this app won't open (a user name in it, a scheme it doesn't take).
    refused: Option<MediaKey>,
    /// The clip whose card shows its engine words (Details).
    details: Option<MediaKey>,
    /// A save that failed, and whether its engine words show; a save running answers on `saved`.
    save_failed: Option<String>,
    save_details: bool,
    saved: Option<std::sync::mpsc::Receiver<Result<(), String>>>,
}

impl Default for Media {
    fn default() -> Self {
        Self {
            host: MediaHost::default(),
            hover: None,
            picked: None,
            focused: None,
            seeking: None,
            tracks: Mutex::new(Vec::new()),
            seconds: Vec::new(),
            busy: None,
            before_full: None,
            panel_at: Live::new([0.0, 0.0]),
            panel_rest: [0.0, 0.0],
            refused: None,
            details: None,
            save_failed: None,
            save_details: false,
            saved: None,
        }
    }
}

struct Track {
    key: MediaKey,
    fill: Live<[f32; 4]>,
    w: f32,
}

impl Media {
    /// The fill of `key`'s scrub (one per clip shown, made the first time it's asked for).
    fn fill(&self, key: MediaKey) -> Live<[f32; 4]> {
        let mut tracks = self.tracks.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(t) = tracks.iter().find(|t| t.key == key) {
            return t.fill.clone();
        }
        let fill = Live::new([0.0, 0.0, 0.0, TRACK_H]);
        tracks.push(Track { key, fill: fill.clone(), w: 0.0 });
        fill
    }

    /// Place `key`'s fill at `frac` of its track (`w`, when its layout just said).
    fn place(&self, key: MediaKey, frac: f64, w: Option<f32>) {
        let mut tracks = self.tracks.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(t) = tracks.iter_mut().find(|t| t.key == key) {
            if let Some(w) = w {
                t.w = w;
            }
            t.fill.snap([0.0, 0.0, t.w * frac.clamp(0.0, 1.0) as f32, TRACK_H]);
        }
    }
}

// ---- What a page carries ----------------------------------------------------

/// A media annotation's key in the machine.
fn key_of(doc: &Document, m: &PageMedia) -> MediaKey {
    MediaKey::new(doc.id(), m.page as u32, m.index as u32)
}

/// What a click or the keyboard can reach: not hidden, and not a 3D model (its own viewer).
fn shown(m: &PageMedia) -> bool {
    !m.hidden && m.kind != MediaKind::ThreeD
}

/// The rendition the machine learns for an annotation. A clip on the web is listed as
/// unsupported (nothing here streams it), which the machine refuses outright; it learns it as
/// the video or sound it declares instead, so a click reaches the question and the browser. The
/// host still never fetches it.
fn rendition_of(m: &PageMedia) -> Arc<MediaRendition> {
    let kind = match &m.source {
        MediaSource::ExternalUrl { uri, mime } if m.kind == MediaKind::Unsupported => {
            let declared = mime.as_deref().and_then(reader_core::media::format_from_mime).or_else(|| reader_core::media::format_from_extension(uri.split(['?', '#']).next().unwrap_or(uri)));
            if declared.is_some_and(|f| f.kind == MediaKind::Audio) { MediaKind::Audio } else { MediaKind::Video }
        }
        _ => m.kind,
    };
    Arc::new(MediaRendition { source: m.source.clone(), kind, play: m.play, window: m.window.clone(), temp_file: m.temp_file })
}

/// A sound, by what it is or what it came from (a broken sound annotation is still a sound).
fn is_sound(m: &PageMedia) -> bool {
    m.kind == MediaKind::Audio || (m.kind != MediaKind::Video && m.origin == MediaOrigin::Sound)
}

/// Its name: the PDF's title, else what it is.
fn title_of(m: &PageMedia) -> String {
    match m.title.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        Some(title) => title.to_string(),
        None if is_sound(m) => t::media_sound().to_string(),
        None => t::media_video().to_string(),
    }
}

/// What a clip is called to assistive technology: "Video: <title>".
fn named(m: &PageMedia) -> String {
    let title = title_of(m);
    if is_sound(m) { t::media_sound_named(title) } else { t::media_video_named(title) }
}

/// The document a key belongs to, from the open tabs.
fn doc_of(s: &App, id: u64) -> Option<Document> {
    s.tabs.iter().filter_map(|t| t.doc.as_ref()).find(|d| d.id() == id).cloned()
}

/// The annotation a key names, when it is one (a sound action's slot isn't).
fn item(s: &App, key: MediaKey) -> Option<PageMedia> {
    if key.annot >= SOUND_SLOT {
        return None;
    }
    let doc = doc_of(s, key.doc)?;
    let page = key.page as usize;
    if !doc.has_media_on_page(page) {
        return None;
    }
    doc.media(page).iter().find(|m| m.index == key.annot as usize).cloned()
}

/// The media annotation under page point `pt` on `page`, topmost first.
fn hit(doc: &Document, page: usize, pt: [f32; 2]) -> Option<MediaKey> {
    if !doc.has_media_on_page(page) {
        return None;
    }
    let list = doc.media(page);
    let inside = |r: &[f32; 4]| pt[0] >= r[0] && pt[0] <= r[2] && pt[1] >= r[1] && pt[1] <= r[3];
    list.iter().rev().find(|m| shown(m) && inside(&m.rect)).map(|m| key_of(doc, m))
}

/// The clip under view point (x, y) of the focused pane.
fn at_view_point(tab: &Tab, x: f32, y: f32) -> Option<MediaKey> {
    let doc = tab.doc.as_ref()?;
    let l = &tab.view.layout;
    if l.is_empty() || tab.view.pinch != 1.0 || l.arrange.grid() || tab.reading.shows() {
        return None;
    }
    let (page, pt) = l.to_page(reader_core::Point::new(tab.view.scroll[0] + x, tab.view.scroll[1] + y));
    hit(doc, page, [pt.x, pt.y])
}

// ---- What the person does ---------------------------------------------------

/// Settings ▸ General ▸ Active content: Audio and video (on by default).
const PREF: &str = "media";

pub fn enabled() -> bool {
    crate::config::switch(PREF) != Some(false)
}

pub fn set_enabled(s: &mut App, on: bool) {
    crate::config::set(PREF, Some(on));
    if !on {
        stop_all(s);
    }
    s.mark_dirty();
}

pub fn reread(s: &mut App) {
    if !enabled() {
        stop_all(s);
    }
}

fn stop_all(s: &mut App) {
    s.media.host.stop_all();
    s.media.hover = None;
    s.media.picked = None;
    s.media.focused = None;
    s.media.seeking = None;
    s.media.refused = None;
    s.media.details = None;
    s.media.busy = None;
    s.media.seconds.clear();
}

/// Settings ▸ General ▸ Active content: Audio and video.
pub fn setting(_s: &App, k: &Kit) -> El {
    let on = enabled();
    let switch = rune_kit::Switch::new(on)
        .label(t::settings_media())
        .hide_label()
        .on_toggle(move |s: &mut App| set_enabled(s, !on))
        .build(crate::chrome::switch_kit(k.dark))
        .key("media-switch");
    crate::settings::setting(k, "media", t::settings_media(), Some(t::settings_media_about()), Some(switch))
}

/// The person pressed a clip (its pill, its poster, its picture, Space on it): it plays, or
/// pauses, or asks about its host first. A clip whose own click action names another clip
/// drives that one, as the PDF says.
fn activate(s: &mut App, key: MediaKey) {
    if !enabled() {
        return;
    }
    let Some(doc) = doc_of(s, key.doc) else { return };
    let Some(m) = item(s, key) else { return };
    s.media.host.add_document(doc.clone());
    s.media.picked = Some(key);
    s.media.details = None;
    if s.media.refused == Some(key) {
        s.media.refused = None;
    }
    if let Some(action) = m.activate.as_deref()
        && let Some(target) = target_of(&doc, m.page, Some(key), action)
        && target != key
    {
        announce(s, &doc, target);
        s.media.host.dispatch_action(target, action, true);
        s.media.picked = Some(target);
        return;
    }
    s.media.host.announce(key, rendition_of(&m));
    s.media.host.toggle_play(key);
    if s.trace {
        let source = match &m.source {
            MediaSource::Embedded { .. } => "embedded",
            MediaSource::LegacySound { .. } => "sound",
            MediaSource::ExternalUrl { .. } => "url",
            MediaSource::ExternalFile { .. } => "file",
            MediaSource::Unsupported { .. } => "unsupported",
        };
        eprintln!("trace: media {key} pressed ({:?}, {source}): {:?}", m.kind, s.media.host.status(&key));
    }
}

/// A clip the machine may not know yet (stopped, or never shown): it learns its rendition.
fn announce(s: &mut App, doc: &Document, key: MediaKey) {
    if key.annot >= SOUND_SLOT || s.media.host.status(&key).is_some() {
        return;
    }
    let page = key.page as usize;
    if !doc.has_media_on_page(page) {
        return;
    }
    if let Some(m) = doc.media(page).iter().find(|m| m.index == key.annot as usize) {
        s.media.host.announce(key, rendition_of(m));
    }
}

/// The clip a media action drives. `owner` is the annotation it came from (a link has none);
/// `page` the page it's on.
fn target_of(doc: &Document, page: usize, owner: Option<MediaKey>, action: &MediaAction) -> Option<MediaKey> {
    let target = match action {
        MediaAction::Rendition { target, .. } | MediaAction::RichMediaExecute { target, .. } | MediaAction::Movie { target, .. } => target,
        MediaAction::Sound { sound, .. } => return Some(MediaKey::new(doc.id(), page as u32, SOUND_SLOT | sound.num)),
    };
    let find = |page: usize, f: &dyn Fn(&PageMedia) -> bool| {
        if !doc.has_media_on_page(page) {
            return None;
        }
        doc.media(page).iter().find(|m| f(m)).map(|m| key_of(doc, m))
    };
    match target {
        MediaTarget::Owner => owner,
        MediaTarget::Annot { page: Some(p), index: Some(i), .. } => Some(MediaKey::new(doc.id(), *p as u32, *i as u32)),
        MediaTarget::Annot { obj, page: p, .. } => find(p.unwrap_or(page), &|m| m.obj == *obj),
        MediaTarget::Title(title) => find(page, &|m| m.title.as_deref() == Some(title.as_str())),
    }
}

/// A link's media action (`LinkTarget::Media`), followed from page `page`: the clip it names
/// plays, pauses or stops. Whether it named one.
pub fn follow(s: &mut App, page: usize, action: &MediaAction) -> bool {
    if !enabled() {
        return false;
    }
    let Some(doc) = s.tab().and_then(|t| t.doc.clone()) else { return false };
    let Some(target) = target_of(&doc, page, None, action) else { return false };
    s.media.host.add_document(doc.clone());
    announce(s, &doc, target);
    s.media.host.dispatch_action(target, action, true);
    s.media.picked = Some(target);
    true
}

/// A click on the pages at page point `pt` of `page` (`viewer::on_drag`, before markup picks
/// what's there): the clip under it, pressed. Whether there was one.
pub fn click(s: &mut App, page: usize, pt: [f32; 2]) -> bool {
    if !enabled() || crate::edit::markup::busy(s) || s.edit.cr.on {
        return false;
    }
    let Some(key) = s.tab().and_then(|t| t.doc.as_ref()).and_then(|d| hit(d, page, pt)) else { return false };
    activate(s, key);
    true
}

/// The pointer over the pages (`nav::hover`): the clip under it, for its disc and bar. Whether
/// that changed (the view is built again only then).
pub fn hover(s: &mut App, x: f32, y: f32) -> bool {
    let over = if !enabled() || crate::edit::markup::busy(s) || s.edit.cr.on { None } else { s.tab().and_then(|t| at_view_point(t, x, y)) };
    if over == s.media.hover {
        return false;
    }
    s.media.hover = over;
    true
}

/// Whether the pointer is over a clip in the focused pane (the hand, not the text cursor).
pub fn hovering(s: &App) -> bool {
    s.media.hover.is_some()
}

/// The clip the media keys act on: the one last pressed while it's live, else the one that
/// may be heard, else any live one in the document shown.
fn current(s: &App) -> Option<MediaKey> {
    let host = &s.media.host;
    let live = |k: &MediaKey| matches!(host.status(k), Some(Status::Playing | Status::Paused | Status::Ended));
    if let Some(k) = s.media.picked.filter(live) {
        // One tab plays one clip: never show a paused pick while another clip of the same
        // document is actually playing (the muted-start/unmute ordering used to leave the
        // wrong slot as the survivor).
        if host.status(&k) == Some(Status::Paused)
            && let Some(f) = host.playback().focus().filter(live)
            && f.doc == k.doc
            && host.status(&f) == Some(Status::Playing)
        {
            return Some(f);
        }
        return Some(k);
    }
    if let Some(k) = host.playback().focus().filter(live) {
        return Some(k);
    }
    let doc = s.tab().and_then(|t| t.doc.as_ref()).map(Document::id);
    host.playback().keys().find(|k| Some(k.doc) == doc && live(k))
}

/// Whether the media keys have a clip to act on (`commands.rs`): one with the keyboard, or one
/// live.
pub fn active(s: &App) -> bool {
    s.media.focused.is_some() || current(s).is_some()
}

/// Whether the media keys' layer is open (`keymap::Layer::Media`): a clip with the keyboard, or
/// a live one while focus is on it or nowhere; full screen and the panel take Esc wherever focus
/// is.
pub fn keys_open(s: &App, tx: &Tx) -> bool {
    if keyed(s, tx).is_some() {
        return true;
    }
    let Some(key) = current(s) else { return false };
    matches!(s.media.host.window(&key), Some(WindowMode::Fullscreen | WindowMode::Floating)) || tx.focused().is_none() || REGIONS.iter().any(|r| tx.focus_within(r))
}

/// The clip with the keyboard, while focus really is on the media (an element that went away
/// with focus on it never says it lost it).
fn keyed(s: &App, tx: &Tx) -> Option<MediaKey> {
    s.media.focused.filter(|_| REGIONS.iter().any(|r| tx.focus_within(r)))
}

/// A clip's pill, picture or capsule took the keyboard, or let it go.
fn focus(s: &mut App, key: MediaKey, on: bool) {
    if on {
        s.media.focused = Some(key);
    } else if s.media.focused == Some(key) {
        s.media.focused = None;
    }
}

/// Space: the clip with the keyboard plays or pauses (one at rest starts), else the live one.
pub fn play_pause(s: &mut App, tx: &mut Tx) {
    match keyed(s, tx).or_else(|| current(s)) {
        Some(key) if item(s, key).is_some() && s.media.host.status(&key).is_none_or(|st| !matches!(st, Status::Playing | Status::Paused | Status::Ended)) => activate(s, key),
        Some(key) => s.media.host.toggle_play(key),
        None => {}
    }
}

fn seek_by(s: &mut App, tx: &Tx, by: f64) {
    if let Some(key) = keyed(s, tx).or_else(|| current(s)) {
        let at = s.media.host.position(&key) + by;
        s.media.host.seek(key, at.max(0.0));
    }
}

pub fn seek_back(s: &mut App, tx: &mut Tx) {
    seek_by(s, tx, -SEEK_STEP);
}

pub fn seek_forward(s: &mut App, tx: &mut Tx) {
    seek_by(s, tx, SEEK_STEP);
}

pub fn toggle_mute(s: &mut App, tx: &mut Tx) {
    let doc = keyed(s, tx).or_else(|| current(s)).map(|k| k.doc).or_else(|| s.tab().and_then(|t| t.doc.as_ref()).map(Document::id));
    if let Some(doc) = doc {
        s.media.host.toggle_doc_mute(doc);
        s.mark_dirty();
    }
}

/// Toggle per-tab mute for `tab_id` directly from whichever tab is active, without switching tabs.
/// A tab without playable media has nothing to mute (an already muted one can still be cleared).
pub fn toggle_tab_mute(s: &mut App, tab_id: u64) {
    let Some(doc) = s.tabs.iter().find(|t| t.id == tab_id).and_then(|t| t.doc.as_ref()) else { return };
    let id = doc.id();
    if !doc.has_media() && !s.media.host.is_doc_muted(id) {
        return;
    }
    s.media.host.toggle_doc_mute(id);
    s.mark_dirty();
}

/// Whether `tab_id`'s open document is muted.
pub fn tab_muted(s: &App, tab_id: u64) -> bool {
    s.tabs.iter().find(|t| t.id == tab_id).and_then(|t| t.doc.as_ref()).is_some_and(|d| s.media.host.is_doc_muted(d.id()))
}

/// Clickable speaker / muted icon shown on a tab while its PDF is playing audio or while the tab
/// is muted. Clicking toggles mute for that tab directly without changing the active tab.
pub fn tab_mark(s: &App, tab_id: u64, k: &Kit) -> Option<El> {
    if !enabled() {
        return None;
    }
    let doc = s.tabs.iter().find(|t| t.id == tab_id).and_then(|t| t.doc.as_ref())?;
    let audio = s.media.host.tab_audio_state(doc.id());
    if audio == reader_core::media::TabAudio::None || !doc.has_media() {
        return None;
    }
    let muted = audio == reader_core::media::TabAudio::Muted;
    let glyph = if muted { &MUTED } else { &SPEAKER };
    let words = if muted { t::unmute_tab() } else { t::mute_tab() };
    let ink = if muted { k.c.text_muted } else { k.c.icon_base };
    Some(
        el().key(format!("tab-mute-{tab_id}"))
            .size(18.0, 18.0)
            .radius(4.0)
            .center()
            .hover_fill(k.c.pressed)
            .cursor(Cursor::Pointer)
            .role("button")
            .label(words.to_string())
            .help(words.to_string())
            .preserve_focus_on_press(true)
            .on_drag(|_: &mut App, _: &mut Drag, _: &mut Tx| {})
            .on_press(move |s: &mut App| toggle_tab_mute(s, tab_id))
            .child(icon(glyph, 14.0).color(ink)),
    )
}

/// F: full screen, or back to where the clip was. A sound has no picture to fill it with.
pub fn toggle_full(s: &mut App, tx: &mut Tx) {
    if let Some(key) = current(s) {
        full(s, key);
        focus_where(s, key, tx);
    }
}

/// The keyboard goes where the clip shows now (its one Tab stop), after a change of place.
fn focus_where(s: &App, key: MediaKey, tx: &mut Tx) {
    let to = match s.media.host.window(&key) {
        Some(WindowMode::Fullscreen) => "media-full".to_string(),
        Some(WindowMode::Floating) => "media-panel-card".to_string(),
        Some(WindowMode::AudioBar) => "media-capsule".to_string(),
        Some(WindowMode::Inline) if s.media.host.surface(&key).is_some() => surface_key(key),
        Some(WindowMode::Inline) => "media-capsule".to_string(),
        None => return,
    };
    tx.focus_when_shown(to, false);
}

fn full(s: &mut App, key: MediaKey) {
    if s.media.host.surface(&key).is_none() {
        return;
    }
    match s.media.host.window(&key) {
        Some(WindowMode::Fullscreen) => {
            let back = s.media.before_full.take().unwrap_or(WindowMode::Inline);
            s.media.host.set_window_mode(key, back);
        }
        Some(mode) => {
            s.media.before_full = Some(mode);
            s.media.host.set_window_mode(key, WindowMode::Fullscreen);
        }
        None => {}
    }
}

/// The floating panel, or back on the page.
pub fn toggle_floating(s: &mut App, tx: &mut Tx) {
    if let Some(key) = current(s) {
        floating(s, key);
        focus_where(s, key, tx);
    }
}

fn floating(s: &mut App, key: MediaKey) {
    if s.media.host.surface(&key).is_none() {
        return;
    }
    let to = if s.media.host.window(&key) == Some(WindowMode::Floating) { WindowMode::Inline } else { WindowMode::Floating };
    s.media.before_full = None;
    s.media.host.set_window_mode(key, to);
}

/// Whether the current clip has a picture (full screen and the panel need one).
pub fn has_picture(s: &App) -> bool {
    current(s).is_some_and(|k| s.media.host.surface(&k).is_some())
}

/// Close: stop, let go of the player, and the poster is back with its pill (and the keys).
fn close(s: &mut App, key: MediaKey, tx: Option<&mut Tx>) {
    s.media.host.close_clip(key);
    s.media.seeking = None;
    s.media.before_full = None;
    if let Some(tx) = tx {
        tx.focus_when_shown(pill_key(key), false);
    }
}

/// Esc (`keymap::Layer::escape`): full screen goes back, then the panel goes back on the page,
/// then the clip stops and its poster and focus come back. False when nothing of the media's
/// was open, so Esc keeps its page meaning.
pub fn escape(s: &mut App, tx: &mut Tx) -> bool {
    let Some(key) = current(s) else { return false };
    match s.media.host.window(&key) {
        Some(WindowMode::Fullscreen) => full(s, key),
        Some(WindowMode::Floating) => floating(s, key),
        Some(_) => {
            close(s, key, Some(tx));
            return true;
        }
        None => return false,
    }
    focus_where(s, key, tx);
    true
}

// ---- Lifecycle --------------------------------------------------------------

/// A document is open in a tab: its clips can play.
pub fn opened(s: &mut Media, doc: &Document) {
    s.host.add_document(doc.clone());
}

/// Match a previously registered clip on `old` to its surviving counterpart on `new`.
fn match_clip_after_edit(old: &Document, new: &Document, key: MediaKey) -> Option<MediaKey> {
    if key.annot >= SOUND_SLOT {
        // Sound action link: keep playing while the document still carries media and the page exists.
        return (new.has_media() && (key.page as usize) < new.page_count()).then(|| MediaKey::new(new.id(), key.page, key.annot));
    }
    let old_page = key.page as usize;
    let old_list = old.media(old_page);
    let old_m = old_list.iter().find(|m| m.index == key.annot as usize)?;
    let matches = |m: &PageMedia, same_page: bool| -> bool {
        if !m.playable() || m.source != old_m.source {
            return false;
        }
        if old_m.obj != reader_core::media::ObjId::default() && m.obj == old_m.obj {
            return true;
        }
        same_page && m.index == old_m.index
    };
    if old_page < new.page_count()
        && new.has_media_on_page(old_page)
        && let Some(found) = new.media(old_page).iter().find(|m| matches(m, true))
    {
        return Some(MediaKey::new(new.id(), old_page as u32, found.index as u32));
    }
    // Pages may have been reordered or inserted/deleted: locate the clip by object + source.
    if old_m.obj != reader_core::media::ObjId::default() {
        for p in 0..new.page_count() {
            if p == old_page || !new.has_media_on_page(p) {
                continue;
            }
            if let Some(found) = new.media(p).iter().find(|m| matches(m, false)) {
                return Some(MediaKey::new(new.id(), p as u32, found.index as u32));
            }
        }
    }
    None
}

/// A tab's document was replaced (an edit, form fill, annotation, timer script, or save): carry
/// every clip that still exists in `new` across the new `Document::id` without interrupting
/// playback, and stop only clips that the edit removed or replaced.
pub fn replaced(s: &mut Media, old: Option<&Document>, new: &Document) {
    if let Some(old) = old.filter(|o| o.id() != new.id()) {
        let old_id = old.id();
        let keys: Vec<MediaKey> = s.host.playback().keys().filter(|k| k.doc == old_id).collect();
        if keys.is_empty() {
            closed(s, old_id);
            opened(s, new);
            return;
        }
        let remap: Vec<(MediaKey, MediaKey)> = keys.iter().filter_map(|&k| match_clip_after_edit(old, new, k).map(|nk| (k, nk))).collect();
        let remap_key = |k: MediaKey| -> Option<MediaKey> {
            if k.doc != old_id {
                Some(k)
            } else {
                remap.iter().find_map(|&(o, n)| (o == k).then_some(n))
            }
        };
        s.host.on_document_replaced(old, new, &remap);
        s.hover = s.hover.and_then(remap_key);
        s.picked = s.picked.and_then(remap_key);
        s.focused = s.focused.and_then(remap_key);
        s.seeking = s.seeking.and_then(|(k, v)| remap_key(k).map(|nk| (nk, v)));
        s.busy = s.busy.and_then(|(k, t, b)| remap_key(k).map(|nk| (nk, t, b)));
        s.refused = s.refused.and_then(remap_key);
        s.details = s.details.and_then(remap_key);
        s.seconds = s.seconds.drain(..).filter_map(|(k, sec)| remap_key(k).map(|nk| (nk, sec))).collect();
        return;
    }
    opened(s, new);
}

/// A document closed: its clips stop and their players go now, not when a frame drops them.
pub fn closed(s: &mut Media, doc: u64) {
    s.host.on_document_closed(doc);
    s.hover = s.hover.filter(|k| k.doc != doc);
    s.picked = s.picked.filter(|k| k.doc != doc);
    s.focused = s.focused.filter(|k| k.doc != doc);
    s.seeking = s.seeking.filter(|(k, _)| k.doc != doc);
    s.refused = s.refused.filter(|k| k.doc != doc);
}

/// The tab showing `doc` went behind another: its inline videos pause, full screen goes back;
/// sound keeps playing.
pub fn hidden(s: &mut Media, doc: u64) {
    s.host.on_tab_hidden(doc);
    s.hover = None;
}

/// The window's waker reaches the players, so a state change arrives without polling.
pub fn setup(s: &mut Media, waker: rune::Waker) {
    s.host.set_waker(waker);
}

/// The frame's media work (`app::poll`): players' news into the machine, the off-screen dwell,
/// the fill and time of what plays. True when the view must be built again.
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    s.media.host.begin_frame();
    let mut changed = s.media.host.poll();
    // Nothing known and nothing asked: no more work this frame (every document without media).
    if s.media.host.playback().is_empty() && s.media.host.ask().is_none() && s.media.saved.is_none() {
        changed |= s.media.busy.take().is_some() | !s.media.seconds.is_empty();
        s.media.seconds.clear();
        return changed;
    }
    let now = tx.clock();
    let now_ms = (now * 1000.0).max(0.0) as u64;
    if let Some(uri) = s.media.host.take_open() {
        crate::open_url::open(&uri, s.trace);
    }
    // A link with a user name in it or a scheme this app doesn't open is never asked about.
    if let Some(ask) = s.media.host.ask()
        && ask.host.is_none()
    {
        let key = ask.key;
        s.media.host.dismiss_prompt(key);
        s.media.refused = Some(key);
        changed = true;
    }
    changed |= visibility(s, now_ms);
    if let Some(at) = s.media.host.next_wake() {
        if now_ms >= at {
            s.media.host.on_tick(now_ms);
            changed |= s.media.host.poll();
        } else {
            tx.wake_at(at as f64 / 1000.0);
        }
    }
    // A clip still preparing after 150 ms shows a spinner in its pill.
    let preparing = s.media.host.playback().keys().find(|k| s.media.host.status(k) == Some(Status::Preparing));
    match (preparing, s.media.busy) {
        (None, Some(_)) => {
            s.media.busy = None;
            changed = true;
        }
        (Some(k), Some((b, since, shown))) if k == b => {
            if !shown && now - since >= BUSY_AFTER {
                s.media.busy = Some((k, since, true));
                changed = true;
            } else if !shown {
                tx.wake_at(since + BUSY_AFTER);
            }
        }
        (Some(k), _) => {
            s.media.busy = Some((k, now, false));
            tx.wake_at(now + BUSY_AFTER);
        }
        (None, None) => {}
    }
    // What plays: its fill at the player's position, its time once a second.
    let mut playing = false;
    let mut seconds = std::mem::take(&mut s.media.seconds);
    seconds.retain(|(k, _)| s.media.host.clip(k).is_some());
    for k in s.media.host.playback().keys().collect::<Vec<_>>() {
        if s.media.host.clip(&k).is_none() {
            continue;
        }
        playing |= s.media.host.is_playing(&k);
        let at = s.media.host.position(&k);
        let whole = at.max(0.0) as u64;
        match seconds.iter_mut().find(|(sk, _)| *sk == k) {
            Some((_, sec)) if *sec == whole => {}
            Some((_, sec)) => {
                *sec = whole;
                changed = true;
            }
            None => seconds.push((k, whole)),
        }
        if s.media.seeking.is_none_or(|(sk, _)| sk != k) {
            let frac = s.media.host.duration(&k).filter(|d| *d > 0.0 && d.is_finite()).map_or(0.0, |d| at / d);
            s.media.place(k, frac, None);
        }
    }
    s.media.seconds = seconds;
    s.media.tracks.lock().unwrap_or_else(PoisonError::into_inner).retain(|t| s.media.host.clip(&t.key).is_some());
    if playing {
        tx.wake_after(TICK);
    }
    // A save's answer.
    if let Some(rx) = &s.media.saved
        && let Ok(result) = rx.try_recv()
    {
        s.media.saved = None;
        s.media.save_failed = result.err();
        s.media.save_details = false;
        changed = true;
    }
    changed
}

/// The clips the view shows, for the machine's off-screen dwell (an inline video scrolled away
/// stops after 150 ms): on the stack, and nothing sent when it's what was sent last.
fn visibility(s: &mut App, now_ms: u64) -> bool {
    let Some(tab) = s.tab() else { return false };
    let Some(doc) = tab.doc.clone() else { return false };
    let id = doc.id();
    if !s.media.host.playback().keys().any(|k| k.doc == id) {
        return false;
    }
    let mut keys = [MediaKey::default(); 8];
    let mut n = 0;
    let v = &tab.view;
    if !tab.reading.shows() {
        for page in v.layout.range(v.scroll[1], v.scroll[1] + s.viewport[1]) {
            if !doc.has_media_on_page(page) {
                continue;
            }
            for m in doc.media(page).iter().filter(|m| shown(m)) {
                if n < keys.len() {
                    keys[n] = key_of(&doc, m);
                    n += 1;
                }
            }
        }
    }
    let before = s.media.host.playback().revision();
    s.media.host.on_page_visibility(id, &keys[..n], now_ms);
    s.media.host.playback().revision() != before
}

// ---- Saving a clip ----------------------------------------------------------

/// Save media…: the clip's own bytes (a `/Sound` as a WAV) where the person picks.
fn save(s: &mut App, key: MediaKey, tx: &mut Tx) {
    let (Some(doc), Some(m)) = (doc_of(s, key.doc), item(s, key)) else { return };
    let format = match &m.source {
        MediaSource::Embedded { filename, mime, .. } => mime.as_deref().and_then(reader_core::media::format_from_mime).or_else(|| filename.as_deref().and_then(reader_core::media::format_from_extension)),
        MediaSource::LegacySound { .. } => reader_core::media::format_from_mime("audio/wav"),
        _ => return,
    };
    let declared = match &m.source {
        MediaSource::Embedded { filename, .. } => filename.clone().or_else(|| m.title.clone()),
        _ => m.title.clone(),
    };
    let name = reader_core::media::safe_file_name(declared.as_deref(), format, t::media_file_name());
    let ext = name.rsplit_once('.').map_or("bin", |(_, e)| e).to_string();
    let options = rune::FileDialogOptions { title: t::media_save().trim_end_matches('…').trim_end().into(), file_name: Some(name), ..Default::default() }.filter(ext.to_uppercase(), &[ext.as_str()]);
    let (back, rx) = std::sync::mpsc::channel();
    s.media.saved = Some(rx);
    s.media.save_failed = None;
    let (source, temp) = (m.source.clone(), m.temp_file);
    crate::files::ask_save(tx, options, move |_: &mut App, target, _tx| {
        let _ = crate::background::spawn("save-media", move || {
            let mut bytes = Vec::new();
            let result = doc.write_media(&source, &mut bytes, doc.rights(), temp).map_err(|e| e.to_string()).and_then(|_| crate::files::write(&target, &bytes));
            if let Err(e) = &result {
                tracing::warn!("media: can't save {}: {e}", crate::files::name(&target));
            }
            let _ = back.send(result);
            crate::ocr::wake();
        });
    });
}

/// A save that failed, where the status pills sit (DESIGN.md: errors).
pub fn error_pill(s: &App, k: &Kit) -> Option<El> {
    let why = s.media.save_failed.clone()?;
    Some(crate::chrome::error_pill(
        crate::chrome::Failed {
            key: "media-save-error",
            title: t::media_save_failed().to_string(),
            about: None,
            fix: None,
            details: Some(crate::chrome::Details { why, shown: s.media.save_details, toggle: |s: &mut App| s.media.save_details = !s.media.save_details }),
            close: |s: &mut App| s.media.save_failed = None,
        },
        k,
    ))
}

// ---- Drawing ----------------------------------------------------------------

/// "1:05", or "1:02:05" past an hour.
fn clock(seconds: f64) -> String {
    let s = if seconds.is_finite() { seconds.max(0.0) as u64 } else { 0 };
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// A clip's time and length as the bar shows them: the length rounded up to its whole second,
/// so a sound under a second reads "0:00 / 0:01" while its fill moves, never "0:00 / 0:00";
/// at its end the time is the length.
fn times(at: f64, length: f64) -> (String, String) {
    let whole = if length.is_finite() { length.max(0.0).ceil() } else { 0.0 };
    let at = if length > 0.0 && at >= length { whole } else { at };
    (clock(at), clock(whole))
}

fn pill_key(key: MediaKey) -> String {
    format!("media-pill-{}-{}", key.page, key.annot)
}

fn surface_key(key: MediaKey) -> String {
    format!("media-surface-{}-{}", key.page, key.annot)
}

/// The keyboard follows a clip its pill started to where it plays (its pill goes): the picture
/// on the page, the audio capsule, the panel or full screen. One Tab stop, wherever it is.
fn follow_focus(s: &App, key: MediaKey, tx: &mut Tx) {
    let Some(m) = item(s, key) else { return };
    let to = match (rendition_of(&m).kind, &m.window, &m.source) {
        // The question takes it (a dialog), or nothing plays.
        (_, _, MediaSource::ExternalUrl { .. } | MediaSource::ExternalFile { .. } | MediaSource::Unsupported { .. }) => return,
        // The in-page pill stays mounted for audio/hidden-window clips and tracks play/pause/replay
        // directly where the reader pressed it, so keep keyboard focus on the pill.
        (MediaKind::Audio, _, _) | (_, reader_core::media::MediaWindow::Hidden, _) => return,
        (_, reader_core::media::MediaWindow::Floating { .. }, _) => "media-panel-card".to_string(),
        (_, reader_core::media::MediaWindow::Fullscreen, _) => "media-full".to_string(),
        _ => surface_key(key),
    };
    tx.focus_when_shown(to, false);
}

/// What a clip on a page shows now.
enum State {
    /// At rest (or stopped): the poster and its pill. `busy` once its player is late.
    Idle { busy: bool },
    /// Active without an inline picture (a sound or hidden-window clip): keep the in-page card
    /// and pill mounted right where the reader pressed it and show its live play/pause/replay state.
    Live { playing: bool, ended: bool },
    /// Its picture in its rect.
    Picture(rune::NativeSurface),
    /// Live in a separate video window (the floating panel or full screen).
    Elsewhere,
}

#[derive(Clone, Copy)]
enum PillState {
    Idle { busy: bool },
    Playing,
    Paused,
    Ended,
}

fn state(s: &App, key: MediaKey) -> State {
    let host = &s.media.host;
    match host.status(&key) {
        Some(status @ (Status::Playing | Status::Paused | Status::Ended)) => match (host.surface(&key), host.window(&key)) {
            (Some(surface), Some(WindowMode::Inline)) => State::Picture(surface),
            (_, Some(WindowMode::AudioBar)) | (None, Some(WindowMode::Inline)) => State::Live {
                playing: status == Status::Playing,
                ended: status == Status::Ended,
            },
            _ => State::Elsewhere,
        },
        Some(Status::Preparing) => State::Idle { busy: s.media.busy.is_some_and(|(k, _, shown)| k == key && shown) },
        _ => State::Idle { busy: false },
    }
}

/// Page `i`'s clips drawn into the page itself, at its zoom (`viewer::page`, focused pane, not
/// the grid): a playing video's picture over its rect, and a card where the PDF has no poster.
/// The page's flips, pinch and clipping carry them.
pub fn page_content(s: &App, doc: &Document, i: usize, z: f32, size: (f32, f32), e: El) -> El {
    if !enabled() || s.edit.cr.on || !doc.has_media_on_page(i) {
        return e;
    }
    let paper = crate::chrome::kit(false);
    let c = &paper.c;
    let mut out = Vec::new();
    for m in doc.media(i).iter().filter(|m| shown(m)) {
        let key = key_of(doc, m);
        let [x0, y0, x1, y1] = m.rect.map(|v| v * z);
        let (w, h) = (x1 - x0, y1 - y0);
        match state(s, key) {
            State::Picture(surface) => {
                // Rune paints an element's fill after its native surface: the black for the
                // letterbox goes on the parent, the surface's own element stays transparent.
                let fit = s.media.host.fit(&key).surface_fit();
                let picture = el().absolute(0.0, 0.0).size(w, h).native_surface(&surface, fit).fill(Color::TRANSPARENT);
                out.push(
                    el().key(surface_key(key))
                        .absolute(x0, y0)
                        .size(w, h)
                        .fill(Color::BLACK)
                        .role("group")
                        .label(named(m))
                        .focusable(true)
                        .focus_ring(2.0, 1.0, c.border_focus)
                        .cursor(Cursor::Pointer)
                        .on_focus_change(move |s: &mut App, on: bool, _tx: &mut Tx| focus(s, key, on))
                        .on_press(move |s: &mut App| activate(s, key))
                        .child(picture),
                );
            }
            State::Idle { .. } | State::Live { .. } if !m.poster && w >= 24.0 && h >= 24.0 => {
                // No poster: a framed card of the rect the PDF gives, in paper colours. Its foot
                // is the play capsule's when it holds one (`layer`); what fits above it shows,
                // the icon first.
                let glyph = if is_sound(m) { &ic::OUTLINE_WAVE_AUDIO } else { &ic::OUTLINE_VIDEO };
                let kind = if is_sound(m) { t::media_sound() } else { t::media_video() };
                let foot = if holds_pill(w, h) { CARD_FOOT } else { 8.0 };
                let room = h - foot - 8.0;
                let mut card = col().key(format!("media-card-{}", m.index)).absolute(x0, y0).size(w, h).fill(Color::WHITE).border(1.0, c.border_base).radius(4.0).padding(8.0).pb(foot).gap(4.0).center().clip_soft(0.0).a11y_hidden();
                if room >= 48.0 {
                    card = card.child(text(kind.to_string()).font(paper.ty.small).color(c.text_faint));
                }
                if room >= 28.0 {
                    card = card.child(icon(glyph, 24.0).color(c.icon_muted));
                }
                if room >= 76.0 && m.title.as_deref().is_some_and(|t| !t.trim().is_empty()) {
                    card = card.child(text(title_of(m)).font(paper.ty.ui_medium).color(c.text_base).truncate_middle().max_w((w - 16.0).max(0.0)));
                }
                out.push(card);
            }
            _ => {}
        }
    }
    if out.is_empty() {
        return e;
    }
    e.child(el().key("media").absolute(0.0, 0.0).size(size.0, size.1).children(out))
}

/// Page `i`'s controls, at one size whatever the zoom (`viewer::pages`, over the page as notes'
/// markers are): the play pill, the disc, the transport bar, and what a clip that won't play
/// says. Pushed onto `out`; nothing on a page without media.
pub fn layer(s: &App, v: &View, doc: &Document, i: usize, focused: bool, out: &mut Vec<El>) {
    if !enabled() || !focused || s.edit.cr.on || !doc.has_media_on_page(i) {
        return;
    }
    let page = v.layout.page_rect(i);
    let (px, py) = (page.x0, page.y0 - v.origin_y);
    let (pw, ph) = (page.width(), page.height());
    let flip = v.flip(i);
    let paper = crate::chrome::kit(false);
    let rtl = crate::i18n::direction() == Direction::Rtl;
    // At one size whatever the zoom or pinch, held at `anchor` (page points, zoomed) and moving
    // with the page's own spring while it flips, as notes' markers are.
    let fixed = |e: El, mark: usize, origin: [f32; 2], anchor: [f32; 2]| {
        let e = e.absolute(px + anchor[0] - origin[0], py + anchor[1] - origin[1]).origin(origin[0], origin[1]).live_scale(&v.unscale);
        match flip {
            Some(f) => e.live_offset(f.mark(MARK | mark, anchor).smooth(f.spring)),
            None => e,
        }
    };
    for m in doc.media(i).iter().filter(|m| shown(m)) {
        let key = key_of(doc, m);
        let lr = v.layout.rect_to_local(i, reader_core::Rect::new(m.rect[0], m.rect[1], m.rect[2], m.rect[3]));
        let [x0, y0, x1, y1] = [lr.x0, lr.y0, lr.x1, lr.y1];
        let w = x1 - x0;
        let hovered = s.media.hover == Some(key);
        match state(s, key) {
            State::Idle { busy } => {
                render_pill(m, key, i, [x0, y0, x1, y1], (pw, ph), rtl, hovered, PillState::Idle { busy }, paper, &fixed, out);
            }
            State::Live { playing, ended } => {
                let ps = if playing { PillState::Playing } else if ended { PillState::Ended } else { PillState::Paused };
                render_pill(m, key, i, [x0, y0, x1, y1], (pw, ph), rtl, hovered, ps, paper, &fixed, out);
            }
            State::Picture(_) => {
                let paused = !s.media.host.is_playing(&key);
                if paused || hovered || s.media.focused == Some(key) {
                    // Along the video's foot, one inset in; under it when the video is too
                    // narrow for a bar.
                    let inside = w - 12.0 >= 200.0;
                    let bw = if inside { w - 12.0 } else { w.max(240.0) };
                    let bar = transport(s, key, bw, Mode::Inline, crate::chrome::kit(true)).key(format!("media-bar-{i}-{}", m.index));
                    let anchor = if inside { [(x0 + x1) / 2.0, y1 - 6.0] } else { [(x0 + x1) / 2.0, y1 + 6.0 + BAR] };
                    out.push(fixed(bar, m.index * 4 + 2, [bw / 2.0, BAR], anchor));
                }
            }
            State::Elsewhere => {}
        }
        if let Some(card) = trouble(s, m, key, paper) {
            let cw = w.clamp(240.0, 360.0);
            out.push(fixed(card.w(cw), m.index * 4 + 3, [0.0, 0.0], [x0, y1 + 6.0]));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_pill(
    m: &PageMedia,
    key: MediaKey,
    i: usize,
    rect: [f32; 4],
    page: (f32, f32),
    rtl: bool,
    hovered: bool,
    ps: PillState,
    paper: &Kit,
    fixed: &impl Fn(El, usize, [f32; 2], [f32; 2]) -> El,
    out: &mut Vec<El>,
) {
    let [x0, y0, x1, y1] = rect;
    let (pw, ph) = page;
    let w = x1 - x0;
    if !m.poster && holds_pill(w, y1 - y0) {
        // The card's play/pause/replay capsule, 12 up from its foot, centred.
        let pill = play_pill(m, key, CARD_PILL, true, ps, paper);
        let row_w = w.max(CARD_PILL);
        out.push(fixed(row().key(format!("media-play-{i}-{}", m.index)).w(row_w).h(CARD_PILL).justify_center().child(pill), m.index * 4, [row_w / 2.0, CARD_PILL], [(x0 + x1) / 2.0, y1 - 12.0]));
    } else {
        // Outside the poster's (or a small card's) bottom-leading corner, 4 pt off; above it when
        // that leaves the page; inside the corner, 6 pt in, when both do. A clip with no poster
        // keeps its name: nothing else on the page says what it is.
        let titled = w >= TITLED_W || !m.poster;
        let pill = play_pill(m, key, PILL, titled, ps, paper);
        let below = y1 + 4.0 + PILL <= ph;
        let above = y0 - 4.0 - PILL >= 0.0;
        let inside = !below && !above;
        let (lead, trail) = if inside { (x0 + 6.0, x1 - 6.0) } else { (x0, x1) };
        let row_w = (trail - lead).max(if titled { TITLED_W } else { PILL }).min(pw.max(PILL));
        let (oy, ay) = if below { (0.0, y1 + 4.0) } else if above { (PILL, y0 - 4.0) } else { (PILL, y1 - 6.0) };
        let (ox, ax) = if rtl { (row_w, trail) } else { (0.0, lead) };
        let holder = row().key(format!("media-play-{i}-{}", m.index)).w(row_w).h(PILL).child(pill);
        let holder = if rtl { holder.justify_end() } else { holder.justify_start() };
        out.push(fixed(holder, m.index * 4, [ox, oy], [ax, ay]));
        if hovered && m.poster {
            // What the pill's own disc shows: a clip getting ready spins here too, not Play.
            let (fill, ink) = filled(paper);
            let face = match ps {
                PillState::Idle { busy: true } => rune_kit::Spinner::new().size(18.0).color(ink).build(paper),
                PillState::Playing => icon(&PAUSE, 18.0).color(ink),
                PillState::Ended => icon(&ic::OUTLINE_ROTATE_CLOCKWISE, 18.0).color(ink),
                PillState::Idle { busy: false } | PillState::Paused => icon(&PLAY, 18.0).color(ink),
            };
            let disc = el()
                .key(format!("media-disc-{i}-{}", m.index))
                .size(DISC, DISC)
                .radius(DISC / 2.0)
                .center()
                .fill(fill)
                .cursor(Cursor::Pointer)
                .a11y_hidden()
                .on_press(move |s: &mut App| activate(s, key))
                .child(face);
            out.push(fixed(disc, m.index * 4 + 1, [DISC / 2.0, DISC / 2.0], [(x0 + x1) / 2.0, (y0 + y1) / 2.0]));
        }
    }
}

/// Whether a poster-less clip's card holds its titled play capsule at its foot: as wide as the
/// capsule and tall enough for it under the card's padding. A smaller card (a Sound annotation's
/// icon-sized rect) would sit under a capsule wider than itself, so its pill goes outside.
fn holds_pill(w: f32, h: f32) -> bool {
    w >= TITLED_W && h >= CARD_FOOT + 8.0
}

/// The in-page media pill: a capsule `h` high, the play/pause/replay glyph in its own concentric
/// capsule and, when `titled`, the clip's name cut in the middle.
fn play_pill(m: &PageMedia, key: MediaKey, h: f32, titled: bool, ps: PillState, k: &Kit) -> El {
    let c = &k.c;
    let inner = h - 2.0 * INSET;
    let title = title_of(m);
    // The glyph's disc stays filled while the clip gets ready, the spinner in Play's place
    // (DESIGN.md: a running action keeps its button, with a spinner).
    let (fill, ink) = filled(k);
    let disc = || el().size(inner, inner).radius(inner / 2.0).center().fill(fill);
    let (glyph, words) = match ps {
        PillState::Idle { busy: true } => (disc().child(rune_kit::Spinner::new().size(12.0).color(ink).build(k)), t::media_play_named(&title)),
        PillState::Playing => (disc().child(icon(&PAUSE, 10.0).color(ink)), t::media_pause().to_string()),
        PillState::Ended => (disc().child(icon(&ic::OUTLINE_ROTATE_CLOCKWISE, 11.0).color(ink)), t::media_play_again().to_string()),
        PillState::Idle { busy: false } | PillState::Paused => (disc().child(icon(&PLAY, 10.0).color(ink)), t::media_play_named(&title)),
    };
    let mut p = row()
        .key(pill_key(key))
        .h(h)
        .padding(INSET)
        .gap(6.0)
        .center_y()
        .radius(h / 2.0)
        .fill(c.bg_base)
        // Opaque: it sits over the page and a card's border, which a tint would let through.
        .hover_fill(c.surface_raised_hover)
        .border(1.0, c.border_base)
        .role("button")
        .label(words.clone())
        .help(words)
        .focusable(true)
        .focus_ring(2.0, 1.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .on_focus_change(move |s: &mut App, on: bool, _tx: &mut Tx| focus(s, key, on))
        .on_press(move |s: &mut App, tx: &mut Tx| {
            activate(s, key);
            follow_focus(s, key, tx);
        })
        .child(glyph);
    if titled {
        p = p.pr(10.0).child(text(title).font(k.ty.small_medium).color(c.text_base).truncate_middle().max_w(160.0).a11y_hidden());
    }
    k.elevate(p, &k.elevation.raised)
}

/// Where a transport bar is: the controls it can afford differ.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Inline,
    Panel,
    Full,
}

/// What a filled play, pause or replay disc is drawn in: the primary button's colour and what's
/// on it, as every filled control is (DESIGN.md: the theme colour fills the primary buttons, white
/// on it; Black and white's near-white in dark, ink on it). The accent is for marks (the scrub's
/// fill): dark's is light, and white on it is about 2:1.
fn filled(k: &Kit) -> (Color, Color) {
    (k.c.bg_icon_button_contrast, k.c.submit_icon)
}

/// One of a bar's buttons: an icon in a concentric capsule `side` high in a bar `bar` high, its
/// tooltip and accessible name the action. The tooltip goes against the bar's whole height across
/// the button, so it clears the bar's rim instead of sitting on it. A pointer control: the clip is
/// the one Tab stop.
#[allow(clippy::too_many_arguments)]
fn button(key: String, glyph: &'static Icon, words: &str, side: f32, bar: f32, accent: bool, k: &Kit, then: impl Fn(&mut App, &mut Tx) + 'static) -> El {
    let c = &k.c;
    let tip = el().key("tip").absolute(0.0, (side - bar) / 2.0).size(side, bar).a11y_hidden();
    let b = el().key(key).size(side, side).radius(side / 2.0).center().role("button").label(words.to_string()).help(words.to_string()).help_anchor("tip").focusable(false).cursor(Cursor::Pointer).on_press(then).child(tip);
    if accent {
        let (fill, ink) = filled(k);
        b.fill(fill).child(icon(glyph, 12.0).color(ink))
    } else {
        b.hover_fill(c.pressed).child(icon(glyph, 14.0).color(c.icon_base))
    }
}

/// A bar's button moved the clip (`floating`, `full`): the keyboard goes with it.
fn moved(s: &mut App, key: MediaKey, tx: &mut Tx, change: fn(&mut App, MediaKey)) {
    change(s, key);
    focus_where(s, key, tx);
}

/// The play or pause button, or Play again at the end.
fn play_button(s: &App, key: MediaKey, side: f32, bar: f32, k: &Kit) -> El {
    let (glyph, words) = match s.media.host.status(&key) {
        Some(Status::Playing) => (&PAUSE, t::media_pause()),
        Some(Status::Ended) => (&ic::OUTLINE_ROTATE_CLOCKWISE, t::media_play_again()),
        _ => (&PLAY, t::media_play()),
    };
    button(format!("media-pp-{}-{}", key.page, key.annot), glyph, words, side, bar, true, k, move |s: &mut App, _| s.media.host.toggle_play(key))
}

/// The scrub: a knobless 4 pt track, its fill the position (a live value: the 10 Hz tick never
/// lays the bar out). A drag moves the picture with the pointer (`seek_fast`), the release
/// lands exactly (`seek`). Its time, to assistive technology, as words.
fn scrub(s: &App, key: MediaKey, k: &Kit) -> El {
    let c = &k.c;
    let at = s.media.host.position(&key);
    let length = s.media.host.duration(&key).filter(|d| d.is_finite() && *d > 0.0);
    let (now, whole) = times(at, length.unwrap_or(0.0));
    let said = t::media_time_said(now, whole);
    let fill = el().absolute(0.0, 0.0).live_rect(&s.media.fill(key)).radius(TRACK_H / 2.0).fill(c.bg_accent);
    let track = el().h(TRACK_H).w_full().radius(TRACK_H / 2.0).fill(c.text_faint.alpha(0.35)).child(fill);
    el().key(format!("media-scrub-{}-{}", key.page, key.annot))
        .grow(1.0)
        .min_w(48.0)
        .h(24.0)
        .center_y()
        .dir(Direction::Ltr)
        .role("slider")
        .label(t::media_position())
        .range_value(at, 0.0, length.unwrap_or(0.0))
        .range_step(SEEK_STEP)
        .a11y_value(said)
        .focusable(false)
        .cursor(Cursor::Pointer)
        .on_layout_tx(move |s: &mut App, r: [f32; 4], tx: &mut Tx| {
            let frac = s.media.host.duration(&key).filter(|d| *d > 0.0 && d.is_finite()).map_or(0.0, |d| s.media.host.position(&key) / d);
            s.media.place(key, frac, Some(r[2]));
            tx.live_only();
        })
        .on_drag(move |s: &mut App, d: &mut Drag, tx: &mut Tx| {
            let Some(length) = s.media.host.duration(&key).filter(|d| d.is_finite() && *d > 0.0) else { return };
            let frac = if d.w > 0.0 { (d.x / d.w).clamp(0.0, 1.0) as f64 } else { 0.0 };
            let to = frac * length;
            s.media.place(key, frac, Some(d.w));
            if d.phase == Phase::Up {
                s.media.seeking = None;
                s.media.host.seek(key, to);
            } else {
                s.media.seeking = Some((key, to));
                s.media.host.seek_fast(key, to);
                tx.live_only();
            }
        })
        .child(track)
}

/// The time, "0:12 / 1:45", in tabular figures and always left to right (Arabic doesn't turn
/// the two round); the scrub says it to assistive technology.
fn time_label(s: &App, key: MediaKey, k: &Kit) -> El {
    let at = s.media.host.position(&key);
    let length = s.media.host.duration(&key).filter(|d| d.is_finite() && *d > 0.0).unwrap_or(0.0);
    let (now, whole) = times(at, length);
    text(t::media_time(now, whole)).font(k.ty.small.features(crate::chrome::TNUM)).color(k.c.text_muted).dir(Direction::Ltr).a11y_hidden()
}

fn mute_button(s: &App, key: MediaKey, side: f32, bar: f32, k: &Kit) -> El {
    let muted = s.media.host.is_muted(&key);
    let (glyph, words) = if muted { (&MUTED, t::media_unmute()) } else { (&SPEAKER, t::media_mute()) };
    button(format!("media-mute-{}-{}", key.page, key.annot), glyph, words, side, bar, false, k, move |s: &mut App, _| {
        s.media.host.toggle_doc_mute(key.doc);
        s.mark_dirty();
    })
}

fn close_button(key: MediaKey, side: f32, bar: f32, k: &Kit) -> El {
    button(format!("media-close-{}-{}", key.page, key.annot), &ic::XMARK_SMALL, t::media_close_player(), side, bar, false, k, move |s: &mut App, tx: &mut Tx| close(s, key, Some(tx)))
}

/// The transport bar, `w` wide: a 32 pt capsule, its items 24 pt and concentric. A narrow bar
/// leaves pop-out and full screen out, then mute; none is ever greyed.
fn transport(s: &App, key: MediaKey, w: f32, mode: Mode, k: &Kit) -> El {
    let c = &k.c;
    let side = BAR - 2.0 * INSET;
    let id = |what: &str| format!("media-{what}-{}-{}", key.page, key.annot);
    let mut bar = row().w(w).h(BAR).padding(INSET).pr(INSET + 2.0).gap(6.0).center_y().radius(BAR / 2.0).fill(c.bg_base.alpha(0.92)).dir(Direction::Ltr).child(play_button(s, key, side, BAR, k)).child(scrub(s, key, k)).child(time_label(s, key, k));
    if w >= BAR_MUTE || mode != Mode::Inline {
        bar = bar.child(mute_button(s, key, side, BAR, k));
    }
    match mode {
        Mode::Inline if w >= BAR_POP => {
            bar = bar
                .child(button(id("pop"), &POP_OUT, t::media_open_floating(), side, BAR, false, k, move |s: &mut App, tx| moved(s, key, tx, floating)))
                .child(button(id("full"), &ic::OUTLINE_MAXIMIZE, t::media_enter_full_screen(), side, BAR, false, k, move |s: &mut App, tx| moved(s, key, tx, full)));
        }
        Mode::Panel => {
            bar = bar
                .child(button(id("back"), &PUT_BACK, t::media_put_back(), side, BAR, false, k, move |s: &mut App, tx| moved(s, key, tx, floating)))
                .child(button(id("full"), &ic::OUTLINE_MAXIMIZE, t::media_enter_full_screen(), side, BAR, false, k, move |s: &mut App, tx| moved(s, key, tx, full)));
        }
        Mode::Full => {
            bar = bar.child(button(id("full"), &LEAVE_FULL, t::media_leave_full_screen(), side, BAR, false, k, move |s: &mut App, tx| moved(s, key, tx, full)));
        }
        Mode::Inline => {}
    }
    k.elevate(bar.child(close_button(key, side, BAR, k)), &k.elevation.floating)
}

/// What a clip that won't play says, under its rect, the poster left as it is (DESIGN.md:
/// errors about an object go under it): what happened and what to do, the engine's words behind
/// Details, Save media… when the document keeps the clip, and Close.
fn trouble(s: &App, m: &PageMedia, key: MediaKey, k: &Kit) -> Option<El> {
    let c = &k.c;
    // Each clip's own state, so a second clip failing doesn't take the first one's card away.
    let notice: Option<(Arc<str>, bool)> = match s.media.host.status(&key) {
        Some(Status::Failed { message }) => Some((message, false)),
        Some(Status::Unsupported { reason }) => Some((reason, true)),
        _ => None,
    };
    let refused = s.media.refused == Some(key);
    if notice.is_none() && !refused {
        return None;
    }
    let flash = m.wrapper.as_deref().is_some_and(|w| w.to_ascii_lowercase().contains("flash")) || m.reason.as_deref().is_some_and(|r| r.contains("Flash") || r.contains("SWF"));
    let (title, about) = match &m.source {
        _ if refused => (t::media_refused(), None),
        _ if flash => (t::media_flash(), Some(t::media_flash_about())),
        MediaSource::ExternalFile { .. } => (t::media_file_outside(), Some(t::media_file_outside_about())),
        MediaSource::Unsupported { .. } => (t::media_unsupported(), None),
        _ if notice.as_ref().is_some_and(|(_, unsupported)| *unsupported) => (t::media_unsupported(), None),
        _ if is_sound(m) => (t::media_cant_play_sound(), Some(t::media_cant_play_about())),
        _ => (t::media_cant_play(), Some(t::media_cant_play_about())),
    };
    let keep = matches!(m.source, MediaSource::Embedded { .. } | MediaSource::LegacySound { .. }) && !flash;
    let id = |what: &str| format!("media-{what}-{}-{}", key.page, key.annot);
    let mut card = col().key(id("trouble")).padding(10.0).gap(6.0).radius(8.0).fill(c.bg_base).border(1.0, c.border_base).child(crate::chrome::inline_error(&id("trouble-words"), title.to_string(), k));
    if let Some(about) = about {
        card = card.child(text(about.to_string()).font(k.ty.small).color(c.text_muted).wrap().w_full());
    }
    let why = notice.map(|(message, _)| message.to_string()).filter(|m| !m.is_empty());
    let open = s.media.details == Some(key);
    if let Some(why) = why.as_ref().filter(|_| open) {
        card = card.child(text(why.clone()).font(k.ty.small).color(c.text_faint).wrap_anywhere().w_full().key(id("why")));
    }
    let small = |b: rune_kit::Button| b.control_size(rune_kit::ControlSize::Small);
    let mut actions = row().w_full().gap(4.0).center_y();
    if keep {
        actions = actions.child(small(rune_kit::Button::new(t::media_save()).variant(rune_kit::ButtonVariant::Ghost)).on_press(move |s: &mut App, tx: &mut Tx| save(s, key, tx)).build(k).key(id("save")));
    }
    if why.is_some() {
        let words = if open { t::open_hide_details() } else { t::open_details() };
        actions = actions.child(
            small(rune_kit::Button::new(words).variant(rune_kit::ButtonVariant::GhostMuted))
                .expanded(open)
                .on_press(move |s: &mut App| s.media.details = if s.media.details == Some(key) { None } else { Some(key) })
                .build(k)
                .key(id("details")),
        );
    }
    actions = actions.child(el().grow(1.0)).child(small(rune_kit::Button::new(t::close()).variant(rune_kit::ButtonVariant::GhostMuted)).on_press(move |s: &mut App| dismiss(s, key)).build(k).key(id("dismiss")));
    Some(k.elevate(card.child(actions), &k.elevation.raised))
}

/// The card closed: the clip is at rest again, its poster and pill as they were.
fn dismiss(s: &mut App, key: MediaKey) {
    if s.media.refused == Some(key) {
        s.media.refused = None;
    }
    if s.media.details == Some(key) {
        s.media.details = None;
    }
    s.media.host.close_clip(key);
}

// ---- The pane's and the window's -------------------------------------------

/// The live clip the audio capsule shows: a sound, or a clip with no window of its own.
fn sounding(s: &App) -> Option<MediaKey> {
    let host = &s.media.host;
    let live = |k: &MediaKey| matches!(host.status(k), Some(Status::Playing | Status::Paused | Status::Ended));
    let pick = |k: &MediaKey| live(k) && host.clip(k).is_some() && (host.surface(k).is_none() || host.window(k) == Some(WindowMode::AudioBar));
    s.media.picked.filter(pick).or_else(|| host.playback().keys().find(pick))
}

/// How far the status pills move up for the audio capsule (`viewer::pane`): its height and a gap.
pub fn capsule_room(s: &App) -> f32 {
    if sounding(s).is_some() { CAPSULE + 6.0 } else { 0.0 }
}

/// The audio capsule (`viewer::pane`), `foot` off the pane's bottom, centred: 44 pt, its items
/// concentric, at most 420 pt wide, so the pages stay readable while a sound plays.
pub fn capsule(s: &App, k: &Kit, foot: f32) -> Option<El> {
    let key = sounding(s)?;
    let c = &k.c;
    let side = CAPSULE - 2.0 * INSET;
    let title = item(s, key).map(|m| title_of(&m)).unwrap_or_else(|| t::media_sound().to_string());
    let small = 24.0;
    let bar = row()
        .key("media-capsule")
        .h(CAPSULE)
        .max_w(CAPSULE_MAX_W)
        .w_full()
        .padding(INSET)
        .pr(10.0)
        .gap(8.0)
        .center_y()
        .radius(CAPSULE / 2.0)
        .fill(c.bg_base)
        .border(1.0, c.border_base)
        .role("group")
        .label(t::media_sound_named(&title))
        .focusable(true)
        .focus_ring(2.0, 1.0, c.border_focus)
        .on_focus_change(move |s: &mut App, on: bool, _tx: &mut Tx| focus(s, key, on))
        .child(play_button(s, key, side, CAPSULE, k))
        .child(text(title).font(k.ty.ui_medium).color(c.text_base).truncate_middle().shrink().min_w(60.0).max_w(160.0).a11y_hidden())
        .child(scrub(s, key, k).min_w(96.0))
        .child(time_label(s, key, k))
        .child(mute_button(s, key, small, CAPSULE, k))
        .child(close_button(key, small, CAPSULE, k));
    Some(row().key("media-bar").pin(Some(16.0), None, Some(16.0), Some(foot)).justify_center().child(k.elevate(bar, &k.elevation.floating)))
}

/// The floating panel (`viewer::pane`): the picture 320×180 over the pages' corner, dragged 1:1
/// by its picture, its bar always there with Close.
pub fn panel(s: &App, k: &Kit, foot: f32) -> Option<El> {
    let host = &s.media.host;
    let key = host.playback().keys().find(|k| host.window(k) == Some(WindowMode::Floating) && host.clip(k).is_some())?;
    let surface = host.surface(&key)?;
    let fit = host.fit(&key).surface_fit();
    let title = item(s, key).map(|m| named(&m)).unwrap_or_default();
    let h = host.natural_size(&key).filter(|(w, h)| *w > 0 && *h > 0).map_or(PANEL[1], |(w, h)| (PANEL[0] * h as f32 / w as f32).clamp(140.0, 240.0));
    let picture = el()
        .key("media-panel-picture")
        .size(PANEL[0], h)
        .fill(Color::BLACK)
        .cursor(Cursor::Grab)
        .on_drag(|s: &mut App, d: &mut Drag, tx: &mut Tx| {
            let at = [s.media.panel_rest[0] + d.dx, s.media.panel_rest[1] + d.dy];
            s.media.panel_at.snap(at);
            if d.phase == Phase::Up {
                s.media.panel_rest = at;
            }
            tx.live_only();
        })
        .child(el().absolute(0.0, 0.0).size(PANEL[0], h).native_surface(&surface, fit).fill(Color::TRANSPARENT));
    let bar_w = PANEL[0] - 12.0;
    let card = el()
        .key("media-panel-card")
        .size(PANEL[0], h)
        .radius(10.0)
        .clip_rounded(10.0)
        .role("group")
        .label(title)
        .focusable(true)
        .focus_ring(2.0, 1.0, k.c.border_focus)
        .on_focus_change(move |s: &mut App, on: bool, _tx: &mut Tx| focus(s, key, on))
        .child(picture)
        .child(el().absolute(6.0, h - 6.0 - BAR).child(transport(s, key, bar_w, Mode::Panel, crate::chrome::kit(true))));
    Some(el().key("media-panel").pin(None, None, Some(16.0), Some(foot)).live_offset(&s.media.panel_at).child(k.elevate(card, &k.elevation.overlay)))
}

/// Over the window (`main::view`): the remote-media question and full screen.
pub fn layers(s: &App, k: &Kit, layer: &mut Vec<El>) {
    question(s, k, layer);
    full_screen(s, layer);
}

/// Whether a dialog of the media's is open (`keymap::Layer::Dialog`).
pub fn asking(s: &App) -> bool {
    s.media.host.ask().is_some_and(|a| a.host.is_some())
}

/// A clip the document links to on the web: asked, with the host in full (punycode for a
/// look-alike), before anything is opened; nothing is fetched by this app either way.
fn question(s: &App, k: &Kit, layer: &mut Vec<El>) {
    use rune_kit::{Button, ButtonVariant};
    let Some(ask) = s.media.host.ask() else { return };
    let Some(host) = ask.host.clone() else { return };
    let key = ask.key;
    let plain = ask.uri.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("http://"));
    let actions = row()
        .w_full()
        .padding(16.0)
        .gap(8.0)
        .child(el().grow(1.0))
        .child(Button::new(t::cancel()).variant(ButtonVariant::Ghost).on_press(move |s: &mut App| s.media.host.dismiss_prompt(key)).build(k).key("media-ask-cancel"))
        .child(
            Button::new(t::media_open_in_browser())
                .variant(ButtonVariant::Submit)
                .on_press(move |s: &mut App| {
                    if let Some(uri) = s.media.host.open_external(key) {
                        crate::open_url::open(&uri, s.trace);
                    }
                })
                .build(k)
                .key("media-ask-open")
                .default_button(),
        );
    let mut d = crate::chrome::dialog("media-ask", t::media_ask_title(), Some(t::media_ask_body(&host)), k).width(420.0).fit().open(true).on_close(move |s: &mut App| s.media.host.dismiss_prompt(key));
    if plain {
        d = d.child(row().w_full().px(16.0).child(text(t::media_ask_unencrypted().to_string()).font(k.ty.small).color(k.c.text_muted).wrap().grow(1.0)));
    }
    d.child(actions).build(k, layer);
}

/// Full screen: the picture over the whole window, black at 92%, 48 pt in, its bar under it;
/// complete on the next frame, a dialog to assistive technology, Esc back (`escape`).
fn full_screen(s: &App, layer: &mut Vec<El>) {
    let host = &s.media.host;
    let Some(key) = host.playback().keys().find(|k| host.window(k) == Some(WindowMode::Fullscreen) && host.clip(k).is_some()) else { return };
    let Some(surface) = host.surface(&key) else { return };
    let fit = host.fit(&key).surface_fit();
    let k = crate::chrome::kit(true);
    let title = item(s, key).map(|m| named(&m)).unwrap_or_default();
    let picture = el().key("media-full-picture").grow(1.0).w_full().min_h(0.0).native_surface(&surface, fit).fill(Color::TRANSPARENT).on_press(move |s: &mut App| s.media.host.toggle_play(key));
    let bar = row().w_full().justify_center().child(transport(s, key, 640.0, Mode::Full, k));
    layer.push(
        col()
            .key("media-full")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .padding(48.0)
            .gap(12.0)
            .fill(Color::BLACK.alpha(0.92))
            .role("dialog")
            .label(title)
            .focusable(true)
            .modal(false, move |s: &mut App| full(s, key))
            .child(picture)
            .child(bar),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a minimal valid 1-page PDF with optional extra objects and page `/Annots` entries.
    fn minimal_pdf(annots: &str, extra_objects: &[(u32, &str)]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"%PDF-1.7\n");
        let mut objects: Vec<(u32, String)> = vec![
            (1, "<< /Type /Catalog /Pages 2 0 R >>".into()),
            (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into()),
            (
                3,
                if annots.is_empty() {
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] >>".into()
                } else {
                    format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Annots [{annots}] >>")
                },
            ),
        ];
        for (id, body) in extra_objects {
            objects.push((*id, (*body).into()));
        }
        objects.sort_by_key(|(id, _)| *id);
        let max_id = objects.last().map(|(id, _)| *id).unwrap_or(3);
        let mut offsets = vec![0usize; max_id as usize + 1];
        for (id, body) in &objects {
            offsets[*id as usize] = out.len();
            out.extend_from_slice(format!("{id} 0 obj\n{body}\nendobj\n").as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", max_id + 1).as_bytes());
        for off in offsets.iter().skip(1) {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", max_id + 1).as_bytes());
        out
    }

    fn sound_stream() -> &'static str {
        "<< /R 8000 /C 1 /B 8 /E /Raw /Length 4 >>\nstream\n0000\nendstream"
    }

    fn doc_plain() -> Document {
        Document::from_bytes(minimal_pdf("", &[]), None).expect("plain pdf")
    }

    fn doc_with_sound_annot() -> Document {
        let bytes = minimal_pdf(
            "4 0 R",
            &[
                (4, "<< /Type /Annot /Subtype /Sound /Rect [10 10 40 40] /Sound 5 0 R >>"),
                (5, sound_stream()),
            ],
        );
        Document::from_bytes(bytes, None).expect("sound annot pdf")
    }

    fn doc_with_sound_link() -> Document {
        let bytes = minimal_pdf(
            "4 0 R",
            &[
                (4, "<< /Type /Annot /Subtype /Link /Rect [10 10 80 30] /A << /S /Sound /Sound 5 0 R >> >>"),
                (5, sound_stream()),
            ],
        );
        Document::from_bytes(bytes, None).expect("sound link pdf")
    }

    fn doc_with_3d_only() -> Document {
        let bytes = minimal_pdf(
            "4 0 R",
            &[(4, "<< /Type /Annot /Subtype /3D /Rect [10 10 80 80] >>")],
        );
        Document::from_bytes(bytes, None).expect("3d pdf")
    }

    /// The accessibility node keyed `key`, as Rune's headless tree nests it.
    fn a11y_node<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
        if v["key"] == key {
            return Some(v);
        }
        v["children"].as_array()?.iter().find_map(|c| a11y_node(c, key))
    }

    /// Per-tab mute lives on the tab itself:
    /// - background tab keeps playing audio and shows its speaker icon;
    /// - clicking the icon on the background tab mutes ONLY that tab without switching active tab;
    /// - muting a tab before playing shows the crossed-out speaker and starts new clips muted;
    /// - mute survives document edits (overlay swaps) on that tab and clears when the tab closes.
    #[test]
    fn per_tab_mute_icon_controls_background_tab_without_switching() {
        crate::config::with_test("version = 1\n", || {
            let plain = doc_plain();
            let sound = doc_with_sound_annot();
            let link = doc_with_sound_link();
            let only_3d = doc_with_3d_only();

            assert!(!plain.has_media(), "plain PDF has no media");
            assert!(sound.has_media(), "Sound annotation counts as playable media");
            assert!(link.has_media(), "Sound action link counts as playable media");
            assert!(!only_3d.has_media(), "3D annotation alone is not playable audio/video");

            let mut app = crate::app::init();
            app.viewport = [960.0, 760.0];
            app.canvas = [1200.0, 800.0];
            app.scale = 1.0;

            let sound_id = sound.id();
            let item = sound.media(0)[0].clone();
            let key = key_of(&sound, &item);
            let mut r = (*rendition_of(&item)).clone();
            r.window = reader_core::media::MediaWindow::Hidden;
            let stream = Arc::new(sound.open_page_media(0, 0, sound.rights()).expect("sound stream"));
            let clip = backend::ActiveClip::open(backend::ClipSource::new(MediaKind::Audio, stream)).expect("open clip");

            let mut tab_sound = crate::tab::Tab::new(1, std::path::PathBuf::from("sound.pdf"));
            tab_sound.doc = Some(sound.clone());
            let mut tab_plain = crate::tab::Tab::new(2, std::path::PathBuf::from("plain.pdf"));
            tab_plain.doc = Some(plain.clone());
            app.tabs = vec![tab_sound, tab_plain];
            app.active = 0;

            // Start playing in tab 1, then switch to tab 2 (tab 1 plays audio in the background).
            app.media.host.add_document(sound.clone());
            let _ = app.media.host.drive_test_open(key, Arc::new(r), clip);
            app.activate(1);
            assert_eq!(app.active, 1, "tab 2 is active");
            assert_eq!(app.media.host.status(&key), Some(Status::Playing), "background audio keeps playing");
            assert_eq!(app.media.host.tab_audio_state(sound_id), reader_core::media::TabAudio::Playing);
            assert_eq!(app.media.host.tab_audio_state(plain.id()), reader_core::media::TabAudio::None);

            fn view(s: &App, _: &mut rune::Cx<App>) -> El {
                let k = crate::chrome::kit(false);
                col()
                    .w_full()
                    .h_full()
                    .child(crate::chrome::tab_bar(s, k, rune::ChromeInsets::default(), Some(800.0)))
                    .child(crate::chrome::toolbar(s, k))
            }
            let mut rt = rune::Runtime::new(app, view, (800.0, 120.0), rune::Env::new(false, 1.0));
            rt.frame(0.0);

            // Toolbar has no mute button; background tab 1 has its clickable speaker icon; tab 2 does not.
            assert!(rt.find("media-global-mute").is_none(), "toolbar mute button must be removed");
            assert!(rt.find("tab-mute-2").is_none(), "idle unmuted plain tab has no speaker icon");
            let (x, y) = rt.find("tab-mute-1").expect("background playing tab must show speaker icon");

            // The speaker is a real button in the accessibility tree, under the tab, not pruned
            // with the tab's leading avatar.
            let tree = rt.accessibility_json();
            let mark = a11y_node(&tree, "tab-mute-1").expect("speaker button must be in the accessibility tree");
            assert_eq!(mark["role"], "button", "the speaker mark is a button");
            assert_eq!(mark["name"].as_str(), Some(t::mute_tab()), "a playing tab's button names Mute tab");
            assert!(a11y_node(&tree, "tab-mute-2").is_none(), "the plain tab has no speaker button");

            // Clicking tab 1's speaker icon from tab 2 mutes tab 1 without switching away from tab 2.
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(1.0 / 60.0);
            assert_eq!(rt.state.active, 1, "clicking background tab's mute icon must not switch tabs");
            assert!(rt.state.media.host.is_doc_muted(sound_id), "tab 1 must now be muted");
            assert!(rt.state.media.host.is_muted(&key), "playing clip in tab 1 must be muted");
            assert!(!rt.state.media.host.is_doc_muted(plain.id()), "tab 2 must stay unmuted");
            assert_eq!(rt.state.media.host.tab_audio_state(sound_id), reader_core::media::TabAudio::Muted);
            assert!(rt.find("tab-mute-1").is_some(), "muted tab keeps its crossed-out speaker icon");
            let tree = rt.accessibility_json();
            let mark = a11y_node(&tree, "tab-mute-1").expect("muted speaker button stays in the accessibility tree");
            assert_eq!(mark["name"].as_str(), Some(t::unmute_tab()), "a muted tab's button names Unmute tab");

            // The overlay covers only its own 18 pt box: clicking the tab's title selects it.
            let (tx0, ty0) = rt.find("t-1").expect("tab 1's slot");
            rt.pointer_down(tx0, ty0);
            rt.pointer_up(tx0, ty0);
            rt.frame(1.0 / 60.0);
            assert_eq!(rt.state.active, 0, "clicking the tab's title still selects the tab");

            // Muting survives an edit overlay swap on tab 1 and clears when tab 1 closes.
            let sound_edited = doc_with_sound_annot();
            let edited_id = sound_edited.id();
            replaced(&mut rt.state.media, Some(&sound), &sound_edited);
            assert!(rt.state.media.host.is_doc_muted(edited_id), "per-tab mute survives document edits");
            closed(&mut rt.state.media, edited_id);
            assert!(!rt.state.media.host.is_doc_muted(edited_id), "per-tab mute clears on close");
        });
    }

    /// The tab's context menu offers Mute tab only when its document has playable audio/video:
    /// a plain PDF (like one with only a 3D annotation) has nothing to mute, a sound PDF does.
    #[test]
    fn tab_menu_offers_mute_only_for_documents_with_media() {
        crate::config::with_test("version = 1\n", || {
            let mut app = crate::app::init();
            let mut tab_plain = crate::tab::Tab::new(1, std::path::PathBuf::from("plain.pdf"));
            tab_plain.doc = Some(doc_plain());
            let mut tab_sound = crate::tab::Tab::new(2, std::path::PathBuf::from("sound.pdf"));
            tab_sound.doc = Some(doc_with_sound_annot());
            let mut tab_3d = crate::tab::Tab::new(3, std::path::PathBuf::from("only-3d.pdf"));
            tab_3d.doc = Some(doc_with_3d_only());
            app.tabs = vec![tab_plain, tab_sound, tab_3d];
            app.active = 0;

            assert!(!crate::chrome::tab_can_mute(&app, 1), "a plain PDF must not offer Mute tab");
            assert!(crate::chrome::tab_can_mute(&app, 2), "a PDF with playable media offers Mute tab");
            assert!(!crate::chrome::tab_can_mute(&app, 3), "a 3D-only PDF must not offer Mute tab");
            app.tabs[1].doc = None;
            assert!(!crate::chrome::tab_can_mute(&app, 2), "a document-less tab must not offer Mute tab");
        });
    }

    /// G46: for a sound with no drawn appearance (or a Sound annotation), the in-page Play pill
    /// and its paper card must stay mounted while the clip is playing, paused, and ended, showing
    /// live state and letting the reader pause, resume, and replay in place.
    #[test]
    fn in_page_sound_pill_stays_mounted_and_tracks_playback_state() {
        crate::config::with_test("version = 1\n", || {
            let doc = doc_with_sound_annot();
            let sizes = Arc::new(doc.page_sizes_quick(&[]).0);
            let mut app = crate::app::init();
            app.viewport = [800.0, 600.0];
            app.canvas = [800.0, 600.0];
            app.scale = 1.0;
            let mut tab = crate::tab::Tab::new(1, std::path::PathBuf::from("sound.pdf"));
            tab.view.layout = crate::layout::Layout::new(sizes, 1.0, app.viewport, app.scale);
            tab.view.placed = true;
            tab.view.viewport = app.viewport;
            let item = doc.media(0)[0].clone();
            let key = key_of(&doc, &item);
            tab.doc = Some(doc.clone());
            app.tabs = vec![tab];
            app.active = 0;

            // Seed the media machine in the AudioBar slot with the real decoded WAV stream.
            let mut r = (*rendition_of(&item)).clone();
            r.window = reader_core::media::MediaWindow::Hidden;
            let stream = Arc::new(doc.open_page_media(0, 0, doc.rights()).expect("sound stream"));
            let clip = backend::ActiveClip::open(backend::ClipSource::new(MediaKind::Audio, stream)).expect("open clip");
            app.media.host.add_document(doc.clone());
            let ticket = app.media.host.drive_test_open(key, Arc::new(r), clip);
            assert_eq!(app.media.host.status(&key), Some(Status::Playing));
            assert_eq!(app.media.host.window(&key), Some(WindowMode::AudioBar));

            fn view(s: &App, _: &mut rune::Cx<App>) -> El {
                let tab = s.tab().expect("tab");
                let doc = tab.doc.as_ref().expect("doc");
                let page = page_content(s, doc, 0, tab.view.layout.zoom, (800.0, 600.0), el().size(800.0, 600.0));
                let mut overlays = Vec::new();
                layer(s, &tab.view, doc, 0, true, &mut overlays);
                el().size(800.0, 600.0).child(page).children(overlays)
            }

            let mut rt = rune::Runtime::new(app, view, (800.0, 600.0), rune::Env::new(false, 1.0));
            rt.frame(0.0);
            let pkey = pill_key(key);
            let ckey = format!("media-card-{}", item.index);

            // Playing: both the poster-less card and the in-page pill stay mounted.
            assert!(rt.find(&ckey).is_some(), "paper card must remain mounted while playing");
            assert!(rt.find(&pkey).is_some(), "in-page pill must remain mounted while playing");
            assert!(matches!(state(&rt.state, key), State::Live { playing: true, ended: false }));

            // A 30 pt card can't hold the titled capsule: the pill sits outside it, never across
            // its border.
            fn rect_of(rt: &rune::Runtime<App>, key: &str) -> [f32; 4] {
                rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key) && !e.exiting).expect(key).rect
            }
            let ([cx, cy, cw, ch], [px, py, pw, ph]) = (rect_of(&rt, &ckey), rect_of(&rt, &pkey));
            // The card is drawn in the page (at 0, 0 here), the pill where `layer` puts the page.
            let v = &rt.state.tab().expect("tab").view;
            let page = v.layout.page_rect(0);
            let (cx, cy) = (cx + page.x0, cy + page.y0 - v.origin_y);
            assert!(px >= cx + cw || px + pw <= cx || py >= cy + ch || py + ph <= cy, "pill {:?} overlaps its card {:?}", [px, py, pw, ph], [cx, cy, cw, ch]);

            // Pressing the pill pauses in place; pill and card remain mounted.
            let (x, y) = rt.find(&pkey).expect("pill");
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(1.0 / 60.0);
            assert_eq!(rt.state.media.host.status(&key), Some(Status::Paused));
            assert!(rt.find(&ckey).is_some(), "paper card must remain mounted while paused");
            assert!(rt.find(&pkey).is_some(), "in-page pill must remain mounted while paused");
            assert!(matches!(state(&rt.state, key), State::Live { playing: false, ended: false }));

            // Pressing the pill while paused resumes playback in place.
            let (x, y) = rt.find(&pkey).expect("pill while paused");
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(2.0 / 60.0);
            assert_eq!(rt.state.media.host.status(&key), Some(Status::Playing));

            // Clip ends: pill and card stay mounted in replay (ended) state, and pressing replays.
            rt.state.media.host.drive_test_ended(ticket);
            let mut rt2 = rune::Runtime::new(rt.state, view, (800.0, 600.0), rune::Env::new(false, 1.0));
            rt2.frame(0.0);
            assert_eq!(rt2.state.media.host.status(&key), Some(Status::Ended));
            assert!(rt2.find(&ckey).is_some(), "paper card must remain mounted when ended");
            let (x, y) = rt2.find(&pkey).expect("in-page pill must remain mounted when ended");
            assert!(matches!(state(&rt2.state, key), State::Live { playing: false, ended: true }));
            rt2.pointer_down(x, y);
            rt2.pointer_up(x, y);
            rt2.frame(1.0 / 60.0);
            assert_eq!(rt2.state.media.host.status(&key), Some(Status::Playing), "pressing ended pill must replay");
        });
    }

    /// G45: replacing a tab's document with an edited overlay (new `Document::id`, as happens on
    /// form fills, annotations, scripts, and timer ticks) must keep playing clips uninterrupted as
    /// long as the clip survives in the new document, and stop them when the clip is removed.
    #[test]
    fn playing_media_survives_document_edits_and_stops_when_removed() {
        crate::config::with_test("version = 1\n", || {
            let doc1 = doc_with_sound_annot();
            let item = doc1.media(0)[0].clone();
            let key1 = key_of(&doc1, &item);

            let mut media = Media::default();
            media.host.add_document(doc1.clone());
            let mut r = (*rendition_of(&item)).clone();
            r.window = reader_core::media::MediaWindow::Hidden;
            let stream = Arc::new(doc1.open_page_media(0, 0, doc1.rights()).expect("sound stream"));
            let clip = backend::ActiveClip::open(backend::ClipSource::new(MediaKind::Audio, stream)).expect("open clip");
            let _ = media.host.drive_test_open(key1, Arc::new(r), clip);
            assert_eq!(media.host.status(&key1), Some(Status::Playing));
            media.picked = Some(key1);

            // Simulate an edit overlay (new Document::id containing the same Sound annotation).
            let doc2 = doc_with_sound_annot();
            assert_ne!(doc1.id(), doc2.id(), "overlay always gets a fresh Document::id");
            replaced(&mut media, Some(&doc1), &doc2);

            let key2 = MediaKey::new(doc2.id(), key1.page, key1.annot);
            assert_eq!(media.host.status(&key1), None, "old doc id must be rekeyed");
            assert_eq!(media.host.status(&key2), Some(Status::Playing), "clip must stay Playing across edits");
            assert_eq!(media.picked, Some(key2), "UI key references must follow the rekeyed clip");

            // Now replace with a document where the clip was removed: playback must stop.
            let doc_plain = doc_plain();
            replaced(&mut media, Some(&doc2), &doc_plain);
            assert_eq!(media.host.status(&key2), None, "removed clip must stop");
            assert!(media.host.playback().is_empty(), "no lingering slots after clip removal");
            assert_eq!(media.picked, None);
        });
    }
}