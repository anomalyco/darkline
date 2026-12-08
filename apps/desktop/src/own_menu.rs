//! The app's own pop-up menus: rune-kit's Menu, as the toolbar's ⋯ and the tools' option menus,
//! for every right-click and button menu (the system's grey, icon-less menus are gone; macOS's
//! menu bar stays native). One open at a time: `open` sets it, `layer` draws it over the window.
//! Rows that can't act now are left out, not greyed (DESIGN.md).

use crate::app::App;
use rune::{El, Icon, Tx};
use rune_kit::{Kit, Menu, MenuEntry, MenuItem, Placement};
use std::rc::Rc;

/// A row: an item or a rule between groups.
pub enum Row {
    Item(Item),
    Separator,
}

/// What a row says and does: its id (handed to the menu's pick), label, icon, shortcut, check and
/// the rows of its submenu.
pub struct Item {
    id: String,
    label: String,
    icon: Option<&'static Icon>,
    shortcut: String,
    checked: Option<bool>,
    /// A colour's swatch in the icon's place (a highlight colour).
    swatch: Option<rune::Color>,
    /// It destroys something (Delete): drawn in the danger colour.
    danger: bool,
    /// A line under its label (an update's version).
    description: Option<String>,
    sub: Vec<Row>,
}

impl Item {
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Item { id: id.into(), label: label.into(), icon: None, shortcut: String::new(), checked: None, swatch: None, danger: false, description: None, sub: Vec::new() }
    }
    pub fn icon(mut self, i: &'static Icon) -> Self {
        self.icon = Some(i);
        self
    }
    /// Command `id`'s chord, as the menu bar writes it (the person's own, if changed).
    pub fn shortcut_of(mut self, id: &str) -> Self {
        self.shortcut = crate::keymap::label(id);
        self
    }
    pub fn swatch(mut self, c: rune::Color) -> Self {
        self.swatch = Some(c);
        self
    }
    pub fn checked(mut self, on: bool) -> Self {
        self.checked = Some(on);
        self
    }
    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }
    pub fn description(mut self, d: impl Into<String>) -> Self {
        self.description = Some(d.into());
        self
    }
    pub fn sub(mut self, rows: Vec<Row>) -> Self {
        self.sub = rows;
        self
    }
}

/// Rows built group by group: a rule only between groups that have rows.
#[derive(Default)]
pub struct Rows(Vec<Row>);

impl Rows {
    pub fn new() -> Self {
        Rows(Vec::new())
    }
    /// `it` in the current group.
    pub fn item(mut self, it: Item) -> Self {
        self.0.push(Row::Item(it));
        self
    }
    /// `it` when `shown`.
    pub fn item_if(self, shown: bool, it: Item) -> Self {
        if shown { self.item(it) } else { self }
    }
    /// The next group starts here (a rule, once it has a row after one before).
    pub fn group(mut self) -> Self {
        if matches!(self.0.last(), Some(Row::Item(_))) {
            self.0.push(Row::Separator);
        }
        self
    }
    pub fn done(mut self) -> Vec<Row> {
        while matches!(self.0.last(), Some(Row::Separator)) {
            self.0.pop();
        }
        self.0
    }
}

/// Where a menu opens: at a right-click's point, or under the element with this key (a button).
#[derive(Clone)]
pub enum At {
    Point(f32, f32),
    Under(String),
    /// Under the text selection's last line (reading mode's column), else under the element keyed
    /// so (the selection's last text) once the selection's gone.
    Selection(String),
    /// Beside the text a finger selected on the pages (the viewer keys it `BESIDE`): under it,
    /// or over it where there's no room under. Nothing is shut out round this one, so the
    /// selection's handles can be dragged and the pages scrolled with it open; a press on the
    /// pages closes it (viewer.rs), as a pick does.
    Beside,
}

/// What an `At::Beside` menu is anchored to, keyed as rune-kit keys a menu's trigger.
pub const BESIDE: &str = "own-menu-trigger";

/// Closes the menu beside a finger's selection, if that's the one open.
pub fn close_beside(s: &mut App) {
    if s.own_menu.as_ref().is_some_and(|o| matches!(o.at, At::Beside)) {
        s.own_menu = None;
    }
}

impl From<rune::PointerPress> for At {
    fn from(p: rune::PointerPress) -> Self {
        At::Point(p.x, p.y)
    }
}

/// An empty icon: a row without one, in a menu where others have one, keeps its label in line.
static BLANK: Icon = Icon { name: "blank", view: 16.0, body: "" };

/// Whether any of `rows` has an icon (then the others get `BLANK`).
fn inset(rows: &[Row]) -> bool {
    rows.iter().any(|r| matches!(r, Row::Item(it) if it.icon.is_some()))
}

/// What the picked item's id does.
type Pick = Rc<dyn Fn(&mut App, &str, &mut Tx)>;

/// The menu open: its name for screen readers, rows, place, the submenus open (each one's row,
/// from the top) and what a pick does.
pub struct Open {
    label: String,
    rows: Vec<Row>,
    pub at: At,
    sub: Vec<usize>,
    pick: Pick,
}

/// Opens `rows` at `at`, `pick` running with the picked item's id (the menu closed first).
pub fn open(s: &mut App, label: impl Into<String>, rows: Vec<Row>, at: impl Into<At>, pick: impl Fn(&mut App, &str, &mut Tx) + 'static) {
    if rows.is_empty() {
        return;
    }
    s.own_menu = Some(Open { label: label.into(), rows, at: at.into(), sub: Vec::new(), pick: Rc::new(pick) });
    s.mark_dirty();
}

/// The open menu with its submenu `id` shown (a row at its top level).
pub fn show_sub(s: &mut App, id: &str) {
    if let Some(o) = &mut s.own_menu
        && let Some(i) = o.rows.iter().position(|r| matches!(r, Row::Item(it) if it.id == id && !it.sub.is_empty()))
    {
        o.sub = vec![i];
    }
}

/// A window narrower than this can't hold a menu and its submenu side by side (a menu with
/// shortcuts is about 300 pt wide, and a squeezed submenu cuts its words to a letter): there a
/// submenu opens in its menu's place, as the phones' menus do, under a row back to its parent.
const IN_PLACE_BELOW: f32 = 600.0;

/// The open menu, over the window. `under`: the box an `At::Under` or `At::Selection` menu opens
/// beneath, from the layout (none yet: it opens next frame); `window_w`: the window's width;
/// `touch`: a finger is the pointer, so no keyboard to show shortcuts for.
pub fn layer(s: &App, k: &Kit, under: Option<[f32; 4]>, window_w: Option<f32>, touch: bool, layer: &mut Vec<El>) {
    let Some(o) = &s.own_menu else { return };
    let m = Menu::new("own-menu").label(o.label.clone()).open(true).min_width(200.0);
    let mut m = match &o.at {
        At::Point(x, y) => m.at(*x, *y).on_close(|s: &mut App| s.own_menu = None),
        At::Under(_) | At::Selection(_) => match under {
            Some([x, y, _, h]) => m.at(x, y + h + 4.0).on_close(|s: &mut App| s.own_menu = None),
            None => return,
        },
        // No `on_close`: that is what shuts the window out round a menu. Gone with its selection.
        At::Beside if crate::export::has_selection(s) => m.placement(Placement::BottomStart).gutter(4.0),
        At::Beside => return,
    };
    let keys = !touch;
    if window_w.is_some_and(|w| w < IN_PLACE_BELOW) {
        // The submenu open (`o.sub`, from the top) in the menu's place, under its parent's name.
        let (mut rows, mut parent) = (&o.rows, None);
        for &i in &o.sub {
            let Some(Row::Item(it)) = rows.get(i) else { break };
            if it.sub.is_empty() {
                break;
            }
            (rows, parent) = (&it.sub, Some(it));
        }
        if let Some(p) = parent {
            let back = rune::icon(&rune_theme_opencode::icons::CHEVRON_LEFT, k.text_size(14.0)).color(k.c.icon_base).mirror_in_rtl();
            m = m
                .item(MenuItem::new(p.label.clone()).key("own-menu-back").lead(back).on_select(|s: &mut App| {
                    if let Some(o) = &mut s.own_menu {
                        o.sub.pop();
                    }
                }))
                .separator();
        }
        let pad = inset(rows);
        for (i, row) in rows.iter().enumerate() {
            m = match row {
                Row::Separator => m.separator(),
                Row::Item(it) if it.sub.is_empty() => m.item(leaf(it, pad, keys, &o.pick)),
                Row::Item(it) => {
                    let path = [o.sub.as_slice(), &[i]].concat();
                    // Its chevron, with nothing beside it: picked, the submenu takes the menu's place.
                    m.item(base(it, pad, keys).submenu(Vec::new(), false).on_select(move |s: &mut App| {
                        if let Some(o) = &mut s.own_menu {
                            o.sub = path.clone();
                        }
                    }))
                }
            };
        }
        let _ = m.build(k, layer);
        return;
    }
    let pad = inset(&o.rows);
    for (i, row) in o.rows.iter().enumerate() {
        m = match row {
            Row::Separator => m.separator(),
            Row::Item(it) => m.item(item(it, pad, keys, vec![i], &o.sub, &o.pick)),
        };
    }
    let _ = m.build(k, layer);
}

/// Row `it` at `path` (its index in each menu from the top), `pad` when a row beside it has an
/// icon, `keys` to show its shortcut; `open` the submenus open.
fn item(it: &Item, pad: bool, keys: bool, path: Vec<usize>, open: &[usize], pick: &Pick) -> MenuItem {
    if it.sub.is_empty() {
        return leaf(it, pad, keys, pick);
    }
    let sub_pad = inset(&it.sub);
    let entries = it
        .sub
        .iter()
        .enumerate()
        .map(|(j, r)| match r {
            Row::Separator => MenuEntry::Separator,
            Row::Item(sub) => MenuEntry::item(item(sub, sub_pad, keys, [path.as_slice(), &[j]].concat(), open, pick)),
        })
        .collect();
    let shown = open.starts_with(&path);
    base(it, pad, keys).submenu(entries, shown).on_submenu(move |s: &mut App, on| {
        if let Some(o) = &mut s.own_menu {
            if on {
                o.sub = path.clone();
            } else if o.sub.starts_with(&path) {
                o.sub.truncate(path.len() - 1);
            }
        }
    })
}

/// A row's look: label, icon (or room for one, `pad`), shortcut (with `keys`) and check.
fn base(it: &Item, pad: bool, keys: bool) -> MenuItem {
    let mut m = MenuItem::new(it.label.clone()).key(format!("own-menu-{}", it.id));
    match (it.swatch, it.icon) {
        (Some(c), _) => m = m.lead(crate::edit::markup::swatch(c, 14.0, crate::chrome::kit(false))),
        (None, Some(i)) => m = m.icon(i),
        (None, None) if pad => m = m.icon(&BLANK),
        (None, None) => {}
    }
    if keys && !it.shortcut.is_empty() {
        m = m.shortcut(it.shortcut.clone());
    }
    if let Some(c) = it.checked {
        m = m.checked(c);
    }
    if let Some(d) = &it.description {
        m = m.description(d.clone());
    }
    m.danger(it.danger)
}

fn leaf(it: &Item, pad: bool, keys: bool, pick: &Pick) -> MenuItem {
    let (id, pick) = (it.id.clone(), pick.clone());
    base(it, pad, keys).on_select_tx(move |s: &mut App, tx: &mut Tx| {
        s.own_menu = None;
        pick(s, &id, tx);
    })
}
