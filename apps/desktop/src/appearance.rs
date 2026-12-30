//! The app's appearance (Settings ▸ Appearance): light, dark, or as the system is (the default).
//! `appearance` in settings.toml: "light" or "dark", absent for the system's.
//!
//! Kept here as a value the view reads each frame, as the theme colour is (theme_color.rs): a
//! change shows whole on the next. Rune's own colour scheme sets only what the platform draws
//! (the titlebar, menus and system dialogs), and `Cx::system_dark` stays the system's under it,
//! so the view asks `dark` and the window is told apart (`apply`, from `poll`). The browser
//! has no window to tell: there the page around the canvas follows (assets/web/appearance.js).

use crate::app::App;
use reader_i18n::t;
use rune::{ColorScheme, El, Tx};
use rune_kit::{Kit, SegmentedControl};

/// The setting's key in settings.toml.
pub const KEY: &str = "appearance";

/// The choices in the control's order, each with the setting's value (none: the default).
const ALL: [(ColorScheme, Option<&str>); 3] = [(ColorScheme::System, None), (ColorScheme::Light, Some("light")), (ColorScheme::Dark, Some("dark"))];

/// The choice, an index into `ALL`. Read from the file the first time it's asked for (`UNREAD`),
/// again when the file changes (`reread`).
#[cfg(not(test))]
use std::sync::atomic::{AtomicU8, Ordering};
#[cfg(not(test))]
static CHOSEN: AtomicU8 = AtomicU8::new(UNREAD);
#[cfg(test)]
thread_local! {
    static CHOSEN: std::cell::Cell<u8> = const { std::cell::Cell::new(UNREAD) };
}
const UNREAD: u8 = u8::MAX;

#[cfg(not(test))]
fn load() -> u8 {
    CHOSEN.load(Ordering::Relaxed)
}
#[cfg(not(test))]
fn swap(n: u8) -> u8 {
    CHOSEN.swap(n, Ordering::Relaxed)
}
#[cfg(test)]
fn load() -> u8 {
    CHOSEN.with(|c| c.get())
}
#[cfg(test)]
fn swap(n: u8) -> u8 {
    CHOSEN.with(|c| {
        let old = c.get();
        c.set(n);
        old
    })
}

#[cfg(test)]
pub(crate) fn reset_for_test() {
    let _ = swap(UNREAD);
}

fn read_choice() -> usize {
    let id = crate::config::string(KEY);
    id.and_then(|id| ALL.iter().position(|(_, v)| *v == Some(id.as_str()))).unwrap_or(0)
}

/// The choice's index in `ALL`: 0 = System, 1 = Light, 2 = Dark.
pub fn index() -> usize {
    match load() {
        UNREAD => {
            let n = read_choice();
            let _ = swap(n as u8);
            n
        }
        n => n.into(),
    }
}

/// What was chosen.
pub fn chosen() -> ColorScheme {
    ALL[index()].0
}

/// Whether the app draws dark, when the system is `system_dark`.
pub fn dark(system_dark: bool) -> bool {
    match chosen() {
        ColorScheme::System => system_dark,
        ColorScheme::Light => false,
        ColorScheme::Dark => true,
    }
}

/// The file's choice (settings.toml changed, or was imported); a value this version doesn't know
/// is the system's, and kept. True only when the stored choice actually changed.
pub fn reread() -> bool {
    let n = read_choice() as u8;
    let old = swap(n);
    let old = if old == UNREAD { 0 } else { old };
    old != n
}

/// Choice `n`, kept in the file; the window and the view have it on the next frame, at once.
pub fn set(s: &mut App, n: usize, tx: &mut Tx) {
    let n = n.min(ALL.len() - 1);
    let _ = swap(n as u8);
    crate::config::set(KEY, ALL[n].1);
    s.sync_color_scheme = true;
    s.sync_app_dark();
    tx.instant();
}

/// What's drawn around the view, told the choice: the window's own chrome, or the browser's page.
pub fn apply(tx: &mut Tx) {
    tx.set_color_scheme(chosen());
    #[cfg(target_arch = "wasm32")]
    page_appearance(ALL[index()].1.unwrap_or(""));
}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(inline_js = "export function pageAppearance(value) { globalThis.__webAppearance?.(value); }")]
extern "C" {
    #[wasm_bindgen::prelude::wasm_bindgen(js_name = pageAppearance)]
    fn page_appearance(value: &str);
}

/// Settings ▸ Appearance's first row.
pub fn setting(s: &App, k: &Kit) -> El {
    let labels = [t::mobile_appearance_system(), t::mobile_appearance_light(), t::mobile_appearance_dark()];
    let content = crate::settings::content_width(s);
    let seg = SegmentedControl::new(&labels, Some(index()));
    let seg = if content < 420.0 {
        let seg = seg.width(Some(content));
        if seg.labels_fit(k) { seg } else { seg.fit().scrolls(true) }
    } else {
        seg.fit()
    };
    let control = seg.label(t::mobile_appearance()).on_pick(set).build(k).key("appearance-choice");
    crate::settings::setting(k, "appearance-choice", t::mobile_appearance(), None, Some(control))
}
