//! Updates in the browser build: a new build of the page, which its service worker
//! (assets/web/sw.js, driven from pwa.js through `crate::pwa`) downloads whole beside the running
//! one and keeps waiting until the person picks Update now; the page then reloads into it. The
//! window shows it as the desktop's updater does (`updater/view.rs`): the ≡'s dot and its Update
//! now row, Check for updates, the toast, and Settings ▸ General's Updates section, without what a
//! page has no use for (automatic downloads, when to install, the channel: the site serves one
//! build). Update now asks about unsaved changes first, with the question quitting asks, and
//! reloads only once the browser has written every save; a reload empties the page's documents.

use crate::pwa;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};

/// Check for updates is in the ≡ menu and the palette.
pub const BUILT: bool = true;

/// What the window shows of the page's update.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Status {
    /// Nothing known yet: no check this visit.
    Idle,
    Checking,
    /// A new build downloading, with its version once its worker says it.
    Downloading(Option<String>),
    Current,
    /// A new build is ready: Update now reloads into it.
    Available(Option<String>),
    /// Update now is under way: the new build takes over and the page reloads.
    Applying,
    Failed(String),
}

/// The page has news (`pwa::listen`).
static NEWS: AtomicBool = AtomicBool::new(true);

thread_local! {
    /// What the page said last, read again when it has news.
    static STATUS: RefCell<Status> = const { RefCell::new(Status::Idle) };
}

pub fn set_waker(w: rune::Waker) {
    pwa::listen(move || {
        NEWS.store(true, Ordering::Release);
        w();
    });
}

pub fn on_quit(_relaunch: bool) -> bool {
    false
}

/// The page's state, read again if it changed: true when it did.
fn refresh() -> bool {
    if !NEWS.swap(false, Ordering::AcqRel) {
        return false;
    }
    let next = read();
    STATUS.with(|s| s.replace(next.clone()) != next)
}

fn read() -> Status {
    let Some(state) = pwa::call("state", &[]) else { return Status::Idle };
    let next = pwa::string(&state, "next");
    match pwa::string(&state, "phase").as_deref() {
        Some("checking") => Status::Checking,
        Some("downloading") => Status::Downloading(next),
        Some("current") => Status::Current,
        Some("available") => Status::Available(next),
        Some("applying") => Status::Applying,
        // The browser's own words otherwise, as the desktop's updater shows its transport's.
        Some("failed") => Status::Failed(match pwa::string(&state, "error").as_deref() {
            Some("incomplete") => reader_i18n::t::updates_web_incomplete().to_owned(),
            Some(e) if e != "offline" => e.to_owned(),
            _ => reader_i18n::t::ocr_models_offline().to_owned(),
        }),
        _ => Status::Idle,
    }
}

fn status() -> Status {
    STATUS.with(|s| s.borrow().clone())
}

/// This build's version, as the page has it stamped (scripts/web.sh): the app's and a digest of
/// the build's files.
fn version() -> String {
    pwa::call("state", &[]).and_then(|s| pwa::string(&s, "version")).filter(|v| !v.is_empty()).unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned())
}

pub mod view {
    use super::{Status, status};
    use crate::app::App;
    use crate::brand::NAME;
    use crate::pwa;
    use reader_i18n::t;
    use rune::{El, Transition, Tx, row, text};
    use rune_kit::{Button, ButtonVariant, ControlSize, Kit, Toast};
    use rune_theme_opencode::icons;

    /// The machine's state (`config::state`): the version whose toast was closed (same key as
    /// desktop's `updater/view.rs`).
    const DISMISSED: &str = "updates-dismissed";

    /// The window's part of the page's update.
    #[derive(Default)]
    pub struct Updates {
        /// Update now was picked: the unsaved-changes question may be open (`edit::settle`).
        pub restarting: bool,
        /// Answered: reload once the browser has written every save.
        reload: bool,
        /// Check for updates was picked: the toast follows that check until it's closed.
        asked: bool,
        /// The version whose toast was closed, read lazily from `config::state()`.
        dismissed: Option<Option<String>>,
        /// What the page was told last: whether leaving it loses work (its `beforeunload`).
        dirty: bool,
    }

    impl Updates {
        fn load_dismissed(&mut self) -> Option<&str> {
            self.dismissed.get_or_insert_with(|| crate::config::state().get(DISMISSED)).as_deref()
        }

        fn dismissed(&self) -> Option<&str> {
            self.dismissed.as_ref().and_then(|d| d.as_deref())
        }
    }

    /// After the first page is up (`app::poll`): the service worker, which the first time
    /// downloads the build once more for offline use (DESIGN.md: slow work after the first frame).
    pub fn start() {
        pwa::call("start", &[]);
    }

    fn any_unsaved(s: &App) -> bool {
        s.tabs.iter().any(|t| t.edit.dirty())
    }

    /// The page's news, what leaving it would lose, and the reload Update now is waiting to do.
    pub fn poll(s: &mut App, _: &mut Tx) -> bool {
        let changed = super::refresh();
        s.updates.load_dismissed();
        #[cfg(not(feature = "ocr-native"))]
        let ocr_saving = s.ocr.save_active();
        #[cfg(feature = "ocr-native")]
        let ocr_saving = false;
        let writing = crate::files::writing() || crate::store::writing() || ocr_saving;
        let unsaved = any_unsaved(s) || crate::drive::has_unsaved();
        let dirty = unsaved || writing;
        if dirty != s.updates.dirty {
            s.updates.dirty = dirty;
            pwa::call("setDirty", &[dirty.into()]);
        }
        if s.updates.reload && !writing {
            // The page reloads; if it can't now (a newer build began downloading meanwhile), Update
            // now is there again once that one is ready. Recheck unsaved changes right before
            // applying so a failed/cancelled save or an edit made while waiting never loses work.
            s.updates.reload = false;
            s.updates.restarting = false;
            if unsaved {
                tracing::warn!("update reload aborted: unsaved changes remain");
            } else {
                tracing::info!("reloading into the new build");
                pwa::call("apply", &[]);
            }
        }
        changed
    }

    /// The unsaved-changes question was cancelled: the page stays as it is.
    pub fn quit_cancelled(s: &mut App) {
        s.updates.restarting = false;
    }

    /// A save failed or was cancelled while waiting to reload: stay on this build so work isn't lost.
    pub fn cancel_reload(s: &mut App) {
        s.updates.reload = false;
        s.updates.restarting = false;
    }

    /// Every unsaved change saved or discarded (`edit::settle`): reload into the new build once the
    /// browser has written the saves, which it does in the background (`files::writing`).
    pub fn reload(s: &mut App) {
        s.updates.reload = true;
        crate::ocr::wake();
    }

    /// The version a new build at this stage is of, for the dot, the toast and dismissing.
    fn offered(status: &Status) -> Option<&str> {
        match status {
            Status::Available(v) | Status::Downloading(v) => Some(v.as_deref().unwrap_or("")),
            _ => None,
        }
    }

    pub fn menu_title() -> &'static str {
        match status() {
            Status::Available(_) | Status::Applying => t::update_now(),
            Status::Downloading(_) => t::updates_downloading_short(),
            _ => t::check_for_updates(),
        }
    }

    /// The menu's item: Update now once there's a new build, else Check for updates.
    pub fn menu_action(s: &mut App, tx: &mut Tx) {
        match status() {
            Status::Available(_) => update_now(s, tx),
            Status::Downloading(_) | Status::Applying => {}
            _ => {
                s.updates.asked = true;
                pwa::call("check", &[]);
            }
        }
    }

    /// Update now, wherever it's picked: the question quitting asks about each document with
    /// unsaved changes, then the reload (`reload`); cancelled, nothing happens.
    pub fn update_now(s: &mut App, tx: &mut Tx) {
        if !matches!(status(), Status::Available(_)) || s.updates.restarting {
            return;
        }
        s.updates.restarting = true;
        if matches!(crate::edit::on_quit_request(s, tx), rune::QuitResponse::Quit) {
            reload(s);
        }
    }

    fn badged(s: &App) -> bool {
        let status = status();
        offered(&status).is_some_and(|v| s.updates.dismissed() != Some(v))
    }

    /// `button` with the dot at its top end while there's a new build (`badged`), as the desktop's.
    pub fn badge(s: &App, k: &Kit, button: El) -> El {
        if !badged(s) {
            return button;
        }
        // Ringed in the bar's colour, so it stands off the icon under it.
        let dot = rune::el().key("update-badge").size(8.0, 8.0).radius(4.0).fill(crate::chrome::progress(k, k.c.text_accent)).border(1.5, k.c.bg_deep).pin(None, Some(3.0), Some(3.0), None).a11y_hidden();
        rune::el().key("update-badged").child(button).child(dot)
    }

    /// What a new build's version says, or that there is one when its worker didn't say.
    fn available(version: &Option<String>) -> String {
        version.as_deref().map_or_else(|| t::updates_ready_title(NAME), t::updates_available)
    }

    /// The new build's row at the top of the ≡ menu (it's built as it opens).
    pub fn popup_item() -> Option<crate::own_menu::Item> {
        let item = match status() {
            Status::Available(v) => crate::own_menu::Item::new("update", t::update_now()).description(available(&v)),
            Status::Downloading(Some(v)) => crate::own_menu::Item::new("update", t::updates_downloading_short()).description(t::updates_app_version(NAME, &v)),
            Status::Downloading(None) => crate::own_menu::Item::new("update", t::updates_downloading_short()),
            _ => return None,
        };
        Some(item.icon(&icons::DOWNLOAD))
    }

    fn spinner(k: &Kit) -> El {
        rune_kit::Spinner::new().size(14.0).color(crate::chrome::progress(k, k.c.text_muted)).build(k)
    }

    fn mark(k: &Kit, icon: &'static rune::Icon) -> El {
        rune::icon(icon, 16.0).color(crate::chrome::progress(k, k.c.icon_base))
    }

    /// Whether `toast` will render, taking the bottom-right slot ahead of `whats_new::toast`.
    pub fn has_toast(s: &App) -> bool {
        match &status() {
            Status::Available(v) => s.updates.asked || s.updates.dismissed() != Some(v.as_deref().unwrap_or("")),
            Status::Checking | Status::Downloading(_) | Status::Current | Status::Failed(_) => s.updates.asked,
            _ => false,
        }
    }

    /// The toast, bottom right where the desktop's shows: a new build ready (not dismissed), and
    /// after Check for updates, how that check goes.
    pub fn toast(s: &App, k: &Kit, window_w: Option<f32>) -> Option<El> {
        let status = status();
        let close = |s: &mut App| {
            s.updates.asked = false;
            if let Some(v) = offered(&super::status()) {
                s.updates.dismissed = Some(Some(v.to_owned()));
                if let Err(e) = crate::config::state().set(DISMISSED, v) {
                    tracing::warn!("can't keep the dismissed update: {e:?}");
                }
            }
        };
        let base = |title: String| Toast::new("update-toast", title).on_close(close);
        let new = |v: &Option<String>| s.updates.asked || s.updates.dismissed() != Some(v.as_deref().unwrap_or(""));
        let toast = match &status {
            Status::Available(v) if new(v) => {
                let toast = base(t::updates_ready_title(NAME)).lead(mark(k, &icons::DOWNLOAD));
                let toast = match v {
                    Some(v) => toast.description(t::updates_available(v)),
                    None => toast,
                };
                toast.action(k, t::update_now(), true, update_now).build(k)
            }
            _ if !s.updates.asked => return None,
            Status::Checking => base(t::updates_checking().to_string()).lead(spinner(k)).build(k),
            Status::Downloading(v) => base(v.as_deref().map_or_else(|| t::updates_downloading_short().to_string(), t::updates_downloading)).lead(spinner(k)).build(k),
            Status::Current => base(t::updates_current(NAME)).lead(mark(k, &icons::CIRCLE_CHECK)).description(t::about_version(super::version())).build(k),
            Status::Failed(e) => base(t::updates_failed_title().to_string())
                .lead(rune::icon(&icons::WARNING, 16.0).color(k.c.danger.fg))
                .description(e.clone())
                .action(k, t::updates_try_again(), true, |_: &mut App, _: &mut Tx| {
                    pwa::call("check", &[]);
                })
                .build(k),
            _ => return None,
        };
        let toast = toast.transition(Transition::asymmetric(Transition::none(), Transition::opacity()));
        Some(match window_w.filter(|w| *w <= 600.0) {
            Some(w) => toast.w((w - 32.0).max(0.0)).pin(Some(16.0), None, None, Some(16.0)),
            None => toast.pin(None, None, Some(32.0), Some(48.0)),
        })
    }

    /// Settings ▸ General's Updates section: this build, its state, Check for updates and Update now.
    pub fn settings(_: &App, k: &Kit) -> Option<El> {
        use crate::settings::{section, setting_with};
        let status = status();
        let button = |label: &str, key: &str, primary: bool, f: fn(&mut App, &mut Tx)| {
            Button::new(label.to_string()).variant(if primary { ButtonVariant::Submit } else { ButtonVariant::Neutral }).control_size(ControlSize::Regular).on_press(f).build(k).key(key.to_string())
        };
        // A running action keeps its button, with a spinner (DESIGN.md).
        let busy = |label: &str, key: &str| Button::new(label.to_string()).variant(ButtonVariant::Loading).control_size(ControlSize::Regular).build(k).key(key.to_string());
        let check = if status == Status::Checking {
            busy(t::check_for_updates(), "updates-check")
        } else {
            button(t::check_for_updates(), "updates-check", false, |_, _| {
                pwa::call("check", &[]);
            })
        };
        let (about, danger, action): (String, bool, Option<El>) = match &status {
            Status::Idle => (t::updates_web_about().into(), false, None),
            Status::Checking => (t::updates_checking().into(), false, None),
            Status::Downloading(v) => (v.as_deref().map_or_else(|| t::updates_downloading_short().to_string(), t::updates_downloading), false, Some(busy(t::updates_downloading_short(), "updates-now"))),
            Status::Current => (t::updates_current(NAME), false, None),
            Status::Available(v) => (available(v), false, Some(button(t::update_now(), "updates-now", true, update_now))),
            Status::Applying => (t::updates_ready_title(NAME), false, Some(busy(t::update_now(), "updates-now"))),
            Status::Failed(e) => (t::updates_failed(e), true, None),
        };
        let controls = row().gap(8.0).child(check).children(action);
        let color = if danger { k.c.danger.fg } else { k.c.text_muted };
        let rows = vec![setting_with(k, "updates", &t::updates_app_version(NAME, super::version()), Some(text(about).font(k.ty.small).color(color).wrap().w_full()), Some(controls))];
        Some(section(k, "updates", Some(t::updates()), rows))
    }
}