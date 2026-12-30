//! What the person sees of agents: the pill at the foot of the pages while one works (its grid, the
//! step in a few words, Stop; then Resume or Undo its changes) and the mark on its document's tab
//! (`chrome::tab_bar`), the outlines it points at, the Agents section of Settings (OpenCode, other
//! apps), and the offer to connect OpenCode.

use super::handoff;
use super::grid::{Figure, Pose};
use super::opencode::{Job, Status};
use super::{Ended, Working};
use crate::app::App;
use reader_i18n::t;
use rune::{Anim, Color, Curve, Easing, El, Spring, TextStyle, Transition, Tx, col, el, row, text};
use rune_kit::{Badge, Button, ButtonVariant, ControlSize, Kit, Spinner, Switch, Toast};

/// The pill's height: a capsule, round-ended.
pub const H: f32 = 46.0;
/// Its words at their widest: a longer step, or a long file's name, is cut.
const WIDE: f32 = 320.0;
/// Its width, and its place beside Stop, glide to a new step's words: no bounce, stopping dead
/// (DESIGN.md's springs).
const GLIDE: Spring = Spring::new(0.22, 0.0);
/// It leaves as a popover does (DESIGN.md): fading, a little smaller.
const LEAVE: Curve = Curve::tween(0.2, Easing::EASE_OUT);
const NAME: TextStyle = TextStyle::new(13.0, 600.0).lh(20.0);
/// Tabular figures: a scan's page number counts up in place.
const WORDS: TextStyle = TextStyle { features: "'tnum' 1", ..TextStyle::new(13.0, 500.0).lh(20.0) };
const BUTTON: TextStyle = TextStyle::new(12.5, 500.0).lh(16.0);
/// OpenCode's mark as its own UI draws it (`Mark`, 16 × 20, in anomalyco/opencode's
/// packages/ui/src/components/logo.tsx), at the left of a square icon: the O in the colour it's
/// given, its inner square at the 0.2 OpenCode's app gives it (packages/app's opencode-logo.tsx),
/// as its --icon-weak-base sits under --icon-strong-base in both themes.
pub(super) static OPENCODE_MARK: rune::Icon = rune::Icon {
    name: "opencode-mark",
    view: 20.0,
    body: r#"<path d="M12 16H4V8H12V16Z" fill="currentColor" fill-opacity="0.2"/><path d="M12 4H4V16H12V4ZM16 20H0V0H16V20Z" fill="currentColor"/>"#,
};
/// Its height beside OpenCode's name: 1.5 pt a unit of its 20, so its edges land on whole pixels
/// at 1× and 2×.
const MARK: f32 = 30.0;
const STOP: TextStyle = TextStyle::new(12.5, 600.0).lh(16.0);

/// What the pill says: who, the step in a few words (none: its name alone), and the moment.
#[derive(Clone, PartialEq)]
pub(super) struct Line {
    pub agent: String,
    pub words: String,
    pub state: State,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum State {
    Working,
    /// Waiting for the person.
    Asking,
    Stopped,
    Done,
    Failed,
}

/// The pill's line now. Working: what it waits for or scans, where it works when that isn't the
/// document in front, else the agent's own words or its latest call's, until it's been quiet a
/// while (then its name alone: what it does between calls isn't known).
pub(super) fn line(s: &App) -> Option<Line> {
    let w = s.agents.working.as_ref()?;
    let (state, words) = if s.agents.stopped.contains(&w.session) {
        (State::Stopped, t::agents_stopped_step().to_string())
    } else if let Some((how, _)) = w.ended {
        match how {
            Ended::Done => (State::Done, t::done().to_string()),
            Ended::Failed => (State::Failed, t::agents_failed().to_string()),
        }
    } else if super::asking(s, w) {
        (State::Asking, t::agents_waiting_password().to_string())
    } else if let Some((page, _)) = scanning(s, w) {
        (State::Working, t::scan_scanning_page(page))
    } else if !here(s, w) {
        (State::Working, t::agents_in_document(title(s, w)))
    } else if s.agents.idle {
        (State::Working, String::new())
    } else {
        (State::Working, w.message.clone().unwrap_or_else(|| step(w.figure).to_string()))
    };
    Some(Line { agent: w.session.name(), words, state })
}

/// The line as a screen reader hears it when it changes; nothing for the name alone.
pub(super) fn spoken(l: &Line) -> Option<String> {
    match l.state {
        State::Stopped => Some(t::agents_stopped(&l.agent)),
        _ if l.words.is_empty() => None,
        _ => Some(t::agents_said(&l.agent, &l.words)),
    }
}

/// A call's figure in words.
fn step(f: Figure) -> &'static str {
    match f {
        Figure::Scan => t::agents_step_reading(),
        Figure::Stamp => t::agents_step_marking(),
        Figure::Fill => t::agents_step_redacting(),
        Figure::Turn => t::agents_step_turning(),
        Figure::Shift => t::agents_step_arranging(),
        Figure::Caret => t::agents_step_writing(),
    }
}

/// The agent works in the document in front.
fn here(s: &App, w: &Working) -> bool {
    s.tab().is_some_and(|t| t.id == w.tab)
}

/// Its document's name.
fn title<'a>(s: &'a App, w: &Working) -> &'a str {
    s.tabs.iter().find(|t| t.id == w.tab).map_or("", |t| t.title.as_str())
}

/// The agent's scan under way: the page at the scanner, as the scan row numbers it, and its
/// number in this run.
fn scanning(s: &App, w: &Working) -> Option<(u64, usize)> {
    let sc = s.agents.scanning.as_ref().filter(|sc| sc.session == w.session)?;
    let page = crate::scan::page_now(s)?;
    Some((page, (page as usize).saturating_sub(sc.count + sc.blanks).max(1)))
}

/// The pill while an agent works: a dark capsule at the foot of the pages, under the status pills
/// (`viewer::pane`), so it covers no control and moves nothing. Its grid (`grid`), its name, the step
/// in a few words, and Stop beside it; waiting for the person, a ring in the focus colour; done, a word and it
/// leaves; failed, Dismiss; stopped, Undo its changes and Resume.
///
/// Whole on its first frame, and its words and buttons change at once (DESIGN.md); only its
/// width glides to them, and Stop with it. Nothing here lays out or shapes text between steps:
/// the grid's dots are loops the renderer samples, and the glide moves the capsules' frames.
pub fn pill(s: &App, k: &Kit, foot: f32) -> Option<El> {
    let w = s.agents.working.as_ref()?;
    let Line { agent, words, state } = line(s)?;
    let hex = |h: &str| rune::color::hex(h).unwrap_or(Color::BLACK);
    let white = Color::WHITE;
    // Dark in both appearances, a little lifted off a light page.
    let fill = hex(if k.dark { "#060607" } else { "#0b0b0d" });
    let edge = white.alpha(if k.dark { 0.2 } else { 0.08 });
    let shade = Color::BLACK.alpha(if k.dark { 0.6 } else { 0.3 });
    let focus = crate::chrome::kit(true).c.border_focus;
    // Its colours land at once, as its words do; its frame has the glide.
    let capsule = |key: &'static str| row().key(key).h(H).radius(H / 2.0).center_y().fill(fill).shadow(10.0, 30.0, shade).motion(Spring::NONE).frame_motion(GLIDE);
    let button = |key: &'static str, words: &'static str, solid: bool, f: fn(&mut App)| {
        row()
            .key(key)
            .h(28.0)
            .px(12.0)
            .radius(14.0)
            .center()
            .fill(white.alpha(if solid { 0.16 } else { 0.0 }))
            .hover_fill(white.alpha(if solid { 0.24 } else { 0.1 }))
            .role("button")
            .label(words)
            .focusable(true)
            // A click presses it and leaves the keyboard's focus where it was (it goes with the press).
            .keyboard_focus_only()
            .preserve_focus_on_press(true)
            .focus_ring(2.0, 1.0, focus)
            .focus_ring_radius(14.0)
            .on_press(f)
            .child(text(words).font(BUTTON).color(white.alpha(if solid { 1.0 } else { 0.72 })))
    };
    let mark = super::grid::grid(pose(s, w), s.agents.fading.map(|f| f.0), w.landed.map(|l| l.0), s.agents.unseen, 20.0, white);
    let mut inner = row().key("agent-pill-line").h(H).pl(14.0).center_y().shrink().min_w(0.0).instant_changes().child(mark).child(text(agent.clone()).font(NAME).color(white).ml(10.0));
    if !words.is_empty() {
        let ink = match state {
            State::Working => white.alpha(0.62),
            State::Failed => hex("#ffb4ad").alpha(0.95),
            _ => white.alpha(0.9),
        };
        let said = text(words.clone()).font(WORDS).color(ink).ml(8.0).shrink().min_w(0.0).max_w(WIDE);
        // A file's name is cut in the middle (DESIGN.md).
        inner = inner.child(if state == State::Working && !here(s, w) { said.truncate_middle() } else { said.truncate() });
    }
    inner = match state {
        State::Stopped => inner.child(button("agent-undo", t::agents_undo_changes(), false, super::undo_stopped).ml(14.0)).child(button("agent-resume", t::agents_resume(), true, super::resume).ml(4.0)).pr(9.0),
        State::Failed => inner.child(button("agent-dismiss", t::agents_dismiss(), true, super::leave).ml(14.0)).pr(9.0),
        _ => inner.pr(18.0),
    };
    let about = match state {
        State::Stopped => t::agents_stopped(&agent),
        State::Working => t::agents_working(&agent, title(s, w)),
        _ => t::agents_said(&agent, &words),
    };
    let mut p = capsule("agent-pill").clip_rounded(H / 2.0).shrink().min_w(0.0).role("group").label(about).child(inner);
    p = match state {
        State::Asking => p.border(1.5, hex("#6ea0ff")).shadow(0.0, 26.0, hex("#3b7bff").alpha(0.55)),
        State::Failed => p.border(1.0, hex("#ff6b63").alpha(0.7)),
        _ => p.border(1.0, edge),
    };
    // Stop, a capsule of its own beside it while there's something to stop (⌘. and Esc too).
    let stop = matches!(state, State::Working | State::Asking).then(|| {
        capsule("agent-stop")
            .pl(15.0)
            .pr(16.0)
            .gap(7.0)
            .border(1.0, edge)
            .hover_fill(hex("#1b1b1e"))
            .role("button")
            .label(t::agents_stop())
            .focusable(true)
            .keyboard_focus_only()
            .preserve_focus_on_press(true)
            .focus_ring(2.0, 1.0, focus)
            .focus_ring_radius(H / 2.0)
            .on_press(super::stop)
            .transition(Transition::none())
            .child(el().size(9.0, 9.0).radius(2.5).fill(white))
            .child(text(t::agents_stop()).font(STOP).color(white))
    });
    // An overlay of its own, so it's there to fade as it leaves; inside the body, whose changes
    // land at once, its own animate again.
    let leaving = Transition::asymmetric(Transition::none(), Transition::opacity().combined(Transition::scale(0.96)));
    Some(row().key("agent-pill-place").pin(Some(0.0), None, Some(0.0), Some(foot)).justify_center().px(12.0).gap(8.0).animated_changes().transition(leaving).transition_motion(Anim::INSTANT, LEAVE).child(p).children(stop))
}

/// What the working agent's grid shows.
pub(super) fn pose(s: &App, w: &Working) -> Pose {
    match w.ended {
        _ if s.agents.stopped.contains(&w.session) => Pose::Stopped,
        Some((Ended::Done, _)) => Pose::Finished,
        Some((Ended::Failed, _)) => Pose::Failed,
        None if super::asking(s, w) => Pose::Asking,
        None => match scanning(s, w) {
            // A dot a page, starting again when the grid is full.
            Some((_, n)) => Pose::Counting(((n - 1) % 25 + 1) as u8),
            None if s.agents.acting => Pose::Acting(w.figure),
            None => Pose::Breathing,
        },
    }
}

/// Tab `tab`'s mark while an agent works in it, so it's seen from the other tabs: the pill's
/// grid, in phase with it, at the tab ring's size and ink (rune-kit's `busy_ring`).
pub fn tab_mark(s: &App, tab: u64, k: &Kit) -> Option<El> {
    let w = s.agents.working.as_ref().filter(|w| w.tab == tab && !s.agents.stopped.contains(&w.session))?;
    Some(super::grid::grid(pose(s, w), None, None, s.agents.unseen, 14.0, k.c.icon_base))
}

/// The outlines an agent points at on page `i` (at zoom `z`), as the app marks what has focus:
/// the focus ring's colour, rounded, over a faint wash of it. Not saved.
pub fn pointers(s: &App, i: usize, z: f32, paper: &Kit, mut e: El) -> El {
    let Some(tab) = s.tab() else { return e };
    let Some((doc, page, rects)) = &s.agents.pointers else { return e };
    if *doc != tab.id || *page != i {
        return e;
    }
    let ink = paper.c.border_focus;
    for (n, r) in rects.iter().enumerate() {
        let (x0, y0, x1, y1) = (r[0].min(r[2]), r[1].min(r[3]), r[0].max(r[2]), r[1].max(r[3]));
        e = e.child(el().key(format!("agent-pointer-{n}")).absolute(x0 * z - 4.0, y0 * z - 4.0).size((x1 - x0) * z + 8.0, (y1 - y0) * z + 8.0).radius(paper.radius.md).border(2.0, ink).fill(ink.alpha(0.08)));
    }
    e
}

/// A button's words and what it does.
type Action = (String, fn(&mut App, &mut Tx));

/// Settings' Agents page: who's working now (with Stop), OpenCode, and other apps.
pub(super) fn page(s: &App, k: &Kit) -> El {
    use crate::settings::{section, setting_with};
    let c = &k.c;
    let words = |w: String| text(w).font(k.ty.small.lh(18.0)).color(c.text_muted).wrap_anywhere().w_full();
    let warn = |w: String| text(w).font(k.ty.small).color(c.danger.fg).wrap_anywhere().w_full();
    let button = |label: String, key: &'static str, f: fn(&mut App, &mut Tx)| Button::new(label).variant(ButtonVariant::Neutral).control_size(ControlSize::Regular).on_press(f).build(k).key(key);
    let mut page = col().key("agents-page").w_full().gap(24.0);
    // While one works: a line saying so, with Stop, above the rest.
    if let Some(w) = s.agents.working.as_ref().filter(|_| super::working(s)) {
        let stop = Button::new(t::agents_stop()).variant(ButtonVariant::Neutral).control_size(ControlSize::Regular).on_press(super::stop).build(k).key("agents-settings-stop");
        page = page.child(section(k, "agents-working", None, vec![setting_with(k, "agents-working", &t::agents_working(w.session.name(), title(s, w)), None, Some(stop))]));
    }
    let connected = super::pref(super::PREF_OPENCODE);
    let status = super::opencode::status();
    // Its server is too old: the command updated and the server not (restart it), the command old
    // too (update it from here), or no command found (its website).
    let too_old = |running: String| -> (String, Option<Action>) {
        match super::opencode::installed_version() {
            Some(i) if super::opencode::new_enough(&i) => (t::agents_opencode_server_old(i, running), Some((t::agents_restart_server().to_string(), restart))),
            Some(_) => (t::agents_opencode_too_old(running), Some((t::agents_update_opencode().to_string(), update))),
            None => (t::agents_opencode_too_old(running), Some((t::agents_get_opencode().to_string(), get_opencode))),
        }
    };
    let (mut about, mut action): (String, Option<Action>) = match status.clone() {
        _ if connected => match status.clone() {
            Status::Unknown => (t::agents_connecting().to_string(), Some((t::agents_disconnect().to_string(), disconnect))),
            Status::Waiting => (t::agents_waiting_project(crate::brand::NAME), Some((t::agents_disconnect().to_string(), disconnect))),
            Status::Ready => (t::agents_opencode_connected().to_string(), Some((t::agents_disconnect().to_string(), disconnect))),
            Status::TooOld(v) => too_old(v),
            Status::NotOurs => (t::agents_opencode_not_ours().to_string(), Some((t::agents_disconnect().to_string(), disconnect))),
            _ => (t::agents_opencode_not_running().to_string(), Some((t::agents_disconnect().to_string(), disconnect))),
        },
        Status::NotInstalled => (t::agents_opencode_not_installed().to_string(), Some((t::agents_get_opencode().to_string(), get_opencode))),
        Status::TooOld(v) => too_old(v),
        Status::Unknown => (t::agents_opencode_about().to_string(), None),
        _ => (t::agents_opencode_about().to_string(), Some((t::agents_connect().to_string(), connect))),
    };
    // An update or restart the person started: while it runs, its button stays, running (below),
    // and the line says what's happening; if it failed, its message, with the website when the
    // update itself failed (an install `opencode upgrade` can't update).
    let mut failed = false;
    let mut running = false;
    match super::opencode::job() {
        Job::Updating | Job::Restarting(true) => {
            about = if super::opencode::job() == Job::Updating { t::agents_updating_opencode() } else { t::agents_restarting_server() }.to_string();
            action = Some((t::agents_update_opencode().to_string(), update));
            running = true;
        }
        Job::Restarting(false) => {
            about = t::agents_restarting_server().to_string();
            action = Some((t::agents_restart_server().to_string(), restart));
            running = true;
        }
        Job::UpdateFailed(e) if matches!(status, Status::TooOld(_)) => {
            about = t::agents_update_failed(e);
            action = Some((t::agents_get_opencode().to_string(), get_opencode));
            failed = true;
        }
        Job::RestartFailed(e) if matches!(status, Status::TooOld(_)) => {
            about = t::agents_restart_failed(e);
            action = Some((t::agents_restart_server().to_string(), restart));
            failed = true;
        }
        _ => {}
    }
    // Beta beside the name, as OpenCode desktop tags a provider (`widgets::badge`): the client MCP
    // it uses is still experimental in OpenCode. OpenCode's row comes first and stands out a
    // little from the other apps' below: its mark before it, its name a step larger. The mark is
    // decorative, the name already saying OpenCode.
    let title = row().gap(8.0).center_y().child(text(t::agents_opencode().to_string()).font(k.ty.body_medium).color(c.text_strong)).child(Badge::new(t::agents_beta()).build(k));
    let about = if failed { warn(about) } else { words(about) };
    let control = action.map(|(label, f)| if running { running_button(k, label) } else { button(label, "agents-opencode-button", f) });
    // In a box as wide as the mark (its icon's square overhangs it, empty), so its O starts where
    // the words of the rows below do.
    let mark = el().key("agents-opencode-mark").dir(rune::Direction::Ltr).size(MARK * 0.8, MARK).a11y_hidden().child(rune::icon(&OPENCODE_MARK, MARK).color(c.text_strong));
    let opencode = crate::settings::setting_marked("agents-opencode", Some(mark), title, Some(about), control);
    let mut rows = vec![opencode];
    if connected && !running && matches!(status, Status::Ready | Status::Waiting | Status::NotRunning | Status::NotInstalled) {
        let ready = status == Status::Ready;
        let mut actions = row().w_full().flex_wrap().gap(8.0);
        if ready {
            actions = actions.child(handoff::copy_button(s, k, t::agents_copy_example()));
        }
        actions = actions.child(handoff::open_button(k));
        rows.push(col().w_full().py(12.0).gap(10.0)
            .children(ready.then(|| handoff::example_card(s, k)))
            .child(actions).children(handoff::feedback(s, k)));
    }
    page = page.child(section(k, "agents-opencode", None, rows));
    let on = super::local::enabled();
    let switch = Switch::new(on).label(t::agents_local_switch(crate::brand::NAME)).hide_label().on_toggle(|_: &mut App| super::set_local(!super::local::enabled())).build(crate::chrome::switch_kit(k.dark)).key("agents-local-switch");
    let n = super::local::connected();
    let local_about = if on && n > 0 { t::agents_local_connected(n.to_string()) } else { t::agents_local_about(crate::brand::NAME) };
    // Copy setup once it's on: what an agent app needs is this install's command.
    let copy = on.then(|| Button::new(t::agents_copy_setup().to_string()).variant(ButtonVariant::Neutral).control_size(ControlSize::Regular).on_press(setup_menu).build(k).key("agents-copy-setup"));
    let controls = row().gap(12.0).center_y().flex_wrap().children(copy).child(switch);
    let local = setting_with(k, "agents-local", t::agents_local(), Some(words(local_about)), Some(controls));
    page.child(section(k, "agents-local", None, vec![local]))
}

/// A button whose action is running (DESIGN.md): its width kept by its label, unseen, and Rune's
/// activity spinner over it; it can't be pressed again meanwhile.
fn running_button(k: &Kit, label: String) -> El {
    let spin = Spinner::new().size(14.0).color(k.c.icon_muted).build(k);
    Button::new(label.clone())
        .variant(ButtonVariant::Loading)
        .control_size(ControlSize::Regular)
        .label_with(move |font, ink| el().child(text(label).font(font).color(ink).opacity(0.0)).child(row().absolute(0.0, 0.0).w_full().h_full().center().child(spin)))
        .build(k)
        .key("agents-opencode-button")
}

fn connect(s: &mut App, _: &mut Tx) {
    super::connect::start(s);
}

fn disconnect(s: &mut App, _: &mut Tx) {
    s.agents.handoff = Default::default();
    super::set_opencode(false);
    super::let_go(s, &super::Host::OpenCode);
}

fn update(_: &mut App, _: &mut Tx) {
    super::opencode::update();
}

fn restart(_: &mut App, _: &mut Tx) {
    super::opencode::restart();
}

fn get_opencode(_: &mut App, tx: &mut Tx) {
    let _ = tx.open_url("https://opencode.ai/download");
}

/// Copy setup: the server's entry for each agent app, with this install's command.
fn setup_menu(s: &mut App, _tx: &mut Tx) {
    use crate::own_menu::{At, Item, Rows};
    let rows = Rows::new()
        .item(Item::new("claude", t::agents_copy_claude()))
        .item(Item::new("cursor", t::agents_copy_cursor()))
        .item(Item::new("codex", t::agents_copy_codex()))
        .item(Item::new("json", t::agents_copy_json()))
        .done();
    crate::own_menu::open(s, t::agents_copy_setup(), rows, At::Under("agents-copy-setup".into()), |_, picked, tx| tx.copy(setup(picked)));
}

/// An agent app's entry for this server: Claude Desktop's and Cursor's `mcpServers`, Codex's
/// `mcp_servers` (TOML), or the bare command.
pub fn setup(app: &str) -> String {
    let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
    let name = super::opencode::client_name();
    let entry = serde_json::json!({"command": exe, "args": ["--mcp"]});
    match app {
        "codex" => format!("[mcp_servers.{name}]\ncommand = {}\nargs = [\"--mcp\"]\n", serde_json::Value::String(exe)),
        "json" => serde_json::to_string_pretty(&entry).unwrap_or_default(),
        _ => serde_json::to_string_pretty(&serde_json::json!({"mcpServers": {name: entry}})).unwrap_or_default(),
    }
}

/// The offer to connect OpenCode: bottom right, as the default PDF reader's, when it's its turn.
pub fn offer(s: &App, k: &Kit, window_w: Option<f32>) -> Option<El> {
    if !s.offers.opencode {
        return None;
    }
    let toast = Toast::new("opencode-offer", t::agents_offer_title(crate::brand::NAME))
        .icon(k, &rune_theme_opencode::icons::FILE_DOCUMENT)
        .description(t::agents_offer_about().to_string())
        .action(k, t::agents_connect(), true, |s: &mut App, _: &mut Tx| {
            crate::offers::answer_opencode(s);
            super::connect::start(s);
        })
        .on_close(|s: &mut App| crate::offers::answer_opencode(s))
        .build(k)
        .transition(Transition::asymmetric(Transition::none(), Transition::opacity()));
    Some(match window_w.filter(|w| *w <= 600.0) {
        Some(w) => toast.w((w - 32.0).max(0.0)).pin(Some(16.0), None, None, Some(16.0)),
        None => toast.pin(None, None, Some(32.0), Some(48.0)),
    })
}
