//! The theme colour (Settings ▸ Appearance, and the palette's "Theme colour: …" commands): Verdigris
//! (the brand's own, the default), one of msg-bot's palette (`colors.rs`, made with the mobile apps'
//! by scripts/mobile-theme.sh), or Black and white, the text colour as without one. It fills the primary
//! buttons (Submit) and the checked switches and checkboxes (`chrome::kit`, `chrome::switch_kit`),
//! white on it: 4.60:1 or more in light, 6.18:1 or more in dark. Its accent (msg-bot's `--accent`,
//! lightness .50 in light and .80 in dark, or the brand's own for Verdigris: 4.8:1 or more on every
//! surface) marks meaning in place of Rune's blue: the selection,
//! focus rings, the current page, the active tool (`chrome::on_kit`), reading mode on and progress
//! (`chrome::progress`). Black and white's is neutral: Rune's ink in light, a graphite in dark
//! (`colors::MONO_ACCENT_*`, 3.36:1 or more on white paper and every surface).
//! Decided by the owner 2026-12-01: the colour defines meaning, as msg-bot's does; 2026-12-03:
//! Verdigris by default.
//!
//! `theme-color` in settings.toml (shared with the file): absent for Verdigris, "black-and-white"
//! for none. Kept here as an index
//! that `chrome::kit` reads each frame: a change shows whole on the next.

mod colors;

use crate::app::App;
use reader_i18n::t;
use rune::{Color, El, Tx, el};
use rune_kit::Kit;
use std::sync::atomic::{AtomicUsize, Ordering};

pub use colors::ALL;
use colors::{MONO_ACCENT_DARK, MONO_ACCENT_LIGHT};

/// The setting's key in settings.toml.
pub const KEY: &str = "theme-color";

/// A colour of the palette: its id (the setting's value), its name, its primary in light and dark
/// (sRGB), what's on it, and its accent in light and dark (what marks meaning).
pub struct ThemeColor {
    pub id: &'static str,
    pub name: fn() -> &'static str,
    pub light: &'static str,
    pub dark: &'static str,
    pub ink: &'static str,
    pub accent_light: &'static str,
    pub accent_dark: &'static str,
}

/// The colour a fresh install has: Verdigris, `ALL`'s first.
pub const DEFAULT: usize = 1;

/// The setting's value for Black and white, no theme colour.
const BLACK_AND_WHITE: &str = "black-and-white";

/// The colour chosen: 0 for Black and white, else `ALL[n - 1]`. Read from the file the first time a kit
/// asks (`UNREAD`), again when the file changes (`reread`).
static CHOSEN: AtomicUsize = AtomicUsize::new(UNREAD);
const UNREAD: usize = usize::MAX;

#[cfg(test)]
thread_local! {
    static TEST_CHOSEN: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// Run `f` with thread-local theme colour `n` (0: Black and white) without mutating global state
/// or writing `settings.toml`; restores the previous override even on panic.
#[cfg(test)]
pub fn with_test<R>(n: usize, f: impl FnOnce() -> R) -> R {
    struct Guard(Option<usize>);
    impl Drop for Guard {
        fn drop(&mut self) {
            TEST_CHOSEN.with(|c| c.set(self.0));
        }
    }
    let prev = TEST_CHOSEN.with(|c| c.replace(Some(n.min(ALL.len()))));
    let _guard = Guard(prev);
    f()
}

/// The colour chosen: 0 for Black and white, else `ALL[n - 1]`.
pub fn chosen() -> usize {
    #[cfg(test)]
    if let Some(n) = TEST_CHOSEN.with(std::cell::Cell::get) {
        return n;
    }
    match CHOSEN.load(Ordering::Relaxed) {
        UNREAD => reread(),
        n => n,
    }
}

/// The file's colour (settings.toml changed, or was imported); an id this version doesn't know is
/// the default, and kept.
pub fn reread() -> usize {
    let n = match crate::config::string(KEY) {
        Some(id) if id == BLACK_AND_WHITE => 0,
        id => id.and_then(|id| ALL.iter().position(|c| c.id == id)).map_or(DEFAULT, |i| i + 1),
    };
    CHOSEN.store(n, Ordering::Relaxed);
    n
}

/// Colour `n` (0: Black and white), kept in the file; the kit has it on the next frame, at once.
pub fn set(n: usize, tx: &mut Tx) {
    let n = n.min(ALL.len());
    CHOSEN.store(n, Ordering::Relaxed);
    crate::config::set(KEY, (n != DEFAULT).then(|| id(n)));
    tx.instant();
}

/// Colour `n`'s id, the setting's value and its command's ("theme-colour-rose").
pub fn id(n: usize) -> &'static str {
    n.checked_sub(1).and_then(|i| ALL.get(i)).map_or(BLACK_AND_WHITE, |c| c.id)
}

/// Colour `n`'s name ("Rose", "Black and white").
pub fn name(n: usize) -> &'static str {
    n.checked_sub(1).and_then(|i| ALL.get(i)).map_or_else(t::theme_colour_black_and_white, |c| (c.name)())
}

/// Colour `n`'s primary and what's on it, in an appearance; none for Black and white.
pub fn primary(n: usize, dark: bool) -> Option<(Color, Color)> {
    let c = ALL.get(n.checked_sub(1)?)?;
    let hex = |h: &str| rune::color::hex(h).unwrap_or(Color::BLACK);
    Some((hex(if dark { c.dark } else { c.light }), hex(c.ink)))
}

/// Colour `n`'s accent in an appearance, msg-bot's `--accent`: the selection, focus, the current
/// page, the active tool and progress take it; Black and white's neutral ink or graphite.
pub fn accent(n: usize, dark: bool) -> Option<Color> {
    let pair = n.checked_sub(1).and_then(|i| ALL.get(i)).map_or((MONO_ACCENT_LIGHT, MONO_ACCENT_DARK), |c| (c.accent_light, c.accent_dark));
    rune::color::hex(if dark { pair.1 } else { pair.0 })
}

/// Settings ▸ Appearance's row: Black and white, then the palette, a swatch each (Black and white's
/// the primary button's colour without one), the one chosen ringed in the text colour. A roving
/// group, as the markup colours': ← and → between them, Tab onto the one chosen, Space or Return
/// picks.
pub fn setting(k: &Kit) -> El {
    let now = chosen();
    let swatches = (0..=ALL.len()).map(|n| {
        let on = n == now;
        let fill = primary(n, k.dark).map_or(rune_theme_opencode::kit(k.dark).c.bg_icon_button_contrast, |p| p.0);
        el().key(format!("theme-colour-{}", id(n)))
            .role("radio")
            .checked(on)
            .label(name(n))
            .help(name(n))
            .focusable(true)
            .press_on_return()
            .focus_selected(on)
            .cursor(rune::Cursor::Pointer)
            .padding(2.0)
            .radius(12.0)
            .border(2.0, if on { k.c.text_base } else { Color::TRANSPARENT })
            .child(crate::edit::markup::swatch(fill, 18.0, k))
            .hit_slop(1.0)
            .on_press(move |_: &mut App, tx: &mut Tx| set(n, tx))
    });
    let group = rune::row().key("theme-colours").role("radiogroup").label(t::theme_colour()).gap(4.0).focus_group().children(swatches);
    crate::settings::setting(k, "theme-colour", t::theme_colour(), Some(t::theme_colour_about()), Some(group))
}
