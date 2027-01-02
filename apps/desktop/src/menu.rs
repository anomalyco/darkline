//! One command registry for the macOS menu bar and the titlebar's ≡ menu. The latter
//! promotes opening and saving to the first level and omits commands that can't run.
//! Native items are keys_first so the keymap gets the first chance at each shortcut.
//! On macOS the system adds the standard Edit and Window items.

use crate::app::App;
use crate::commands::{self, Command};
use crate::keymap::Layer;
use crate::own_menu::{Item, Row, Rows};
use reader_core::PagePreset;
use reader_i18n::{Msg, t};
use rune::{MenuItem, Tx};
use rune_kit::glyphs;
use rune_theme_opencode::icons as ic;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// What a menu is called in the current language. The ids stay English: the macOS menu bar
/// takes these names through Rune's labels (`Label::Menu`), the ≡ menu from here.
pub fn menu_name(id: &str) -> &'static str {
    match id {
        "File" => t::menu_file(),
        "Edit" => t::menu_edit(),
        "View" => t::menu_view(),
        "Pages" => t::pages(),
        "Bookmarks" => t::menu_bookmarks(),
        "Tools" => t::menu_tools(),
        "Window" => t::menu_window(),
        _ => "",
    }
}

/// The order of the menu bar and the sections of the pop-up.
const MENUS: [&str; 7] = ["File", "Edit", "View", "Pages", "Bookmarks", "Tools", "Window"];

/// The ≡ menu's own commands by id, group by group, with their icons: opening and saving files
/// above the menus, the app's own below them (macOS's app menu, and View ▸ All commands). The
/// menus leave these out, and Quit (Exit on Windows) comes last, off macOS.
const TOP: [&[(&str, Option<&rune::Icon>)]; 3] = [
    &[("open", Some(&ic::FOLDER)), ("open-recent", Some(&ic::FILE_DOCUMENT))],
    // Saving at the top, not in File (owner): Save, the browser's Save as (Drive)…, Save as…, and
    // Save searchable PDF…; on a Google Drive file's tab Save (Drive), Save as (Drive)… and
    // Download… (`icon_now`).
    &[("save", Some(&ic::DOWNLOAD)), ("save-as-drive", Some(&ic::CLOUD_UPLOAD)), ("save-as", None), ("save-searchable-pdf", None)],
    // The kit's keyboard: the theme's KEYBOARD is an arrow up, which reads as Shift.
    &[("all-commands", Some(&ic::MAGNIFYING_GLASS_MENU)), ("settings", Some(&ic::SETTINGS_GEAR)), ("keyboard-shortcuts", Some(&glyphs::KEYBOARD)), ("whats-new", Some(&ic::OUTLINE_LIST_CHANGELOG)), ("check-for-updates", None), ("about", Some(&ic::INFO))],
];
const QUIT: [&str; 2] = ["quit", "exit"];

fn on_top(id: &str) -> bool {
    if id == "all-commands" && !cfg!(target_os = "macos") {
        return false;
    }
    TOP.iter().any(|g| g.iter().any(|(t, _)| *t == id)) || QUIT.contains(&id)
}

/// The menu bar wants building again (`sync`): a shortcut, a language or an item's words changed.
static STALE: AtomicBool = AtomicBool::new(false);
/// What the menu bar was last built from (`shown`); 0 before it was.
static SHOWN: AtomicU64 = AtomicU64::new(0);

/// macOS: the menu bar again, with the shortcuts and words as they are now, at the next poll
/// (`sync`). The ≡ menu reads them as it opens.
pub fn refresh() {
    STALE.store(true, Ordering::Relaxed);
    if let Some(h) = crate::WINDOW_HANDLE.get() {
        h.wake();
    }
}

/// What the menu bar shows that changes with the window: enabled items, checked items and the
/// recent files.
fn shown(s: &App) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    for c in commands::all().iter().filter(|c| c.is_placed() && c.is_command()) {
        c.is_enabled(s).hash(&mut h);
    }
    s.dark_pages().hash(&mut h);
    s.page_theme_override().hash(&mut h);
    crate::arrange::grid_shown(s).hash(&mut h);
    s.recent.hash(&mut h);
    // Windows opening, closing, retitling or changing focus.
    s.windows.current.hash(&mut h);
    crate::windows::list(s).hash(&mut h);
    // The tab commands' titles and whether they show follow these.
    s.tab_layout.vertical.hash(&mut h);
    s.tab_layout.pinned.hash(&mut h);
    s.tab().and_then(|t| t.group).hash(&mut h);
    for g in &s.tab_groups {
        g.id.hash(&mut h);
        g.collapsed.hash(&mut h);
    }
    h.finish() | 1
}

/// macOS, after every turn (`app::poll`): the menu bar again when what it shows changed. Its items
/// are enabled as the ≡ menu and the palette offer them (AppKit can't ask the app as a menu opens),
/// so with no document File ▸ Save waits for one rather than doing nothing.
pub fn sync(s: &App) {
    if !cfg!(target_os = "macos") {
        return;
    }
    // An unfocused background window must never overwrite the shared menu bar with its own state.
    if s.windows.count() > 1 && !s.windows.is_focused() {
        return;
    }
    let now = shown(s);
    if SHOWN.swap(now, Ordering::Relaxed) == now && !STALE.swap(false, Ordering::Relaxed) {
        return;
    }
    STALE.store(false, Ordering::Relaxed);
    if let Some(h) = crate::WINDOW_HANDLE.get()
        && let Err(e) = h.set_menu(items(Some(s)))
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

fn menu_title(c: &Command, s: Option<&App>) -> &'static str {
    c.submenu_title().unwrap_or_else(|| s.map_or_else(|| c.title(), |s| c.title_for(s)))
}

/// Keep ordinary commands in stable positions in the native bar. A temporary
/// mode's actions only exist while that mode is available, including at startup.
fn visible(c: &Command, s: Option<&App>) -> bool {
    match c.id() {
        "save-searchable-pdf" | "save-repaired-copy" | "convert-to-pdf" | "stop-the-agent" | "resume-the-agent"
        | "bigger-text" | "smaller-text" | "next-change" | "previous-change" | "stop-comparing" => s.is_some_and(|s| c.is_enabled(s)),
        _ => true,
    }
}

fn checked(id: &str, s: Option<&App>) -> Option<bool> {
    let preset = s.and_then(App::page_theme_override);
    Some(match id {
        "dark-pages" => s.is_some_and(App::dark_pages),
        "page-grid" => s.is_some_and(crate::arrange::grid_shown),
        "page-appearance-default" => s.is_some() && preset.is_none(),
        "page-appearance-original" => preset == Some(PagePreset::Original),
        "page-appearance-sepia" => preset == Some(PagePreset::Sepia),
        "page-appearance-sage" => preset == Some(PagePreset::Sage),
        "page-appearance-dark" => preset == Some(PagePreset::Dark),
        "page-appearance-custom" => preset == Some(PagePreset::Custom),
        _ => return None,
    })
}

fn checked_menu(m: MenuItem<App>, id: &str, s: Option<&App>) -> MenuItem<App> {
    match checked(id, s) {
        Some(on) => m.checked(on),
        None => m,
    }
}

/// A recent file's name, and the folder it's in.
fn name_and_folder(path: &Path) -> (String, String) {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let dir = path.parent().and_then(|d| d.file_name()).map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
    (name, dir)
}

/// The macOS menu bar, its items enabled as `s` has them (all of them before there's a state).
pub fn items(s: Option<&App>) -> Vec<MenuItem<App>> {
    let on = |c: &Command| s.is_none_or(|s| c.is_enabled(s));
    // Picked, it runs as from the palette (`Command::run`): only if it still can.
    let run = |c: &'static Command| MenuItem::with_action(menu_title(c, s), move |s: &mut App, tx: &mut Tx| c.run(s, tx)).id(c.id()).keys_first();
    let recent = |c: &'static Command| {
        let files = s.map_or(&[][..], |s| s.recent.as_slice()).iter().enumerate().map(|(i, path)| {
            let open = path.clone();
            MenuItem::with_action(name_and_folder(path).0, move |s: &mut App, _: &mut Tx| s.open_path(open.clone())).id(format!("{}-{i}", c.id()))
        });
        MenuItem::submenu(c.title(), files.collect::<Vec<_>>()).id(c.id())
    };
    let move_to_window = |c: &'static Command| {
        let targets = s.map_or_else(Vec::new, crate::windows::others).into_iter().map(|(key, label)| {
            let id = format!("move-win-{key}");
            MenuItem::with_action(label, move |s: &mut App, tx: &mut Tx| {
                if let Some(id) = s.tab().map(|t| t.id) {
                    crate::windows::move_tab_to_window(s, id, &key, tx);
                }
            }).id(id)
        }).collect::<Vec<_>>();
        MenuItem::submenu(c.title(), targets).id(c.id())
    };
    let one = |c: &'static Command| {
        let m = match (c.action(), c.is_app_menu()) {
            // Its id is the command's (`Command::id`), the same in every language, so scripts
            // and tools name it once (`{"menu": "compare-with"}`).
            (Some(action), true) if c.is_about() => MenuItem::about(c.title(), action).id(c.id()),
            (Some(_), true) => run(c),
            (Some(_), false) if c.id() == "open-recent" => recent(c).menu(c.menu()),
            (Some(_), false) if c.id() == "move-tab-to-window" => move_to_window(c).menu(c.menu()),
            (Some(_), false) => run(c).menu(c.menu()),
            (None, true) => MenuItem::separator(),
            (None, false) => MenuItem::separator().menu(c.menu()),
        };
        let m = checked_menu(equivalent(m, c).enabled(on(c)), c.id(), s);
        match c.after() {
            Some(a) => m.after(a),
            None => m,
        }
    };
    let mut out: Vec<MenuItem<App>> = Vec::new();
    // The submenu being filled: its title, menu, anchor, items, and whether any can run.
    type Open = Option<(Msg, &'static str, Option<&'static str>, Vec<MenuItem<App>>, bool)>;
    let mut open: Open = None;
    let close = |open: &mut Open, out: &mut Vec<MenuItem<App>>| {
        if let Some((sub, menu, after, items, any)) = open.take() {
            let m = MenuItem::submenu(sub.text(), items).id(sub.english()).menu(menu).enabled(any);
            out.push(match after {
                Some(a) => m.after(a),
                None => m,
            });
        }
    };
    let entries = MENUS.iter().flat_map(|name| commands::all().iter().filter(move |c| c.menu() == *name));
    for c in entries.filter(|c| !c.is_popup_only() && visible(c, s)) {
        match c.sub() {
            Some(sub) => {
                if open.as_ref().is_none_or(|(s, menu, ..)| *s != sub || *menu != c.menu()) {
                    close(&mut open, &mut out);
                    open = Some((sub, c.menu(), c.after(), Vec::new(), false));
                }
                // A separator inside the submenu.
                if !c.is_command() {
                    if let Some((.., items, _)) = open.as_mut() {
                        items.push(MenuItem::separator());
                    }
                    continue;
                }
                // Inside a submenu an item has no menu of its own.
                let m = checked_menu(equivalent(run(c), c).enabled(on(c)), c.id(), s);
                if let Some((.., items, any)) = open.as_mut() {
                    items.push(m);
                    *any |= on(c);
                }
            }
            None => {
                close(&mut open, &mut out);
                out.push(one(c));
            }
        }
    }
    close(&mut open, &mut out);
    // macOS lists the open windows itself (Rune's set_windows_menu), so none is appended here.
    out
}

/// The ≡ menu: the update, opening and saving files, off macOS the menus (one submenu each), the
/// app's own items, then off macOS Quit. An item's id is its place in `commands::all`, for
/// `pick`; what can't run now is left out (a submenu with nothing in it too), not greyed.
pub fn popup(s: &App) -> Vec<Row> {
    let all = commands::all();
    let item_of = |i: usize, c: &Command| {
        // Undo names an agent's edit while one is next (agents.rs). macOS's Edit ▸ Undo is
        // AppKit's own item, which the table can't retitle: there the strip's Undo its changes does.
        let title = (c.id() == "undo").then(crate::agents::undo_title_now).flatten().unwrap_or_else(|| menu_title(c, Some(s)).to_string());
        let item = Item::new(i.to_string(), title).shortcut_of(c.id());
        let item = match c.id() {
            "new-from-scanner" => item.icon(&crate::tools::SCANNER),
            "delete-pages" | "delete-bookmark" => item.danger(),
            _ => match c.tool {
                Some((_, icon)) => item.icon(icon),
                None => item,
            },
        };
        match checked(c.id(), Some(s)) {
            Some(on) => item.checked(on),
            None => item,
        }
    };
    // An update first, with its action (updater/view.rs); Check for updates then stands down.
    let update = crate::updater::view::popup_item();
    let updating = update.is_some();
    let mut rows = match update {
        Some(update) => Rows::new().item(update).group(),
        None => Rows::new(),
    };
    for (n, group) in TOP.iter().enumerate() {
        if n == TOP.len() - 1 && !cfg!(target_os = "macos") {
            rows = menus(s, rows, &item_of).group();
        }
        for (id, icon) in group.iter() {
            let Some((i, c)) = all.iter().enumerate().find(|(_, c)| c.is_command() && c.id() == *id) else { continue };
            if !on_top(id) || !c.is_enabled(s) || (updating && *id == "check-for-updates") {
                continue;
            }
            let item = if *id == "open-recent" { recent(s, c) } else { item_of(i, c) };
            rows = rows.item(match icon_now(id).or(*icon) {
                Some(icon) => item.icon(icon),
                None => item,
            });
        }
        rows = rows.group();
    }
    if !cfg!(target_os = "macos")
        && let Some((i, c)) = all.iter().enumerate().find(|(_, c)| c.is_command() && QUIT.contains(&c.id()))
    {
        rows = rows.item(item_of(i, c));
    }
    rows.done()
}

/// On a Google Drive file's tab in the browser, Save goes to Drive and Save as downloads
/// (`drive::menu_title`): their icons say so.
fn icon_now(_id: &str) -> Option<&'static rune::Icon> {
    #[cfg(target_arch = "wasm32")]
    if crate::drive::menu_title(reader_i18n::msg::SAVE).is_some() {
        return match _id {
            "save" => Some(&ic::CLOUD_UPLOAD),
            "save-as" => Some(&ic::DOWNLOAD),
            _ => None,
        };
    }
    None
}

/// Open recent ▸, the files closed last with their folders.
fn recent(s: &App, c: &Command) -> Item {
    let files = s.recent.iter().enumerate().fold(Rows::new(), |rows, (i, path)| {
        let (name, dir) = name_and_folder(path);
        rows.item(Item::new(format!("recent-{i}"), name).icon(&ic::FILE_DOCUMENT).description(dir))
    });
    Item::new(c.id(), c.title()).submenu(files.done())
}

/// Off macOS, the menu bar's menus as submenus of `rows`, without what ≡ has on its own.
fn menus(s: &App, rows: Rows, item_of: &dyn Fn(usize, &Command) -> Item) -> Rows {
    let all = commands::all();
    MENUS.iter().fold(rows, |menu, name| {
        let mine: Vec<(usize, &Command)> = all.iter().enumerate().filter(|(_, c)| c.menu() == *name && !(c.is_app_menu() && !c.is_command()) && !on_top(c.id())).collect();
        let mut sub = Rows::new();
        let mut k = 0;
        while k < mine.len() {
            let (i, c) = mine[k];
            match (c.is_command(), c.sub()) {
                (false, _) => sub = sub.group(),
                // A submenu of the other open windows.
                (true, None) if c.id() == "move-tab-to-window" => {
                    if c.is_enabled(s) {
                        let targets = crate::windows::others(s)
                            .into_iter()
                            .fold(Rows::new(), |r, (key, label)| r.item(Item::new(format!("move-win-{key}"), label)))
                            .done();
                        sub = sub.item_if(!targets.is_empty(), Item::new(c.id(), c.title()).submenu(targets));
                    }
                }
                (true, None) => sub = sub.item_if(c.is_enabled(s), item_of(i, c)),
                // A submenu of the neighbouring entries that share it.
                (true, Some(title)) => {
                    let mut inner = Rows::new();
                    while k < mine.len() && mine[k].1.sub() == Some(title) {
                        let (i, c) = mine[k];
                        if c.is_command() {
                            inner = inner.item_if(c.is_enabled(s), item_of(i, c));
                        } else {
                            inner = inner.group();
                        }
                        k += 1;
                    }
                    let inner = inner.done();
                    sub = sub.item_if(!inner.is_empty(), Item::new(format!("sub-{i}"), title.text()).submenu(inner));
                    continue;
                }
            }
            k += 1;
        }
        if *name == "Window" && !cfg!(target_arch = "wasm32") && s.windows.count() > 1 {
            sub = sub.group();
            for (key, label, is_current) in crate::windows::list(s) {
                sub = sub.item(Item::new(format!("focus-win-{key}"), label).checked(is_current));
            }
        }
        let sub = sub.done();
        menu.item_if(!sub.is_empty(), Item::new(*name, menu_name(name)).submenu(sub))
    })
}

/// An item picked from `popup`.
pub fn pick(s: &mut App, id: &str, tx: &mut Tx) {
    if id == "update" {
        return crate::updater::view::update_now(s, tx);
    }
    if let Some(path) = id.strip_prefix("recent-").and_then(|i| i.parse::<usize>().ok()).and_then(|i| s.recent.get(i).cloned()) {
        return s.open_path(path);
    }
    if let Some(key) = id.strip_prefix("move-win-") {
        if let Some(tab_id) = s.tab().map(|t| t.id) {
            crate::windows::move_tab_to_window(s, tab_id, key, tx);
        }
        return;
    }
    if let Some(key) = id.strip_prefix("focus-win-") {
        return crate::windows::focus(s, key, tx);
    }
    if let Some(c) = id.parse::<usize>().ok().and_then(|i| commands::all().get(i)) {
        c.run(s, tx);
    }
}
