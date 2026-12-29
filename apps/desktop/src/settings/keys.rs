//! Settings › Keyboard shortcuts: every command, by scope, with its chords; search by name, scope
//! or keys; press a chord (click, Space or Return) and type a new one. A chord another command
//! can hear at the same time says whose it is and in which scope, with Swap or Cancel (Esc); one
//! the system keeps says who keeps it; Esc, Tab and F6 move around and can't be one. Reset one,
//! or all. ↑ and ↓ go through the rows (from the search field too), Esc cancels recording.
//! Changes go in the settings file (`keymap::set`).

use crate::app::App;
use crate::commands::Command;
use crate::keymap::{self, Layer, Scope, Taken};
use reader_i18n::t;
use rune::{El, Key, KeyEvent, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Keybind, Kit, TextInput};

use super::{Notice, Page};

pub(super) const PAGE: Page = Page { id: "shortcuts", title: t::shortcuts_title, icon: &rune_kit::glyphs::KEYBOARD, shown: |_| true, view };

/// On macOS the pop-up's own items (Undo, Redo, Copy, Select All, Quit) are AppKit's standard
/// Edit and app menu items, with their chords there; and a command the system runs by a chord of
/// its own (Quit's ⌘Q, Exit's Alt+F4) shows it. Both show but don't change.
fn locked_on(c: &Command, platform: rune::KeyPlatform) -> bool {
    (platform == rune::KeyPlatform::Mac && c.is_popup_only()) || keymap::system_owned(c.id())
}

fn locked(c: &Command) -> bool {
    locked_on(c, rune::KeyPlatform::current())
}

/// Who sets a locked row's chord, for its tooltip.
fn set_by_on(platform: rune::KeyPlatform) -> &'static str {
    match platform {
        rune::KeyPlatform::Mac => t::shortcuts_set_by_macos(),
        rune::KeyPlatform::Windows => t::shortcuts_set_by_windows(),
        rune::KeyPlatform::Linux => "",
    }
}

fn set_by() -> &'static str {
    set_by_on(rune::KeyPlatform::current())
}

/// What ⌫ is called while recording a chord.
fn clear_keycap_on(platform: rune::KeyPlatform) -> &'static str {
    match platform {
        rune::KeyPlatform::Mac => "⌫",
        rune::KeyPlatform::Windows | rune::KeyPlatform::Linux => crate::i18n::keycap("Backspace"),
    }
}

/// Swap (a notice's default, Return): command `id` takes `sc` from `other`, which takes `id`'s.
fn swap(s: &mut App, id: &'static str, other: &'static str, sc: rune::Chord) {
    let mine = keymap::chords(id);
    keymap::set(other, &mine);
    keymap::set(id, &[sc]);
    s.settings.notice = None;
}

/// Return while a notice offers Swap (`keymap.rs`'s ShortcutList layer).
pub(super) fn swap_offered(s: &App) -> bool {
    s.settings.notice.as_ref().is_some_and(|n| n.swap.is_some())
}

pub(super) fn swap_now(s: &mut App) {
    if let Some(Notice { id, swap: Some((other, sc)), .. }) = s.settings.notice.take() {
        swap(s, id, other, sc);
    }
}

/// The commands the search lists, scope by scope: by name, scope or any of their chords.
fn listed(s: &App) -> Vec<&'static Command> {
    let q = s.settings.search.text.trim().to_lowercase();
    Scope::ALL
        .into_iter()
        .flat_map(|scope| crate::commands::all().iter().filter(move |e| e.is_command() && e.layer().scope() == scope))
        .filter(|e| {
            q.is_empty()
                || e.name_for(s).to_lowercase().contains(&q)
                || e.layer().scope().name().to_lowercase().contains(&q)
                || keymap::chords(e.id()).iter().any(|ch| keymap::caps(ch).to_lowercase().contains(&q))
        })
        .collect()
}

/// ↑ and ↓ in the list: the row before or after gets the keyboard (from the search field, the
/// first or last), kept in view.
pub(super) fn step(s: &mut App, tx: &mut Tx, forward: bool) {
    let list = listed(s);
    let at = list.iter().position(|e| tx.focused() == Some(format!("sc-{}", e.id()).as_str()));
    let to = match at {
        Some(i) if forward => (i + 1).min(list.len().saturating_sub(1)),
        Some(i) => i.saturating_sub(1),
        None if forward => 0,
        None => list.len().saturating_sub(1),
    };
    // Up from the first row: back to the search field.
    if at == Some(0) && !forward {
        tx.focus("shortcuts-search", true);
        return;
    }
    if let Some(e) = list.get(to) {
        tx.focus(format!("sc-{}", e.id()), true);
        tx.scroll_into_view(format!("scrow-{}", e.id()));
    }
}

/// Keyboard shortcuts: every command, by scope, with its chords; press one and type a new chord.
/// The page's full width, the whole screen scrolling it.
pub(super) fn view(s: &App, k: &Kit) -> El {
    let c = &k.c;
    let mut list = col().key("shortcuts-list").w_full().gap(0.0);
    let rows = listed(s);
    let shown = rows.len();
    let mut last = None;
    for e in rows {
        let scope = e.layer().scope();
        if last != Some(scope) {
            last = Some(scope);
            list = list.child(text(scope.name()).font(k.ty.small_medium).color(c.text_faint).pt(12.0).pb(2.0));
        }
        list = list.child(shortcut_row(s, k, e));
    }
    if shown == 0 {
        list = list.child(text(t::shortcuts_no_match()).font(k.ty.small).color(c.text_faint).py(12.0));
    }
    let mut search = TextInput::new(&s.settings.search).placeholder(t::shortcuts_search()).label(t::shortcuts_search()).leading_icon(k.glyph.search);
    // The × only with something to clear.
    if !s.settings.search.text.is_empty() {
        search = search.clear_button();
    }
    let search = search.width(None).on_edit(|s: &mut App| &mut s.settings.search).build(k).key("shortcuts-search");
    let reset_all = Button::new(t::shortcuts_reset_all())
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Regular)
        .on_press(|s: &mut App| {
            keymap::reset_all();
            s.settings.notice = None;
            s.settings.recording = None;
        })
        .build(k)
        .key("shortcuts-reset-all")
        .preserve_focus_on_press(true);
    col()
        .key("set-shortcuts")
        .w_full()
        .gap(16.0)
        .child(row().w_full().gap(8.0).center_y().child(search.grow(1.0)).children(keymap::any_changed().then_some(reset_all)))
        .child(super::card(k, "shortcuts-list-card", vec![list.pb(8.0)]))
}

/// A command, its chord (a button: click, then type the new one), and Reset when it's changed.
fn shortcut_row(s: &App, k: &Kit, e: &'static Command) -> El {
    let c = &k.c;
    let id = e.id();
    let recording = s.settings.recording == Some(id);
    let noticed = s.settings.notice.as_ref().is_some_and(|n| n.id == id);
    let current = keymap::shown(id);
    let shown: El = if recording {
        text(t::shortcuts_type()).font(k.ty.small_medium).color(c.text_accent)
    } else if current.is_empty() {
        text(t::shortcuts_none()).font(k.ty.small).color(c.text_faint)
    } else {
        // Every chord it has (All commands: ⇧⌘P or ⌘K), each left to right in every language, as
        // Windows writes them in Arabic, with "or" between them.
        let mut chips = row().gap(6.0).center_y();
        for (i, sc) in current.iter().enumerate() {
            if i > 0 {
                chips = chips.child(text(t::shortcuts_or()).font(k.ty.small).color(c.text_faint));
            }
            chips = chips.child(Keybind::new(&keymap::keycaps(sc)).build(k).dir(rune::Direction::Ltr));
        }
        chips
    };
    let said = if current.is_empty() { t::shortcuts_none().to_string() } else { current.iter().map(keymap::caps).collect::<Vec<_>>().join(&format!(" {} ", t::shortcuts_or())) };
    let name = e.name_for(s);
    let mut chord = row()
        .key(format!("sc-{id}"))
        .min_w(96.0)
        .h(28.0)
        .px(8.0)
        .radius(k.radius.md)
        .center()
        .border(1.0, if recording { c.border_focus } else { c.border_muted })
        .child(shown)
        .role("button")
        .label(t::shortcuts_row_label(name.clone(), said));
    if locked(e) {
        chord = chord.opacity(0.6).help(set_by());
    } else {
        chord = chord
            .focusable(true)
            .press_on_return()
            .cursor(rune::Cursor::Pointer)
            .hover_fill(c.hover)
            // No tooltip while it records or has a notice: the pointer is usually still on it, and
            // the tooltip would cover the hint, or Swap and Cancel.
            .help(if recording || noticed { "" } else { t::shortcuts_click_to_change() })
            .on_press(move |s: &mut App, tx: &mut Tx| {
                s.settings.recording = if s.settings.recording == Some(id) { None } else { Some(id) };
                s.settings.notice = None;
                tx.focus(format!("sc-{id}"), true);
            });
    }
    let reset: El = if keymap::is_changed(id) {
        IconButton::new(&rune_theme_opencode::icons::RESET)
            .variant(IconButtonVariant::GhostMuted)
            .control_size(ControlSize::Small)
            .help(t::shortcuts_reset_one())
            .on_press(move |s: &mut App| {
                if let Some(e) = crate::commands::by_id(id) {
                    keymap::set(id, &keymap::defaults(e, rune::KeyPlatform::current()));
                }
                s.settings.notice = None;
            })
            .build(k)
            .key(format!("sc-reset-{id}"))
            .preserve_focus_on_press(true)
    } else {
        el().size(24.0, 24.0)
    };
    let line = row().key(format!("scrow-{id}")).w_full().h(36.0).gap(8.0).center_y().child(text(name).font(k.ty.ui).color(c.text_base).grow(1.0).shrink().min_w(0.0).truncate()).child(chord).child(reset);
    // Always a column, so the chord keeps its place in the tree (and its focus) as a notice comes.
    match s.settings.notice.as_ref().filter(|n| n.id == id) {
        // While typing a chord, how to get out, under the row (a tooltip would cover the next).
        None if recording => col()
            .w_full()
            .child(line)
            .child(text(t::shortcuts_hint(crate::i18n::keycap("Esc"), clear_keycap_on(rune::KeyPlatform::current()))).font(k.ty.small).color(c.text_faint).pb(6.0).key(format!("sc-hint-{id}"))),
        None => col().w_full().child(line),
        Some(n) => {
            let mut note = row().key(format!("sc-note-{id}")).w_full().gap(8.0).pb(6.0).center_y().child(text(n.text.clone()).font(k.ty.small).color(c.text_muted).grow(1.0).wrap());
            if let Some((other, sc)) = n.swap {
                note = note
                    // Swap is the notice's default: Return (`swap_now`), Esc is Cancel.
                    .child(Button::new(t::shortcuts_swap()).variant(ButtonVariant::Neutral).control_size(ControlSize::Small).shortcut("↩").on_press(move |s: &mut App| swap(s, id, other, sc)).build(k).key("sc-swap"))
                    .child(Button::new(t::cancel()).variant(ButtonVariant::Ghost).control_size(ControlSize::Small).on_press(|s: &mut App| s.settings.notice = None).build(k).key("sc-cancel"));
            }
            col().w_full().child(line).child(note)
        }
    }
}

/// Keys while a chord is being recorded (the keymap's Recording layer hands them all here): Esc
/// cancels, ⌫ clears, anything else is the chord, taken unless the system, a key that moves
/// around, or another command that can hear it at the same time has it.
pub(super) fn record(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    record_on(s, ev, tx, rune::KeyPlatform::current())
}

fn record_on(s: &mut App, ev: &KeyEvent, tx: &mut Tx, platform: rune::KeyPlatform) -> bool {
    let Some(id) = s.settings.recording else { return false };
    let Some(cmd) = crate::commands::by_id(id) else { return false };
    let bare = !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.shift);
    match ev.key {
        Key::Escape if bare => {
            s.settings.recording = None;
            return true;
        }
        Key::Backspace | Key::Delete if bare => {
            keymap::set(id, &[]);
            s.settings.recording = None;
            return true;
        }
        Key::Modifier { .. } => return false,
        _ => {}
    }
    let notice = |text: String, swap| Some(Notice { id, text, swap });
    let mac = platform == rune::KeyPlatform::Mac;
    let held = ev.mods.cmd || ev.mods.ctrl || ev.mods.alt;
    let typing = |sc: &rune::Chord| keymap::types_instead(sc, platform);
    match keymap::chord_of(ev, tx) {
        None => s.settings.notice = notice(t::shortcuts_bad_key().into(), None),
        // Ctrl+Alt (AltGr) on Windows, Option alone on macOS: it would type, not run.
        Some(sc) if typing(&sc).is_some() => s.settings.notice = notice(typing(&sc).unwrap_or_default().into(), None),
        // What works everywhere needs ⌘, ⌃ or ⌥ (Ctrl or Alt), or an F-key: a bare key would be
        // taken from the page.
        Some(sc) if cmd.layer() == Layer::Global && !held && !matches!(sc.key(), rune::ChordKey::Function(_)) => {
            s.settings.notice = notice(if mac { t::shortcuts_add_mods_mac().into() } else { t::shortcuts_add_mods(crate::i18n::keycap("Ctrl"), crate::i18n::keycap("Alt")) }, None)
        }
        Some(sc) => match keymap::taken(&sc, cmd) {
            None => {
                keymap::set(id, &[sc]);
                s.settings.recording = None;
                s.settings.notice = None;
            }
            Some(Taken::System(who)) => s.settings.notice = notice(t::shortcuts_taken_system(keymap::caps(&sc), who), None),
            Some(Taken::Fixed) => s.settings.notice = notice(t::shortcuts_moves_around(keymap::caps(&sc)), None),
            Some(Taken::Command(other)) => {
                let who = other.name_for(s);
                let text = t::shortcuts_taken_command(keymap::caps(&sc), who, other.layer().scope().name());
                s.settings.recording = None;
                s.settings.notice = notice(text, Some((other.id(), sc)));
            }
        },
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notice_text(s: &App) -> Option<&str> {
        s.settings.notice.as_ref().map(|n| n.text.as_str())
    }

    fn bare_key(c: char) -> KeyEvent {
        KeyEvent { key: Key::Text(c.to_string()), mods: rune::Mods::default() }
    }

    #[test]
    fn platform_helpers_follow_runtime_platform() {
        crate::init_headless_process();
        let undo = crate::commands::by_id("undo").expect("undo");
        let open = crate::commands::by_id("open").expect("open");
        for p in [rune::KeyPlatform::Mac, rune::KeyPlatform::Windows, rune::KeyPlatform::Linux] {
            assert_eq!(locked_on(undo, p), p == rune::KeyPlatform::Mac, "popup-only undo locked only on macOS: {p:?}");
            assert!(!locked_on(open, p), "open is never locked: {p:?}");
        }
        assert_eq!(set_by_on(rune::KeyPlatform::Mac), t::shortcuts_set_by_macos());
        assert_eq!(set_by_on(rune::KeyPlatform::Windows), t::shortcuts_set_by_windows());
        assert_eq!(set_by_on(rune::KeyPlatform::Linux), "");
        assert_eq!(clear_keycap_on(rune::KeyPlatform::Mac), "⌫");
        assert_eq!(clear_keycap_on(rune::KeyPlatform::Windows), crate::i18n::keycap("Backspace"));
        assert_eq!(clear_keycap_on(rune::KeyPlatform::Linux), crate::i18n::keycap("Backspace"));
    }

    #[test]
    fn record_on_adds_modifiers_for_bare_global_keys_by_platform() {
        crate::init_headless_process();
        let id = "keep-image-colours";
        let cmd = crate::commands::by_id(id).expect("global command");
        assert_eq!(cmd.layer(), Layer::Global, "test command is in the Global layer");
        for p in [rune::KeyPlatform::Mac, rune::KeyPlatform::Windows, rune::KeyPlatform::Linux] {
            let mut s = crate::app::init_headless();
            s.settings.recording = Some(id);
            let mut tx = rune::Tx::default();
            assert!(record_on(&mut s, &bare_key('k'), &mut tx, p), "bare key recorded/refused: {p:?}");
            let want = if p == rune::KeyPlatform::Mac {
                t::shortcuts_add_mods_mac().to_owned()
            } else {
                t::shortcuts_add_mods(crate::i18n::keycap("Ctrl"), crate::i18n::keycap("Alt"))
            };
            assert_eq!(notice_text(&s), Some(want.as_str()), "bare Global key notice on {p:?}");
            assert_eq!(s.settings.recording, Some(id), "refused bare Global key keeps recording on {p:?}");
        }
    }

    #[test]
    fn record_on_refuses_typing_chords_on_mac_and_windows() {
        crate::init_headless_process();
        let id = "keep-image-colours";
        let option_char = KeyEvent { key: Key::Text("j".into()), mods: rune::Mods { alt: true, ..Default::default() } };
        let ctrl_alt_char = KeyEvent { key: Key::Text("j".into()), mods: rune::Mods { cmd: true, alt: true, ..Default::default() } };
        {
            let mut s = crate::app::init_headless();
            s.settings.recording = Some(id);
            let mut tx = rune::Tx::default();
            assert!(record_on(&mut s, &option_char, &mut tx, rune::KeyPlatform::Mac));
            assert_eq!(notice_text(&s), Some(t::shortcuts_option_types()), "Option+char types instead on macOS");
        }
        {
            let mut s = crate::app::init_headless();
            s.settings.recording = Some(id);
            let mut tx = rune::Tx::default();
            assert!(record_on(&mut s, &ctrl_alt_char, &mut tx, rune::KeyPlatform::Windows));
            assert_eq!(notice_text(&s), Some(t::shortcuts_altgr()), "Ctrl+Alt+char types instead on Windows");
        }
        // The same chords are not typing chords on the other platforms.
        let tx = rune::Tx::default();
        let option_chord = keymap::chord_of(&option_char, &tx).expect("Option+J chord");
        let ctrl_alt_chord = keymap::chord_of(&ctrl_alt_char, &tx).expect("Ctrl+Alt+J chord");
        assert!(keymap::types_instead(&option_chord, rune::KeyPlatform::Mac).is_some());
        assert!(keymap::types_instead(&option_chord, rune::KeyPlatform::Windows).is_none());
        assert!(keymap::types_instead(&option_chord, rune::KeyPlatform::Linux).is_none());
        assert!(keymap::types_instead(&ctrl_alt_chord, rune::KeyPlatform::Windows).is_some());
        assert!(keymap::types_instead(&ctrl_alt_chord, rune::KeyPlatform::Mac).is_none());
        assert!(keymap::types_instead(&ctrl_alt_chord, rune::KeyPlatform::Linux).is_none());
    }
}
