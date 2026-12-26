//! The updater in the window. When an update is out, downloading or ready, the titlebar's ≡ (the
//! app's menu, on every OS, with or without a document) carries a dot in the theme colour's
//! accent, and its menu opens with the update and its action, Update now, which follows the stage:
//! it downloads and installs, shows the download's progress, or restarts into the update. The
//! toolbar's ⋯ is the document's, without it. A toast
//! bottom right, as the offers' (`default_app.rs`), says so too (and, after Check for updates, how
//! the check went); closing it dismisses that version, which clears the dot. Settings ▸ General's
//! Updates section keeps the state and any error, Check for updates and Update now, and the
//! settings: automatic downloads, when to install, the channel. The macOS menu bar's item (the app
//! menu, after About) and the ≡ menu's follow the same stage. Hex shows its update in its
//! sidebar's footer and tray, which this app hasn't.

use super::{Install, Status, UpdateNow, Why};
use crate::app::App;
use crate::brand::NAME;
use reader_i18n::t;
use rune::{El, Transition, Tx, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, Switch, Toast};
use rune_theme_opencode::icons;

/// The machine's state (`config::state`): the version whose toast was closed.
const DISMISSED: &str = "updates-dismissed";

/// The window's part of the updater.
#[derive(Default)]
pub struct Updates {
    /// Check for updates was picked: the toast follows that check until it's closed.
    asked: bool,
    /// The version whose toast was closed, kept with the machine's state: no dot or toast for it.
    dismissed: Option<Option<String>>,
    /// Restart to update is quitting the app (`main.rs`'s quit installs and opens the update).
    pub restarting: bool,
    /// The menu item's words in the menu bar, to put new ones there when they change.
    title: &'static str,
}

impl Updates {
    fn dismissed(&mut self) -> Option<&str> {
        self.dismissed.get_or_insert_with(|| crate::config::state().get(DISMISSED)).as_deref()
    }
}

/// After the first page is up (`app::poll`): starts the updater, once.
pub fn start() {
    super::start();
}

/// The version an update at this stage is of, for the dot, the toast and dismissing.
fn offered(status: &Status) -> Option<&str> {
    match status {
        Status::Available { version } | Status::Downloading { version, .. } | Status::Ready { version } | Status::Download { version, .. } => Some(version),
        _ => None,
    }
}

fn any_unsaved(s: &App) -> bool {
    s.tabs.iter().any(|t| t.edit.dirty()) || crate::edit::has_uncommitted(s)
}

/// What changed on the updater's worker. Restart to update's final check done quits the app;
/// an update Update now asked for, once staged, restarts into it; and with Install updates on
/// Right away, a staged update restarts the app as soon as nothing's unsaved.
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let changed = super::news();
    s.updates.dismissed();
    match super::take_restart() {
        Some(Ok(())) => {
            s.updates.restarting = true;
            // Unsaved changes first: the system's quits ask through `on_quit_request`, the app's own
            // don't. Saved or discarded, the question quits (`edit::settle`); cancelled, it stays.
            if matches!(crate::edit::on_quit_request(s, tx), rune::QuitResponse::Quit) {
                tx.quit();
            }
        }
        Some(Err(why)) => tracing::warn!("can't restart into the update: {why}"),
        None => {}
    }
    if super::take_install() {
        tracing::info!("restarting into the update Update now asked for");
        super::restart();
    } else if matches!(super::peek(), Some(Status::Ready { .. })) && Install::setting() == Install::Now && !any_unsaved(s) && !restarting(s) {
        tracing::info!("restarting into the update: Install updates is Right away and nothing's unsaved");
        super::restart();
    }
    let title = menu_title();
    if changed && title != s.updates.title {
        s.updates.title = title;
        crate::menu::refresh();
    }
    changed
}

fn restarting(s: &App) -> bool {
    s.updates.restarting || super::restarting()
}

/// The quit Restart to update began was cancelled (unsaved changes kept the window): the update
/// stays staged.
pub fn quit_cancelled(s: &mut App) {
    s.updates.restarting = false;
}

/// The menu bar's item. It's built before the updater has looked at this install (that waits for
/// the first page): until then, Check for updates.
pub fn menu_title() -> &'static str {
    match super::peek() {
        Some(Status::Available { .. }) => t::update_now(),
        Some(Status::Download { .. }) => t::download_update(),
        Some(Status::Downloading { .. }) => t::updates_downloading_short(),
        Some(Status::Ready { .. }) => t::restart_to_update(),
        _ => t::check_for_updates(),
    }
}

/// The menu bar's item: Update now at its stage, else Check for updates.
pub fn menu_action(s: &mut App, tx: &mut Tx) {
    match super::status() {
        Status::Available { .. } | Status::Downloading { .. } | Status::Ready { .. } | Status::Download { .. } => update_now(s, tx),
        _ => {
            s.updates.asked = true;
            super::check_now();
        }
    }
}

/// Update now, wherever it's picked: downloads, checks and installs the update, and restarts into
/// it; the quit asks about unsaved changes first. An install that can't update itself (Windows,
/// until its builds are signed) opens the download, and its button says Download update.
pub fn update_now(_: &mut App, tx: &mut Tx) {
    match super::update_now() {
        UpdateNow::Restart => super::restart(),
        UpdateNow::Open(url) => {
            if let Err(e) = tx.open_url(&url) {
                tracing::warn!("can't open {url}: {e:?}");
            }
        }
        UpdateNow::Wait | UpdateNow::Nothing => {}
    }
}

/// Whether the ≡ carries the dot: an update out, downloading or ready, not dismissed.
fn badged(s: &App) -> bool {
    let status = super::peek();
    let version = status.as_ref().and_then(offered);
    version.is_some() && s.updates.dismissed.as_ref().and_then(|d| d.as_deref()) != version
}

/// `button` with the dot at its top end while there's an update (`badged`).
pub fn badge(s: &App, k: &Kit, button: El) -> El {
    if !badged(s) {
        return button;
    }
    // Ringed in the bar's colour, so it stands off the icon under it.
    let dot = el().key("update-badge").size(8.0, 8.0).radius(4.0).fill(crate::chrome::progress(k, k.c.text_accent)).border(1.5, k.c.bg_deep).pin(None, Some(3.0), Some(3.0), None).a11y_hidden();
    el().key("update-badged").child(button).child(dot)
}

/// What the update's row says at the top of the ≡ menu: its action and, under it, the stage.
fn stage(status: &Status) -> Option<(String, String)> {
    let app = |v: &str| t::updates_app_version(NAME, v);
    Some(match status {
        Status::Available { version } => (t::update_now().into(), t::updates_available(version)),
        Status::Download { version, .. } => (t::download_update().into(), t::updates_available(version)),
        Status::Downloading { version, percent } => (percent.map_or_else(|| t::updates_downloading_short().into(), |p| t::updates_downloading_percent(u64::from(p))), app(version)),
        Status::Ready { version } => (t::restart_to_update().into(), app(version)),
        _ => return None,
    })
}

/// The update's row at the top of the ≡ menu (it's built as it opens).
pub fn popup_item() -> Option<crate::own_menu::Item> {
    let (label, about) = stage(&super::peek()?)?;
    Some(crate::own_menu::Item::new("update", label).icon(&icons::DOWNLOAD).description(about))
}

fn channel_name(channel: &str) -> &'static str {
    if channel == "dev" { t::update_channel_dev() } else { t::update_channel_stable() }
}

fn install_name(i: Install) -> &'static str {
    match i {
        Install::Quit => t::updates_install_quit(),
        Install::Ask => t::updates_install_ask(),
        Install::Now => t::updates_install_now(),
    }
}

/// Why this copy links to the download, and what to do.
fn why(why: Why, version: &str) -> String {
    match why {
        Why::ReadOnly => t::updates_read_only(version, NAME),
        Why::NotInstalled => t::updates_not_installed(version, NAME),
    }
}

/// When a staged update installs, as Install updates has it.
fn ready(version: &str, s: &App) -> String {
    match Install::setting() {
        Install::Quit => t::updates_ready_quit(version),
        Install::Ask => t::updates_ready_ask(version),
        Install::Now if any_unsaved(s) => t::updates_ready_unsaved(version),
        Install::Now => t::updates_ready_now(version),
    }
}

fn spinner(k: &Kit) -> El {
    rune_kit::Spinner::new().size(14.0).color(crate::chrome::progress(k, k.c.text_muted)).build(k)
}

/// A 16 point mark in the theme colour's accent (DESIGN.md: its accent marks meaning).
fn mark(k: &Kit, icon: &'static rune::Icon) -> El {
    rune::icon(icon, 16.0).color(crate::chrome::progress(k, k.c.icon_base))
}

/// Whether `toast` will render, taking the bottom-right slot ahead of `whats_new::toast`.
pub fn has_toast(s: &App) -> bool {
    let Some(status) = super::peek() else { return false };
    let dismissed = s.updates.dismissed.as_ref().and_then(|d| d.as_deref());
    let new = |v: &str| s.updates.asked || dismissed != Some(v);
    match &status {
        Status::Ready { version } | Status::Available { version } | Status::Download { version, .. } => new(version),
        Status::Checking | Status::Downloading { .. } | Status::Current { .. } | Status::Failed(_) => s.updates.asked,
        _ => false,
    }
}

/// The toast, bottom right where the offers' shows: an update out or ready (not dismissed), and
/// after Check for updates, how that check goes.
pub fn toast(s: &App, k: &Kit, window_w: Option<f32>) -> Option<El> {
    let status = super::peek()?;
    let close = |s: &mut App| {
        s.updates.asked = false;
        if let Some(v) = super::peek().as_ref().and_then(offered) {
            s.updates.dismissed = Some(Some(v.to_owned()));
            if let Err(e) = crate::config::state().set(DISMISSED, v) {
                tracing::warn!("can't keep the dismissed update: {e:?}");
            }
        }
    };
    let dismissed = s.updates.dismissed.as_ref().and_then(|d| d.as_deref());
    let new = |v: &str| s.updates.asked || dismissed != Some(v);
    let base = |title: String| Toast::new("update-toast", title).on_close(close);
    let now = |s: &mut App, tx: &mut Tx| update_now(s, tx);
    let toast = match &status {
        Status::Ready { version } if new(version) => {
            let toast = base(t::updates_ready_title(NAME)).description(ready(version, s));
            // Restart to update's final check, then the quit: a spinner in the mark's place.
            if restarting(s) { toast.lead(spinner(k)) } else { toast.lead(mark(k, &icons::DOWNLOAD)).action(k, t::restart_to_update(), true, now) }.build(k)
        }
        Status::Available { version } if new(version) => base(t::updates_out_title(NAME)).lead(mark(k, &icons::DOWNLOAD)).description(t::updates_available(version)).action(k, t::update_now(), true, now).build(k),
        Status::Download { version, why: w } if new(version) => base(t::updates_out_title(NAME)).lead(mark(k, &icons::DOWNLOAD)).description(why(*w, version)).action(k, t::download_update(), true, now).build(k),
        _ if !s.updates.asked => return None,
        Status::Checking => base(t::updates_checking().to_string()).lead(spinner(k)).build(k),
        Status::Downloading { version, percent } => {
            let toast = base(t::updates_downloading(version)).lead(spinner(k));
            match percent {
                Some(p) => toast.description(t::updates_percent(u64::from(*p))),
                None => toast,
            }
            .build(k)
        }
        Status::Current { .. } => base(t::updates_current(NAME)).lead(mark(k, &icons::CIRCLE_CHECK)).description(t::about_version(super::VERSION)).build(k),
        Status::Failed(e) => base(t::updates_failed_title().to_string()).lead(rune::icon(&icons::WARNING, 16.0).color(k.c.danger.fg)).description(e.clone()).action(k, t::updates_try_again(), true, |_: &mut App, _: &mut Tx| super::check_now()).build(k),
        _ => return None,
    };
    let toast = toast.transition(Transition::asymmetric(Transition::none(), Transition::opacity()));
    Some(match window_w.filter(|w| *w <= 600.0) {
        Some(w) => toast.w((w - 32.0).max(0.0)).pin(Some(16.0), None, None, Some(16.0)),
        None => toast.pin(None, None, Some(32.0), Some(48.0)),
    })
}

/// Settings ▸ General's Updates section: the state with Check for updates and Update now, then
/// the settings.
pub fn settings(s: &App, k: &Kit) -> Option<El> {
    use crate::settings::{section, setting, setting_with};
    let status = super::status();
    let button = |label: &str, key: &str, primary: bool, f: fn(&mut App, &mut Tx)| {
        Button::new(label.to_string()).variant(if primary { ButtonVariant::Submit } else { ButtonVariant::Neutral }).control_size(ControlSize::Regular).on_press(f).build(k).key(key.to_string())
    };
    // A running action keeps its button, with a spinner (DESIGN.md).
    let busy = |label: &str, key: &str| Button::new(label.to_string()).variant(ButtonVariant::Loading).control_size(ControlSize::Regular).build(k).key(key.to_string());
    let checking = matches!(status, Status::Checking);
    let check = if checking { busy(t::check_for_updates(), "updates-check") } else { button(t::check_for_updates(), "updates-check", false, |_, _| super::check_now()) };
    let now = |label: &str| button(label, "updates-now", true, update_now);
    let (about, danger, action): (String, bool, Option<El>) = match &status {
        Status::Off(super::Off::Source) => (t::updates_source().into(), false, None),
        Status::Off(super::Off::Disabled) => (t::updates_disabled().into(), false, None),
        Status::Off(super::Off::Managed) => (t::updates_managed().into(), false, None),
        Status::Current { checked: false } => (t::updates_about().into(), false, None),
        Status::Current { checked: true } => (t::updates_current(NAME), false, None),
        Status::Checking => (t::updates_checking().into(), false, None),
        Status::Available { version } => (t::updates_available(version), false, Some(now(t::update_now()))),
        Status::Downloading { version, percent } => (t::updates_downloading(version), false, Some(busy(&percent.map_or_else(|| t::updates_downloading_short().into(), |p| t::updates_downloading_percent(u64::from(p))), "updates-now"))),
        Status::Ready { version } if restarting(s) => (ready(version, s), false, Some(busy(t::restart_to_update(), "updates-now"))),
        Status::Ready { version } => (ready(version, s), false, Some(now(t::restart_to_update()))),
        Status::Download { version, why: w } => (why(*w, version), false, Some(now(t::download_update()))),
        Status::Switch { channel, version } => {
            let name = channel_name(channel);
            (t::updates_switch(version, name), false, Some(button(&t::updates_switch_to(name, version), "updates-switch", true, |_, _| super::confirm_switch())))
        }
        Status::Failed(e) => (t::updates_failed(e), true, None),
    };
    let controls = (!matches!(status, Status::Off(_))).then(|| row().gap(8.0).child(check).children(action));
    let color = if danger { k.c.danger.fg } else { k.c.text_muted };
    let mut rows = vec![setting_with(k, "updates", &t::updates_app_version(NAME, super::VERSION), Some(text(about).font(k.ty.small).color(color).wrap().w_full()), controls)];
    if super::updates_itself() {
        let auto = Switch::new(super::auto_download())
            .label(t::updates_download_auto())
            .hide_label()
            .on_toggle(|_: &mut App| {
                // On is the default, left unset.
                crate::config::set(super::DOWNLOAD_SETTING, super::auto_download().then_some(false));
                super::check_now();
            })
            .build(crate::chrome::switch_kit(k.dark))
            .key("updates-download-switch");
        rows.push(setting(k, "updates-download", t::updates_download_auto(), Some(t::updates_download_auto_about()), Some(auto)));
        let install = Button::new(install_name(Install::setting()).to_string()).variant(ButtonVariant::Neutral).control_size(ControlSize::Regular).on_press(install_menu).build(k).key("updates-install");
        rows.push(setting(k, "updates-install", t::updates_install(), Some(t::updates_install_about()), Some(install)));
    }
    if super::checks() {
        let channel = Button::new(channel_name(&super::channel()).to_string()).variant(ButtonVariant::Neutral).control_size(ControlSize::Regular).on_press(channel_menu).build(k).key("update-channel");
        rows.push(setting(k, "update-channel", t::update_channel(), Some(t::update_channel_about()), Some(channel)));
    }
    Some(section(k, "updates", Some(t::updates()), rows))
}

/// When to install; the default, When I quit or restart, is left unset.
fn install_menu(s: &mut App, _: &mut Tx) {
    use crate::own_menu::{At, Item, Rows};
    let now = Install::setting();
    let rows = Install::ALL.iter().fold(Rows::new(), |r, i| r.item(Item::new(i.id(), install_name(*i)).checked(now == *i))).done();
    crate::own_menu::open(s, t::updates_install(), rows, At::Under("updates-install".into()), |_, picked, _| {
        crate::config::set(super::INSTALL_SETTING, (picked != Install::Quit.id()).then(|| picked.to_string()));
    });
}

/// Stable or Dev; Stable is the universal default (left unset), while Dev is always persisted so
/// dev builds stay on Dev and stable builds offer a switch confirmation.
fn channel_menu(s: &mut App, _: &mut Tx) {
    use crate::own_menu::{At, Item, Rows};
    let now = super::channel();
    let rows = super::CHANNELS.iter().fold(Rows::new(), |r, c| r.item(Item::new(*c, channel_name(c)).checked(now == *c))).done();
    crate::own_menu::open(s, t::update_channel(), rows, At::Under("update-channel".into()), |_, picked, _| {
        // Stable is the default for every build, so it's left unset; Dev is always persisted.
        crate::config::set(super::CHANNEL_SETTING, super::channel_setting_value(picked));
        super::channel_changed();
    });
}
