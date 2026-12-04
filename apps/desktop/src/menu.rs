//! The window's commands as menus: the native menu bar on macOS, and off macOS (where Rune has
//! none) the pop-up behind the titlebar's menu button (`chrome::tab_bar`), as OpenCode does. Both
//! are built from the commands' table (`commands::all`), those with a menu. Menu-bar items are
//! `keys_first`, so the keymap (`keymap::dispatch`) hears their keys first and an item runs
//! only when it's picked. On macOS Rune adds the standard Edit and Window items; the pop-up
//! carries its own Edit basics and Quit.

use crate::app::App;
use crate::commands::{self, Command};
use crate::keymap::Layer;
use reader_i18n::{Msg, t};
use rune::{MenuItem, Tx};
use std::sync::OnceLock;

/// What a menu is called in the current language. The ids stay English: the macOS menu bar
/// takes these names through Rune's labels (`Label::Menu`), the ≡ menu from here.
pub fn menu_name(id: &str) -> &'static str {
    match id {
        "File" => t::menu_file(),
        "Edit" => t::menu_edit(),
        "View" => t::menu_view(),
        "Bookmarks" => t::menu_bookmarks(),
        "Window" => t::menu_window(),
        _ => "",
    }
}

/// The menus in the order the pop-up shows them.
const MENUS: [&str; 5] = ["File", "Edit", "View", "Bookmarks", "Window"];

/// The running app, to put changed shortcuts in its menu bar (`refresh`).
static HANDLE: OnceLock<rune::AppHandle<App>> = OnceLock::new();

pub fn set_handle(h: rune::AppHandle<App>) {
    let _ = HANDLE.set(h);
}

/// macOS: the menu bar again, with the shortcuts as they are now. The ≡ menu reads them as it
/// opens.
pub fn refresh() {
    if cfg!(target_os = "macos")
        && let Some(h) = HANDLE.get()
        && let Err(e) = h.set_menu(items())
    {
        tracing::warn!("can't update the menu bar: {e}");
    }
}

/// `c`'s key equivalent in the menu bar: only a command whose keys work anywhere in the window.
/// One that works in a part of it (Return in the outline, ⌫ on selected pages) would run from
/// the menu bar whenever the keymap left the key.
fn equivalent(m: MenuItem<App>, c: &Command) -> MenuItem<App> {
    if !matches!(c.layer(), Layer::Global | Layer::Document) {
        return m;
    }
    match crate::keymap::chords(c.id()).first().and_then(crate::keymap::shortcut) {
        Some(sc) => m.key_equivalent(sc),
        None => m,
    }
}

/// The macOS menu bar.
pub fn items() -> Vec<MenuItem<App>> {
    let one = |c: &Command| {
        let m = match (c.action(), c.is_app_menu()) {
            // Its id is the command's (`Command::id`), the same in every language, so scripts
            // and tools name it once (`{"menu": "compare-with"}`).
            (Some(action), true) if c.is_about() => MenuItem::about(c.title(), action).id(c.id()),
            (Some(action), true) => MenuItem::new(c.title(), action).id(c.id()).keys_first(),
            (Some(action), false) => MenuItem::new(c.title(), action).id(c.id()).menu(c.menu()).keys_first(),
            (None, true) => MenuItem::separator(),
            (None, false) => MenuItem::separator().menu(c.menu()),
        };
        let m = equivalent(m, c);
        match c.after() {
            Some(a) => m.after(a),
            None => m,
        }
    };
    let mut out: Vec<MenuItem<App>> = Vec::new();
    type Open = Option<(Msg, &'static str, Option<&'static str>, Vec<MenuItem<App>>)>;
    let mut open: Open = None;
    let close = |open: &mut Open, out: &mut Vec<MenuItem<App>>| {
        if let Some((sub, menu, after, items)) = open.take() {
            let m = MenuItem::submenu(sub.text(), items).id(sub.english()).menu(menu);
            out.push(match after {
                Some(a) => m.after(a),
                None => m,
            });
        }
    };
    for c in commands::all().iter().filter(|c| c.is_placed() && !c.is_popup_only()) {
        match c.sub() {
            Some(sub) => {
                if open.as_ref().is_none_or(|(s, ..)| *s != sub) {
                    close(&mut open, &mut out);
                    open = Some((sub, c.menu(), c.after(), Vec::new()));
                }
                // Inside a submenu an item has no menu of its own.
                let m = equivalent(MenuItem::new(c.title(), c.action().unwrap_or(|_, _| {})).id(c.id()).keys_first(), c);
                if let Some((.., items)) = open.as_mut() {
                    items.push(m);
                }
            }
            None => {
                close(&mut open, &mut out);
                out.push(one(c));
            }
        }
    }
    close(&mut open, &mut out);
    out
}

/// The titlebar button's pop-up off macOS: the same commands, one submenu per menu. An item's
/// id is its place in `commands::all`, for `pick`; what can't run now is left out (a submenu
/// with nothing in it too), not greyed.
pub fn popup(s: &App) -> Vec<crate::own_menu::Row> {
    use crate::own_menu::{Item, Rows};
    let all = commands::all();
    let item_of = |i: usize, c: &Command| {
        // Undo names an agent's edit while one is next (agents.rs). macOS's Edit ▸ Undo is
        // AppKit's own item, which the table can't retitle: there the strip's Undo its changes does.
        let title = (c.id() == "undo").then(crate::agents::undo_title_now).flatten().unwrap_or_else(|| c.title().to_string());
        let item = Item::new(i.to_string(), title).shortcut_of(c.id());
        match c.tool {
            Some((_, icon)) => item.icon(icon),
            None => item,
        }
    };
    // An update first, with its action (updater/view.rs).
    let rows = match crate::updater::view::popup_item() {
        Some(update) => Rows::new().item(update).group(),
        None => Rows::new(),
    };
    MENUS.iter().fold(rows, |menu, name| {
        let mine: Vec<(usize, &Command)> = all.iter().enumerate().filter(|(_, c)| c.menu() == *name && !(c.is_app_menu() && !c.is_command())).collect();
        let mut sub = Rows::new();
        let mut k = 0;
        while k < mine.len() {
            let (i, c) = mine[k];
            match (c.is_command(), c.sub()) {
                (false, _) => sub = sub.group(),
                (true, None) => sub = sub.item_if(c.is_enabled(s), item_of(i, c)),
                // A submenu of the neighbouring entries that share it.
                (true, Some(title)) => {
                    let mut inner = Rows::new();
                    while k < mine.len() && mine[k].1.sub() == Some(title) {
                        inner = inner.item_if(mine[k].1.is_enabled(s), item_of(mine[k].0, mine[k].1));
                        k += 1;
                    }
                    let inner = inner.done();
                    sub = sub.item_if(!inner.is_empty(), Item::new(format!("sub-{i}"), title.text()).sub(inner));
                    continue;
                }
            }
            k += 1;
        }
        let sub = sub.done();
        menu.item_if(!sub.is_empty(), Item::new(*name, menu_name(name)).sub(sub))
    })
    .done()
}

/// An item picked from `popup`.
pub fn pick(s: &mut App, id: &str, tx: &mut Tx) {
    if id == "update" {
        return crate::updater::view::update_now(s, tx);
    }
    if let Some(c) = id.parse::<usize>().ok().and_then(|i| commands::all().get(i)) {
        c.run(s, tx);
    }
}
