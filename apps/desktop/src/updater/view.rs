//! The updater in the window: a toast bottom right, as the offers' (`default_app.rs`), when an
//! update is ready or out (and, after Check for updates, how the check went); the Updates rows in
//! Settings ▸ General, where its state and any error stay; and one menu item (macOS: the app menu,
//! after About; elsewhere File) whose words follow the state, as Hex's: Check for updates, Restart
//! to update, Download update. Hex shows its state in its sidebar's footer and tray, which this
//! app hasn't: the toast tells, Settings keeps (DESIGN.md: a toast is never the only place).

use super::{Status, Why};
use crate::app::App;
use crate::brand::NAME;
use reader_i18n::t;
use rune::{El, Transition, Tx, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, Toast};
use rune_theme_opencode::icons;

/// The window's part of the updater.
#[derive(Default)]
pub struct Updates {
    /// Check for updates was picked: the toast follows that check until it's closed.
    asked: bool,
    /// The toast was closed for this version: it doesn't come back for it.
    dismissed: Option<String>,
    /// Restart to update is quitting the app (`main.rs`'s quit installs and opens the update).
    pub restarting: bool,
    /// The menu item's words in the menu bar, to put new ones there when they change.
    title: &'static str,
}

/// After the first page is up (`app::poll`): starts the updater, once.
pub fn start() {
    super::start();
}

/// What changed on the updater's worker; Restart to update's final check done quits the app.
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let changed = super::news();
    match super::take_restart() {
        Some(Ok(())) => {
            s.updates.restarting = true;
            tx.quit();
        }
        Some(Err(why)) => tracing::warn!("can't restart into the update: {why}"),
        None => {}
    }
    let title = menu_title();
    if changed && title != s.updates.title {
        s.updates.title = title;
        crate::menu::refresh();
    }
    changed
}

/// The quit Restart to update began was cancelled (unsaved changes kept the window): a later quit
/// installs the update without opening it.
pub fn quit_cancelled(s: &mut App) {
    s.updates.restarting = false;
}

/// The menu item's words. The menu bar is built before the updater has looked at this install,
/// and that look waits for the first page: until then, Check for updates.
pub fn menu_title() -> &'static str {
    match super::peek() {
        Some(Status::Ready { .. }) => t::restart_to_update(),
        Some(Status::Download { .. }) => t::download_update(),
        _ => t::check_for_updates(),
    }
}

/// The menu item: what its words say.
pub fn menu_action(s: &mut App, tx: &mut Tx) {
    match super::status() {
        Status::Ready { .. } => super::restart(),
        Status::Download { .. } => open_download(s, tx),
        _ => {
            s.updates.asked = true;
            s.updates.dismissed = None;
            super::check_now();
        }
    }
}

fn open_download(_: &mut App, tx: &mut Tx) {
    if let Some(url) = super::download_url()
        && let Err(e) = tx.open_url(&url)
    {
        tracing::warn!("can't open {url}: {e:?}");
    }
}

fn channel_name(channel: &str) -> &'static str {
    if channel == "dev" { t::update_channel_dev() } else { t::update_channel_stable() }
}

/// Why this copy links to the download, and what to do.
fn why(why: Why, version: &str) -> String {
    match why {
        Why::Unsigned => t::updates_unsigned(version, NAME),
        Why::ReadOnly => t::updates_read_only(version, NAME),
        Why::NotInstalled => t::updates_not_installed(version, NAME),
    }
}

fn spinner(k: &Kit) -> El {
    rune_kit::Spinner::new().size(14.0).color(crate::chrome::progress(k, k.c.text_muted)).build(k)
}

/// The toast, bottom right where the offers' shows.
pub fn toast(s: &App, k: &Kit, window_w: Option<f32>) -> Option<El> {
    let close = |s: &mut App| {
        s.updates.asked = false;
        s.updates.dismissed = match super::status() {
            Status::Ready { version } | Status::Download { version, .. } => Some(version),
            _ => None,
        };
    };
    let base = |title: String| Toast::new("update-toast", title).on_close(close);
    let toast = match super::status() {
        Status::Ready { version } if s.updates.dismissed.as_ref() != Some(&version) || s.updates.asked => {
            let toast = base(t::updates_ready_title(NAME)).description(t::updates_ready(&version));
            // Restart to update's final check, then the quit: its spinner in the mark's place.
            if super::restarting() || s.updates.restarting { toast.lead(spinner(k)) } else { toast.lead(mark(k, &icons::DOWNLOAD)).action(k, t::restart_to_update(), true, |_: &mut App, _: &mut Tx| super::restart()) }.build(k)
        }
        Status::Download { version, why: w } if s.updates.dismissed.as_ref() != Some(&version) || s.updates.asked => {
            base(t::updates_out_title(NAME)).lead(mark(k, &icons::DOWNLOAD)).description(why(w, &version)).action(k, t::download_update(), true, open_download).build(k)
        }
        _ if !s.updates.asked => return None,
        Status::Checking => base(t::updates_checking().to_string()).lead(spinner(k)).build(k),
        Status::Downloading { version, percent } => {
            let toast = base(t::updates_downloading(&version)).lead(spinner(k));
            match percent {
                Some(p) => toast.description(t::updates_percent(u64::from(p))),
                None => toast,
            }
            .build(k)
        }
        Status::Current { .. } => base(t::updates_current(NAME)).lead(mark(k, &icons::CIRCLE_CHECK)).description(t::about_version(super::VERSION)).build(k),
        Status::Failed(e) => base(t::updates_failed_title().to_string()).lead(rune::icon(&icons::WARNING, 16.0).color(k.c.danger.fg)).description(e).action(k, t::updates_try_again(), true, |_: &mut App, _: &mut Tx| super::check_now()).build(k),
        Status::Switch { .. } | Status::Ready { .. } | Status::Download { .. } | Status::Off(_) => return None,
    };
    let toast = toast.transition(Transition::asymmetric(Transition::none(), Transition::opacity()));
    Some(match window_w.filter(|w| *w <= 600.0) {
        Some(w) => toast.w((w - 32.0).max(0.0)).pin(Some(16.0), None, None, Some(16.0)),
        None => toast.pin(None, None, Some(32.0), Some(48.0)),
    })
}

/// The toast's 16 point mark, in the theme colour's accent (DESIGN.md: its accent marks meaning).
fn mark(k: &Kit, icon: &'static rune::Icon) -> El {
    rune::icon(icon, 16.0).color(crate::chrome::progress(k, k.c.icon_base))
}

/// Settings ▸ General's Updates section: the state with its one action, and the channel.
pub fn settings(s: &App, k: &Kit) -> Option<El> {
    use crate::settings::{section, setting, setting_with};
    let status = super::status();
    let action = |label: &str, key: &str, primary: bool, f: fn(&mut App, &mut Tx)| {
        Button::new(label.to_string()).variant(if primary { ButtonVariant::Submit } else { ButtonVariant::Neutral }).control_size(ControlSize::Regular).on_press_tx(f).build(k).key(key.to_string())
    };
    let check = || action(t::check_for_updates(), "updates-check", false, |_, _| super::check_now());
    let busy = |label: &str, key: &str| Button::new(label.to_string()).variant(ButtonVariant::Loading).control_size(ControlSize::Regular).build(k).key(key.to_string());
    let (about, danger, control): (String, bool, Option<El>) = match &status {
        super::Status::Off(super::Off::Source) => (t::updates_source().into(), false, None),
        super::Status::Off(super::Off::Disabled) => (t::updates_disabled().into(), false, None),
        super::Status::Off(super::Off::Managed) => (t::updates_managed().into(), false, None),
        Status::Current { checked: false } => (t::updates_about().into(), false, Some(check())),
        Status::Current { checked: true } => (t::updates_current(NAME), false, Some(check())),
        // A running action keeps its button, with a spinner (DESIGN.md).
        Status::Checking => (t::updates_checking().into(), false, Some(busy(t::check_for_updates(), "updates-check"))),
        Status::Downloading { version, percent } => (t::updates_downloading(version), false, Some(busy(&percent.map_or_else(String::new, |p| t::updates_percent(u64::from(p))), "updates-check"))),
        Status::Ready { version } if super::restarting() || s.updates.restarting => (t::updates_ready(version), false, Some(busy(t::restart_to_update(), "updates-restart"))),
        Status::Ready { version } => (t::updates_ready(version), false, Some(action(t::restart_to_update(), "updates-restart", true, |_, _| super::restart()))),
        Status::Download { version, why: w } => (why(*w, version), false, Some(action(t::download_update(), "updates-download", true, open_download))),
        Status::Switch { channel, version } => {
            let name = channel_name(channel);
            (t::updates_switch(version, name), false, Some(action(&t::updates_switch_to(name, version), "updates-switch", true, |_, _| super::confirm_switch())))
        }
        Status::Failed(e) => (t::updates_failed(e), true, Some(action(t::updates_try_again(), "updates-check", false, |_, _| super::check_now()))),
    };
    let color = if danger { k.c.danger.fg } else { k.c.text_muted };
    let state = setting_with(k, "updates", &t::updates_app_version(NAME, super::VERSION), Some(text(about).font(k.ty.small).color(color).wrap().w_full()), control);
    let mut rows = vec![state];
    if super::checks() {
        let channel = Button::new(channel_name(&super::channel()).to_string()).variant(ButtonVariant::Neutral).control_size(ControlSize::Regular).on_press_tx(channel_menu).build(k).key("update-channel");
        rows.push(setting(k, "update-channel", t::update_channel(), Some(t::update_channel_about()), Some(channel)));
    }
    Some(section(k, "updates", Some(t::updates()), rows))
}

/// Stable or Dev; picking another than the build's offers the switch, which waits for the person.
fn channel_menu(s: &mut App, _: &mut Tx) {
    use crate::own_menu::{At, Item, Rows};
    let now = super::channel();
    let rows = super::CHANNELS.iter().fold(Rows::new(), |r, c| r.item(Item::new(*c, channel_name(c)).checked(now == *c))).done();
    crate::own_menu::open(s, t::update_channel(), rows, At::Under("update-channel".into()), |_, picked, _| {
        let home = super::home_channel();
        // The build's own channel is the default, so it's left unset.
        crate::config::set(super::CHANNEL_SETTING, (picked != home).then(|| picked.to_string()));
        super::channel_changed();
    });
}
