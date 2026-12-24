//! Tool chest: named sets of ready-made tools holding the properties a markup takes when placed,
//! or a normalized shape to copy exactly. The sidebar panel (Panel::ToolChest), its dialogs and
//! its placing mode.

use super::markup;
use crate::app::App;
use crate::own_menu::{At, Item, Rows};
use reader_core::measure::MeasureKind;
use reader_i18n::t;
use reader_ops::edit::annots;
use reader_ops::edit::tool_chest::{
    ChestKind, ChestMode, ChestTool, ToolChest, ToolSet, export_set_json, import_set_json,
    markup_from_tool, starter_chest, tool_from_markup,
};
use reader_ops::edit::{Op, OpResult};
use rune::time::Instant;
use rune::{Color, Cursor, El, FileDialogOptions, Icon, ScrollSpec, TextEdit, Tx, col, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Dialog, IconButton, IconButtonVariant, Kit, ScrollBar, TextInput};
use rune_theme_opencode::icons as ic;
use std::time::Duration;

/// The sidebar tab's icon: a crisp 16 pt toolbox with a grid lid.
pub const ICON: rune::Icon = Icon {
    name: "tool-chest",
    view: 16.0,
    body: r#"<rect x="2.5" y="4.5" width="11" height="8.5" rx="1.5" fill="none" stroke="currentColor"/><path d="M6 4.5V3.5C6 2.94772 6.44772 2.5 7 2.5H9C9.55228 2.5 10 2.94772 10 3.5V4.5" fill="none" stroke="currentColor" stroke-linecap="round"/><path d="M2.5 7.5H13.5" fill="none" stroke="currentColor"/><path d="M7 7.5V9.5H9V7.5" fill="none" stroke="currentColor" stroke-linejoin="round"/>"#,
};

/// How long a saved, imported or exported hint stays in the foot pill.
const HINT_SHOW: Duration = Duration::from_millis(2500);

/// A tile's exact size and the gap between two, in points: 118 + 8 + 118 = 244, the sidebar's
/// inner width (260 - 8 - 8).
const TILE_W: f32 = 118.0;
const TILE_H: f32 = 52.0;
const TILE_GAP: f32 = 8.0;

const CONFIG_KEY: &str = "tool-chest";

static RULER: Icon = Icon {
    name: "chest-measure-length",
    view: 16.0,
    body: r#"<path d="M2.5 10.5L10.5 2.5L13.5 5.5L5.5 13.5Z" fill="none" stroke="currentColor" stroke-linejoin="round"/><path d="M5.5 7.5L7 9M7.5 5.5L9 7M4.5 9.5L5.5 10.5" fill="none" stroke="currentColor" stroke-linecap="round"/>"#,
};
static PERIMETER: Icon = Icon {
    name: "chest-measure-perimeter",
    view: 16.0,
    body: r#"<path d="M3 4H13V12H3Z" fill="none" stroke="currentColor" stroke-linejoin="round" stroke-dasharray="2 1.5"/>"#,
};
static AREA: Icon = Icon {
    name: "chest-measure-area",
    view: 16.0,
    body: r#"<rect x="2.5" y="3.5" width="11" height="9" rx="0.5" fill="none" stroke="currentColor"/><path d="M5 8H11M8 5.5V10.5" fill="none" stroke="currentColor" stroke-linecap="round"/>"#,
};
static COUNT: Icon = Icon {
    name: "chest-measure-count",
    view: 16.0,
    body: r#"<path d="M6 2.5V13.5M10 2.5V13.5M3 5.5H13M3 10.5H13" fill="none" stroke="currentColor" stroke-linecap="round"/>"#,
};
static RECT_ICON: Icon = Icon {
    name: "chest-rect",
    view: 16.0,
    body: r#"<rect x="2.5" y="3.5" width="11" height="9" rx="0.5" fill="none" stroke="currentColor"/>"#,
};
static ELLIPSE_ICON: Icon = Icon {
    name: "chest-ellipse",
    view: 16.0,
    body: r#"<ellipse cx="8" cy="8" rx="5.5" ry="4.5" fill="none" stroke="currentColor"/>"#,
};
static LINE_ICON: Icon = Icon {
    name: "chest-line",
    view: 16.0,
    body: r#"<path d="M3.5 12.5L12.5 3.5" fill="none" stroke="currentColor" stroke-linecap="round"/>"#,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DialogKind {
    NewSet,
    RenameSet(String),
    RenameTool(String, String),
}

#[derive(Default)]
pub struct State {
    pub enabled: bool,
    chest: Option<ToolChest>,
    pub active_tool: Option<(String, String)>,
    pub placing: Option<ChestTool>,
    pub dialog: Option<DialogKind>,
    pub input: TextEdit,
    pub hint: Option<(String, Instant)>,
    pub error: Option<String>,
}

// ---- Lifetime ----

pub fn load(s: &mut App) {
    s.edit.tc.enabled = crate::config::switch(CONFIG_KEY).unwrap_or(false);
    let raw = crate::store::tool_chest_read(s.dirs.as_ref());
    s.edit.tc.chest = Some(ToolChest::load_or_default(raw.as_deref()));
}

pub fn enabled(s: &App) -> bool {
    s.edit.tc.enabled
}

pub fn toggle(s: &mut App) {
    let on = !s.edit.tc.enabled;
    s.edit.tc.enabled = on;
    crate::config::set(CONFIG_KEY, on.then_some(true));
    if on {
        ensure(s);
        super::show_panel(s, super::Panel::ToolChest);
    } else {
        s.edit.tc.placing = None;
        s.edit.tc.dialog = None;
        if s.edit.panel == super::Panel::ToolChest {
            super::show_panel(s, super::Panel::Pages);
        }
    }
    s.mark_dirty();
}

pub fn shows(s: &App) -> bool {
    s.edit.tc.enabled && s.edit.panel == super::Panel::ToolChest
}

pub fn placing(s: &App) -> bool {
    s.edit.tc.placing.is_some()
}

pub fn cancel_placing(s: &mut App) {
    if s.edit.tc.placing.take().is_some() {
        s.mark_dirty();
    }
}

pub fn dialog_open(s: &App) -> bool {
    s.edit.tc.dialog.is_some()
}

fn ensure(s: &mut App) {
    if s.edit.tc.chest.is_none() {
        let raw = crate::store::tool_chest_read(s.dirs.as_ref());
        s.edit.tc.chest = Some(ToolChest::load_or_default(raw.as_deref()));
    }
}

fn save_chest(s: &mut App) {
    let encoded = s.edit.tc.chest.as_ref().map(ToolChest::to_json);
    match encoded {
        Some(Ok(json)) => crate::store::tool_chest_save(s.dirs.as_ref(), &json),
        Some(Err(e)) => s.edit.tc.error = Some(e),
        None => {}
    }
}

fn mutate_chest<R>(s: &mut App, f: impl FnOnce(&mut ToolChest) -> R) -> Option<R> {
    ensure(s);
    let out = s.edit.tc.chest.as_mut().map(f);
    save_chest(s);
    out
}

/// The chest as it stands, loaded if it hadn't been yet.
pub fn chest_snapshot(s: &mut App) -> ToolChest {
    ensure(s);
    s.edit.tc.chest.clone().unwrap_or_else(starter_chest)
}

// ---- The sidebar ----

fn kind_icon(kind: &ChestKind) -> &'static Icon {
    match kind {
        ChestKind::MeasureLength => &RULER,
        ChestKind::MeasurePerimeter => &PERIMETER,
        ChestKind::MeasureArea => &AREA,
        ChestKind::MeasureCount => &COUNT,
        ChestKind::Highlight => &markup::HIGHLIGHT,
        ChestKind::Underline => &markup::UNDERLINE,
        ChestKind::StrikeOut => &markup::STRIKE,
        ChestKind::Note => &ic::COMMENT,
        ChestKind::TextBox => &ic::OUTLINE_TEXT,
        ChestKind::Ink => &markup::INK,
        ChestKind::Rect => &RECT_ICON,
        ChestKind::Ellipse => &ELLIPSE_ICON,
        ChestKind::Arrow => &ic::ARROW_UP_RIGHT,
        ChestKind::Line => &LINE_ICON,
        ChestKind::Stamp => &super::stamping::ICON,
    }
}

fn measure_kind(kind: &ChestKind) -> Option<MeasureKind> {
    match kind {
        ChestKind::MeasureLength => Some(MeasureKind::Length),
        ChestKind::MeasurePerimeter => Some(MeasureKind::Perimeter),
        ChestKind::MeasureArea => Some(MeasureKind::Area),
        ChestKind::MeasureCount => Some(MeasureKind::Count),
        _ => None,
    }
}

fn default_tool_name(kind: &ChestKind) -> String {
    match kind {
        ChestKind::MeasureLength => t::measure_length().to_string(),
        ChestKind::MeasurePerimeter => t::measure_perimeter().to_string(),
        ChestKind::MeasureArea => t::measure_area().to_string(),
        ChestKind::MeasureCount => t::measure_count().to_string(),
        ChestKind::Highlight => t::markup_highlight().to_string(),
        ChestKind::Underline => t::markup_underline().to_string(),
        ChestKind::StrikeOut => t::markup_strike_through().to_string(),
        ChestKind::Note => t::markup_note().to_string(),
        ChestKind::TextBox => t::markup_text_box().to_string(),
        ChestKind::Ink => t::pen().to_string(),
        ChestKind::Rect => t::markup_rectangle().to_string(),
        ChestKind::Ellipse => t::markup_ellipse().to_string(),
        ChestKind::Arrow => t::markup_arrow().to_string(),
        ChestKind::Line => t::markup_line().to_string(),
        ChestKind::Stamp => t::markup_text_box().to_string(),
    }
}

fn color_from_rgb(rgb: [f64; 3]) -> Color {
    let [r, g, b] = rgb.map(|v| rune::color::srgb_decode(v as f32));
    Color { r, g, b, a: 1.0 }
}

/// A tile icon's colour: in light mode a bright palette colour (yellow) is darkened to warm
/// amber so it reads on the light card (about 4:1), without altering the stored tool colour.
fn tile_tint(rgb: [f64; 3], dark: bool) -> Color {
    let [r, g, b] = rgb;
    let adjusted = if !dark && 0.299 * r + 0.587 * g + 0.114 * b > 0.62 {
        [r * 0.65, g * 0.56, b * 0.25]
    } else {
        rgb
    };
    color_from_rgb(adjusted)
}

fn color_distance(c: Color, rgb: [f64; 3]) -> f64 {
    let dr = f64::from(c.r) - rgb[0];
    let dg = f64::from(c.g) - rgb[1];
    let db = f64::from(c.b) - rgb[2];
    dr * dr + dg * dg + db * db
}

fn nearest_color_index(rgb: [f64; 3]) -> usize {
    (0..markup::COLORS.len())
        .min_by(|&a, &b| color_distance(markup::color(a, false), rgb).total_cmp(&color_distance(markup::color(b, false), rgb)))
        .unwrap_or(0)
}

fn tool_color_index(tool: &ChestTool) -> usize {
    tool.color_index.unwrap_or_else(|| nearest_color_index(tool.color)) % markup::COLORS.len()
}

fn nearest_fill_index(rgb: [f64; 3]) -> usize {
    (0..markup::FILLS)
        .min_by(|&a, &b| color_distance(markup::fill(a), rgb).total_cmp(&color_distance(markup::fill(b), rgb)))
        .unwrap_or(0)
}

fn nearest_size(size: f64) -> f64 {
    markup::SIZES.iter().copied().min_by(|a, b| (a - size).abs().total_cmp(&(b - size).abs())).unwrap_or(size)
}

pub fn panel(s: &App, k: &Kit) -> El {
    let fallback;
    let chest = match &s.edit.tc.chest {
        Some(chest) => chest,
        None => {
            let raw = crate::store::tool_chest_read(s.dirs.as_ref());
            fallback = ToolChest::load_or_default(raw.as_deref());
            &fallback
        }
    };
    let c = &k.c;
    let more_open = crate::own_menu::open_under(s, "chest-more");
    let more = IconButton::new(&ic::OUTLINE_DOTS)
        .variant(IconButtonVariant::GhostMuted)
        .help(t::chest_more())
        .expanded(more_open)
        .on_press(open_more_menu)
        .build(k)
        .key("chest-more")
        .preserve_focus_on_press(true);
    let head = row()
        .key("chest-head")
        .w_full()
        .h(40.0)
        .pl(10.0)
        .pr(4.0)
        .gap(4.0)
        .center_y()
        .child(text(t::chest_title()).font(k.ty.ui_medium).color(c.text_base).grow(1.0).truncate().min_w(0.0))
        .child(IconButton::new(&ic::PLUS).variant(IconButtonVariant::GhostMuted).help(t::chest_new_set()).on_press(new_set).build(k).key("chest-new-set"))
        .child(more);
    let mut root = col().key("tool-chest").role("complementary").label(t::chest_title()).w_full().grow(1.0).min_h(0.0).child(head);
    if super::markup::picked_annot(s).is_some() {
        let save = Button::new(t::chest_save_selection())
            .variant(ButtonVariant::Outline)
            .on_press(save_picked)
            .build(k)
            .key("chest-save-sel")
            .w_full();
        root = root.child(row().key("chest-save-row").w_full().px(8.0).pb(6.0).child(save));
    }
    if chest.sets.is_empty() {
        let empty = col()
            .key("chest-empty")
            .w_full()
            .grow(1.0)
            .center()
            .gap(10.0)
            .px(16.0)
            .child(text(t::chest_empty_hint()).font(k.ty.ui).color(c.text_muted).wrap().align(rune::Align::Center));
        return root.child(empty);
    }
    let mut list = col()
        .key("chest-list")
        .role("list")
        .label(t::chest_title())
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(8.0)
        .pb(8.0)
        .gap(10.0)
        .scroll(ScrollSpec::default());
    for (i, set) in chest.sets.iter().enumerate() {
        list = list.child(set_section(s, k, i, set));
    }
    root.child(list.scroll_bar(k))
}

fn set_section(s: &App, k: &Kit, set_idx: usize, set: &ToolSet) -> El {
    let c = &k.c;
    let chevron = if set.collapsed { &ic::CHEVRON_RIGHT } else { &ic::CHEVRON_DOWN };
    let set_id_head = set.id.clone();
    let head_main = row()
        .key(format!("chest-set-{set_idx}-head"))
        .grow(1.0)
        .min_w(0.0)
        .min_h(28.0)
        .gap(4.0)
        .center_y()
        .role("button")
        .label(set.name.clone())
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut App| toggle_set(s, &set_id_head))
        .child(icon(chevron, 16.0).color(c.icon_muted).mirror_in_rtl())
        .child(text(set.name.clone()).font(k.ty.small_medium).color(c.text_base).truncate().shrink().min_w(0.0).grow(1.0))
        .child(text(t::chest_set_count(set.tools.len() as u64)).font(k.ty.small.features(crate::chrome::TNUM)).color(c.text_faint).shrink());
    let more_key = format!("chest-set-{set_idx}-more");
    let more_id = set.id.clone();
    let more_key_c = more_key.clone();
    let more = IconButton::new(&ic::OUTLINE_DOTS)
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .help(t::chest_more())
        .expanded(crate::own_menu::open_under(s, &more_key))
        .on_press(move |s: &mut App| open_set_menu(s, &more_id, &more_key_c))
        .build(k)
        .key(more_key)
        .preserve_focus_on_press(true);
    let header = row().key(format!("chest-set-{set_idx}-row")).w_full().min_w(0.0).gap(2.0).center_y().child(head_main).child(more);
    let mut section = col().key(format!("chest-set-{set_idx}")).w_full().gap(8.0).child(header);
    if !set.collapsed {
        let body = if set.tools.is_empty() {
            col()
                .key(format!("chest-set-{set_idx}-empty"))
                .w_full()
                .px(8.0)
                .pb(4.0)
                .child(text(t::chest_empty_set()).font(k.ty.small).color(c.text_faint))
        } else {
            let mut grid = col().key(format!("chest-set-{set_idx}-tools")).w_full().gap(TILE_GAP);
            let mut i = 0;
            while i < set.tools.len() {
                let end = (i + 2).min(set.tools.len());
                let mut line = row().w_full().gap(TILE_GAP);
                for j in i..end {
                    line = line.child(tile(s, k, set_idx, j, &set.id, &set.tools[j]));
                }
                grid = grid.child(line);
                i = end;
            }
            grid
        };
        section = section.child(body);
    }
    section
}

fn tile(s: &App, k: &Kit, set_idx: usize, tool_idx: usize, set_id: &str, tool: &ChestTool) -> El {
    let c = &k.c;
    let active = s.edit.tc.active_tool.as_ref().is_some_and(|(sid, tid)| sid == set_id && tid == &tool.id);
    let fill = if active { c.pressed } else { c.layer_01 };
    let border = if active { c.border_focus } else { c.border_base };
    let border_w = if active { 1.5 } else { 1.0 };
    let tint = tile_tint(tool.color, k.c.bg_base.r < 0.5);
    let (mode_icon, mode_label) = match tool.mode {
        ChestMode::Properties => (&ic::SLIDERS, t::chest_mode_properties()),
        ChestMode::Drawing => (&ic::COPY, t::chest_mode_drawing()),
    };
    let mode = row()
        .key(format!("chest-tile-{set_idx}-{tool_idx}-mode"))
        .size(12.0, 12.0)
        .center()
        .help(mode_label)
        .label(mode_label)
        .child(icon(mode_icon, 12.0).color(c.text_faint));
    let top = row()
        .w_full()
        .gap(4.0)
        .center_y()
        .child(icon(kind_icon(&tool.kind), 16.0).color(tint))
        .child(el().grow(1.0))
        .child(mode);
    let name = tool.name.clone();
    let bottom = row()
        .w_full()
        .min_w(0.0)
        .help(name.clone())
        .child(text(name).font(k.ty.small).color(c.text_base).truncate().shrink().min_w(0.0));
    let set_id_press = set_id.to_string();
    let tool_press = tool.clone();
    let set_id_menu = set_id.to_string();
    let tool_menu = tool.clone();
    col()
        .key(format!("chest-tile-{set_idx}-{tool_idx}"))
        .w(TILE_W)
        .h(TILE_H)
        .px(8.0)
        .py(6.0)
        .gap(4.0)
        .radius(k.radius.md)
        .fill(fill)
        .border(border_w, border)
        .role("button")
        .label(tool.name.clone())
        .focusable(true)
        .focus_ring(2.0, 1.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(move |s: &mut App| activate_tool(s, &set_id_press, tool_press.clone()))
        .on_secondary_press_local(move |s: &mut App, p: rune::PointerEvent, _tx: &mut Tx| {
            open_tool_menu(s, &set_id_menu, tool_menu.clone(), At::Point(p.window_x, p.window_y));
        })
        .child(top)
        .child(bottom)
}

// ---- Acting ----

fn open_dialog(s: &mut App, kind: DialogKind, text: &str) {
    s.edit.tc.input = TextEdit::new(text);
    s.edit.tc.dialog = Some(kind);
    s.edit.tc.error = None;
    s.mark_dirty();
}

fn close_dialog(s: &mut App) {
    s.edit.tc.dialog = None;
    s.edit.tc.input = TextEdit::default();
    s.edit.tc.error = None;
    s.mark_dirty();
}

fn new_set(s: &mut App) {
    open_dialog(s, DialogKind::NewSet, "");
}

fn confirm_dialog(s: &mut App) {
    let Some(kind) = s.edit.tc.dialog.clone() else { return };
    let typed = s.edit.tc.input.text.trim().to_string();
    match kind {
        DialogKind::NewSet => {
            let name = if typed.is_empty() { t::chest_new_set_default().to_string() } else { typed };
            mutate_chest(s, |chest| {
                chest.add_set(name);
            });
        }
        DialogKind::RenameSet(set_id) => {
            if !typed.is_empty() {
                mutate_chest(s, |chest| {
                    chest.rename_set(&set_id, typed);
                });
            }
        }
        DialogKind::RenameTool(set_id, tool_id) => {
            if !typed.is_empty() {
                mutate_chest(s, |chest| {
                    chest.rename_tool(&set_id, &tool_id, typed);
                });
            }
        }
    }
    close_dialog(s);
}

pub fn dialog(s: &App, k: &Kit, layer: &mut Vec<El>) {
    let Some(kind) = &s.edit.tc.dialog else { return };
    let (title, field_label, placeholder, ok_label) = match kind {
        DialogKind::NewSet => (t::chest_new_set_title(), t::chest_new_set_placeholder(), t::chest_new_set_placeholder(), t::chest_new_set_create()),
        DialogKind::RenameSet(_) => (t::chest_rename_set(), t::chest_rename_set(), t::chest_rename_set(), t::chest_rename_save()),
        DialogKind::RenameTool(_, _) => (t::chest_rename_title(), t::chest_rename_title(), t::chest_rename_title(), t::chest_rename_save()),
    };
    let input = TextInput::new(&s.edit.tc.input)
        .label(field_label)
        .placeholder(placeholder)
        .width(None)
        .autofocus()
        .on_edit(|s: &mut App| &mut s.edit.tc.input)
        .on_submit(|s: &mut App, _tx: &mut Tx| confirm_dialog(s))
        .build(k)
        .key("chest-input");
    let body = col().w_full().px(16.0).py(16.0).child(input);
    let foot = row()
        .w_full()
        .padding(16.0)
        .gap(8.0)
        .center_y()
        .child(el().grow(1.0))
        .child(Button::new(t::cancel()).variant(ButtonVariant::Ghost).on_press(close_dialog).build(k).key("chest-dialog-cancel"))
        .child(Button::new(ok_label).variant(ButtonVariant::Submit).shortcut("↩").on_press(confirm_dialog).build(k).key("chest-dialog-ok").default_button());
    Dialog::new("chest-dialog", title)
        .close_button(false)
        .width(360.0)
        .fit()
        .open(true)
        .on_close(close_dialog)
        .child(body)
        .child(foot)
        .build(k, layer);
}

fn toggle_set(s: &mut App, set_id: &str) {
    mutate_chest(s, |chest| {
        chest.toggle_set(set_id);
    });
    s.mark_dirty();
}

fn activate_tool(s: &mut App, set_id: &str, tool: ChestTool) {
    s.edit.tc.active_tool = Some((set_id.to_string(), tool.id.clone()));
    s.edit.tc.hint = None;
    s.edit.tc.error = None;
    s.edit.tc.placing = None;
    match tool.mode {
        ChestMode::Properties => apply_properties(s, &tool),
        ChestMode::Drawing => {
            markup::set_tool(s, markup::Tool::Select);
            super::measure::close(s);
            s.edit.tc.placing = Some(tool);
        }
    }
    s.mark_dirty();
}

fn apply_properties(s: &mut App, tool: &ChestTool) {
    if let Some(kind) = measure_kind(&tool.kind) {
        super::measure::apply_tool_preset(
            s,
            kind,
            Some(tool_color_index(tool)),
            tool.subject.clone(),
            tool.label.clone(),
            tool.depth,
        );
        s.edit.ms.unit = tool.unit.unwrap_or_default();
        return;
    }
    let target = match tool.kind {
        ChestKind::Highlight => markup::Tool::Highlight,
        ChestKind::Underline => markup::Tool::Underline,
        ChestKind::StrikeOut => markup::Tool::StrikeOut,
        ChestKind::Note => markup::Tool::Note,
        ChestKind::TextBox | ChestKind::Stamp => markup::Tool::TextBox,
        ChestKind::Ink => markup::Tool::Ink,
        ChestKind::Rect => markup::Tool::Rect,
        ChestKind::Ellipse => markup::Tool::Ellipse,
        ChestKind::Arrow => markup::Tool::Arrow,
        ChestKind::Line => markup::Tool::Line,
        ChestKind::MeasureLength | ChestKind::MeasurePerimeter | ChestKind::MeasureArea | ChestKind::MeasureCount => markup::Tool::Select,
    };
    markup::set_tool(s, target);
    let ci = tool_color_index(tool);
    let uses_ink = matches!(tool.kind, ChestKind::TextBox | ChestKind::Stamp | ChestKind::Ink | ChestKind::Rect | ChestKind::Ellipse | ChestKind::Arrow | ChestKind::Line);
    if uses_ink {
        s.edit.mk.ink = ci;
    } else {
        s.edit.mk.color = ci;
    }
    s.edit.mk.width = tool.width;
    if matches!(tool.kind, ChestKind::Rect | ChestKind::Ellipse) {
        s.edit.mk.fill = tool.fill_color.map(nearest_fill_index);
    }
    if matches!(tool.kind, ChestKind::TextBox | ChestKind::Stamp)
        && let Some(size) = tool.font_size
    {
        s.edit.mk.size = nearest_size(size);
    }
}

pub fn on_click(s: &mut App, page: usize, pt: [f64; 2]) -> bool {
    let Some(tool) = s.edit.tc.placing.clone() else { return false };
    let scale = super::editor(s).and_then(|ed| reader_ops::edit::measure::page_scale(&ed.doc, page));
    let count_index = if matches!(tool.kind, ChestKind::MeasureCount) {
        super::editor(s).map(|ed| {
            let subject = tool.subject.as_deref().unwrap_or("");
            reader_ops::edit::measure::next_count_index(&ed.doc, subject)
        })
    } else {
        None
    };
    let m = markup_from_tool(&tool, pt, scale.as_ref(), count_index);
    let (id, date) = annots::stamp();
    match super::apply(s, Op::AddMarkup { page, markup: m, id, date }) {
        Some(OpResult::Annot(r)) => {
            s.edit.mk.tool = markup::Tool::Select;
            s.edit.mk.picked = Some((page, r));
            s.edit.tc.placing = None;
            s.mark_dirty();
            true
        }
        _ => false,
    }
}

pub fn save_picked(s: &mut App) {
    let _ = save_picked_inner(s);
}

pub fn save_picked_for_test(s: &mut App) -> bool {
    save_picked_inner(s)
}

fn save_picked_inner(s: &mut App) -> bool {
    let Some((_, a)) = super::markup::picked_annot(s) else { return false };
    let Some(m) = a.markup else { return false };
    ensure(s);
    let ci = nearest_color_index(m.color);
    let mut tool = tool_from_markup(&m, None, Some(ci));
    tool.name = default_tool_name(&tool.kind);
    let active_set = s.edit.tc.active_tool.as_ref().map(|(sid, _)| sid.clone());
    let target = active_set
        .filter(|sid| s.edit.tc.chest.as_ref().is_some_and(|c| c.sets.iter().any(|set| &set.id == sid)))
        .or_else(|| s.edit.tc.chest.as_ref().and_then(|c| c.sets.last().map(|set| set.id.clone())));
    let default_name = t::chest_new_set_default().to_string();
    let saved = mutate_chest(s, move |chest| {
        let idx = target.as_deref().and_then(|id| chest.sets.iter().position(|set| set.id == id));
        let set = match idx {
            Some(i) => &mut chest.sets[i],
            None => chest.add_set(default_name),
        };
        set.collapsed = false;
        let (set_id, set_name) = (set.id.clone(), set.name.clone());
        let tool_id = tool.id.clone();
        set.tools.push(tool);
        (set_id, tool_id, set_name)
    });
    let Some((set_id, tool_id, set_name)) = saved else { return false };
    s.edit.tc.active_tool = Some((set_id, tool_id));
    s.edit.tc.placing = None;
    s.edit.tc.hint = Some((t::chest_saved_hint(set_name), Instant::now()));
    s.edit.tc.error = None;
    s.mark_dirty();
    true
}

// ---- Menus and files ----

fn target_set(s: &mut App) -> Option<ToolSet> {
    ensure(s);
    let chest = s.edit.tc.chest.as_ref()?;
    let active = s.edit.tc.active_tool.as_ref().map(|(sid, _)| sid.as_str());
    let set = active.and_then(|id| chest.sets.iter().find(|set| set.id == id)).or_else(|| chest.sets.last())?;
    Some(set.clone())
}

fn toggle_tool_mode(s: &mut App, set_id: &str, tool_id: &str) {
    let active = s.edit.tc.active_tool.as_ref().is_some_and(|(sid, tid)| sid == set_id && tid == tool_id);
    let was_placing = s.edit.tc.placing.as_ref().is_some_and(|tool| tool.id == tool_id);
    let updated = mutate_chest(s, |chest| {
        if !chest.toggle_tool_mode(set_id, tool_id) {
            return None;
        }
        chest.find_tool(set_id, tool_id).cloned()
    });
    if let Some(Some(tool)) = updated {
        if active {
            activate_tool(s, set_id, tool);
        } else if was_placing {
            s.edit.tc.placing = None;
        }
    }
    s.mark_dirty();
}

fn rename_tool(s: &mut App, set_id: &str, tool_id: &str) {
    ensure(s);
    let current = s.edit.tc.chest.as_ref().and_then(|chest| chest.find_tool(set_id, tool_id).map(|tool| tool.name.clone())).unwrap_or_default();
    open_dialog(s, DialogKind::RenameTool(set_id.to_string(), tool_id.to_string()), &current);
}

fn remove_tool(s: &mut App, set_id: &str, tool_id: &str) {
    if s.edit.tc.active_tool.as_ref().is_some_and(|(sid, tid)| sid == set_id && tid == tool_id) {
        s.edit.tc.active_tool = None;
    }
    if s.edit.tc.placing.as_ref().is_some_and(|tool| tool.id == tool_id) {
        s.edit.tc.placing = None;
    }
    mutate_chest(s, |chest| {
        chest.remove_tool(set_id, tool_id);
    });
    s.mark_dirty();
}

fn delete_set(s: &mut App, set_id: &str) {
    if s.edit.tc.active_tool.as_ref().is_some_and(|(sid, _)| sid == set_id) {
        s.edit.tc.active_tool = None;
    }
    let placing_id = s.edit.tc.placing.as_ref().map(|tool| tool.id.clone());
    if placing_id.as_deref().is_some_and(|tid| s.edit.tc.chest.as_ref().is_some_and(|chest| chest.find_tool(set_id, tid).is_some())) {
        s.edit.tc.placing = None;
    }
    mutate_chest(s, |chest| {
        chest.remove_set(set_id);
    });
    s.mark_dirty();
}

fn open_more_menu(s: &mut App) {
    ensure(s);
    let exportable = target_set(s).is_some();
    let rows = Rows::new()
        .item(Item::new("chest-import", t::chest_import()).icon(&ic::FOLDER))
        .item_if(exportable, Item::new("chest-export", t::chest_export()).icon(&ic::DOWNLOAD))
        .done();
    crate::own_menu::open(s, t::chest_title(), rows, At::Under("chest-more".into()), |s, picked, tx| match picked {
        "chest-import" => import_set(s, tx),
        "chest-export" => {
            if let Some(set) = target_set(s) {
                export_set(s, set, tx);
            }
        }
        _ => {}
    });
}

fn open_set_menu(s: &mut App, set_id: &str, key: &str) {
    ensure(s);
    let Some(chest) = s.edit.tc.chest.as_ref() else { return };
    let Some(idx) = chest.sets.iter().position(|set| set.id == set_id) else { return };
    let total = chest.sets.len();
    let name = chest.sets[idx].name.clone();
    let rows = Rows::new()
        .item(Item::new("chest-rename-set", t::chest_rename_set()).icon(&ic::PENCIL_LINE))
        .item_if(idx > 0, Item::new("chest-move-up", t::chest_move_up()))
        .item_if(idx + 1 < total, Item::new("chest-move-down", t::chest_move_down()))
        .item(Item::new("chest-export-set", t::chest_export_set()).icon(&ic::DOWNLOAD))
        .group()
        .item(Item::new("chest-delete-set", t::chest_delete_set()).icon(&ic::TRASH).danger())
        .done();
    let sid = set_id.to_string();
    crate::own_menu::open(s, name, rows, At::Under(key.to_string()), move |s, picked, tx| match picked {
        "chest-rename-set" => {
            ensure(s);
            let current = s.edit.tc.chest.as_ref().and_then(|chest| chest.sets.iter().find(|set| set.id == sid).map(|set| set.name.clone())).unwrap_or_default();
            open_dialog(s, DialogKind::RenameSet(sid.clone()), &current);
        }
        "chest-move-up" => {
            mutate_chest(s, |chest| {
                chest.move_set(&sid, true);
            });
            s.mark_dirty();
        }
        "chest-move-down" => {
            mutate_chest(s, |chest| {
                chest.move_set(&sid, false);
            });
            s.mark_dirty();
        }
        "chest-export-set" => {
            let set = s.edit.tc.chest.as_ref().and_then(|chest| chest.sets.iter().find(|set| set.id == sid).cloned());
            if let Some(set) = set {
                export_set(s, set, tx);
            }
        }
        "chest-delete-set" => delete_set(s, &sid),
        _ => {}
    });
}

fn open_tool_menu(s: &mut App, set_id: &str, tool: ChestTool, at: At) {
    let switch = match tool.mode {
        ChestMode::Properties => t::chest_switch_drawing(),
        ChestMode::Drawing => t::chest_switch_properties(),
    };
    let rows = Rows::new()
        .item(Item::new("chest-switch-mode", switch))
        .item(Item::new("chest-rename-tool", t::chest_rename()).icon(&ic::PENCIL_LINE))
        .item(Item::new("chest-duplicate", t::chest_duplicate()).icon(&ic::OUTLINE_COPY))
        .group()
        .item(Item::new("chest-remove", t::chest_remove()).icon(&ic::TRASH).danger())
        .done();
    let label = tool.name.clone();
    let ids = (set_id.to_string(), tool.id.clone());
    crate::own_menu::open(s, label, rows, at, move |s, picked, _tx| match picked {
        "chest-switch-mode" => toggle_tool_mode(s, &ids.0, &ids.1),
        "chest-rename-tool" => rename_tool(s, &ids.0, &ids.1),
        "chest-duplicate" => {
            mutate_chest(s, |chest| {
                chest.duplicate_tool(&ids.0, &ids.1);
            });
            s.mark_dirty();
        }
        "chest-remove" => remove_tool(s, &ids.0, &ids.1),
        _ => {}
    });
}

fn export_file_name(set_name: &str) -> String {
    let cleaned: String = set_name
        .chars()
        .map(|ch| if matches!(ch, '/' | '\\' | ':') { '-' } else { ch })
        .collect();
    let stem = cleaned.trim();
    let stem = if stem.is_empty() { t::chest_tab() } else { stem };
    format!("{stem}.json")
}

fn export_set(_s: &mut App, set: ToolSet, tx: &mut Tx) {
    let options = FileDialogOptions { title: t::chest_export_set().into(), file_name: Some(export_file_name(&set.name)), ..Default::default() }
        .filter("JSON", &["json"]);
    crate::files::ask_save(tx, options, move |s: &mut App, to, _tx| {
        let done = export_set_json(&set).and_then(|json| crate::files::write(&to, json.as_bytes()));
        match done {
            Ok(()) => {
                s.edit.tc.hint = Some((t::chest_export_done(crate::files::file_name(&to)), Instant::now()));
                s.edit.tc.error = None;
            }
            Err(_) => {
                s.edit.tc.hint = None;
                s.edit.tc.error = Some(t::chest_export_failed().to_string());
            }
        }
        s.mark_dirty();
    });
}

fn import_set(_s: &mut App, tx: &mut Tx) {
    let options = FileDialogOptions { title: t::chest_import().into(), ..Default::default() }.filter("JSON", &["json"]);
    crate::files::ask_open(tx, options, |s: &mut App, paths, _tx| {
        let Some(path) = paths.first() else { return };
        let read = crate::files::read(path);
        crate::files::release(path);
        for p in paths.iter().skip(1) {
            crate::files::release(p);
        }
        let parsed = read
            .map_err(|e| e.to_string())
            .and_then(|bytes| String::from_utf8(bytes).map_err(|e| e.to_string()))
            .and_then(|text| import_set_json(&text));
        match parsed {
            Ok(mut set) => {
                set.collapsed = false;
                let name = set.name.clone();
                mutate_chest(s, move |chest| {
                    chest.sets.push(set);
                });
                s.edit.tc.hint = Some((t::chest_import_done(name), Instant::now()));
                s.edit.tc.error = None;
            }
            Err(_) => {
                s.edit.tc.hint = None;
                s.edit.tc.error = Some(t::chest_import_failed().to_string());
            }
        }
        s.mark_dirty();
    });
}

// ---- Pills and polling ----

pub fn pill_note(s: &App) -> Option<String> {
    if let Some(tool) = &s.edit.tc.placing {
        return Some(t::chest_place_hint(tool.name.clone()));
    }
    s.edit.tc.hint.as_ref().map(|(words, _)| words.clone())
}

pub fn error_pill(s: &App, k: &Kit) -> Option<El> {
    let error = s.edit.tc.error.clone()?;
    Some(crate::chrome::error_pill(
        crate::chrome::Failed {
            key: "chest-error",
            title: error,
            about: None,
            fix: None,
            details: None,
            close: |s: &mut App| s.edit.tc.error = None,
        },
        k,
    ))
}

pub fn poll(s: &mut App) -> bool {
    let Some((_, at)) = s.edit.tc.hint.as_ref() else { return false };
    if at.elapsed() >= HINT_SHOW {
        s.edit.tc.hint = None;
        true
    } else {
        false
    }
}
