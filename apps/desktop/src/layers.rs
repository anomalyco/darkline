//! The Layers sidebar panel: the document's optional content groups (`reader_core::layers`) as
//! the tree its `/Order` gives, each group's eye showing or hiding it at once (DESIGN.md: a
//! switch applies at once). A view state only, per tab: the rows and the folding are worked out
//! when the document or the folding changes, never while drawing, and the state shown is the
//! document's, read again whenever its layer generation moves (a link's or outline entry's
//! `SetOCGState`, a script, this panel).
//!
//! The tree is presentation only (ISO 32000-2 8.11.4.3): a group's eye turns that group alone on
//! or off, never the groups under it; its arrow only folds them.

use crate::app::App;
use crate::edit::Panel;
use crate::tab::Tab;
use reader_core::Document;
use reader_core::layers::{FlatLayerKind, FlatLayerRow, LayerId, LayerToggleResult};
use reader_i18n::t;
use rune::{Direction, El, Icon, Key, KeyEvent, TextStyle, Tx, col, el, icon, row, text};
use rune_kit::shell::{INDENT, ROW_HEIGHT, Sidebar};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit};
use rune_theme_opencode::icons as ic;
use std::collections::{HashMap, HashSet};

/// The sidebar switch's icon where its words don't fit: three sheets, one over the next.
pub static ICON: Icon = Icon {
    name: "layers",
    view: 16.0,
    body: r#"<path d="M8 2L14.5 5.25L8 8.5L1.5 5.25L8 2Z" fill="none" stroke="currentColor" stroke-linejoin="round"/><path d="M1.5 8L8 11.25L14.5 8M1.5 10.75L8 14L14.5 10.75" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Past this many rows (a CAD drawing's hundreds of layers), the top level starts folded so the
/// panel opens short enough to scan.
const FOLD_PAST: usize = 200;
/// Rows sit this far in from the sidebar's sides (rune-kit's `SidebarRow`).
const INSET: f32 = 8.0;

/// What one row shows, worked out once per document.
#[derive(Clone, Debug, Default)]
struct Look {
    name: String,
    locked: bool,
    radio: bool,
}

/// A tab's Layers panel: the document's rows, the folding, and the state last read.
#[derive(Default)]
pub struct State {
    /// The document the rows are of, once read.
    doc: Option<u64>,
    /// The layer generation `inactive` was read at.
    generation: u64,
    pub rows: Vec<FlatLayerRow>,
    looks: Vec<Look>,
    /// Rows with children whose children aren't listed.
    pub folded: HashSet<usize>,
    /// The rows listed, in order (indices into `rows`), after the folding.
    pub shown: Vec<u32>,
    /// Past each row's last descendant.
    end: Vec<u32>,
    /// The groups off, and whether that's the document's own default.
    inactive: HashSet<LayerId>,
    is_default: bool,
    /// Some row has children (every row leaves room for a disclosure arrow).
    nested: bool,
}

impl State {
    /// The rows of `doc`'s layers, folded as before when they're the same rows (a reload).
    fn rebuild(&mut self, doc: &Document) {
        let snap = doc.layer_snapshot();
        let rows = snap.as_ref().map(|s| s.flatten()).unwrap_or_default();
        self.doc = Some(doc.id());
        self.looks.clear();
        if let Some(snap) = &snap {
            let at: HashMap<LayerId, usize> = snap.catalog.groups.iter().enumerate().map(|(i, g)| (g.id, i)).collect();
            self.looks.extend(rows.iter().map(|r| match &r.kind {
                FlatLayerKind::Label(title) => Look { name: title.clone(), ..Look::default() },
                FlatLayerKind::Group(id) => match at.get(id).map(|&i| (i, &snap.catalog.groups[i])) {
                    Some((i, g)) => Look {
                        name: if g.name.trim().is_empty() { t::layer_unnamed(i as u64 + 1) } else { g.name.clone() },
                        locked: g.locked,
                        radio: !g.radio_groups.is_empty(),
                    },
                    None => Look { name: t::layer_unnamed(0), ..Look::default() },
                },
            }));
        }
        let same = rows == self.rows;
        self.set_rows(rows, !same);
        self.read(doc);
    }

    /// New rows, folded afresh when `fresh`: past `FOLD_PAST` rows the top level starts folded,
    /// otherwise everything is open.
    fn set_rows(&mut self, rows: Vec<FlatLayerRow>, fresh: bool) {
        // Rows come parents first, each followed by its descendants (`flatten_order`).
        self.end.clear();
        self.end.resize(rows.len(), rows.len() as u32);
        let mut open: Vec<usize> = Vec::new();
        for (i, r) in rows.iter().enumerate() {
            while let Some(&p) = open.last() {
                if rows[p].depth < r.depth {
                    break;
                }
                self.end[p] = i as u32;
                open.pop();
            }
            open.push(i);
        }
        if fresh {
            self.folded.clear();
            if rows.len() > FOLD_PAST {
                self.folded.extend(rows.iter().enumerate().filter(|(_, r)| r.depth == 0 && r.has_children).map(|(i, _)| i));
            }
        }
        self.nested = rows.iter().any(|r| r.has_children);
        self.rows = rows;
        self.refresh();
    }

    /// The rows listed, by the folding.
    fn refresh(&mut self) {
        self.shown.clear();
        let n = self.rows.len().min(self.end.len());
        let mut i = 0;
        while i < n {
            self.shown.push(i as u32);
            i = if self.folded.contains(&i) { self.end[i] as usize } else { i + 1 };
        }
    }

    /// The groups off now.
    fn read(&mut self, doc: &Document) {
        match doc.layer_snapshot() {
            Some(snap) => {
                self.generation = snap.generation;
                self.inactive = snap.inactive;
                self.is_default = snap.is_default;
            }
            None => {
                self.generation = doc.layer_generation();
                self.inactive.clear();
                self.is_default = true;
            }
        }
    }

    fn current(&self, doc: &Document) -> bool {
        self.doc == Some(doc.id())
    }

    fn visible(&self, id: LayerId) -> bool {
        !self.inactive.contains(&id)
    }

    fn open(&self, r: usize) -> bool {
        !self.folded.contains(&r)
    }

    /// Fold or unfold row `r`; `all` does the same to every row below it.
    fn set(&mut self, r: usize, open: bool, all: bool) {
        if !self.rows.get(r).is_some_and(|row| row.has_children) {
            return;
        }
        let z = if all { self.end[r] as usize } else { r + 1 };
        for i in r..z {
            if open {
                self.folded.remove(&i);
            } else if self.rows[i].has_children {
                self.folded.insert(i);
            }
        }
        self.refresh();
    }
}

// ---- Keeping it current ----

/// The tab's panel caught up with its document: rows for a document just opened or reloaded, the
/// state after a change. True when what it shows changed.
fn catch_up(tab: &mut Tab) -> bool {
    let Some(doc) = tab.doc.clone() else { return false };
    let st = &mut tab.layers_ui;
    if !st.current(&doc) {
        st.rebuild(&doc);
        return true;
    }
    if st.generation != doc.layer_generation() {
        st.read(&doc);
        return true;
    }
    false
}

/// Document `doc`'s layers changed (`tiles::layers_changed`): every tab showing it reads the new
/// state, so the panel shows it on the next frame.
pub fn changed(s: &mut App, doc: u64) {
    for tab in s.tabs.iter_mut().filter(|t| t.doc.as_ref().is_some_and(|d| d.id() == doc)) {
        catch_up(tab);
    }
}

/// Each frame: the active tab's panel caught up, and the sidebar panel resolved for the active
/// document (falling back to Pages when the preferred panel is unavailable without overwriting
/// the saved preference).
pub fn poll(s: &mut App) -> bool {
    let mut changed = crate::edit::sync_panel(s);
    if changed {
        crate::tiles::sync(s);
    }
    if let Some(tab) = s.tab_mut() {
        changed |= catch_up(tab);
    }
    changed
}

/// The active document has layers to show (the switch lists Layers, its command runs).
pub fn available(s: &App) -> bool {
    s.tab().and_then(|t| t.doc.as_ref()).is_some_and(|d| d.has_layers())
}

/// The sidebar shows the Layers panel.
pub fn shows(s: &App) -> bool {
    s.edit.panel == Panel::Layers && available(s)
}

/// View ▸ Sidebar ▸ Layers: the sidebar, showing the layers.
pub fn show(s: &mut App) {
    if available(s) {
        crate::edit::show_panel(s, Panel::Layers);
    }
}

// ---- What the rows do ----

/// Turn row `r`'s group on or off, now. A radio-button group's others go off as it comes on
/// (`LayerRuntime::set_visible`); a locked group doesn't move.
pub fn toggle(s: &mut App, r: usize) {
    let Some(tab) = s.tab() else { return };
    let Some(doc) = tab.doc.clone() else { return };
    let st = &tab.layers_ui;
    if !st.current(&doc) {
        return;
    }
    let Some(FlatLayerKind::Group(id)) = st.rows.get(r).map(|r| &r.kind) else { return };
    let (id, visible) = (*id, st.visible(*id));
    if let LayerToggleResult::Changed { .. } = doc.set_layer_visible(id, !visible) {
        crate::tiles::layers_changed(s, doc.id());
    }
}

/// Fold or unfold row `r`; `all` (Option held) does the same to every row below it.
pub fn fold(s: &mut App, r: usize, all: bool) {
    let Some(tab) = s.tab_mut() else { return };
    let open = !tab.layers_ui.open(r);
    tab.layers_ui.set(r, open, all);
    s.mark_dirty();
}

fn set_fold(s: &mut App, r: usize, open: bool, all: bool) {
    let Some(tab) = s.tab_mut() else { return };
    tab.layers_ui.set(r, open, all);
    s.mark_dirty();
}

/// Reset layers: every group back as the document has it.
pub fn reset(s: &mut App) {
    let Some(doc) = s.tab().and_then(|t| t.doc.clone()) else { return };
    if doc.reset_layers() {
        crate::tiles::layers_changed(s, doc.id());
    }
}

// ---- The panel ----

/// The panel under the sidebar's switch: Reset layers while the state isn't the document's own,
/// then the rows, only those near the view built.
pub fn panel(s: &App, k: &Kit, dark: bool) -> El {
    let c = &k.c;
    let Some(tab) = s.tab() else { return el() };
    let st = &tab.layers_ui;
    let current = tab.doc.as_ref().is_some_and(|d| st.current(d));
    let count = if current { st.shown.len() } else { 0 };
    let mut list = Sidebar::new().label(t::layers()).virtual_rows(
        count,
        |_: &App, i| format!("l{i}").into(),
        move |s: &App, i| {
            let Some(tab) = s.tab() else { return el() };
            layer_row(&tab.layers_ui, i, crate::chrome::kit(dark)).key(format!("l{i}"))
        },
    );
    // The header keeps its height whether Reset shows or not, so the rows stay put under the
    // pointer as the first eye turns the state from the document's own.
    let reset = (current && !st.is_default).then(|| {
        Button::new(t::layers_reset())
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .help(t::layers_reset_help())
            .on_press(reset)
            .build(k)
            .key("layers-reset")
    });
    list = list.header(row().key("layers-tools").w_full().h(k.text_size(ROW_HEIGHT)).center_y().justify_end().children(reset));
    if current && !st.rows.iter().any(|r| matches!(r.kind, FlatLayerKind::Group(_))) {
        list = list.header(text(t::layers_empty()).font(k.ty.small).color(c.text_muted).wrap().w_full().key("layers-empty"));
    }
    col().key("layers").w_full().grow(1.0).min_h(0.0).child(list.build(k))
}

/// Listed row `i`: its arrow (room for one where any row has children), its name, and its eye,
/// or its lock where the document keeps the group as it is.
fn layer_row(st: &State, i: usize, k: &Kit) -> El {
    let c = &k.c;
    let Some(r) = st.shown.get(i).map(|&r| r as usize) else { return el() };
    let (Some(item), Some(look)) = (st.rows.get(r), st.looks.get(r)) else { return el() };
    let name = look.name.clone();
    let mut e = row()
        .label(name.clone())
        .w_full()
        .h(k.text_size(ROW_HEIGHT))
        .pl(INSET + item.depth.min(16) as f32 * INDENT)
        .pr(INSET / 2.0)
        .gap(6.0)
        .center_y()
        .radius(k.radius.md)
        .focusable(true);
    e = k.interactive(e);
    if st.nested {
        e = e.child(disclosure(st, r, &name, k));
    }
    if item.has_children {
        e = e.expanded(st.open(r)).on_key(move |s: &mut App, ev: &KeyEvent, _: &mut Tx| {
            // Toward the reading direction unfolds, back folds; Option does every row below.
            let rtl = crate::i18n::direction() == Direction::Rtl;
            let open = match ev.key {
                Key::Right => !rtl,
                Key::Left => rtl,
                _ => return false,
            };
            set_fold(s, r, open, ev.mods.alt);
            true
        });
    }
    match item.kind {
        FlatLayerKind::Label(_) => {
            // A heading from `/Order`: nothing to show or hide; a press folds what's under it.
            let font = TextStyle { weight: 500.0, ..k.ty.ui };
            e = e.child(text(name).key("label").dir(Direction::Auto).font(font).color(c.text_muted).truncate().grow(1.0).shrink().a11y_hidden());
            if item.has_children {
                e = e.on_press(move |s: &mut App, tx: &mut Tx| fold(s, r, tx.mods().alt));
            }
            e.role("listitem")
        }
        FlatLayerKind::Group(id) => {
            let visible = st.visible(id);
            // Full ink while shown, faint while hidden, a locked group's too: the name says its
            // state, never a disabled look.
            let ink = if visible { c.text_base } else { c.text_faint };
            e = e.child(text(name.clone()).key("label").dir(Direction::Auto).font(k.ty.ui).color(ink).truncate().grow(1.0).shrink().a11y_hidden());
            let side = k.text_size(20.0);
            if look.locked {
                let lock = row()
                    .key("layer-lock")
                    .size(side, side)
                    .center()
                    .help(t::layer_locked_help(&name))
                    .label(t::layer_locked())
                    .child(icon(&ic::LOCK, 16.0).color(c.icon_muted));
                return e.child(lock).role("checkbox").checked(visible).description(t::layer_locked());
            }
            let words = if visible { t::layer_hide(&name) } else { t::layer_show(&name) };
            let eye = IconButton::new(if visible { &ic::OUTLINE_EYE } else { &ic::OUTLINE_EYE_SLASH })
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label(words.clone());
            let eye = if look.radio { eye.help(format!("{words}\n{}", t::layer_radio_help())) } else { eye.help(words) };
            // The row takes the keyboard; the eye is its pointer's target.
            let mut eye = eye.on_press(move |s: &mut App| toggle(s, r)).build(k).key("layer-eye").focusable(false);
            if look.radio {
                // One of a set shown one at a time: a capsule round its eye, in the theme's
                // accent while it's the one shown.
                eye = eye.radius(side / 2.0).border(1.0, if visible { c.bg_accent } else { c.border_base });
            }
            let e = e.child(eye).on_press(move |s: &mut App| toggle(s, r)).role("checkbox").checked(visible);
            if look.radio { e.description(t::layer_radio_help()) } else { e }
        }
    }
}

/// A row's disclosure arrow (room for one on rows without children): a click folds or unfolds
/// it, Option-click everything below it too.
fn disclosure(st: &State, r: usize, name: &str, k: &Kit) -> El {
    if !st.rows.get(r).is_some_and(|row| row.has_children) {
        return el().size(16.0, 16.0);
    }
    let open = st.open(r);
    // The outline's chevrons: pointing along the reading direction when folded.
    let glyph = if open { &ic::CHEVRON_DOWN } else { &ic::CHEVRON_RIGHT };
    let words = if open { t::layer_collapse(name) } else { t::layer_expand(name) };
    row()
        .key("disclosure")
        .size(16.0, 16.0)
        .center()
        .role("button")
        .label(words.clone())
        .help(words)
        .expanded(open)
        .focusable(false)
        .child(icon(glyph, 16.0).color(k.c.icon_muted).mirror_in_rtl())
        .on_press(move |s: &mut App, tx: &mut Tx| fold(s, r, tx.mods().alt))
}
