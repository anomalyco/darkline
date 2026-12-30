//! Connect OpenCode, as the person sees it: pressed on the offer or in Settings, a dialog says
//! it's connecting, then that it's done (OpenCode's tile and the app's drawn together, a check
//! between them) or why not, with Try again. Before it, Connect hid the offer and started the
//! connection on its own thread, and nothing on screen changed: whether it worked was only to be
//! read in Settings, under Agents.
//!
//! Exception to DESIGN.md at the owner's request (2026-12-19): the connected emblem moves once,
//! about 1.3 s, as it lands; the dialog itself appears whole and its words land at
//! once. Every frame of it is Rune's own: `Sequence`s and `Tween`s the renderer samples on its
//! clock, so a frame runs no poll, view or layout, and once they end nothing draws again. While
//! connecting, the dots between the tiles are a `Cycle`, as a spinner's are. Under Reduce Motion
//! the sequences land on their last pose, the cycle holds still and the lines are drawn whole.

use super::handoff;
use super::opencode::{self, Status};
use crate::app::App;
use reader_i18n::t;
use rune::time::Instant;
use rune::{Beat, Color, Cycle, Easing, El, LineCap, Sequence, Shape, Tween, Tx, canvas, col, el, row, text};
use rune_kit::{Button, ButtonVariant, Kit, Spinner};
use rune_theme_opencode::icons as ic;
use std::time::Duration;

/// The least time "Connecting" shows: a connection on this machine takes milliseconds, and a
/// dialog that changed on its first frames would read as a flicker, not as something done.
const HOLD: Duration = Duration::from_millis(520);
/// No word from OpenCode by now (its first look takes two requests of 5 s at most): say so.
const ANSWER: Duration = Duration::from_secs(20);
/// While connecting, how often the status is read again. Its change wakes the window
/// (`opencode::set_status`); reading it on a timer too, for the second or so this lasts, keeps a
/// wake that went astray (a headless run's clock) from leaving it connecting.
const LOOK: Duration = Duration::from_millis(100);

/// The dialog while it's up.
pub struct Dialog {
    phase: Phase,
    /// When the phase began.
    since: Instant,
}

enum Phase {
    Connecting,
    Connected(Show),
    Failed(Why),
}

/// Why it didn't connect: what OpenCode's follower found, or no answer in time.
#[derive(Clone, PartialEq)]
enum Why {
    Status(Status),
    Silent,
}

/// The connected emblem's lines, drawn on by the renderer from when they first show; kept here
/// so the view's rebuilds don't start them again.
struct Show {
    link: Tween<[f32; 2]>,
    shine: Tween<[f32; 2]>,
    check: Tween<[f32; 2]>,
}

impl Show {
    fn new() -> Show {
        Show { link: drawn(0.0, 0.30), shine: travel(0.16, 0.62, 0.24), check: drawn(0.44, 0.72) }
    }
}

/// A trim drawing a line on, linearly, from `start` to `end` seconds after it shows: its end
/// starts far enough before 0 to cross it at `start` (a trim is clamped to 0…1).
fn drawn(start: f32, end: f32) -> Tween<[f32; 2]> {
    let from = -start / (end - start);
    Tween::linear([0.0, from], [0.0, 1.0], Duration::from_secs_f32(end))
}

/// A bright stretch `len` long travelling the line, entering at `start` and gone at `end`.
fn travel(start: f32, end: f32, len: f32) -> Tween<[f32; 2]> {
    let speed = (1.0 + len) / (end - start);
    let at0 = -len - speed * start;
    Tween::linear([at0, at0 + len], [at0 + speed * end, at0 + speed * end + len], Duration::from_secs_f32(end))
}

impl Dialog {
    fn connecting() -> Dialog {
        Dialog { phase: Phase::Connecting, since: Instant::now() }
    }
}

/// Connect pressed: OpenCode connected (remembered), and the dialog up, connecting.
pub fn start(s: &mut App) {
    s.agents.handoff = Default::default();
    super::set_pref(super::PREF_OPENCODE, true);
    opencode::connect();
    s.agents.connect = Some(Dialog::connecting());
    s.mark_dirty();
}

/// What the follower's status says of a connection just started: not yet, connected, or why not.
fn outcome(status: &Status) -> Option<Result<(), Why>> {
    match status {
        // Off: the follower hasn't looked yet (a look from before Connect said so).
        Status::Unknown | Status::Off => None,
        Status::Ready => Some(Ok(())),
        s => Some(Err(Why::Status(s.clone()))),
    }
}

/// The dialog's phase as time passes and OpenCode answers; true when it changed. Connecting
/// holds at least `HOLD`, and says OpenCode didn't answer after `ANSWER`; failed, it still
/// turns connected if OpenCode starts meanwhile (the follower keeps looking). Connected stays.
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let Some(d) = &mut s.agents.connect else { return false };
    let status = opencode::status();
    let now = Instant::now();
    let held = now.saturating_duration_since(d.since);
    let next = match (&d.phase, outcome(&status)) {
        (Phase::Connecting, None) if held >= ANSWER => Some(Phase::Failed(Why::Silent)),
        (Phase::Connecting, None) => {
            tx.wake_after((ANSWER - held).min(LOOK));
            None
        }
        (Phase::Connecting, Some(_)) if held < HOLD => {
            tx.wake_after(HOLD - held);
            None
        }
        (Phase::Connecting | Phase::Failed(_), Some(Ok(()))) => Some(Phase::Connected(Show::new())),
        (Phase::Connecting, Some(Err(why))) => Some(Phase::Failed(why)),
        // A different reason now (OpenCode started, but it's too old): say that one.
        (Phase::Failed(was), Some(Err(why))) if *was != why => Some(Phase::Failed(why)),
        _ => None,
    };
    let Some(phase) = next else { return false };
    d.phase = phase;
    d.since = now;
    tx.announce(title(d), rune::LiveRegion::Polite);
    true
}

fn title(d: &Dialog) -> String {
    match d.phase {
        Phase::Connecting => t::agents_connecting().to_string(),
        Phase::Connected(_) => t::agents_connected_title().to_string(),
        Phase::Failed(Why::Status(Status::Waiting | Status::NotRunning)) => t::agents_opencode().to_string(),
        Phase::Failed(_) => t::agents_connect_failed().to_string(),
    }
}

/// Why it didn't connect, in the words Settings uses, and what to do.
fn reason(why: &Why) -> String {
    match why {
        Why::Silent => t::agents_connect_silent().to_string(),
        Why::Status(Status::Waiting) => t::agents_waiting_project(crate::brand::NAME),
        Why::Status(Status::NotInstalled) => t::agents_opencode_not_installed().to_string(),
        Why::Status(Status::NotOurs) => t::agents_opencode_not_ours().to_string(),
        Why::Status(Status::TooOld(running)) => match opencode::installed_version() {
            Some(i) if opencode::new_enough(&i) => t::agents_opencode_server_old(i, running.clone()),
            _ => t::agents_opencode_too_old(running.clone()),
        },
        Why::Status(_) => t::agents_opencode_not_started().to_string(),
    }
}

fn close(s: &mut App) {
    s.agents.connect = None;
    s.agents.handoff = Default::default();
}

fn done(s: &mut App, _: &mut Tx) {
    close(s);
}

fn try_again(s: &mut App, _: &mut Tx) {
    opencode::connect();
    s.agents.connect = Some(Dialog::connecting());
}

fn open_settings(s: &mut App, tx: &mut Tx) {
    close(s);
    crate::settings::open_at(s, super::SETTINGS.id, tx);
}

// ---- The emblem ----

/// The emblem's box, and its tiles' side and place.
const W: f32 = 264.0;
const H: f32 = 96.0;
const TILE: f32 = 56.0;
const TILE_X: f32 = 24.0;
const MID: f32 = H / 2.0;
/// How far each tile comes in as they link.
const IN: f32 = 10.0;
const BADGE: f32 = 30.0;

/// No bounce, stopping softly (DESIGN.md's springs, as a curve).
const OUT: Easing = Easing::cubic(0.2, 0.8, 0.3, 1.0);

static LEFT_IN: [Beat; 2] = [Beat::new(0.0), Beat::new(0.32).translate(IN, 0.0).easing(OUT)];
static RIGHT_IN: [Beat; 2] = [Beat::new(0.0), Beat::new(0.32).translate(-IN, 0.0).easing(OUT)];
/// The badge comes up where the line meets, from half its size: hidden until its delay is up.
static BADGE_UP: [Beat; 2] = [Beat::new(0.0).opacity(0.0).scale(0.5), Beat::new(0.26).easing(OUT)];
/// A ring leaving the badge once: unseen until its delay is up, then wide and gone.
static RING: [Beat; 3] = [Beat::new(0.0).opacity(0.0), Beat::new(0.05).opacity(0.5).scale(1.06).easing(Easing::LINEAR), Beat::new(0.8).opacity(0.0).scale(2.7).easing(OUT)];

/// The dots between the tiles while connecting, as a spinner's: a wave crossing them left to
/// right, OpenCode's side to the app's.
const DOTS: usize = 7;
static WAVE: [(f32, f32); 4] = [(0.0, 0.4), (0.22, 1.0), (0.5, 0.4), (1.0, 0.4)];

fn tile_opencode(k: &Kit) -> El {
    // OpenCode's mark in the inverse of the text, as its own app icon is drawn: a dark tile in
    // light, a light one in dark, beside the app's paper one. The mark is 16 of its icon's 20
    // wide, at its left: centred by its own width.
    let (h, w) = (30.0, 30.0 * 0.8);
    el().dir(rune::Direction::Ltr).size(TILE, TILE).radius(13.0).fill(k.c.text_strong).child(rune::icon(&super::view::OPENCODE_MARK, h).color(k.c.layer_01).absolute((TILE - w) / 2.0, (TILE - h) / 2.0))
}

fn tile_app() -> El {
    crate::about::mark(TILE)
}

/// The emblem for a phase: the two tiles, and between them the dots, the link and its check, or
/// the warning circle.
fn emblem(d: &Dialog, k: &Kit, still: bool) -> El {
    let c = &k.c;
    let left = tile_opencode(k).key("tile-opencode").absolute(TILE_X, MID - TILE / 2.0);
    let right = tile_app().key("tile-app").absolute(W - TILE_X - TILE, MID - TILE / 2.0);
    let gap = (TILE_X + TILE, W - TILE_X - TILE);
    // Each phase its own layer: it lands whole, and what plays in it plays from its start.
    let (key, mut e) = match &d.phase {
        Phase::Connecting => {
            let mut e = el();
            let step = (gap.1 - gap.0) / (DOTS + 1) as f32;
            for i in 0..DOTS {
                let wave = Cycle { period: 1.2, phase: i as f32 * 0.07, stops: &WAVE, still: 0.75, fps: Cycle::DISPLAY_RATE };
                let x = gap.0 + step * (i + 1) as f32;
                e = e.child(el().key(format!("dot-{i}")).absolute(x - 2.0, MID - 2.0).size(4.0, 4.0).radius(2.0).fill(c.text_strong).a11y_hidden().cycle(wave));
            }
            ("connecting", e.child(left).child(right))
        }
        Phase::Failed(_) => {
            let mut e = el();
            let step = (gap.1 - gap.0) / (DOTS + 1) as f32;
            for i in (0..DOTS).filter(|i| *i != DOTS / 2) {
                let x = gap.0 + step * (i + 1) as f32;
                e = e.child(el().absolute(x - 2.0, MID - 2.0).size(4.0, 4.0).radius(2.0).fill(c.text_faint));
            }
            let warn = rune::icon(&ic::CIRCLE_EXCLAMATION, 22.0).color(c.danger.fg).absolute(W / 2.0 - 11.0, MID - 11.0);
            ("failed", e.child(warn).child(left).child(right))
        }
        Phase::Connected(show) => {
            let (x0, x1) = gap;
            let line = |w: f32, ink: Color| canvas(Shape::new().stroke_with(vec![[0.0, 6.0], [x1 - x0, 6.0]], false, w, LineCap::Round, ink)).absolute(x0, MID - 6.0).size(x1 - x0, 12.0);
            let bind = |e: El, tw: &Tween<[f32; 2]>| if still { e } else { e.live_trim(tw) };
            let glow = bind(line(8.0, c.bg_accent.alpha(0.16)).key("glow"), &show.link);
            let link = bind(line(2.0, c.bg_accent).key("link"), &show.link);
            // The shine is all motion: under Reduce Motion there's none.
            let shine = (!still).then(|| line(2.5, Color::WHITE.alpha(if k.dark { 0.9 } else { 0.85 })).key("shine").live_trim(&show.shine));
            let ring = |key: &'static str, delay: f64| {
                el().key(key).absolute(W / 2.0 - BADGE / 2.0, MID - BADGE / 2.0).size(BADGE, BADGE).radius(BADGE / 2.0).border(1.5, c.bg_accent).sequence(Sequence::new(&RING).delay(delay))
            };
            // The check as a pen writes it: the short stroke down full, the long one up thinning
            // as it goes, drawn on in that order.
            let ink = c.submit_fg;
            let check = Shape::new().line([9.4, 15.4], [13.4, 19.4], 2.9, LineCap::Round, ink).line([13.4, 19.4], [17.0, 15.0], 2.5, LineCap::Round, ink).line([17.0, 15.0], [20.8, 10.6], 1.9, LineCap::Round, ink);
            let check = canvas(check).absolute(0.0, 0.0).size(BADGE, BADGE);
            let badge = el()
                .key("badge")
                .absolute(W / 2.0 - BADGE / 2.0, MID - BADGE / 2.0)
                .size(BADGE, BADGE)
                .radius(BADGE / 2.0)
                .fill(c.bg_icon_button_contrast)
                .shadow(2.0, 10.0, c.bg_accent.alpha(0.35))
                .sequence(Sequence::new(&BADGE_UP).delay(0.24))
                .child(bind(check, &show.check));
            // Rune mirrors absolute positions, but translations stay physical.
            let (towards, back) = if reader_i18n::Language::current().rtl() { (&RIGHT_IN, &LEFT_IN) } else { (&LEFT_IN, &RIGHT_IN) };
            let left = left.sequence(Sequence::new(towards));
            let right = right.sequence(Sequence::new(back));
            ("connected", el().child(glow).child(link).children(shine).child(ring("ring-1", 0.42)).child(ring("ring-2", 0.58)).child(left).child(right).child(badge))
        }
    };
    e = e.key(format!("connect-emblem-{key}")).absolute(0.0, 0.0).size(W, H);
    el().key("connect-emblem").size(W, H).pixel_snap(false).a11y_hidden().child(e)
}

// ---- The dialog ----

/// The dialog, over the window's other layers. `still`: Reduce Motion.
pub fn dialog(s: &App, k: &Kit, still: bool, layer: &mut Vec<El>) {
    let Some(d) = &s.agents.connect else { return };
    let c = &k.c;
    let buttons = handoff::button_kit(k);
    let heading = text(title(d)).font(crate::about::display(k, 19.0)).color(c.text_strong).wrap_anywhere().align(rune::Align::Center).max_w(408.0);
    let heading = match d.phase {
        // The spinner before the words while it connects.
        Phase::Connecting => row().gap(8.0).center().child(Spinner::new().size(14.0).color(crate::chrome::progress(k, c.icon_muted)).build(k)).child(heading),
        _ => row().center().child(heading),
    };
    let about = match &d.phase {
        Phase::Connecting => t::agents_connecting_about().to_string(),
        Phase::Connected(_) => t::agents_connected_about().to_string(),
        Phase::Failed(why) => reason(why),
    };
    let ready = matches!(d.phase, Phase::Connected(_));
    let about = text(about).font(k.ty.ui).color(c.text_muted).wrap_anywhere().align(rune::Align::Center).max_w(if ready { 540.0 } else { 390.0 }).shrink().min_w(0.0);
    let button = |label: &str, variant: ButtonVariant, key: &'static str, f: fn(&mut App, &mut Tx)| Button::new(label.to_string()).variant(variant).on_press(f).build(&buttons).key(key);
    let actions = match d.phase {
        Phase::Connecting => vec![button(t::close(), ButtonVariant::Neutral, "connect-close", done)],
        Phase::Failed(Why::Status(Status::Waiting | Status::NotRunning)) => vec![
            button(t::close(), ButtonVariant::Ghost, "connect-close", done),
            handoff::open_button(k),
        ],
        Phase::Connected(_) => vec![handoff::copy_button(s, k, t::agents_copy_prompt()), handoff::open_button(k), button(t::done(), ButtonVariant::Submit, "connect-done", done).default_button()],
        Phase::Failed(_) => vec![
            button(t::close(), ButtonVariant::Ghost, "connect-close", done),
            button(t::agents_open_settings(), ButtonVariant::Neutral, "connect-settings", open_settings),
            button(t::agents_try_again(), ButtonVariant::Submit, "connect-retry", try_again).default_button(),
        ],
    };
    let body = col()
        .key("connect-body")
        .w_full()
        .shrink()
        .min_h(0.0)
        .items_center()
        .scroll(rune::ScrollSpec { stick_bottom: false })
        .scroll_edge_fade(16.0)
        .scroll_margin(16.0)
        .child(emblem(d, k, still))
        .child(heading.w_full().mt(14.0))
        .child(row().w_full().min_h(if ready { k.ty.ui.line_px() } else { 2.0 * k.ty.ui.line_px() }).justify_center().items_start().mt(6.0).child(about))
        .children(ready.then(|| handoff::example_card(s, k).mt(16.0)))
        .children(handoff::feedback(s, k));
    let card = col()
        .key("connect-dialog")
        .role("dialog")
        .label(title(d))
        .w_full().max_w(if ready { 592.0 } else { 492.0 })
        .max_h_full()
        .radius(14.0)
        .clip_rounded(14.0)
        .fill(c.layer_01)
        .border(1.0, c.border_muted)
        .items_center()
        .pt(24.0)
        .px(24.0)
        .pb(20.0)
        .child(body)
        .child(row().key("connect-actions").w_full().justify_center().gap(8.0).flex_wrap().mt(22.0).children(actions))
        .modal(true, close);
    layer.push(el().key("connect-scrim").absolute(0.0, 0.0).w_full().h_full().fill(c.scrim).a11y_hidden());
    layer.push(col().key("connect-layer").absolute(0.0, 0.0).w_full().h_full().padding(16.0).center().child(k.elevate(card, &k.elevation.overlay)));
}
