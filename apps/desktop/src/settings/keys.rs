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
use rune::{El, Key, KeyEvent, KeyPlatform, KeySequence, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Keybind, Kit, TextInput};

use super::{Notice, Page};

pub(super) const PAGE: Page = Page { id: "shortcuts", title: t::shortcuts_title, icon: &rune_kit::glyphs::KEYBOARD, shown: |_| true, view };

/// On macOS the pop-up's own items (Undo, Redo, Copy, Select All, Quit) are AppKit's standard
/// Edit and app menu items, with their chords there; and a command the system runs by a chord of
/// its own (Quit's ⌘Q, Exit's Alt+F4) shows it. Both show but don't change.
fn locked(c: &Command) -> bool {
    (cfg!(target_os = "macos") && c.is_popup_only()) || keymap::system_owned(c.id())
}

/// Who sets a locked row's chord, for its tooltip.
fn set_by() -> &'static str {
    if cfg!(target_os = "macos") { t::shortcuts_set_by_macos() } else if cfg!(windows) { t::shortcuts_set_by_windows() } else { "" }
}

/// Swap (a notice's default, Return): command `id` takes `sc` from `other`, which takes `id`'s.
fn swap(s: &mut App, id: &'static str, other: &'static str, sc: KeySequence) {
    let mine = keymap::bindings(id);
    keymap::set_bindings(other, &mine);
    keymap::set_bindings(id, &[sc]);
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
                || keymap::bindings(e.id()).iter().any(|seq| {
                    let caps = keymap::sequence_label(seq).to_lowercase();
                    caps.contains(&q) || caps.replace(' ', "").contains(&q) || keymap::sequence_spoken(seq).to_lowercase().contains(&q)
                })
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
    let vim = rune_kit::Switch::new(s.vim.enabled).label(t::vim_navigation()).hide_label()
        .on_toggle_tx(crate::vim::toggle).build(crate::chrome::switch_kit(k.dark)).key("vim-navigation-switch");
    let jump = keymap::label("vim-last-page");
    let tip = if jump.is_empty() { t::vim_count().to_string() } else { format!("{} · {} (12{jump})", t::vim_count(), t::go_to_page_help()) };
    col()
        .key("set-shortcuts")
        .w_full()
        .gap(16.0)
        .child(super::card(k, "vim-card", vec![super::setting(k, "vim-navigation", t::vim_navigation(), Some(&tip), Some(vim))]))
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
        let keys = s.settings.strokes.iter().map(keymap::caps).collect::<Vec<_>>().join(" ");
        text(if keys.is_empty() { t::shortcuts_type().to_string() } else { keys }).font(k.ty.small_medium).color(c.text_accent)
    } else if current.is_empty() {
        text(t::shortcuts_none()).font(k.ty.small).color(c.text_faint)
    } else {
        // Every chord it has (All commands: ⇧⌘P or ⌘K), each left to right in every language, as
        // Windows writes them in Arabic, with "or" between them.
        let mut chips = row().gap(6.0).center_y().a11y_hidden();
        for (i, sc) in current.iter().enumerate() {
            if i > 0 {
                chips = chips.child(text(t::shortcuts_or()).font(k.ty.small).color(c.text_faint));
            }
            let caps = match sc.chords() {
                [one] => keymap::keycaps(one),
                many => many.iter().map(keymap::caps).collect(),
            };
            chips = chips.child(Keybind::new(&caps).build(k).dir(rune::Direction::Ltr));
        }
        chips
    };
    let said = if current.is_empty() { t::shortcuts_none().to_string() } else { current.iter().map(keymap::sequence_spoken).collect::<Vec<_>>().join(&format!(" {} ", t::shortcuts_or())) };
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
        chord = chord.opacity(0.6).help(set_by()).aria_disabled(true);
    } else {
        chord = chord
            .checked(recording)
            .focusable(true)
            .press_on_return()
            .cursor(rune::Cursor::Pointer)
            .hover_fill(c.hover)
            // No tooltip while it records or has a notice: the pointer is usually still on it, and
            // the tooltip would cover the hint, or Swap and Cancel.
            .help(if recording || noticed { "" } else { t::shortcuts_click_to_change() })
            .on_press(move |s: &mut App, tx: &mut Tx| {
                s.settings.strokes.clear();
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
                    keymap::set_bindings(id, &keymap::default_bindings(e, KeyPlatform::current()));
                }
                s.settings.notice = None;
            })
            .build(k)
            .key(format!("sc-reset-{id}"))
            .preserve_focus_on_press(true)
            .hit_slop(2.0)
    } else {
        el().size(24.0, 24.0)
    };
    let line = row().key(format!("scrow-{id}")).w_full().h(36.0).gap(8.0).center_y().child(text(name).font(k.ty.ui).color(c.text_base).grow(1.0).shrink().min_w(0.0).truncate()).child(chord).child(reset);
    let hint = || {
        let clear = if KeyPlatform::current() == KeyPlatform::Mac { "⌫" } else { crate::i18n::keycap("Backspace") };
        let hint = t::shortcuts_hint(crate::i18n::keycap("Esc"), clear);
        if e.layer() == Layer::Normal { format!("{} ({}) · {hint}", t::save(), crate::i18n::keycap("Return")) } else { hint }
    };
    // Always a column, so the chord keeps its place in the tree (and its focus) as a notice comes.
    match s.settings.notice.as_ref().filter(|n| n.id == id) {
        // While typing a chord, how to get out, under the row (a tooltip would cover the next).
        None if recording => col()
            .w_full()
            .child(line)
            .child(text(hint()).font(k.ty.small).color(c.text_faint).pb(6.0).key(format!("sc-hint-{id}"))),
        None => col().w_full().child(line),
        Some(n) => {
            let mut note = row().key(format!("sc-note-{id}")).role("alert").w_full().gap(8.0).pb(6.0).center_y().child(text(n.text.clone()).font(k.ty.small).color(c.text_muted).grow(1.0).wrap());
            if let Some((other, sc)) = n.swap.clone() {
                note = note
                    // Swap is the notice's default: Return (`swap_now`), Esc is Cancel.
                    .child(Button::new(t::shortcuts_swap()).variant(ButtonVariant::Neutral).control_size(ControlSize::Small).shortcut("↩").on_press(move |s: &mut App| swap(s, id, other, sc.clone())).build(k).key("sc-swap").hit_slop_xy(0.0, 2.0))
                    .child(Button::new(t::cancel()).variant(ButtonVariant::Ghost).control_size(ControlSize::Small).on_press(|s: &mut App| s.settings.notice = None).build(k).key("sc-cancel").hit_slop_xy(0.0, 2.0));
            }
            col().w_full().child(line).child(note)
        }
    }
}

/// Keys while a chord is being recorded (the keymap's Recording layer hands them all here): Esc
/// cancels, ⌫ clears. Vim motions collect strokes until Return; other commands take one.
pub(super) fn record(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(id) = s.settings.recording else { return false };
    let Some(cmd) = crate::commands::by_id(id) else { return false };
    let bare = !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.shift);
    if tx.key_repeat() { return true }
    match ev.key {
        Key::Enter if bare && !s.settings.strokes.is_empty() => {
            finish(s, cmd);
            return true;
        }
        Key::Escape if bare => {
            s.settings.recording = None;
            s.settings.notice = None;
            return true;
        }
        Key::Backspace | Key::Delete if bare => {
            if ev.key == Key::Delete || s.settings.strokes.pop().is_none() {
                keymap::set(id, &[]);
                s.settings.recording = None;
            }
            s.settings.notice = None;
            return true;
        }
        Key::Modifier { .. } => return false,
        _ => {}
    }
    let notice = |text: String, swap| Some(Notice { id, text, swap });
    let mac = cfg!(target_os = "macos");
    let held = ev.mods.cmd || ev.mods.ctrl || ev.mods.alt;
    let typing = |sc: &rune::Chord| keymap::types_instead(sc, rune::KeyPlatform::current());
    match keymap::chord_of(ev, tx) {
        None => s.settings.notice = notice(t::shortcuts_bad_key().into(), None),
        // Ctrl+Alt (AltGr) on Windows, Option alone on macOS: it would type, not run.
        Some(sc) if typing(&sc).is_some() => s.settings.notice = notice(typing(&sc).unwrap_or_default().into(), None),
        // What works everywhere needs ⌘, ⌃ or ⌥ (Ctrl or Alt), or an F-key: a bare key would be
        // taken from the page.
        Some(sc) if cmd.layer() == Layer::Global && !held && !matches!(sc.key(), rune::ChordKey::Function(_)) => {
            s.settings.notice = notice(if mac { t::shortcuts_add_mods_mac().into() } else { t::shortcuts_add_mods(crate::i18n::keycap("Ctrl"), crate::i18n::keycap("Alt")) }, None)
        }
        Some(sc) if cmd.layer() == Layer::Normal && s.settings.strokes.is_empty() && keymap::count_digit(&sc) => s.settings.notice = notice(t::vim_count().into(), None),
        Some(sc) if cmd.layer() == Layer::Normal => {
            s.settings.strokes.push(sc);
            s.settings.notice = None;
            if s.settings.strokes.len() == rune::MAX_PENDING_STROKES { finish(s, cmd); }
        }
        Some(sc) => assign(s, cmd, KeySequence::single(sc)),
    }
    true
}

fn finish(s: &mut App, cmd: &Command) {
    if let Ok(seq) = KeySequence::from_chords(std::mem::take(&mut s.settings.strokes)) {
        assign(s, cmd, seq);
    }
}

fn assign(s: &mut App, cmd: &Command, seq: KeySequence) {
    let id = cmd.id();
    let notice = |text: String, swap| Some(Notice { id, text, swap });
    let keys = keymap::sequence_label(&seq);
    match keymap::taken_sequence(&seq, cmd) {
        None => {
            keymap::set_bindings(id, &[seq]);
            s.settings.recording = None;
            s.settings.notice = None;
        }
        Some(Taken::System(who)) => s.settings.notice = notice(t::shortcuts_taken_system(keys, who), None),
        Some(Taken::Fixed) => s.settings.notice = notice(t::shortcuts_moves_around(keys), None),
        Some(Taken::Command(other)) => {
            let who = other.name_for(s);
            let scope = other.layer().scope().name();
            // Swapping a prefix can make the sequences that start with it unreachable. A
            // multi-key command can't move into a single-chord scope.
            let same_kind = (cmd.layer() == Layer::Normal) == (other.layer() == Layer::Normal);
            if same_kind && keymap::bindings(other.id()).iter().any(|k| k.same_keys(&seq, KeyPlatform::current())) {
                s.settings.recording = None;
                s.settings.notice = notice(t::shortcuts_taken_command(keys, who, scope), Some((other.id(), seq)));
            } else {
                s.settings.notice = notice(t::vim_conflict(keys, who, scope), None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find_a11y<'a>(node: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
        if node.get("key").and_then(|v| v.as_str()) == Some(key) {
            return Some(node);
        }
        node.get("children")?.as_array()?.iter().find_map(|c| find_a11y(c, key))
    }

    #[test]
    fn backspace_shortcut_search_and_a11y_stay_clean() {
        crate::init_headless_process();
        let mut rt = crate::build_headless_app((1180.0, 860.0)).headless_runtime((1180.0, 860.0), rune::Env::new(true, 1.0));
        rt.update(crate::settings::open);
        rt.state.settings.page = Some("shortcuts");
        // macOS writes and says the key as ⌫ only (`keymap::spoken_on`).
        let named = (rune::KeyPlatform::current() != rune::KeyPlatform::Mac).then_some("backspace");
        for q in std::iter::once("⌫").chain(named) {
            rt.state.settings.search.text = q.to_owned();
            assert!(listed(&rt.state).iter().any(|c| c.id() == "delete-selected"), "query {q:?} missed delete-selected");
        }
        rt.state.settings.search.text = "delete".to_owned();
        rt.invalidate();
        rt.frame(1.0 / 60.0);
        rt.settle_all();
        rt.frame(1.0 / 60.0);
        let tree = rt.accessibility_json();
        let btn = find_a11y(&tree, "sc-delete-selected").expect("missing sc-delete-selected a11y node");
        let name = btn.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let want = if rune::KeyPlatform::current() == rune::KeyPlatform::Mac { "⌫" } else { crate::i18n::keycap("Backspace") };
        assert!(name.contains(want), "sc-delete-selected a11y name {name:?} missing {want:?}");
        let children = btn.get("children").and_then(|v| v.as_array()).map_or(0, |a| a.len());
        assert_eq!(children, 0, "sc-delete-selected leaked nested a11y children: {btn:?}");
    }
}
