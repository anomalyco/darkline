//! The window around the pages, drawn as OpenCode (Rune) and Deadbolt draw theirs:
//! the tabs in the titlebar, the raised frame with its toolbar, the outline
//! beside it, the find bar, the empty state, the status pill and the context menus. rune-kit
//! components on the theme both use; quiet, small and out of the way.

use crate::app::App;
use crate::tab::{Fit, Tab};
use rune::time::Instant;
use rune::{Color, Direction, El, Icon, LineCap, PointerPress, Shape, TextStyle, Tween, Tx, canvas, col, el, icon, row, text, text_input};
use std::time::Duration;
use rune_kit::shell::{Sidebar, SidebarRow, TabDensity, TabItem, TabItemStatus, TabOrientation, TabStrip, TabWords, WindowTitlebar};
use rune_kit::{Button, ButtonVariant, Checkbox, ControlSize, IconButton, IconButtonVariant, Kit, Placement, SegmentedControl};
use reader_i18n::t;
use rune_theme_opencode::icons as ic;

/// Kits by theme colour (Black and white first), appearance, blending and OS increased contrast,
/// each built when first asked for.
type Kits = [[[[std::sync::OnceLock<Kit>; 2]; 2]; 2]; 1 + crate::theme_color::ALL.len()];

const fn kits() -> Kits {
    [const { [const { [const { [const { std::sync::OnceLock::new() }; 2] }; 2] }; 2] }; 1 + crate::theme_color::ALL.len()]
}

/// Whether the OS asked for increased contrast as the last view saw it (`Cx::system_increased_contrast`
/// or a system contrast theme, `Cx::system_contrast`).
#[cfg(not(test))]
static INCREASED_CONTRAST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg(test)]
thread_local! {
    static INCREASED_CONTRAST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Record whether the OS asks for increased contrast; the next `kit` call reflects it.
pub fn set_increased_contrast(on: bool) {
    #[cfg(not(test))]
    INCREASED_CONTRAST.store(on, std::sync::atomic::Ordering::Relaxed);
    #[cfg(test)]
    INCREASED_CONTRAST.with(|c| c.set(on));
}

/// Whether the OS asked for increased contrast (`set_increased_contrast`).
pub fn increased_contrast() -> bool {
    #[cfg(not(test))]
    {
        INCREASED_CONTRAST.load(std::sync::atomic::Ordering::Relaxed)
    }
    #[cfg(test)]
    {
        INCREASED_CONTRAST.with(|c| c.get())
    }
}

/// The base kit for `dark` in theme colour `colour`, before increased-contrast derivation.
fn base_kit(dark: bool, colour: usize) -> Kit {
    let mut k = rune_theme_opencode::kit(dark).clone();
    // A theme colour in place of the primary button's (OpenCode's Submit: near-black in light,
    // near-white in dark), white on it; Black and white keeps it. Its sheen is light's 20% white in dark
    // too: dark's 60%, made for a near-white fill, washed the colour out under the white words.
    if let Some((fill, ink)) = crate::theme_color::primary(colour, dark) {
        let c = &mut k.c;
        (c.bg_icon_button_contrast, c.submit_fg, c.submit_icon) = (fill, ink, ink);
        c.submit_highlight = Color::WHITE.alpha(0.2);
    }
    // Segments sized to their labels when an equal share would cut one (a long translation),
    // and popovers that close on Escape wherever focus is.
    (k.segments_fit_labels, k.popover_escape) = (true, true);
    // A theme colour's accent in place of Rune's blue (msg-bot's --accent: 5.5:1 or more on
    // every surface), so the selection, focus rings and the current page's ring are the
    // colour's too; Black and white's neutral one (`theme_color`). The focus ring takes it too:
    // the theme's border-focus is a light blue under the 3:1 a focus indicator needs.
    if let Some(accent) = crate::theme_color::accent(colour, dark) {
        let c = &mut k.c;
        (c.bg_accent, c.text_accent, c.icon_accent, c.border_focus) = (accent, accent, accent, accent);
    }
    // A checked box in the primary button's colours, not the kit's neutral grey, which read
    // as disabled; its unchecked edge is a 3:1+ grey in both appearances (0x70 in dark on
    // #242424, 0x8A in light on #FAFAFA) instead of the faint border-weak.
    let c = &k.c;
    let unchecked_border = if dark { Color::srgb_u8(0x70, 0x70, 0x70) } else { Color::srgb_u8(0x8A, 0x8A, 0x8A) };
    k.metrics.checkbox = Some(rune_kit::CheckboxColors {
        fill: c.bg_icon_button_contrast,
        border: c.bg_icon_button_contrast,
        mark: c.submit_fg,
        unchecked_border: Some(unchecked_border),
        ..rune_kit::CheckboxColors::kit(&k)
    });
    // Checkbox labels read `std_text`, which the theme resolves to its legacy muted
    // `text-base` grey; use the app's `text_base` so labels are crisp.
    k.c.std_text = k.c.text_base;
    k
}

/// The theme's kit for an appearance, in the theme colour chosen (`theme_color`): built once
/// each, then shared. Under OS increased contrast, muted inks and borders lift and text is held
/// to the 7:1 floor (`Kit::increased_contrast` + `Kit::legible_text`).
pub fn kit(dark: bool) -> &'static Kit {
    static KITS: Kits = kits();
    let srgb = rune::theme::blends_srgb();
    let colour = crate::theme_color::chosen();
    let high = increased_contrast();
    KITS[colour][dark as usize][srgb as usize][high as usize].get_or_init(|| {
        let k = base_kit(dark, colour);
        if high {
            let mut k = k.increased_contrast().legible_text();
            k.c.std_text = k.c.text_base;
            k
        } else {
            k
        }
    })
}

/// The kit a switch is built with: on in the primary button's colours (the theme colour's, when
/// one is chosen), as a checked box is (`kit`), except Black and white in dark appearance where
/// the primary fill is near-white (`#DBDBDB`) and a dark knob (`#161616`) inverts under Rune's
/// white knob depth sheen. There the neutral dark accent (`#8C8C8C`) with a white knob keeps
/// 3.36:1 contrast against the knob, 4.62:1 against the dark card surface, and 3.38:1 against
/// the recessed `layer_03` (`#3A3A3A`) unchecked track.
pub fn switch_kit(dark: bool) -> &'static Kit {
    static KITS: Kits = kits();
    let srgb = rune::theme::blends_srgb();
    let colour = crate::theme_color::chosen();
    let high = increased_contrast();
    KITS[colour][dark as usize][srgb as usize][high as usize].get_or_init(|| {
        let mut k = kit(dark).clone();
        if colour == 0 && dark {
            // `kit(true)` already sets `bg_accent` to `MONO_ACCENT_DARK` (#8C8C8C).
            k.c.layer_04 = k.c.layer_03;
            k.c.knob_on = Color::WHITE;
        } else {
            k.c.bg_accent = k.c.bg_icon_button_contrast;
            k.c.knob_on = k.c.submit_fg;
        }
        k
    })
}

/// The kit a floating bar's items are built with (DESIGN.md: bars and pills): every icon button
/// and button a capsule, its radius half its height, so inside a capsule one inset larger all
/// round each item is concentric with it (`R_inner = R_outer − inset`).
pub fn capsule_kit(dark: bool) -> &'static Kit {
    static KITS: Kits = kits();
    let srgb = rune::theme::blends_srgb();
    let high = increased_contrast();
    KITS[crate::theme_color::chosen()][dark as usize][srgb as usize][high as usize].get_or_init(|| {
        let mut k = kit(dark).clone();
        let mut icons = k.metrics.icon_button.unwrap_or_else(|| rune_kit::IconButtonMetrics::kit(&k));
        let mut buttons = k.metrics.button.unwrap_or_else(|| rune_kit::ButtonMetrics::kit(&k));
        for m in [&mut icons.mini, &mut icons.small, &mut icons.regular, &mut icons.large, &mut icons.extra_large] {
            m.radius = m.size / 2.0;
        }
        for m in [&mut buttons.mini, &mut buttons.small, &mut buttons.regular, &mut buttons.large, &mut buttons.extra_large] {
            m.radius = m.height / 2.0;
        }
        (k.metrics.icon_button, k.metrics.button) = (Some(icons), Some(buttons));
        k
    })
}

/// The kit a toggle that's on is built with (the active tool, reading mode): with a theme colour,
/// its accent's words and icon over a wash of it (msg-bot's checked option); Black and white, `kit` itself.
pub fn on_kit(dark: bool) -> &'static Kit {
    static KITS: Kits = kits();
    let colour = crate::theme_color::chosen();
    if colour == 0 {
        return kit(dark);
    }
    let high = increased_contrast();
    KITS[colour][dark as usize][rune::theme::blends_srgb() as usize][high as usize].get_or_init(|| {
        let mut k = kit(dark).clone();
        let c = &mut k.c;
        (c.text_base, c.text_muted, c.icon_base, c.icon_muted, c.pressed) = (c.text_accent, c.text_accent, c.icon_accent, c.icon_accent, c.bg_accent.alpha(0.14));
        k
    })
}

/// Scales `k`'s large toolbar controls for the Large icons setting: 32 pt glyphs (2× the default
/// 16 pt) in 44 pt buttons so high-DPI displays keep clear, crisp targets.
fn with_large_toolbar_icons(base: &Kit) -> Kit {
    let mut k = base.clone();
    let mut icons = k.metrics.icon_button.unwrap_or_else(|| rune_kit::IconButtonMetrics::kit(&k));
    icons.large = rune_kit::IconButtonMetrics { size: TOOLBAR_BTN_LARGE, radius: 10.0, icon: TOOLBAR_ICON_LARGE };
    let mut buttons = k.metrics.button.unwrap_or_else(|| rune_kit::ButtonMetrics::kit(&k));
    buttons.large = rune_kit::ButtonMetrics { height: TOOLBAR_BTN_LARGE, padding_x: buttons.large.padding_x, radius: 10.0, icon: TOOLBAR_ICON_LARGE };
    (k.metrics.icon_button, k.metrics.button) = (Some(icons), Some(buttons));
    k
}

/// The kit the toolbar's controls use (`kit`, or scaled for Large icons).
pub fn toolbar_kit(dark: bool, large_icons: bool) -> &'static Kit {
    if !large_icons {
        return kit(dark);
    }
    static KITS: Kits = kits();
    let high = increased_contrast();
    KITS[crate::theme_color::chosen()][dark as usize][rune::theme::blends_srgb() as usize][high as usize].get_or_init(|| with_large_toolbar_icons(kit(dark)))
}

/// The kit an active toggle in the toolbar uses (`on_kit`, or scaled for Large icons).
pub fn toolbar_on_kit(dark: bool, large_icons: bool) -> &'static Kit {
    if !large_icons {
        return on_kit(dark);
    }
    static KITS: Kits = kits();
    let high = increased_contrast();
    KITS[crate::theme_color::chosen()][dark as usize][rune::theme::blends_srgb() as usize][high as usize].get_or_init(|| with_large_toolbar_icons(on_kit(dark)))
}

/// A spinner's colour: the theme colour's accent, else (Black and white) `muted`.
pub fn progress(k: &Kit, muted: Color) -> Color {
    if crate::theme_color::chosen() == 0 { muted } else { k.c.text_accent }
}

/// The titlebar the window declares (`App::titlebar`), as OpenCode (Rune) does for top tabs:
/// on macOS a 36 pt band with 28 pt controls 8 pt down and the traffic lights centred on them,
/// 14 pt in; on Windows, and on Linux where Rune draws the frame, a 44 pt row with the caption
/// buttons at its end (nothing on Linux under a native frame).
pub const TITLEBAR_H: f32 = if cfg!(target_os = "macos") { 36.0 } else { 44.0 };

pub fn titlebar_h(text_scale: f32) -> f32 {
    TITLEBAR_H / crate::app::sanitize_text_scale(text_scale).min(1.0)
}
const TOP_ROW_PAD: f32 = 8.0;
/// Visual height of a horizontal tab pill and titlebar icon button; the horizontal tab hit box
/// spans the full titlebar height so clicks at `y = 0` activate tabs directly (#894).
const TAB_PILL_H: f32 = 28.0;
pub const TRAFFIC_LIGHTS: (f32, f32) = (14.0, TOP_ROW_PAD + 14.0 - 7.0);
/// The width kept for the traffic lights before the first tab (`macTrafficLightsBaseWidth`).
const LIGHTS_W: f32 = 74.0;
/// The tab strip's key; its width at the last layout is what the tabs share.
pub const STRIP: &str = "tabs-strip";
/// The shell's inset around the frame: under the band and at its sides and foot (OpenCode's
/// `--shell-top-inset`).
pub(crate) const INSET: f32 = 8.0;
/// The toolbar at the frame's top, its hairline included (default and with Large icons).
pub(crate) const TOOLBAR_H: f32 = 40.0;
pub(crate) const TOOLBAR_H_LARGE: f32 = 56.0;
pub(crate) const TOOLBAR_BTN_LARGE: f32 = 44.0;
pub(crate) const TOOLBAR_ICON_LARGE: f32 = 32.0;

pub(crate) fn toolbar_h(large_icons: bool) -> f32 {
    if large_icons { TOOLBAR_H_LARGE } else { TOOLBAR_H }
}
/// The notes' column on the right (`edit::notes`), and the left sidebar's default width.
pub const SIDEBAR_W: f32 = 260.0;
/// Narrowest the left sidebar may be dragged: at 200 the Pages/Outline switch and 160 pt
/// thumbnails still fit cleanly.
pub const SIDEBAR_MIN_W: f32 = 200.0;
/// Widest the left sidebar may be dragged.
pub const SIDEBAR_MAX_W: f32 = 640.0;
/// Minimum width kept for the frame beside a resized sidebar when the window allows.
const SIDEBAR_MIN_FRAME_W: f32 = 300.0;

/// Clamp a stored or dragged sidebar width to its allowed range, ignoring non-finite values.
pub fn clamp_sidebar_w(w: f32) -> f32 {
    if w.is_finite() { w.clamp(SIDEBAR_MIN_W, SIDEBAR_MAX_W) } else { SIDEBAR_W }
}

/// The widest the left sidebar may be in a body `window_w` points wide with a docked right column
/// of `right_w` (0 when closed), so a wide saved width never crushes the frame on a narrow or
/// zoomed window.
pub fn sidebar_max_w(window_w: f32, right_w: f32) -> f32 {
    let trail = if right_w > 0.0 { right_w } else { INSET };
    let room = (window_w - trail).max(0.0);
    let limit = (room - SIDEBAR_MIN_FRAME_W).min(SIDEBAR_MAX_W);
    if limit >= SIDEBAR_MIN_W {
        limit.floor()
    } else {
        // Narrower than SIDEBAR_MIN_W + SIDEBAR_MIN_FRAME_W (e.g. a 480 pt window, or a pinned
        // vertical tab rail beside notes): hold SIDEBAR_MIN_W while it leaves at least half the
        // remaining width for the frame, else split the remaining width so the frame stays open.
        SIDEBAR_MIN_W.min((room * 0.5).floor().max(0.0))
    }
}

/// The left sidebar's effective width for a preferred width inside `window_w` and `right_w`.
pub fn sidebar_w_in(preferred: f32, window_w: f32, right_w: f32) -> f32 {
    clamp_sidebar_w(preferred).min(sidebar_max_w(window_w, right_w))
}
/// The frame's corners (OpenCode's session frame).
const FRAME_RADIUS: f32 = 10.0;
/// Tabular figures, so a page number or a zoom that changes keeps its width.
pub const TNUM: &str = "'tnum' 1";
/// The empty state's title (Deadbolt's card title).
pub const TITLE: TextStyle = TextStyle::new(17.0, 500.0).lh(22.0);

/// The theme has a chevron down (an up one turned) but none up.
static CHEVRON_UP: Icon = Icon { name: "chevron-up", view: 16.0, body: r#"<path d="M4.5 9.5L8 6.5L11.5 9.5" stroke-linecap="round" stroke-linejoin="round" stroke="currentColor"/>"# };

/// The viewer's size in a window `window` points large, before anything is laid out: what the
/// first page renders for while the window is made (`tests::the_viewport_guess_is_the_layout`).
pub fn viewport_in(window: (f32, f32), sidebar: bool, row: bool, large_icons: bool) -> [f32; 2] {
    viewport_in_scaled(window, sidebar, row, large_icons, 1.0)
}

pub fn viewport_in_scaled(window: (f32, f32), sidebar: bool, row: bool, large_icons: bool, text_scale: f32) -> [f32; 2] {
    viewport_in_with(window, sidebar.then(|| sidebar_w_in(SIDEBAR_W, window.0, 0.0)), row, large_icons, text_scale)
}

/// Like `viewport_in_scaled`, for an already-clamped left sidebar width (`None` when closed).
pub fn viewport_in_with(window: (f32, f32), sidebar_w: Option<f32>, row: bool, large_icons: bool, text_scale: f32) -> [f32; 2] {
    let side = sidebar_w.map_or(2.0 * INSET, |w| w + INSET);
    let row = if row { ROW_H } else { 0.0 };
    [window.0 - side, window.1 - titlebar_h(text_scale) - INSET - toolbar_h(large_icons) - row - INSET]
}

/// The viewport's layout report arrives a frame after a window resize. The ordinary
/// reader has fixed chrome, so commit its new pane sizes before that frame paints
/// (the same mount phase as the presentation stage). Wrapping rows need measurement.
fn resize(s: &App, window: (f32, f32), sidebar: bool, right_width: f32, col_h: f32) -> Option<El> {
    let canvas = canvas_for(s, window, sidebar, right_width, col_h)?;
    Some(el().key("canvas-resize").absolute(0.0, 0.0).size(0.0, 0.0).on_mount(move |s: &mut App, tx: &mut Tx| {
        s.canvas = canvas;
        crate::split::arrange_with_scale(s, Some(tx.scale()));
    }))
}

/// The pages' new size in a window `window` large, when the fixed chrome says it changed.
fn canvas_for(s: &App, window: (f32, f32), sidebar: bool, right_width: f32, col_h: f32) -> Option<[f32; 2]> {
    let tab = s.tab()?;
    if s.canvas[0] <= 0.0 || tab.doc.is_none() || tab.reading.on {
        return None;
    }
    let side = sidebar.then(|| sidebar_w_in(s.sidebar_w, window.0, right_width));
    let mut canvas = viewport_in_with(window, side, false, s.large_icons, s.observed_text_scale.get());
    canvas[0] -= (right_width - INSET).max(0.0);
    canvas[1] -= crate::edit::markups_list::effective_height(s, col_h);
    if (canvas[0] - s.canvas[0]).abs() <= 0.5 && (canvas[1] - s.canvas[1]).abs() <= 0.5 {
        return None;
    }
    if canvas[0] <= 0.0 || canvas[1] <= 0.0 || s.edit.cr.on || crate::scan::shown(s) || crate::overlay::active(s) || crate::ocr::web_prompt(s).is_some() {
        return None;
    }
    Some(canvas)
}

/// The row a mode puts under the toolbar (Crop's, scanning's), its hairline included.
pub const ROW_H: f32 = 40.0;

/// A mode row under the toolbar (Crop, Scan): keeps `lead` on the left and `trail` on the right
/// in a single `ROW_H` line when both fit, and wraps cleanly onto additional lines when the frame
/// is narrow so children never paint underneath one another.
pub fn mode_row(key: &'static str, k: &Kit, lead: El, trail: El) -> El {
    col()
        .key(key)
        .w_full()
        .min_h(ROW_H)
        .child(
            row()
                .w_full()
                .min_h(ROW_H - 1.0)
                .px(6.0)
                .py(4.0)
                .gaps(4.0, 8.0)
                .center_y()
                .justify_between()
                .flex_wrap()
                .child(lead)
                .child(trail),
        )
        .child(el().w_full().h(1.0).fill(k.c.border_muted))
}

/// How every `El::help` tooltip looks: rune-kit's compact tooltip, drawn and timed as OpenCode's
/// (on macOS too, in place of AppKit's late plain one), with a shortcut's keycaps.
pub fn help_look(k: &Kit) -> rune::HelpLook {
    // Shown at once, leaving on a short fade (DESIGN.md: nothing fades in).
    rune_kit::TooltipStyle::from_kit(k, rune_kit::TooltipAppearance::Compact).help_look().fade(0.0, 0.08, 0.96)
}

/// A button that can be busy with its own action (DESIGN.md: a running action keeps its button's
/// width, with a spinner). It's as wide as its label with a spinner's room beside it, busy or not,
/// so nothing around it moves; busy, the spinner shows and it waits for the action in the kit's
/// busy look (`Loading`: its words at full strength, no hover, no press), never greyed out as a
/// disabled one is. At rest it's in `variant`, which is why it's given here: set after, it
/// would make a busy button pressable again.
pub fn busy_button(label: &str, busy: bool, variant: ButtonVariant, k: &Kit) -> Button {
    let label = label.to_string();
    let spin = busy.then(|| rune_kit::Spinner::new().size(12.0).color(progress(k, k.c.text_muted)).build(k));
    Button::new(label.clone()).variant(if busy { ButtonVariant::Loading } else { variant }).label_with(move |font, ink| {
        let room = row().gap(6.0).child(el().size(12.0, 12.0)).child(text(label.clone()).font(font).color(Color::TRANSPARENT)).a11y_hidden();
        let shown = row().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).gap(6.0).center().children(spin).child(text(label).font(font).color(ink)).a11y_hidden();
        el().child(room).child(shown)
    })
}

/// An icon button busy with its own action: a spinner in its icon's place, at its size.
pub fn busy_icon(k: &Kit, size: ControlSize, help: &str) -> El {
    let side = k.metrics.icon_button.unwrap_or_else(|| rune_kit::IconButtonMetrics::kit(k)).get(size).size;
    el().size(side, side).center().role("button").label(help.to_string()).child(rune_kit::Spinner::new().size(14.0).color(progress(k, k.c.icon_muted)).build(k))
}

/// An overlay (a dialog, a popover, a menu, a backdrop) as it comes and goes: whole on the next
/// frame, its contents with it, what changes inside it landing at once (a line it gains doesn't
/// grow it on a spring), and leaving on its own exit (a popover shrinks toward its trigger as it
/// fades), or gone at once when a shortcut opened it (DESIGN.md: nothing fades in; never animate
/// layout; what a shortcut opens also closes at once).
pub fn overlay(e: El, keyed: bool) -> El {
    let e = e.instant_entrances().instant_changes();
    if keyed { e.transition(rune::Transition::none()) } else { e }
}

/// The width at which `tabs` tabs at their full 224 pt, their gaps and the `+` all fit: from
/// there up the strip's width changes nothing, so the view needn't read it.
pub fn full_strip_w(tabs: usize) -> f32 {
    tabs as f32 * (224.0 + 8.0) + 96.0
}

/// The tabs in the window's titlebar, built as OpenCode (Rune)'s are: rune-kit's
/// `WindowTitlebar` keeps them clear of the window's own controls (`Cx::chrome_insets`: the
/// traffic lights on macOS, none in full screen; Rune's caption buttons on Windows and frameless
/// Wayland), and empty space moves the window (a double click zooms it per the system setting);
/// its `TabStrip` shares `strip_w` between the tabs, then scrolls, reorders by drag and closes
/// with a middle click. A right-click opens the tab's menu.
/// Kit used by the horizontal `TabStrip` shell so its slots and scroll viewport span the full
/// titlebar height (clickable/draggable from `y = 0`) while each tab paints its own calm 28 pt
/// visual pill inset inside the slot.
fn horizontal_tab_kit(dark: bool) -> &'static Kit {
    static KITS: Kits = kits();
    let srgb = rune::theme::blends_srgb();
    let colour = crate::theme_color::chosen();
    let high = increased_contrast();
    KITS[colour][dark as usize][srgb as usize][high as usize].get_or_init(|| {
        let mut k = kit(dark).clone();
        k.c.pressed = Color::TRANSPARENT;
        k.c.hover = Color::TRANSPARENT;
        k.c.border_focus = Color::TRANSPARENT;
        k.c.layer_02 = Color::TRANSPARENT;
        k.c.layer_03 = Color::TRANSPARENT;
        k.elevation.floating.clear();
        k
    })
}

/// Titlebar height, top row padding, leading padding, and visual 28 pt pill top inset.
pub(crate) fn tab_bar_metrics(insets: rune::ChromeInsets, text_scale: f32) -> (f32, f32, f32, f32) {
    // Rune draws the window's caption buttons in this row (Windows, frameless Linux).
    let caption_row = cfg!(target_os = "windows") || (cfg!(target_os = "linux") && insets.height > 0.0);
    let (row_pad, leading_pad) = match () {
        _ if caption_row => (0.0, 14.0),
        // `WindowTitlebar` keeps the lights' own width clear; 74 and 10 more from the edge.
        _ if insets.leading > 0.0 => (TOP_ROW_PAD, (LIGHTS_W - insets.leading).max(0.0) + 10.0),
        // macOS in full screen: the band keeps its height, the lights are gone.
        _ if cfg!(target_os = "macos") => (TOP_ROW_PAD, 8.0),
        // Under a native frame (X11, KDE) the tabs sit centred in the band.
        _ => (0.0, 8.0),
    };
    let bar_h = titlebar_h(text_scale);
    let top_inset = row_pad + ((bar_h - row_pad - TAB_PILL_H) * 0.5).max(0.0);
    (bar_h, row_pad, leading_pad, top_inset)
}

pub fn tab_bar(s: &App, k: &Kit, insets: rune::ChromeInsets, strip_w: Option<f32>) -> El {
    let c = &k.c;
    let (bar_h, row_pad, leading_pad, top_inset) = tab_bar_metrics(insets, s.observed_text_scale.get());
    let horizontal_tabs = !s.tab_layout.vertical;
    let bar = WindowTitlebar::from_insets(insets)
        .key("tabs")
        // The same height under every frame, so the view below starts where `viewport_in` says.
        .height(bar_h)
        // Horizontal tabs extend their hit targets to `y = 0`; visual pills stay inset by `top_inset`.
        .top_padding(if horizontal_tabs { 0.0 } else { row_pad })
        .leading_padding(leading_pad)
        // Right to left the tabs run from the right; the room for the window's own controls stays on their side.
        .direction(crate::i18n::direction())
        .fill(c.bg_deep);
    // The app's menu at the row's start on every OS, after the traffic lights on macOS (`menu::popup`).
    let leading = crate::rail::leading(s, k, menu_button(s, k));
    let leading = if horizontal_tabs && row_pad > 0.0 {
        row().h_full().pt(row_pad).center_y().child(leading)
    } else {
        leading
    };
    let bar = bar.leading(leading);
    let bar = if s.tab_layout.vertical {
        let title_ink = if s.window_focused { c.text_base } else { c.text_muted };
        bar.center(text(s.tab().map_or_else(String::new, |tab| tab.title.clone())).font(k.ty.ui_medium).color(title_ink).truncate_middle())
    } else {
        bar.tabs(horizontal_strip(s, k, strip_w, bar_h, row_pad, top_inset))
    };
    // A landmark, so F6 reaches it: the tab bar, the toolbar, the sidebar and the pages, top to
    // bottom as the window shows them (as a toolbar only Tab did).
    bar.build(k)
        .role("navigation")
        .label(t::tabs())
        .chain_on_layout_tx(|s: &mut App, rect, tx: &mut Tx| {
            s.windows.record_titlebar_rect(rect);
            tx.live_only();
        })
        .on_secondary_press(crate::rail::context)
}

// Long course handouts often share both ends. Keep the distinguishing last segment
// when even middle truncation would hide the lecture number. The tooltip keeps the full name.
fn distinct_title<'a>(title: &'a str, tabs: &[Tab], vertical: bool, width: f32) -> &'a str {
    if tabs.len() < 2 || (vertical && title.chars().count() as f32 * 7.0 <= width - 70.0) {
        return title;
    }
    if let Some((prefix, tail)) = title.rsplit_once(" - ")
        && !tail.is_empty() && prefix.len() >= 8
        && tabs.iter().any(|tab| tab.title != title && tab.title.starts_with(prefix))
    {
        return tail;
    }
    title
}

fn tab_status(tab: &Tab) -> Option<TabItemStatus> {
    match (&tab.doc, &tab.error) {
        // A Start tab isn't opening anything.
        _ if tab.start => None,
        (_, Some(_)) => Some(TabItemStatus::Failed),
        (None, None) => Some(TabItemStatus::Busy),
        // Edited (rune-kit has no edited state yet: Unread's dot, said as "Edited").
        _ if tab.edit.dirty() => Some(TabItemStatus::Unread),
        _ => None,
    }
}

fn tab_status_description(status: Option<TabItemStatus>) -> &'static str {
    match status {
        Some(TabItemStatus::Busy) => t::tab_opening(),
        Some(TabItemStatus::Attention) => t::tab_attention(),
        Some(TabItemStatus::Unread) => t::tab_edited(),
        Some(TabItemStatus::Failed) => t::tab_failed(),
        Some(TabItemStatus::Saved) => t::image_saved(),
        None => "",
    }
}

/// Top-edge-reaching `+` button for the horizontal tab bar: the hit target fills `bar_h` from
/// `y = 0` while the visual 28×28 ghost button stays inset at `top_inset`.
fn horizontal_new_tab_button(k: &Kit, bar_h: f32, top_inset: f32) -> El {
    let c = &k.c;
    let radius = k.radius.md;
    let visual = row()
        .key("new-tab-pill")
        .pin(Some(0.0), Some(top_inset), Some(0.0), None)
        .h(TAB_PILL_H)
        .radius(radius)
        .center()
        .focus_ring(2.0, -2.0, c.border_focus)
        .child(
            el().key("hover")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .radius(radius)
                .fill(c.hover)
                .transition(rune::Transition::none())
                .group_opacity(0.0, 1.0)
                .a11y_hidden(),
        )
        .child(
            el().key("press")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .radius(radius)
                .group_press()
                .press_fill(c.pressed)
                .a11y_hidden(),
        )
        .child(icon(&ic::PLUS, 16.0).color(c.icon_muted).group_color(c.icon_base).a11y_hidden());
    IconButton::from_el(visual)
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Large)
        .height(bar_h)
        .skin_with(|mut s| {
            s.hover = Color::TRANSPARENT;
            s.pressed = Color::TRANSPARENT;
            s
        })
        .help(t::mobile_new_tab())
        .shortcut(crate::keymap::label("new-tab"))
        .on_press(|s: &mut App| s.new_start_tab(None))
        .build(k)
        .key("new-tab")
        .chain_on_layout_tx(|s: &mut App, rect, tx: &mut Tx| {
            s.windows.record_new_tab_rect(rect);
            tx.live_only();
        })
        .hover_group_pointer()
        .press_group()
        .hover_motion(rune::Anim::INSTANT, rune::Anim::INSTANT)
        .no_focus_ring()
        .preserve_focus_on_press(true)
}

/// Makes an active tab's filename open the Rename dialog on a clean click without drag, while
/// keeping along-axis reorder (claimed by the enclosing `TabStrip` slot) and cross-axis tear-out
/// into Split View working. Hidden from the accessibility tree so screen readers keep one `tab`
/// node; `File ▸ Rename…`, the tab context menu and the command palette provide keyboard and
/// screen-reader access.
fn rename_title_trigger(el: El, tab_id: u64, vertical: bool) -> El {
    el.key(format!("tab-title-{tab_id}"))
        .focusable(false)
        .no_focus_ring()
        .a11y_hidden()
        .click_slop(4.0)
        // Declare the cross-axis so the enclosing tab slot (`claims_drag_axis(!vertical)`) still
        // claims along-axis drags to reorder (and group-drop when tab groups exist).
        .claims_drag_axis(vertical)
        .drag_threshold(5.0)
        .on_drag(move |s: &mut App, d: &mut rune::Drag, tx: &mut Tx| {
            if !s.tab_groups.is_empty() {
                crate::rail::drag_tab(s, tab_id, d, tx);
                return;
            }
            match d.phase {
            rune::Phase::Down => tx.live_only(),
            rune::Phase::Move => {
                let pt = d.window_point();
                let across = if vertical { d.dx.abs() } else { d.dy.abs() };
                let torn = across > 20.0 || crate::windows::outside_source_strip(s, pt);
                if torn || s.split_drop.is_some() || s.windows.has_transfer() {
                    crate::windows::tear_move_tab(s, tab_id, pt, torn);
                } else {
                    tx.live_only();
                }
            }
            rune::Phase::Up => {
                if d.cancelled() {
                    if !crate::windows::transfer_owned_by_arena(s) && crate::windows::cancel_transfer(s) {
                        tx.cancel_pointer();
                    }
                } else {
                    let pt = d.window_point();
                    let across = if vertical { d.dx.abs() } else { d.dy.abs() };
                    if s.split_drop.is_some() || across > 20.0 || crate::windows::outside_source_strip(s, pt) {
                        crate::windows::tear_out_tab(s, &tab_id.to_string(), Some(pt), tx);
                    } else if !crate::windows::cancel_transfer(s) {
                        tx.live_only();
                    }
                }
            }
            }
        })
        .on_press(move |s: &mut App, tx: &mut Tx| {
            crate::rename::open_for_tab(s, tab_id, tx);
        })
}

/// Visual 28 pt horizontal tab pill pinned at `top_inset` inside a full-height `t-{id}` slot so
/// clicks, hover, middle-clicks, context menus and drag-reorder work from the top edge (`y = 0`)
/// without altering the calm 28 pt pill appearance.
#[allow(clippy::too_many_arguments)]
fn horizontal_tab_pill(
    tab_id: u64,
    label: &str,
    status: Option<TabItemStatus>,
    density: TabDensity,
    active: bool,
    window_focused: bool,
    can_rename_click: bool,
    grouped: bool,
    in_pair: bool,
    lifted: bool,
    torn: bool,
    drop_target: bool,
    touch: bool,
    group_accent: Option<Color>,
    audio_mark: Option<El>,
    agent_mark: Option<El>,
    top_inset: f32,
    lock_w: f32,
    k: &Kit,
) -> El {
    let c = &k.c;
    let radius = k.radius.md;
    let icon_only = density == TabDensity::IconOnly;
    let touch = touch && !icon_only;
    let dotted = matches!(status, Some(TabItemStatus::Attention | TabItemStatus::Unread | TabItemStatus::Failed));
    let busy = status == Some(TabItemStatus::Busy);
    let overlay = if lifted || (active && window_focused) {
        c.pressed
    } else if active || grouped {
        c.hover
    } else {
        Color::TRANSPARENT
    };
    let mut pill = row()
        .key("tab-pill")
        .pin(Some(0.0), Some(top_inset), Some(0.0), None)
        .h(TAB_PILL_H)
        .radius(radius)
        .center_y()
        .focus_ring(2.0, -2.0, c.border_focus);
    pill = if lifted {
        let p = pill
            .fill(c.bg_deep)
            .child(el().key("ground").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).radius(radius).fill(overlay).a11y_hidden());
        if torn { k.elevate(p, &k.elevation.floating) } else { p }
    } else {
        pill.fill(overlay)
    };
    if !active && !lifted && !grouped {
        pill = pill.child(
            el().key("hover-wash")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .radius(radius)
                .fill(c.hover)
                .transition(rune::Transition::none())
                .group_opacity(0.0, 1.0)
                .a11y_hidden(),
        );
    }
    if drop_target {
        pill = pill.border(1.0, c.border_focus);
    }
    pill = if icon_only { pill.justify_center() } else { pill.px(6.0).gap(6.0) };

    // Leading mark (16 pt icon, agent activity grid, or transparent spacer under the clickable audio button).
    let lead_el = if icon_only && busy {
        row().key("avatar").size(16.0, 16.0).a11y_hidden()
    } else {
        let mark = match (&audio_mark, agent_mark) {
            (Some(_), _) => el().size(16.0, 16.0),
            (None, Some(m)) => m,
            (None, None) => icon(if in_pair { &ic::SPLIT } else { &ic::FILE_DOCUMENT }, 16.0)
                .key("icon")
                .color(if active { c.icon_base } else { c.icon_muted }),
        };
        if icon_only && dotted {
            let dot_c = match status {
                Some(TabItemStatus::Attention) => c.warning.fg,
                Some(TabItemStatus::Failed) => c.danger.fg,
                _ => c.bg_accent,
            };
            let cut = row().key("mark").size(16.0, 16.0).center().cutout_circle([16.0, 0.0], 4.0, 5.0).child(mark);
            row().key("avatar").size(16.0, 16.0).center().child(cut).a11y_hidden().child(
                el().key("badge").absolute(13.0, -3.0).size(6.0, 6.0).radius(3.0).fill(dot_c),
            )
        } else {
            row().key("avatar").size(16.0, 16.0).center().child(mark).a11y_hidden()
        }
    };
    pill = pill.child(lead_el);

    // Title (matches rune-kit's horizontal TabStrip fade and hover behaviour).
    if !icon_only {
        let font = TextStyle { weight: k.ty.ui_medium.weight, tracking: 0.0, ..k.ty.ui_compact };
        let ink = if active && window_focused { c.text_base } else if active { c.text_muted } else { c.text_faint };
        let make_label = || {
            text(label.to_owned())
                .key("label")
                .font(font)
                .color(ink)
                .grow(1.0)
                .shrink()
                .a11y_hidden()
                .isolate(0..label.len(), Direction::Auto)
        };
        let slot_at_rest = status.is_some() || touch;
        let room = 4.0 + 20.0 * if touch && status.is_some() { 2.0 } else { 1.0 };
        let fade = 16.0;
        let fade_em = fade / font.size;
        let title_el = if density == TabDensity::Compact {
            if slot_at_rest {
                row().key("title").grow(1.0).shrink().min_w(0.0).child(
                    make_label().truncate_fade_width(0.0).opacity(0.0).transition(rune::Transition::none()),
                )
            } else {
                row().key("title").grow(1.0).shrink().min_w(0.0).mr(4.0).child(
                    make_label().truncate_fade_width(fade_em).transition(rune::Transition::none()).group_opacity(1.0, 0.0),
                )
            }
        } else if slot_at_rest {
            row().key("title").grow(1.0).shrink().min_w(0.0).mr(room).clip_fade_x_linear(0.0, fade).child(
                make_label().truncate_fade_width(0.0),
            )
        } else {
            let rest = row().key("rest").grow(1.0).shrink().min_w(0.0).mr(4.0).child(
                make_label().truncate_fade_width(fade_em).transition(rune::Transition::none()).group_opacity(1.0, 0.0),
            );
            let hovered = row()
                .key("hovered")
                .pin(Some(0.0), Some(0.0), Some(24.0), Some(0.0))
                .clip_fade_x_linear(0.0, fade)
                .transition(rune::Transition::none())
                .group_opacity(0.0, 1.0)
                .child(make_label().truncate_fade_width(0.0));
            row().key("title").grow(1.0).shrink().min_w(0.0).child(rest).child(hovered)
        };
        let title_el = if can_rename_click && density != TabDensity::Compact {
            // Wrap at full pill height (28 pt) so the hit target meets accessibility minimums
            // while keeping the inner title's own height and pinned hover fade unchanged.
            rename_title_trigger(row().h_full().grow(1.0).shrink().min_w(0.0).center_y().child(title_el), tab_id, false)
        } else {
            title_el
        };
        pill = pill.child(title_el);
    }

    // Status mark + hover-revealed close button (`×`), matching `rune-kit`'s 20 pt trailing slot.
    let show_close = !(icon_only && !active);
    let mark = match status {
        Some(TabItemStatus::Busy) => Some(rune_kit::Spinner::new().size(14.0).color(if k.dark { c.icon_base } else { c.icon_muted }).build(k)),
        Some(s) if !icon_only => {
            let dot_c = match s {
                TabItemStatus::Attention => c.warning.fg,
                TabItemStatus::Failed => c.danger.fg,
                _ => c.bg_accent,
            };
            Some(el().size(7.0, 7.0).radius(3.5).fill(dot_c))
        }
        _ => None,
    };
    if mark.is_some() || show_close {
        let side = 20.0;
        let slot_top = (TAB_PILL_H - side) * 0.5;
        let painted = touch || (status.is_some() && !(icon_only && !busy));
        let hover_overlay = (overlay == Color::TRANSPARENT).then_some(c.hover);
        let mut slot = row().key("status").size(side, side).center();
        let ground = |key: &'static str, fill: Color| {
            el().key(key)
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .fill(fill)
                .transition(rune::Transition::none())
                .group_opacity(0.0, 1.0)
                .a11y_hidden()
        };
        if painted {
            slot = slot
                .fill(c.bg_deep)
                .child(el().key("ground").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).fill(overlay).a11y_hidden());
        } else {
            slot = slot.child(ground("ground-base", c.bg_deep));
            if hover_overlay.is_none() {
                slot = slot.child(ground("ground-rest", overlay));
            }
        }
        if let Some(over) = hover_overlay {
            slot = slot.child(ground("ground-hover", over));
        }
        if let Some(m) = mark {
            let keep = icon_only && busy && !active;
            let m = row().key("status-mark").size(side, side).absolute(0.0, 0.0).center().child(m).a11y_hidden();
            slot = slot.child(if touch && show_close {
                m.absolute(4.0 - side, 0.0)
            } else if show_close && !keep {
                m.transition(rune::Transition::none()).group_opacity(1.0, 0.0)
            } else {
                m
            });
        }
        if show_close {
            let button = IconButton::new(k.glyph.close)
                .control_size(ControlSize::Small)
                .variant(IconButtonVariant::GhostMuted)
                .label(t::close_tab())
                .on_press(move |s: &mut App, tx: &mut Tx| {
                    if lock_w > 0.0 {
                        s.tab_drag.width_lock = Some(lock_w);
                    }
                    s.close_tab_id(tab_id);
                    s.flush_quit(tx);
                })
                .build(k)
                .key(format!("tab-close-{tab_id}"))
                .focusable(false)
                .no_focus_ring()
                .hit_slop(2.0)
                .chain_on_layout_tx(move |s: &mut App, rect, tx: &mut Tx| {
                    s.windows.record_close_rect(tab_id, rect);
                    tx.live_only();
                });
            let close = row().key("close").absolute(0.0, 0.0).instant_changes().child(button);
            slot = slot.child(if touch { close } else { close.transition(rune::Transition::none()).group_opacity(0.0, 1.0) });
        }
        if icon_only {
            let wrap = row().key("status-center").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).center().child(slot);
            pill = pill.child(if !busy { wrap.transition(rune::Transition::none()).group_opacity(0.0, 1.0) } else { wrap });
        } else {
            pill = pill.child(slot.pin(None, Some(slot_top), Some(4.0), None));
        }
    }

    if let Some(mark) = audio_mark {
        pill = pill.child(tab_audio_button(mark, density, k));
    }
    if let Some(accent) = group_accent {
        pill = pill.child(el().key("group-accent").pin(Some(4.0), None, Some(4.0), Some(0.0)).h(2.0).radius(1.0).fill(accent).a11y_hidden());
    }
    pill
}

/// Width to lock horizontal tabs at when closing one from the pointer (matches `TabOverflow::HORIZONTAL_DEFAULT`).
fn horizontal_close_lock_width(s: &App, strip_w: Option<f32>, group_headers_w: f32) -> f32 {
    if let Some(lock) = s.tab_drag.width_lock {
        return lock;
    }
    let visible = s.tabs.iter().filter(|t| !s.tab_groups.iter().any(|g| Some(g.id) == t.group && g.collapsed)).count();
    if visible == 0 {
        return 0.0;
    }
    let Some(vw) = strip_w else { return 224.0 };
    let taken = TAB_PILL_H + 6.0 + group_headers_w;
    let gaps = visible.saturating_sub(1) as f32 * 6.0;
    ((vw - taken - gaps) / visible as f32).clamp(28.0, 224.0)
}

fn horizontal_strip(s: &App, k: &Kit, strip_w: Option<f32>, bar_h: f32, row_pad: f32, top_inset: f32) -> El {
    let c = &k.c;
    let tab_kit = horizontal_tab_kit(k.dark);
    let ids: Vec<String> = s.tabs.iter().map(|t| t.id.to_string()).collect();
    let active_id = s.tabs.get(s.active).map(|t| t.id);
    let active = active_id.map(|id| id.to_string());
    // A split's other pane: its tab drawn as hovered, next to the focused one (one group).
    let paired = crate::split::other(s).map(|(i, _)| s.tabs[i].id).filter(|id| Some(*id) != active_id);
    let (headers, group_headers_w) = crate::rail::headers(s, k, false, false, row_pad);
    let lock_w = horizontal_close_lock_width(s, strip_w, group_headers_w);
    let touch = s.hover_none.get();
    let sep_color = if k.dark { c.layer_02 } else { c.layer_03 };
    let dragging_group = s.tab_drag.dragging_group().and_then(|g| g.parse::<u64>().ok());

    let mut prev_was_tab = false;
    let mut prev_group: Option<u64> = None;
    let mut prev_visible_tab: Option<(u64, bool)> = None;
    let items: Vec<TabItem<'_, App>> = s.tabs.iter().enumerate().zip(&ids).map(|((idx, tab), id)| {
        let status = tab_status(tab);
        let tab_id = tab.id;
        let is_active = active_id == Some(tab_id);
        let can_rename_click = is_active && !s.settings.open && crate::rename::can_rename_tab(s, tab);
        let grouped = paired == Some(tab_id);
        let in_pair = grouped || (paired.is_some() && is_active);
        let has_group_header = tab.group.is_some_and(|gid| prev_group != Some(gid) && s.tab_groups.iter().any(|g| g.id == gid));
        prev_group = tab.group;
        if has_group_header {
            prev_was_tab = false;
        }
        let hidden = tab.group.is_some_and(|gid| s.tab_groups.iter().any(|g| g.id == gid && g.collapsed));
        let sep_prev = if !hidden && prev_was_tab && !is_active {
            prev_visible_tab.and_then(|(pid, p_active)| (!p_active).then_some(pid))
        } else {
            None
        };
        if !hidden {
            prev_visible_tab = Some((tab_id, is_active));
            prev_was_tab = true;
        }
        let lifted = s.tab_drag.dragging() == Some(idx) || (tab.group.is_some() && dragging_group == tab.group);
        let torn = lifted && s.tab_drag.torn_out();
        let drop_target = !s.tab_groups.is_empty() && s.rail.over_tab(tab_id);
        let group_accent = tab
            .group
            .and_then(|gid| s.tab_groups.iter().find(|g| g.id == gid))
            .map(|g| crate::groups::color(g.color, k.dark));
        let audio_mark = crate::media::tab_mark(s, tab_id, k);
        let agent_mark = crate::agents::view::tab_mark(s, tab_id, k);
        let label = distinct_title(&tab.title, &s.tabs, false, s.tab_layout.width).to_owned();
        let title_full = tab.title.clone();
        let desc = tab_status_description(status);

        TabItem::new(id.as_str(), "")
            .avatar(el().size(0.0, 0.0))
            .status(None)
            .closable(false)
            .drag_out(!s.tab_groups.is_empty())
            .help(title_full.clone())
            .decorate(move |e: El, density: TabDensity| {
                let mut e = e.label(title_full)
                    .description_static(desc)
                    .on_middle_press(move |s: &mut App, tx: &mut Tx| {
                        if lock_w > 0.0 {
                            s.tab_drag.width_lock = Some(lock_w);
                        }
                        s.close_tab_id(tab_id);
                        s.flush_quit(tx);
                    })
                    .on_secondary_press(move |s: &mut App, p: PointerPress, tx: &mut Tx| tab_menu(s, tab_id, p, tx));
                e = crate::rail::decorate(s, e, tab_id, false, k);
                if let Some(prev_id) = sep_prev {
                    let line = el()
                        .key("line")
                        .absolute(0.0, 0.0)
                        .size(1.5, 12.0)
                        .radius(0.75)
                        .fill(sep_color)
                        .transition(rune::Transition::none())
                        .group_opacity(1.0, 0.0);
                    let around = el()
                        .key("tab-separator")
                        .pin(Some(-3.75), Some(top_inset + (TAB_PILL_H - 12.0) * 0.5), None, None)
                        .size(0.0, 0.0)
                        .a11y_hidden()
                        .hover_motion(rune::Anim::INSTANT, rune::Anim::INSTANT)
                        .group_opacity(1.0, 0.0)
                        .hover_group_shared(format!("{STRIP}-list-hover-{prev_id}"))
                        .transition(rune::Transition::none())
                        .child(line);
                    e = e.child(around);
                }
                if density == TabDensity::IconOnly {
                    s.windows.clear_close_rect(tab_id);
                }
                let transferring = s.windows.is_transfer_source_tab(tab_id);
                let pill = horizontal_tab_pill(
                    tab_id,
                    &label,
                    status,
                    density,
                    is_active,
                    s.window_focused,
                    can_rename_click,
                    grouped,
                    in_pair,
                    lifted,
                    torn,
                    drop_target,
                    touch,
                    group_accent,
                    audio_mark,
                    agent_mark,
                    top_inset,
                    lock_w,
                    k,
                );
                e.child(if transferring { pill.opacity(0.38) } else { pill })
            })
    }).collect();

    let new_tab = horizontal_new_tab_button(k, bar_h, top_inset);
    let words = TabWords { close: t::close_tab(), busy: t::tab_opening(), attention: t::tab_attention(), unread: t::tab_edited(), saved: t::image_saved(), failed: t::tab_failed() };
    // While a tab or group is actively dragged, keep the outer strip ground transparent so
    // rune-kit's full-height grounded wrapper does not paint opaque notches around our 28 pt
    // rounded visual pill; at rest c.bg_deep backs ScrollOverflow's edge gradient.
    let strip_fill = if s.tab_drag.dragging().is_some() || s.tab_drag.dragging_group().is_some() {
        Color::TRANSPARENT
    } else {
        c.bg_deep
    };
    TabStrip::new(STRIP, TabOrientation::Horizontal)
        .row_height(bar_h)
        .groups(headers)
        .on_group_press(|s: &mut App, id, _| {
            if let Ok(id) = id.parse() { crate::groups::toggle_group(s, id); }
        })
        .on_group_reorder(|s: &mut App, r, _| {
            if let Ok(id) = r.id.parse() { crate::groups::move_group(s, id, r.to); }
        })
        .tabs(items)
        .active(active.as_deref())
        .viewport_width(strip_w)
        .fill(strip_fill)
        .label(t::tabs())
        .words(words)
        .trailing_action(new_tab)
        .drag_state(&s.tab_drag, |s: &mut App| &mut s.tab_drag)
        // A tab pulled down over the pages' outer thirds opens in a split there; off the strip
        // elsewhere it tears off to another or a new window. Allow a lone tab to tear out when
        // another window exists to receive it.
        .tear_out(Some(rune_kit::shell::TearOutSpec {
            lone: !cfg!(target_arch = "wasm32") && s.windows.count() > 1,
            ..Default::default()
        }))
        .on_tear_move(|s: &mut App, m: rune_kit::shell::TabTearMove, _tx: &mut Tx| {
            if let Ok(id) = m.id.parse::<u64>() {
                crate::windows::tear_move_from_strip(s, id, m.window_point, m.torn);
            } else {
                crate::split::tear_move(s, m.window_point, m.torn);
            }
        })
        .on_tear_out(|s: &mut App, t: rune_kit::shell::TabTearOut, tx: &mut Tx| crate::windows::tear_out_tab(s, &t.id, t.window_point, tx))
        .on_select(|s: &mut App, id, _| {
            if let Some(i) = s.tabs.iter().position(|t| t.id.to_string() == id) {
                // A tab picked from Settings: back to the documents, that one.
                crate::settings::close(s);
                s.activate(i);
            }
        })
        .on_close(|s: &mut App, id, tx| {
            if let Ok(id) = id.parse() {
                s.close_tab_id(id);
                s.flush_quit(tx);
            }
        })
        .on_reorder(|s: &mut App, r, _| s.move_tab(r.from, r.to))
        .build(tab_kit)
        .chain_on_layout_tx(|s: &mut App, rect, tx: &mut Tx| {
            s.windows.record_strip_rect(rect, false);
            tx.live_only();
        })
}

pub(crate) fn strip(s: &App, k: &Kit, strip_w: Option<f32>, vertical: bool, compact: bool) -> El {
    let c = &k.c;
    let ids: Vec<String> = s.tabs.iter().map(|t| t.id.to_string()).collect();
    let active = s.tabs.get(s.active).map(|t| t.id.to_string());
    // A split's other pane: its tab drawn as hovered, next to the focused one (one group).
    let paired = crate::split::other(s).map(|(i, _)| s.tabs[i].id).filter(|id| Some(*id) != s.tab().map(|t| t.id));
    let hover = c.hover;
    let items = s.tabs.iter().zip(&ids).map(|(tab, id)| {
        let status = tab_status(tab);
        let tab_id = tab.id;
        let grouped = paired == Some(tab_id);
        let in_pair = grouped || (paired.is_some() && s.tab().is_some_and(|t| t.id == tab_id));
        // The speaker button must stay out of `lead()`, which hides its avatar from the
        // accessibility tree; it is painted over a transparent spacer in `decorate` instead.
        let audio_mark = crate::media::tab_mark(s, tab_id, k);
        let label = distinct_title(&tab.title, &s.tabs, vertical, s.tab_layout.width);
        let item = TabItem::new(id.as_str(), if vertical { "" } else { label })
            .drag_out(!s.tab_groups.is_empty()).help(tab.title.clone());
        // Playing/muted audio icon on the tab (or an agent working in it), seen from any tab.
        let item = match (&audio_mark, crate::agents::view::tab_mark(s, tab_id, k)) {
            (Some(_), _) => item.avatar(el().size(k.text_size(16.0), k.text_size(16.0))),
            (None, Some(mark)) => item.avatar(mark),
            (None, None) => item.icon(if in_pair { &ic::SPLIT } else { &ic::FILE_DOCUMENT }),
        };
        item
            .status(status)
            .decorate(move |e: El, density: TabDensity| {
                let e = e.on_secondary_press(move |s: &mut App, p: PointerPress, tx: &mut Tx| tab_menu(s, tab_id, p, tx));
                let e = crate::rail::decorate(s, e, tab_id, vertical, k);
                let e = if vertical {
                    let mut e = e.label(tab.title.clone());
                    if !compact {
                        let (left, right) = (32.0, 26.0);
                        let is_active = s.tab().is_some_and(|t| t.id == tab_id);
                        let ink = if is_active && s.window_focused { c.text_strong } else if is_active || s.window_focused { c.text_base } else { c.text_muted };
                        let label = text(label.to_owned()).font(k.ty.ui_compact).color(ink).truncate_middle().w_full().a11y_hidden();
                        let title_row = row().pin(Some(left), Some(0.0), Some(right), Some(0.0)).center_y().child(label);
                        let title_row = if is_active && !s.settings.open && crate::rename::can_rename_tab(s, tab) {
                            rename_title_trigger(title_row, tab_id, true)
                        } else {
                            title_row
                        };
                        e = e.child(title_row);
                    }
                    e
                } else { e };
                let e = match audio_mark {
                    Some(mark) if vertical => e.child(row().pin(Some(7.0), Some(0.0), None, Some(0.0)).center_y().child(mark)),
                    Some(mark) => e.child(tab_audio_button(mark, density, k)),
                    None => e,
                };
                if grouped { e.fill(hover) } else { e }
            })
    });
    // A Start tab (its recent files, Open…, a drop), not the Open dialog straight away: ⌘O is that.
    let new_tab = IconButton::new(&ic::PLUS)
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Large)
        .help(t::mobile_new_tab())
        .shortcut(crate::keymap::label("new-tab"))
        .on_press(|s: &mut App| s.new_start_tab(None))
        .build(k)
        .key("new-tab")
        .chain_on_layout_tx(|s: &mut App, rect, tx: &mut Tx| {
            s.windows.record_new_tab_rect(rect);
            tx.live_only();
        })
        .preserve_focus_on_press(true);
    let words = TabWords { close: t::close_tab(), busy: t::tab_opening(), attention: t::tab_attention(), unread: t::tab_edited(), saved: t::image_saved(), failed: t::tab_failed() };
    let orientation = if vertical { TabOrientation::Vertical } else { TabOrientation::Horizontal };
    let strip = TabStrip::new(STRIP, orientation)
        .groups(crate::rail::headers(s, k, vertical, compact, 0.0).0)
        .on_group_press(|s: &mut App, id, _| {
            if let Ok(id) = id.parse() { crate::groups::toggle_group(s, id); }
        })
        .on_group_reorder(|s: &mut App, r, _| {
            if let Ok(id) = r.id.parse() { crate::groups::move_group(s, id, r.to); }
        })
        .tabs(items)
        .active(active.as_deref())
        .viewport_width(strip_w)
        .fill(c.bg_deep)
        .label(t::tabs())
        .words(words)
        .trailing_action(new_tab)
        .drag_state(&s.tab_drag, |s: &mut App| &mut s.tab_drag)
        // A tab pulled down over the pages' outer thirds opens in a split there; off the strip
        // elsewhere it tears off to another or a new window. Allow a lone tab to tear out when
        // another window exists to receive it.
        .tear_out(Some(rune_kit::shell::TearOutSpec {
            lone: !cfg!(target_arch = "wasm32") && s.windows.count() > 1,
            ..Default::default()
        }))
        .on_tear_move(|s: &mut App, m: rune_kit::shell::TabTearMove, _tx: &mut Tx| {
            if let Ok(id) = m.id.parse::<u64>() {
                crate::windows::tear_move_from_strip(s, id, m.window_point, m.torn);
            } else {
                crate::split::tear_move(s, m.window_point, m.torn);
            }
        })
        .on_tear_out(|s: &mut App, t: rune_kit::shell::TabTearOut, tx: &mut Tx| crate::windows::tear_out_tab(s, &t.id, t.window_point, tx))
        .on_select(|s: &mut App, id, _| {
            if let Some(i) = s.tabs.iter().position(|t| t.id.to_string() == id) {
                // A tab picked from Settings: back to the documents, that one.
                crate::settings::close(s);
                s.activate(i);
            }
        })
        .on_close(|s: &mut App, id, tx| {
            if let Ok(id) = id.parse() {
                s.close_tab_id(id);
                s.flush_quit(tx);
            }
        })
        .on_reorder(|s: &mut App, r, _| s.move_tab(r.from, r.to));
    let strip = if vertical { strip.row_height(crate::rail::row_height()) } else { strip };
    let built = strip.build(k);
    if vertical {
        built
    } else {
        built.chain_on_layout_tx(|s: &mut App, rect, tx: &mut Tx| {
            s.windows.record_strip_rect(rect, false);
            tx.live_only();
        })
    }
}

/// The tab's speaker button over the 16 pt spacer `lead()` reserves in its leading slot: the
/// mark is 18 pt, centred on that box (6 pt in from the pill's edge, 5 pt left), so the layout
/// and the title's room are unchanged while the control stays in the accessibility tree.
fn tab_audio_button(mark: El, density: TabDensity, k: &Kit) -> El {
    match density {
        // The avatar is centred in the whole pill, so the mark is too.
        TabDensity::IconOnly => row().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).center().child(mark),
        // Horizontal pill: 6 pt padding + a 16 pt box, so an 18 pt mark centres at 5 pt.
        TabDensity::Compact | TabDensity::Full => {
            let top = (k.text_size(28.0) - 18.0) / 2.0;
            row().pin(Some(5.0), Some(top), None, None).child(mark)
        }
    }
}

/// The titlebar's ≡ shows quick actions everywhere and the menu bar's sections off macOS.
/// It carries the update's one dot. The toolbar's ⋯ is for the current document.
fn menu_button(s: &App, k: &Kit) -> El {
    let button = IconButton::new(&ic::MENU)
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Large)
        .help(t::main_menu())
        .shortcut(crate::keymap::label("menu"))
        .expanded(crate::own_menu::open_under(s, "app-menu"))
        .on_press(|s: &mut App, tx: &mut Tx| open_menu(s, tx, false))
        .build(k)
        .key("app-menu")
        .preserve_focus_on_press(true);
    crate::updater::view::badge(s, k, button)
}

/// The ≡ menu under its button. From F10 or a tap of Alt (`keys`), the button takes focus first,
/// as a menu bar does on Windows: Esc gives it back there.
pub fn open_menu(s: &mut App, tx: &mut Tx, keys: bool) {
    if keys {
        tx.focus("app-menu", true);
    }
    let rows = crate::menu::popup(s);
    crate::own_menu::open(s, t::main_menu(), rows, crate::own_menu::At::Under("app-menu".into()), crate::menu::pick);
}

/// Open recent from the palette or a key: the ≡ menu, on its Open recent.
pub fn open_recent(s: &mut App, tx: &mut Tx) {
    open_menu(s, tx, true);
    crate::own_menu::show_sub(s, "open-recent");
}

/// Whether tab `id`'s menu offers Mute tab: its document has playable audio or video.
pub(crate) fn tab_can_mute(s: &App, id: u64) -> bool {
    crate::media::enabled() && s.tabs.iter().find(|t| t.id == id).and_then(|t| t.doc.as_ref()).is_some_and(|d| d.has_media())
}

fn tab_menu(s: &mut App, id: u64, p: PointerPress, _tx: &mut Tx) {
    use crate::own_menu::{Item, Rows};
    let Some(i) = s.tabs.iter().position(|t| t.id == id) else { return };
    let n = s.tabs.len();
    let reveal = crate::settings::reveal_words();
    // What the tab can do: closing others or those to its right only when there are some, the
    // split and comparing only against another tab while one with a document is active.
    let other = i != s.active && s.tab().is_some_and(|t| t.doc.is_some()) && !s.tabs[i].start;
    let can_mute = tab_can_mute(s, id);
    let muted = crate::media::tab_muted(s, id);
    // An untitled document lives only in the cache: nothing on disk to open again.
    let can_duplicate = s.tabs[i].doc.is_some() && !s.tabs[i].edit.untitled;
    let can_rename = crate::rename::can_rename_tab(s, &s.tabs[i]);
    let can_move_new = !cfg!(target_arch = "wasm32") && n > 1;
    let other_windows = if cfg!(target_arch = "wasm32") { Vec::new() } else { crate::windows::others(s) };
    let rows = Rows::new()
        .item(Item::new("close", t::close_tab()).icon(&ic::CLOSE).shortcut_of("close-tab"))
        .item_if(n > 1, Item::new("others", t::close_other_tabs()))
        .item_if(i + 1 < n, Item::new("right", t::close_tabs_right()))
        .group()
        .item_if(can_duplicate, Item::new("duplicate", t::duplicate_tab()))
        .item_if(can_move_new, Item::new("move-new-window", t::move_tab_to_new_window()))
        .item_if(
            !other_windows.is_empty(),
            Item::new("move-to-window", t::move_tab_to_window()).submenu(
                other_windows.into_iter().fold(Rows::new(), |r, (key, label)| r.item(Item::new(format!("move-win-{key}"), label))).done(),
            ),
        )
        .item_if(
            can_mute,
            Item::new("mute-tab", if muted { t::unmute_tab() } else { t::mute_tab() })
                .icon(if muted { &crate::media::SPEAKER } else { &crate::media::MUTED }),
        )
        .item_if(other, Item::new("split", t::open_in_split_view()).icon(&ic::SPLIT))
        .item_if(other, Item::new("compare", t::compare_with_current_tab()).icon(&ic::OUTLINE_PAIR))
        // A file on disk to rename or show; the browser's are held in the page (docs/plans.md).
        .item_if(can_rename, Item::new("rename", t::rename_file()).icon(&ic::EDIT))
        .item_if(cfg!(feature = "fs") && !s.tabs[i].start, Item::new("reveal", reveal).icon(&ic::FOLDER));
    #[cfg(all(feature = "agents", not(feature = "mas")))]
    let rows = if let Some(c) = crate::commands::by_id("ask-opencode").filter(|_| crate::agents::handoff::for_tab(&s.tabs[i])) {
        rows.group().item(Item::new(c.id(), c.title()).icon(&ic::MCP))
    } else {
        rows
    };
    let rows = crate::groups::tab_items(s, id, rows).group()
        .item(Item::new("orientation", crate::rail::orientation_label(s)).shortcut_of("toggle-vertical-tabs"))
        .done();
    crate::own_menu::open(s, t::close_tab(), rows, p, move |s, picked, tx| {
        if picked == "orientation" {
            crate::groups::toggle_vertical(s, tx);
            return;
        }
        if picked == "move-new-window" {
            crate::windows::move_tab_to_new_window(s, id, tx);
            return;
        }
        if let Some(key) = picked.strip_prefix("move-win-") {
            crate::windows::move_tab_to_window(s, id, key, tx);
            return;
        }
        if crate::groups::pick(s, id, picked, tx) { return; }
        let at = s.tabs.iter().position(|t| t.id == id);
        let close: Vec<u64> = match (picked, at) {
            ("close", Some(_)) => vec![id],
            ("others", Some(_)) => s.tabs.iter().map(|t| t.id).filter(|t| *t != id).collect(),
            ("right", Some(i)) => s.tabs[i + 1..].iter().map(|t| t.id).collect(),
            ("ask-opencode", Some(i)) => {
                if let Some(c) = crate::commands::by_id(picked) {
                    crate::settings::close(s);
                    s.activate(i);
                    c.run(s, tx);
                }
                Vec::new()
            }
            ("duplicate", Some(_)) => {
                crate::settings::close(s);
                s.duplicate_tab(id);
                Vec::new()
            }
            ("mute-tab", Some(_)) => {
                crate::media::toggle_tab_mute(s, id);
                Vec::new()
            }
            ("split", Some(_)) => {
                crate::split::open_with(s, id);
                Vec::new()
            }
            ("compare", Some(_)) => {
                crate::split::compare_tab(s, id);
                Vec::new()
            }
            ("rename", Some(_)) => {
                crate::rename::open_for_tab(s, id, tx);
                Vec::new()
            }
            ("reveal", Some(i)) => {
                let _ = tx.reveal_path(&s.tabs[i].path);
                Vec::new()
            }
            _ => Vec::new(),
        };
        for id in close {
            s.close_tab_id(id);
        }
        s.flush_quit(tx);
    });
}

/// A toolbar button: OpenCode's ghost-muted 28 pt square, its shortcut in the tooltip.
///
/// Every button in the window's chrome is built with `preserve_focus_on_press(true)`: as on
/// macOS, a click doesn't move keyboard focus to it (so Space still pages and pans, and a find
/// field keeps its caret), while Tab still reaches it, on macOS whatever its Keyboard navigation
/// setting (`App::tab_visits_controls` in main.rs).
fn tool(glyph: &'static Icon, help: &str, keys: String) -> IconButton {
    IconButton::new(glyph).variant(IconButtonVariant::GhostMuted).control_size(ControlSize::Large).help(help.to_string()).shortcut(keys)
}

// A certificate ribbon indicates presence. A checkmark would imply successful verification.
#[cfg(feature = "fs")]
static SIGNATURES: Icon = Icon {
    name: "certificate",
    view: 16.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-linejoin="round"><path d="M7.5 11.5H1.5V2.5H14.5V7M3.5 5.5H9M3.5 8.5H6.5M9.5 11V14.5L11 13.5L12.5 14.5V11"/><circle cx="11" cy="9" r="2.5"/></g>"#,
};

/// A one-line field in the kit's look: the go-to-page box.
fn field(key: &'static str, edit: &rune::TextEdit, placeholder: &str, w: f32, k: &Kit) -> El {
    let c = &k.c;
    text_input(edit, k.ty.ui.features(TNUM))
        .key(key)
        .single_line()
        .placeholder(placeholder.to_string(), c.text_faint)
        .w(w)
        .h(28.0)
        // The kit's 20 pt line, centred in the toolbar's 28 pt controls.
        .px(8.0)
        .py(4.0)
        .radius(k.radius.md)
        .fill(c.bg_base)
        .border(1.0, c.border_base)
        .color(c.text_base)
        .caret(c.text_base, k.selection())
}

/// The go-to-page field, "[ 12 ] of 340": in the toolbar, or a split pane's header.
/// Focus leaving closes the field without committing; only Return commits (`commands::goto_typed`).
pub fn goto_field(s: &App, k: &Kit, return_to: impl Into<String>) -> El {
    let n = if crate::overlay::active(s) {
        crate::overlay::page_count(s)
    } else {
        s.tab().map_or(0, |t| t.view.layout.len())
    };
    row()
        .center_y()
        .child(
            field("goto", &s.goto_edit, &crate::i18n::range(1, n), 64.0, k)
                .label(t::go_to_page_help().to_string())
                .on_edit(|s: &mut App| &mut s.goto_edit)
                .on_focus_change(|s: &mut App, on, _| {
                    if !on {
                        s.goto_open = false;
                    }
                }),
        )
        .child(text(t::goto_of(n)).font(k.ty.ui.features(TNUM)).color(k.c.text_muted).ml(6.0))
        // Closed, focus goes back to the page number in its place (else on to Read).
        .focus_return(return_to)
}

/// A frame too narrow for the toolbar's zoom − and +, Reading mode's button and Notes (in ⋯ then):
/// with them, its leading end would clip Reading mode's button out of sight (`tools::wide_w`).
pub fn narrow_frame(s: &App) -> bool {
    s.canvas[0] > 0.0 && s.canvas[0] < crate::tools::wide_w(s, toolbar_kit(false, s.large_icons))
}

/// Whether the active document can be edited. No document counts as editable so an empty
/// shell keeps the chrome it had.
fn active_editable(s: &App) -> bool {
    s.tab().and_then(|t| t.doc.as_ref()).is_none_or(|d| d.is_editable())
}

/// The toolbar starts with the sidebar toggle, page, Read, Undo and Redo. The tool group
/// sits in the middle (`tools.rs`), with layout, zoom, Find and ⋯ at the trailing end.
/// Empty space moves the window, and a right-click customises the group.
pub fn toolbar(s: &App, k: &Kit) -> El {
    let c = &k.c;
    let tk = toolbar_kit(k.dark, s.large_icons);
    // A narrow frame (a small window with the sidebar open) drops zoom − and + (the zoom's menu
    // and ⌘− ⌘+ stay) and Notes (in ⋯), and the page number gives way before Find and ⋯ do.
    let narrow = narrow_frame(s);
    // `lead` and `trail` size to their own buttons; equal flexible spacers flank the tool group
    // so it stays centered in the open space between them rather than standing off after Read
    // while the wider trailing controls crowd it. `lead` keeps 4 pt padding all round for focus
    // rings inside its soft clip, paired with a matching 4 pt pad on the trailing side of the
    // tool group so the visible gaps on both sides stay equal to the pixel.
    let mut lead = row().gap(2.0).center_y().shrink().min_w(0.0).py(4.0).px(4.0).clip_soft(0.0);
    let mut trail = row().gap(2.0).center_y().justify_end();
    let mut history: Option<(El, f32)> = None;
    let mut receipt = None;
    let mut width_btn = None;
    let mut group = None;
    let mut rest = None;
    if let Some(tab) = s.tab()
        && let Some(doc) = tab.doc.as_ref()
    {
        let caps = doc.capabilities();
        let editable = caps.is_editable();
        #[cfg(feature = "fs")]
        let can_sign = caps.contains(reader_core::FormatCapabilities::SIGNATURES);
        lead = lead.child(
            tool(&ic::SIDEBAR, t::sidebar(), crate::keymap::label("toggle-sidebar"))
                .pressed(s.sidebar)
                .on_press(crate::edit::toggle_sidebar)
                .build(tk)
                .key("sidebar").preserve_focus_on_press(true),
        );
        let n = tab.view.layout.len();
        // Split, each pane's header has its page (split.rs).
        if crate::split::shown(s) {
            // Comparing: Previous and Next Change, and where among them.
            lead = lead.children(crate::compare::toolbar(s, tk));
        } else if s.goto_open {
            lead = lead.child(goto_field(s, k, "page"));
        } else {
            let label = if crate::overlay::active(s) {
                format!("{} / {}", s.overlay.page + 1, crate::overlay::page_count(s))
            } else {
                let page = crate::reading::current_page(s).unwrap_or(tab.view.vis.current) + 1;
                let provisional = matches!(doc.pagination_state(), reader_core::PaginationState::Provisional { .. });
                if provisional {
                    format!("{page} / ~{n}")
                } else {
                    format!("{page} / {n}")
                }
            };
            lead = lead.child(
                Button::new(label.clone())
                    .variant(ButtonVariant::GhostMuted)
                    .control_size(ControlSize::Large)
                    // "1 / 15" reads left to right in a right-to-left window too ("15 / 1" else).
                    .label_with(move |font, ink| text(label).font(font.features(TNUM)).color(ink).dir(rune::Direction::Ltr))
                    .help(t::go_to_page_help())
                    .shortcut(crate::keymap::label("go-to-page"))
                    .on_press(|s: &mut App, tx: &mut Tx| crate::commands::open_goto(s, tx))
                    .build(tk)
                    .px(crate::tools::NUMBER_PAD).key("page").preserve_focus_on_press(true),
            );
        }
        #[cfg(feature = "fs")]
        if tab.edit.signed && can_sign {
            lead = lead.child(
                tool(&SIGNATURES, t::sig_panel_view(), crate::keymap::label("signatures"))
                    .label(t::sig_panel_view())
                    .pressed(crate::signatures::shown(s))
                    .on_press(crate::signatures::open)
                    .build(tk)
                    .key("signatures").preserve_focus_on_press(true),
            );
        }
        // Reading mode, beside where the pages are (hidden while the revision overlay replaces the pages).
        let overlaying = crate::overlay::active(s);
        if !narrow && !overlaying && !caps.is_reflowable() {
            lead = lead.child(crate::reading::view::toggle(s, tk, crate::tools::labels(s, tk)));
        }
        // Undo and Redo, each only while there's a step to take (no greyed-out buttons). They live
        // at the leading end of the left flex spacer (mirroring `width_btn` on the right) so they
        // leave no blank gap on clean documents and don't shift the centered tool group when they
        // appear; with only Redo left, Undo's place stays so Redo never slides under the pointer.
        let reading = tab.reading.on && !caps.is_reflowable();
        if !reading && editable {
            use reader_view_core::icons;

            let can_undo = crate::edit::can_undo(s);
            let can_redo = crate::edit::can_redo(s);
            if can_undo || can_redo {
                let side = crate::tools::icon_side(tk);
                let mut h = row().key("toolbar-history").gap(2.0).center_y();
                if can_undo {
                    let help = crate::agents::undo_title_now().unwrap_or_else(|| t::undo().to_string());
                    h = h.child(tool(&icons::UNDO, &help, crate::keymap::label("undo")).label(help).on_press(crate::commands::undo).build(tk).key("undo").preserve_focus_on_press(true));
                } else {
                    h = h.child(el().size(side, side).key("undo-room").a11y_hidden());
                }
                if can_redo {
                    h = h.child(tool(&icons::REDO, t::redo(), crate::keymap::label("redo")).label(t::redo()).on_press(crate::commands::redo).build(tk).key("redo").preserve_focus_on_press(true));
                }
                let w = if can_redo { 2.0 * side + 2.0 } else { side };
                history = Some((h, w));
            }
        }
        // "Saved 14:32" after a save, until the next edit (recovery.rs): lives in the left spacer
        // so saving doesn't shift the centered tool group.
        receipt = crate::recovery::receipt(s, k);
        // Reading mode: no tools, no page layout or zoom: Aa, Find and ⋯.
        if reading {
            rest = Some(Vec::new());
        } else if crate::overlay::active(s) {
            group = Some(el().grow(1.0).key("overlay-tool-spacer"));
            rest = Some(Vec::new());
        } else {
            let (g, r) = crate::tools::group(s, tk);
            group = Some(g);
            rest = Some(r);
        }
        let pct = if crate::overlay::active(s) {
            t::zoom_percent(format_args!("{}", (s.overlay.zoom * 100.0).round() as u32))
        } else {
            t::zoom_percent(format_args!("{:.0}", tab.view.user_zoom() * 100.0))
        };
        if reading {
            trail = trail.child(crate::reading::view::aa_button(s, tk));
        } else {
        // Line width lives at the trailing end of the right spacer so toggling Draw doesn't slide
        // the tool group out from under the pointer.
        if !overlaying {
            width_btn = crate::edit::markup::width_button(s, tk);
            trail = trail.child(crate::arrange::button(s, tk));
        }
        if !narrow {
            trail = trail.child(
                tool(&ic::MINUS, t::zoom_out_help(), crate::keymap::label("zoom-out"))
                    .on_press(|s: &mut App| {
                        if crate::overlay::active(s) {
                            crate::overlay::zoom_step(s, false);
                        } else {
                            s.zoom_step(false);
                        }
                    })
                    .build(tk)
                    .key("zoom-out")
                    .preserve_focus_on_press(true),
            );
        }
        trail = trail
            .child(
                Button::new(pct.clone())
                    .variant(ButtonVariant::GhostMuted)
                    .control_size(ControlSize::Large)
                    .label_with(move |font, ink| text(pct).font(font.features(TNUM)).color(ink))
                    .help(t::zoom())
                    .expanded(crate::own_menu::open_under(s, "zoom"))
                    .on_press(|s: &mut App, tx: &mut Tx| zoom_menu(s, tx))
                    .build(tk)
                    .px(crate::tools::NUMBER_PAD).key("zoom").preserve_focus_on_press(true)
                    .min_w(56.0),
            )
            .children((!narrow).then(|| {
                tool(&ic::PLUS, t::zoom_in_help(), crate::keymap::label("zoom-in"))
                    .on_press(|s: &mut App| {
                        if crate::overlay::active(s) {
                            crate::overlay::zoom_step(s, true);
                        } else {
                            s.zoom_step(true);
                        }
                    })
                    .build(tk)
                    .key("zoom-in")
                    .preserve_focus_on_press(true)
            }));
        }
        if !overlaying {
            if caps.is_reflowable() && !reading {
                trail = trail.child(crate::book_style::button(s, tk));
            }
            trail = trail
                .child(
                    tool(&ic::MAGNIFYING_GLASS, t::find(), crate::keymap::label("find"))
                        .pressed(s.search_open)
                        .on_press(|s: &mut App, tx: &mut Tx| {
                            if s.search_open {
                                crate::commands::close_search(s);
                            } else {
                                crate::commands::open_search(s, tx);
                            }
                        })
                        .build(tk)
                        .key("find").preserve_focus_on_press(true),
                );
        }
        // Notes, with how many there are; the list opens only when asked for.
        if !reading && !narrow && editable {
            let n = crate::edit::notes::count(s);
            let keys = crate::keymap::label("notes");
            let notes = if n == 0 {
                tool(&ic::COMMENT, t::notes(), keys)
                    .pressed(s.edit.nt.open)
                    .on_press(crate::edit::notes::toggle)
                    .build(tk)
            } else {
                let shown = n.to_string();
                Button::new(format!("{}, {n}", t::notes()))
                    .variant(ButtonVariant::GhostMuted)
                    .control_size(ControlSize::Large)
                    .icon(&ic::COMMENT)
                    .pressed(s.edit.nt.open)
                    .help(t::notes())
                    .shortcut(keys)
                    .label_with(move |font, ink| text(shown.clone()).font(font).color(ink))
                    .on_press(crate::edit::notes::toggle)
                    .build(tk)
            };
            trail = trail.child(notes.key("notes").preserve_focus_on_press(true));
        }
    }
    if let Some(rest) = &rest {
        trail = trail.child(crate::tools::more(s, tk, rest).build(tk, &mut Vec::new()));
    }
    let has_doc = rest.is_some();
    let mut bar = row()
        .key("toolbar-row")
        .window_drag()
        .w_full()
        .grow(1.0)
        .pl(2.0)
        .pr(6.0)
        .center_y()
        .child(lead);
    if has_doc {
        let left_min = match (&history, group.is_some()) {
            (Some((_, hw)), true) => hw + 2.0,
            (Some((_, hw)), false) => hw + 8.0,
            (None, true) => 4.0,
            (None, false) => 8.0,
        };
        let mut left_space = row()
            .key("toolbar-left-space")
            .w(0.0)
            .min_w(left_min)
            .grow(1.0)
            .center_y();
        if let Some((h, _)) = history {
            left_space = left_space.child(h);
        }
        if let Some(r) = receipt {
            left_space = left_space.child(row().key("saved-receipt-wrap").w(0.0).min_w(0.0).grow(1.0).center_y().clip_soft(0.0).child(r));
        }
        bar = bar.child(left_space);
        if let Some(g) = group {
            let right_min = if width_btn.is_some() { 4.0 + crate::tools::icon_side(tk) + 2.0 } else { 4.0 };
            let mut right_space = row()
                .key("toolbar-right-space")
                .w(0.0)
                .min_w(right_min)
                .grow(1.0)
                .center_y()
                .justify_end();
            if let Some(wb) = width_btn {
                // A separate 2 pt spacer rather than a margin so the gap survives RTL, where the
                // button's margin would move to its other side ahead of the page layout.
                right_space = right_space.child(wb).child(el().w(2.0));
            }
            bar = bar.child(g).child(el().w(4.0)).child(right_space);
        }
    }
    bar = bar.child(trail).on_secondary_press(|s: &mut App, p: PointerPress, tx: &mut Tx| {
        if s.tab().is_some_and(|t| t.doc.is_some()) {
            crate::tools::context(s, p, tx)
        }
    });
    col()
        .key("toolbar")
        // An F6 region, after the tab bar.
        .role("banner")
        .w_full()
        .h(toolbar_h(s.large_icons))
        .instant_changes()
        .child(bar)
        .child(el().key("toolbar-rule").w_full().h(1.0).fill(c.border_muted))
}

/// The zoom's menu: the fits, then a few set zooms, the one in use checked.
fn zoom_menu(s: &mut App, _tx: &mut Tx) {
    use crate::own_menu::{At, Item, Rows};
    let Some(tab) = s.tab() else { return };
    let overlaying = crate::overlay::active(s);
    let z = if overlaying { (s.overlay.zoom * 100.0).round() as u32 } else { (tab.view.user_zoom() * 100.0).round() as u32 };
    let fit = if overlaying { Fit::None } else { tab.view.fit };
    let mut rows = Rows::new()
        .item(Item::new("width", t::fit_width()).checked(fit == Fit::Width).shortcut_of("fit-width"))
        .item(Item::new("page", t::fit_page()).checked(fit == Fit::Page).shortcut_of("fit-page"))
        .group();
    for p in [50, 75, 100, 125, 150, 200, 400] {
        rows = rows.item(Item::new(p.to_string(), t::zoom_percent(p)).checked(fit == Fit::None && z == p));
    }
    crate::own_menu::open(s, t::zoom(), rows.done(), At::Under("zoom".into()), |s, picked, _| {
        if crate::overlay::active(s) {
            match picked {
                "width" => crate::overlay::fit(s, true),
                "page" => crate::overlay::fit(s, false),
                p => {
                    if let Ok(p) = p.parse::<f32>() {
                        crate::overlay::set_zoom(s, p / 100.0);
                    }
                }
            }
        } else {
            match picked {
                "width" => s.fit(Fit::Width),
                "page" => s.fit(Fit::Page),
                p => {
                    if let Ok(p) = p.parse::<f32>() {
                        s.set_zoom(p / 100.0, None);
                    }
                }
            }
        }
    });
}

/// The selection's menu, in groups: what's done with the text, then each a registry command
/// (its words, icon and keys from there, left out when it can't run now). Desktop has no bar over
/// the selection; this is where its actions are, from a right-click or the keyboard.
const SELECTION: [&[&str]; 4] = [&["copy", "copy-as-markdown", "ask-opencode-selection"], &["highlight", "underline", "strike-through", "note"], &["redact", "edit-text"], &["select-all"]];

/// The page's right-click menu: a link's Open in split view, then with text selected the
/// selection's commands (`SELECTION`, Highlight's colours beside it), else Edit text where it was
/// pressed (`local`, the view point), Select all and the fits.
pub fn page_menu_at(s: &mut App, local: (f32, f32), x: f32, y: f32, _tx: &mut Tx) {
    let Some(tab) = s.tab().filter(|t| !t.start && t.error.is_none() && t.doc.is_some() && !t.view.layout.is_empty()) else { return };
    let on_page = {
        let l = &tab.view.layout;
        let (page, pt) = l.to_page(reader_core::Point::new(tab.view.scroll[0] + local.0, tab.view.scroll[1] + local.1));
        l.sizes.get(page).filter(|sz| pt.x >= 0.0 && pt.y >= 0.0 && pt.x <= sz.w && pt.y <= sz.h).map(|_| (page, [pt.x as f64, pt.y as f64]))
    };
    open_page_menu(s, crate::own_menu::At::Point(x, y), on_page);
}

/// The selection's menu from the keyboard (the menu key, Shift+F10): under its last line,
/// scrolled into view.
pub fn selection_menu(s: &mut App, _tx: &mut Tx) {
    if let Some((x, y)) = crate::edit::markup::reveal_selection(s) {
        open_page_menu(s, crate::own_menu::At::Point(x, y), None);
    }
}

/// `edit_at`: the page and page point pressed, where Edit text opens what's there and where
/// embedded page images are hit-tested for Copy image / Save image….
fn open_page_menu(s: &mut App, at: crate::own_menu::At, edit_at: Option<(usize, [f64; 2])>) {
    use crate::own_menu::{Item, Rows};
    if !s.tab().is_some_and(|tab| !tab.start && tab.error.is_none() && tab.doc.is_some() && !tab.view.layout.is_empty()) {
        return;
    }
    let selected = crate::export::has_selection(s);
    // Hit-test embedded page images when right-clicking without an active text selection.
    let image_hit = if !selected {
        edit_at.and_then(|(page, pt)| crate::reading::images::hit_at(s, page, [pt[0] as f32, pt[1] as f32]))
    } else {
        None
    };
    let Some(tab) = s.tab() else { return };
    // A link to a page under the pointer: it can open in the other pane.
    let link = match (&at, &tab.view.nav.over_link) {
        (crate::own_menu::At::Point(..), Some(reader_core::LinkTarget::Page { page, top })) => Some((*page, *top)),
        _ => None,
    };
    let fit = tab.view.fit;
    let plugin_actions = if selected { crate::plugins::actions(s, crate::plugins::Hook::Selection) } else { Vec::new() };
    let mut rows = Rows::new().item_if(link.is_some(), Item::new("split", t::open_in_split_view()).icon(&ic::SPLIT));
    if selected {
        let color = s.edit.mk.color;
        for group in SELECTION {
            rows = rows.group();
            for id in group {
                let Some(c) = crate::commands::by_id(id).filter(|c| c.is_enabled(s)) else { continue };
                let icon = match *id {
                    "copy" => Some(&ic::OUTLINE_COPY),
                    "copy-as-markdown" => Some(&ic::CODE),
                    "ask-opencode-selection" => Some(&ic::MCP),
                    _ => c.tool.map(|(_, i)| i),
                };
                let label = if *id == "ask-opencode-selection" { c.title().to_string() } else { c.name() };
                let item = Item::new(*id, label).shortcut_of(id);
                rows = rows.item(match icon {
                    Some(i) => item.icon(i),
                    None => item,
                });
                // Highlight's colour, picked and applied at once, as the toolbar's ▾ does.
                if *id == "highlight" {
                    let swatches = crate::edit::markup::COLORS.iter().enumerate().map(|(i, (name, _))| crate::own_menu::Row::Item(Item::new(format!("colour-{i}"), name.text()).swatch(crate::edit::markup::color(i, true)).checked(i == color))).collect();
                    rows = rows.item(Item::new("colours", t::colour()).swatch(crate::edit::markup::color(color, true)).submenu(swatches));
                }
            }
        }
        if !plugin_actions.is_empty() {
            rows = rows.group();
            for action in &plugin_actions {
                rows = rows.item(Item::new(action.key.clone(), action.label.clone()).icon(&ic::EXTENSIONS));
            }
        }
    } else {
        if image_hit.is_some() {
            rows = rows
                .group()
                .item(Item::new("copy-image", t::image_copy()).icon(&ic::COPY))
                .item(Item::new("save-image", t::image_save()).icon(&ic::DOWNLOAD));
        }
        let table = !selected && edit_at.is_some_and(|(page, pt)| crate::edit::elements::table_offered(s, page, pt));
        // Changing the page's own text, from where people look for it: on the text itself.
        let editable = edit_at.is_some() && crate::commands::by_id("edit-text").is_some_and(|c| c.is_enabled(s));
        // An image copied here goes where the page was pressed (edit/picture.rs).
        let paste = edit_at.is_some() && s.edit.pi.clip.is_some() && crate::commands::has_editable_document(s);
        let has_synctex = edit_at.is_some() && crate::synctex::has_index(tab);
        rows = rows
            .group()
            .item_if(paste, Item::new("paste-image", t::paste()).icon(&ic::PHOTO))
            .item_if(has_synctex, Item::new("synctex-inverse", t::synctex_jump_to_source()).icon(&ic::CODE))
            .item_if(editable, Item::new("edit-text-here", t::markup_edit_text()).icon(&crate::edit::text_edit::ICON).shortcut_of("edit-text"))
            .item_if(editable && image_hit.is_some(), Item::new("edit-image", t::edit_image()).icon(&ic::PHOTO))
            .item_if(editable && table, Item::new("edit-table", t::edit_table()).icon(&crate::edit::table_edit::ICON))
            .item(Item::new("take-snapshot", t::take_snapshot()).icon(&crate::tools::SNAPSHOT).shortcut_of("take-snapshot"))
            .group()
            .item(Item::new("select-all", t::select_all()).shortcut_of("select-all"))
            .group()
            .item(Item::new("width", t::fit_width()).checked(fit == Fit::Width).shortcut_of("fit-width"))
            .item(Item::new("page", t::fit_page()).checked(fit == Fit::Page).shortcut_of("fit-page"));
    }
    crate::own_menu::open(s, t::copy(), rows.done(), at, move |s, picked, tx| {
        if let Some(action) = plugin_actions.iter().find(|a| a.key.as_str() == picked) {
            crate::plugins::invoke(s, action, tx);
            return;
        }
        match picked {
            "split" => {
                if let Some((page, top)) = link {
                    crate::split::open_link(s, page, top);
                }
            }
            "copy-image" => {
                if let Some(hit) = &image_hit {
                    crate::reading::images::copy_page_image(s, hit, tx);
                }
            }
            "save-image" => {
                if let Some(hit) = &image_hit {
                    crate::reading::images::save_page_image(s, hit, tx);
                }
            }
            "paste-image" => crate::edit::picture::paste_at(s, edit_at, tx),
            "take-snapshot" => crate::snapshot::open(s),
            "width" => s.fit(Fit::Width),
            "page" => s.fit(Fit::Page),
            "synctex-inverse" => {
                if let Some((page, pt)) = edit_at {
                    crate::synctex::inverse_click(s, page, pt[0] as f32, pt[1] as f32);
                }
            }
            "edit-text-here" => {
                if let Some((page, pt)) = edit_at {
                    crate::edit::markup::edit_text_at(s, page, pt);
                }
            }
            "edit-image" => {
                if let Some((page, pt)) = edit_at {
                    crate::edit::elements::edit_image_at(s, page, pt);
                }
            }
            "edit-table" => {
                if let Some((page, pt)) = edit_at {
                    crate::edit::elements::edit_table_at(s, page, pt);
                }
            }
            c if c.starts_with("colour-") => {
                if let Ok(i) = c["colour-".len()..].parse::<usize>() {
                    s.edit.mk.color = i;
                    crate::edit::markup::command(s, crate::edit::markup::Tool::Highlight);
                }
            }
            id => {
                if let Some(c) = crate::commands::by_id(id) {
                    c.run(s, tx);
                }
            }
        }
    });
}

/// OpenCode's find bar, pinned at the top right of the pages: it floats over them, so opening
/// it moves nothing. A capsule, its items concentric with it (DESIGN.md: bars and pills).
pub fn find_bar(s: &App, k: &Kit) -> Option<El> {
    if !s.search_open {
        return None;
    }
    let tab = s.tab()?;
    let c = &k.c;
    let found = &tab.search;
    let count = match (found.total(), found.position(), found.done) {
        _ if found.error.is_some() => t::find_invalid().to_string(),
        (0, _, true) if !found.query.trim().is_empty() => t::find_no_matches().to_string(),
        (0, _, _) => String::new(),
        // The match stepped to, and beside it its page (the approved mockup: a hit's page beside
        // it), in reading mode as on the pages.
        (n, Some(i), done) => {
            let page = found.current.map_or(String::new(), |(p, _)| format!(" · {}", t::find_hit_page(p + 1)));
            format!("{} / {n}{}{page}", i + 1, if done { "" } else { "+" })
        }
        (n, None, done) => format!("{n}{}", if done { "" } else { "+" }),
    };
    let hits = found.total() > 0;
    let ck = capsule_kit(k.dark);
    // No matches, and scans whose words aren't read yet (the browser build): reading them, the
    // hits showing as they're found.
    let recognise = (found.done && found.error.is_none() && !hits && !found.query.trim().is_empty() && crate::ocr::has_unread_scans(s) && crate::ocr::web_prompt(s).is_none()).then(|| {
        Button::new(t::ocr_web_find()).variant(ButtonVariant::Ghost).control_size(ControlSize::Small).on_press(crate::ocr::recognize_for_search).build(ck).key("find-recognise").preserve_focus_on_press(true)
    });
    let step = |glyph: &'static Icon, help: &str, keys: String, forward: bool| {
        IconButton::new(glyph)
            .variant(IconButtonVariant::GhostMuted)
            .help(help.to_string())
            .shortcut(keys)
            .on_press(move |s: &mut App| s.next_hit(forward))
            .build(ck)
    };
    let narrow = narrow_frame(s);
    let input = text_input(&s.search_edit, k.ty.ui)
        .key("search")
        .single_line()
        .label(t::find().to_string())
        .placeholder(t::find().to_string(), c.text_faint)
        .w(176.0)
        .shrink()
        .min_w(64.0)
        // The kit's 20 pt line centred in the box, so the text shares the card's centre line
        // with the icon, the count and the buttons.
        .h(24.0)
        .py(2.0)
        .color(c.text_base)
        .caret(c.text_base, k.selection())
        .on_edit(|s: &mut App| &mut s.search_edit)
        .on_input_change(|s: &mut App, _tx: &mut Tx| {
            let q = s.search_edit.text.clone();
            crate::edit::replace::dismiss(s);
            s.start_search(q);
        });
    // The replace row's chevron first, where the build has replace.
    let chevron = crate::edit::replace::chevron(s, ck);
    // Shown once there's a hit to step to (DESIGN.md: no greyed-out buttons); till then their room
    // stays, so the bar keeps its width and its field doesn't move as the hits come and go.
    let steps = if hits {
        vec![
            step(&CHEVRON_UP, t::previous_match(), crate::keymap::label("find-previous"), false).key("find-prev").preserve_focus_on_press(true),
            step(&ic::CHEVRON_DOWN, t::next_match(), crate::keymap::label("find-next"), true).key("find-next").preserve_focus_on_press(true),
        ]
    } else {
        let side = ck.metrics.icon_button.unwrap_or_else(|| rune_kit::IconButtonMetrics::kit(ck)).get(ControlSize::Regular).size;
        vec![el().w(side), el().w(side)]
    };
    let show_all = (!tab.reading.on).then(|| {
        if hits {
            IconButton::new(&ic::BULLET_LIST)
                .variant(IconButtonVariant::GhostMuted)
                .pressed(crate::search_sidebar::visible(s))
                .help(t::mobile_show_matches())
                .shortcut(crate::keymap::label("search-sidebar"))
                .on_press(crate::search_sidebar::toggle_from_find)
                .build(ck)
                .key("find-show-all")
                .preserve_focus_on_press(true)
        } else {
            let side = ck.metrics.icon_button.unwrap_or_else(|| rune_kit::IconButtonMetrics::kit(ck)).get(ControlSize::Regular).size;
            el().w(side)
        }
    });
    let find = row()
        .h(32.0)
        .pl(if chevron.is_some() { 4.0 } else { 10.0 })
        .pr(4.0)
        .gap(6.0)
        .center_y()
        .children(chevron)
        .child(icon(&ic::MAGNIFYING_GLASS, 14.0).color(c.icon_muted))
        .child(input)
        // A pattern that can't be searched for is said in the danger colour after its sign, in
        // the field, until it's fixed (DESIGN.md: errors).
        .child({
            let room = if narrow { 0.0 } else { count_room(tab, k) };
            if found.error.is_some() {
                row().key("find-count").shrink().min_w(room).max_w(180.0).gap(4.0).center_y().justify_end().role("alert").child(icon(&ic::CIRCLE_EXCLAMATION, 14.0).color(c.danger.fg)).child(text(count).font(k.ty.small).color(c.danger.fg).truncate().shrink().min_w(0.0))
            } else {
                row().key("find-count").shrink().min_w(room).max_w(180.0).justify_end().child(text(count).font(k.ty.small.features(TNUM)).color(c.text_faint).truncate().shrink().min_w(0.0))
            }
        })
        .children(recognise)
        .children(steps)
        .children(show_all)
        .child(
            IconButton::new(&ic::XMARK_SMALL)
                .variant(IconButtonVariant::GhostMuted)
                .help(t::close())
                .on_press(crate::commands::close_search)
                .build(ck)
                .key("find-close").preserve_focus_on_press(true),
        );
    let bar = col()
        .key("find-bar")
        .role("search")
        // Closed, focus goes back to Find (it fell to the window's last control).
        .focus_return("find")
        .shrink()
        .min_w(0.0)
        // Half the find row's 32: the replace row under it makes it taller, never rounder.
        .radius(16.0)
        .fill(c.bg_base)
        .border(1.0, c.border_base)
        .hit()
        .child(find)
        .children(crate::edit::replace::rows(s, ck, hits));
    Some(row().pin(Some(INSET), Some(INSET), Some(INSET), None).justify_end().child(k.elevate(bar, &k.elevation.floating)))
}

/// The find count's room: the widest count the tab's document shows (five-digit counts, still
/// searching, on its last page), in its tabular figures, so the bar keeps its width as the count
/// grows during a search and from one query to the next (DESIGN.md: nothing jumps). Sized to its
/// text, the bar widened, and its field moved, each time the count passed 80 pt.
fn count_room(tab: &Tab, k: &Kit) -> f32 {
    let pages = tab.doc.as_ref().map_or(1, |d| d.page_count());
    let widest = format!("88888 / 88888+ · {}", t::find_hit_page("8".repeat(pages.to_string().len())));
    rune::text::measure(&widest, &[], k.ty.small.features(TNUM), None).0.ceil().clamp(80.0, 180.0)
}

/// Quiet notes over the bottom of the pages, stacked: the first lowest, each later one above it
/// (none overlaps another), `foot` points off the bottom. They take no input and don't animate;
/// `below`, pills that do (actions that failed, `error_pill`; a scan's notice), go under them all.
pub fn pills(notes: &[String], below: Vec<El>, foot: f32, k: &Kit) -> Option<El> {
    if notes.is_empty() && below.is_empty() {
        return None;
    }
    let pill = |i: usize, words: &str| lifted(note(if i == 0 { "pill".to_string() } else { format!("pill-{i}") }, words, k), k);
    Some(col().key("pill-row").pin(Some(INSET), None, Some(INSET), Some(foot)).items_center().gap(6.0).children(notes.iter().enumerate().rev().map(|(i, w)| pill(i, w))).children(below))
}

/// A note's pill: its words, small and muted, on the base, a capsule at least 24 pt high.
pub fn note(key: String, words: &str, k: &Kit) -> El {
    let c = &k.c;
    row().key(key).role("status").min_h(24.0).py(4.0).px(10.0).radius(12.0).center().shrink().min_w(0.0).fill(c.bg_base).child(text(words.to_string()).font(k.ty.small_medium).color(c.text_muted).wrap_anywhere().align(rune::Align::Center).shrink().min_w(0.0))
}

/// An error about a field or an object, under it (DESIGN.md: errors): the warning circle and the
/// words in the danger colour. It stays until it's fixed or what it's about closes.
pub fn inline_error(key: &str, words: String, k: &Kit) -> El {
    let c = &k.c;
    row()
        .key(key.to_string())
        .role("alert")
        .gap(6.0)
        // Center the 14 pt icon on the first 12 pt line, even when the message wraps.
        .items_start()
        .child(icon(&ic::CIRCLE_EXCLAMATION, 14.0).color(c.danger.fg))
        .child(text(words).font(k.ty.small).color(c.danger.fg).wrap_anywhere().shrink().min_w(0.0).mt(1.0))
}

/// The last edit that failed atop a sidebar panel (Pages, Outline): the error's words and sign
/// and Close; it stays until the next edit works or it's closed.
pub fn panel_error(s: &App, k: &Kit) -> Option<El> {
    let e = s.edit.error.clone()?;
    Some(
        row()
            .key("edit-error")
            .w_full()
            .pl(12.0)
            .pr(4.0)
            .py(4.0)
            .gap(4.0)
            .items_start()
            .child(inline_error("edit-error-words", e, k).grow(1.0).py(2.0))
            .child(IconButton::new(&ic::XMARK_SMALL).variant(IconButtonVariant::GhostMuted).control_size(ControlSize::Small).help(t::close()).on_press(|s: &mut App| s.edit.error = None).build(k).key("edit-error-close")),
    )
}

/// An action that failed (save, print, export, replace, a page operation), for `error_pill`.
pub struct Failed {
    pub key: &'static str,
    /// What couldn't be done ("Couldn't print …").
    pub title: String,
    /// What to do, when the fix's button doesn't say it.
    pub about: Option<String>,
    /// The fix, as its button (`fix`).
    pub fix: Option<El>,
    /// A code or the engine's error, under Details.
    pub details: Option<Details>,
    pub close: fn(&mut App),
}

/// An error pill's Details: the words, whether they show, and what its button does.
pub struct Details {
    pub why: String,
    pub shown: bool,
    pub toggle: fn(&mut App),
}

/// An action that failed (DESIGN.md: errors): a pill in the status pills' place, 16 from the
/// sides, on the base surface (never filled red), the warning circle in the danger colour, what
/// happened and what to do, the fix as its button, and Close. It stays until it's closed, its fix
/// works or what it's about goes, so it has no countdown line.
pub fn error_pill(f: Failed, k: &Kit) -> El {
    let c = &k.c;
    let ck = capsule_kit(k.dark);
    let mut words = col().shrink().min_w(0.0).py(5.0).gap(2.0).child(text(f.title).font(k.ty.small_medium).color(c.text_base).wrap_anywhere().min_w(0.0));
    if let Some(about) = f.about {
        words = words.child(text(about).font(k.ty.small).color(c.text_muted).wrap_anywhere().min_w(0.0));
    }
    let mut details = None;
    if let Some(Details { why, shown, toggle }) = f.details {
        if shown {
            words = words.child(text(why).font(k.ty.small).color(c.text_faint).wrap_anywhere().key(format!("{}-why", f.key)));
        }
        details = Some(
            Button::new(if shown { t::open_hide_details() } else { t::open_details() })
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .expanded(shown)
                .on_press(toggle)
                .build(ck)
                .key(format!("{}-details", f.key)),
        );
    }
    let p = row()
        .key(f.key)
        .role("alert")
        .min_h(28.0)
        .pl(10.0)
        .pr(4.0)
        .gap(6.0)
        .radius(14.0)
        .center_y()
        .shrink()
        .min_w(0.0)
        .fill(c.bg_base)
        .child(icon(&ic::CIRCLE_EXCLAMATION, 16.0).color(c.danger.fg))
        .child(words)
        .children(f.fix)
        .children(details)
        .child(IconButton::new(&ic::XMARK_SMALL).variant(IconButtonVariant::GhostMuted).help(t::close()).on_press(f.close).build(ck).key(format!("{}-close", f.key)));
    row().w_full().px(16.0).justify_center().child(k.elevate(p, &k.elevation.floating))
}

/// An error pill's fix: its button.
pub fn fix(key: &str, label: &str, then: fn(&mut App, &mut Tx), k: &Kit) -> El {
    Button::new(label).variant(ButtonVariant::Ghost).control_size(ControlSize::Small).on_press(then).build(capsule_kit(k.dark)).key(key.to_string())
}

/// Under the find bar, 8 below it: its 32 pt row, and the replace row's when that's open.
pub fn below_find(s: &App) -> f32 {
    INSET + if crate::edit::replace::row_open(s) { 64.0 } else { 32.0 } + 8.0
}

/// A notice about the document, not an error (repaired): under the top bar, over the pages'
/// top, centred and 16 from the sides, below the find bar while that's open; neutral.
pub fn top_notice(s: &App, p: El, k: &Kit) -> El {
    #[cfg(feature = "fs")]
    let p = if p.key_ref() == Some("signed-notice") {
        if crate::signatures::shown(s) {
            return el();
        }
        // Keep the notice's own dismissal action last.
        let mut p = p;
        let view = Button::new(t::sig_panel_view())
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .on_press(crate::signatures::open)
            .build(capsule_kit(k.dark))
            .key("signed-view");
        p.children.insert(p.children.len().saturating_sub(1), view);
        p
    } else {
        p
    };
    let top = if s.search_open { below_find(s) } else { INSET };
    row().key("top-notice").role("status").pin(Some(0.0), Some(top), Some(0.0), None).px(16.0).justify_center().child(k.elevate(p, &k.elevation.floating))
}

/// A neutral notice under the top bar while a read-only non-PDF document is open: its format,
/// Convert to PDF… when the format can, and Close.
pub fn readonly_notice(s: &App, k: &Kit) -> Option<El> {
    let tab = s.tab()?;
    let doc = tab.doc.as_ref()?;
    if doc.is_pdf() || doc.is_editable() || tab.readonly_dismissed {
        return None;
    }
    let c = &k.c;
    let ck = capsule_kit(k.dark);
    let words = t::format_read_only_notice(reader_core::FormatRegistry::global().display_name(doc.format()));
    let mut p = row()
        .key("readonly-notice")
        .min_h(28.0)
        .py(2.0)
        .pl(12.0)
        .pr(4.0)
        .gap(6.0)
        .radius(14.0)
        .center()
        .shrink()
        .min_w(0.0)
        .fill(c.bg_base)
        .child(text(words).font(k.ty.small_medium).color(c.text_muted).wrap().shrink().min_w(0.0));
    if doc.capabilities().can_convert_to_pdf() {
        p = p.child(
            Button::new(t::convert_to_pdf())
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(crate::export::convert_to_pdf)
                .build(ck)
                .key("readonly-convert"),
        );
    }
    p = p.child(
        IconButton::new(&ic::XMARK_SMALL)
            .variant(IconButtonVariant::GhostMuted)
            .help(t::close())
            .on_press(|s: &mut App| {
                if let Some(t) = s.tab_mut() {
                    t.readonly_dismissed = true;
                }
            })
            .build(ck)
            .key("readonly-dismiss"),
    );
    Some(top_notice(s, p, k))
}

/// The document asked to open full screen (`/PageMode /FullScreen`): a neutral notice under the
/// top bar, as the repaired one, with the presentation it asked for and Close.
pub fn fullscreen_notice(s: &App, k: &Kit) -> Option<El> {
    if !crate::present::should_show_fullscreen_notice(s) {
        return None;
    }
    let c = &k.c;
    let ck = capsule_kit(k.dark);
    let p = row()
        .key("fullscreen-notice")
        .min_h(28.0)
        .py(2.0)
        .pl(12.0)
        .pr(4.0)
        .gap(6.0)
        .radius(14.0)
        .center()
        .shrink()
        .min_w(0.0)
        .fill(c.bg_base)
        .child(text(t::fullscreen_notice()).font(k.ty.small_medium).color(c.text_muted).wrap().shrink().min_w(0.0))
        .child(
            Button::new(t::fullscreen_notice_action())
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|s: &mut App, tx: &mut Tx| {
                    crate::present::dismiss_fullscreen_notice(s);
                    crate::present::enter(s, tx);
                })
                .build(ck)
                .key("fullscreen-notice-action"),
        )
        .child(IconButton::new(&ic::XMARK_SMALL).variant(IconButtonVariant::GhostMuted).help(t::close()).on_press(crate::present::dismiss_fullscreen_notice).build(ck).key("fullscreen-notice-close"));
    Some(top_notice(s, p, k))
}

/// A document link (`/GoToR`) that couldn't be followed: its error pill, until it's closed or a
/// link opens; a file that isn't where the link says has Choose file… as its fix.
pub fn gotor_pill(s: &App, k: &Kit) -> Option<El> {
    let title = crate::nav::gotor_notice(s)?.to_string();
    let fix = crate::nav::gotor_findable(s).then(|| fix("gotor-error-find", t::gotor_sandboxed_pick(), crate::nav::find_gotor, k));
    Some(error_pill(Failed { key: "gotor-error", title, about: None, fix, details: None, close: crate::nav::dismiss_gotor_notice }, k))
}

/// Cut a long file name or path in the middle with `…` so both ends stay readable (DESIGN.md).
pub fn ellipsize_middle(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    if max_chars < 2 {
        return String::new();
    }
    let keep = max_chars - 1;
    let head = keep.div_ceil(2);
    let tail = keep / 2;
    let start: String = text.chars().take(head).collect();
    let end: String = text.chars().skip(count.saturating_sub(tail)).collect();
    format!("{start}…{end}")
}

fn dialog_padding(k: &Kit) -> f32 {
    let dm = k.metrics.dialog.unwrap_or_else(|| rune_kit::DialogMetrics::kit(k));
    if dm.padding.is_finite() { dm.padding.max(0.0) } else { 0.0 }
}

/// Dialog header matching `rune_kit::Dialog`'s built-in header, with `wrap_anywhere` on both
/// title and description so long unbroken filenames, paths, and hostnames stay inside the card.
fn dialog_header(title: &str, description: Option<&str>, close: Option<El>, k: &Kit) -> El {
    let dm = k.metrics.dialog.unwrap_or_else(|| rune_kit::DialogMetrics::kit(k));
    let padding = dialog_padding(k);
    let title_font = dm.title.unwrap_or_else(|| {
        if description.is_some() {
            TextStyle { size: k.text_size(15.0), tracking: k.text_size(-0.13), ..k.ty.ui_medium }.lh(k.text_size(20.0))
        } else {
            k.ty.ui_medium.lh(k.text_size(16.0))
        }
    });
    let mut head = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(4.0)
        .child(text(title.to_string()).font(title_font).color(k.c.text_base).wrap_anywhere().w_full().min_w(0.0).role("heading").level(1));
    if let Some(desc) = description {
        head = head.child(text(desc.to_string()).font(k.ty.ui.lh(k.text_size(20.0))).color(k.c.text_muted).wrap_anywhere().w_full().min_w(0.0));
    }
    let mut header = row().key("header").w_full().padding(padding).items_start().child(head);
    if let Some(dismiss) = close {
        header = header.gap(8.0).child(dismiss);
    }
    header
}

/// Pinned divider footer matching `rune_kit::Dialog::footer`, placed inside `body` beside
/// `dialog_header` and a shrinking scroll column so header and footer never overlap on short
/// viewports.
pub fn dialog_footer(footer: El, k: &Kit) -> El {
    row()
        .key("footer")
        .w_full()
        .padding(dialog_padding(k))
        .items_center()
        .justify_end()
        .border_sides([k.metrics.divider_thickness.filter(|t| t.is_finite()).map_or(1.0, |t| t.max(0.0)), 0.0, 0.0, 0.0], k.c.border_base)
        .child(footer)
}

/// A `rune_kit::Dialog` without a header close button whose title and description wrap long
/// unbroken tokens inside the card while preserving `Dialog`'s accessible name and description.
/// Callers must not chain `.header(true)`, `.description(...)`, `.body_scrollable(true)`,
/// `.body_padded(true)`, or `.footer(...)` on the returned builder (use an inner shrinking scroll
/// column and [`dialog_footer`] instead).
pub fn dialog(key: impl Into<String>, title: impl Into<String>, description: Option<String>, k: &Kit) -> rune_kit::Dialog {
    let title = title.into();
    let header = dialog_header(&title, description.as_deref(), None, k);
    let mut d = rune_kit::Dialog::new(key, title).header(false).close_button(false);
    if let Some(desc) = description {
        d = d.description(desc);
    }
    d.child(header)
}

/// A `rune_kit::Dialog` with a header close button whose title and description wrap long unbroken
/// tokens inside the card while preserving `Dialog`'s accessible name, description, and dismiss
/// behaviour. Do not chain `.close_disabled(...)` or the header/body/footer setters listed on
/// [`dialog`] on the returned builder.
pub fn dialog_closable<S: 'static>(
    key: impl Into<String>,
    title: impl Into<String>,
    description: Option<String>,
    close_label: impl Into<String>,
    on_close: impl Fn(&mut S) + Clone + 'static,
    k: &Kit,
) -> rune_kit::Dialog {
    let title = title.into();
    let raw_label = close_label.into();
    let close_label = if raw_label.trim().is_empty() {
        rune::labels::label(rune::Label::Close)
    } else {
        raw_label
    };
    let dm = k.metrics.dialog.unwrap_or_else(|| rune_kit::DialogMetrics::kit(k));
    let close_size = dm.close_button_size.unwrap_or(ControlSize::Regular);
    let use_icon_button_metrics = dm.close_button_size.is_some() || k.metrics.icon_button.is_some();
    let mut dismiss = IconButton::new(k.glyph.close)
        .variant(IconButtonVariant::Ghost)
        .control_size(close_size)
        .label(close_label.clone())
        .on_press(on_close.clone())
        .build(k)
        .key("close");
    if !use_icon_button_metrics {
        let side = k.text_size(20.0);
        dismiss = dismiss.size(side, side).mt(-2.0).mr(-2.0);
    }
    let header = dialog_header(&title, description.as_deref(), Some(dismiss), k);
    let mut d = rune_kit::Dialog::new(key, title)
        .header(false)
        .close_button(false)
        .close_label(close_label)
        .on_close(on_close);
    if let Some(desc) = description {
        d = d.description(desc);
    }
    d.child(header)
}

/// A document link's next step, asked in a dialog: open a file outside this document's folder,
/// its path under the question cut in the middle; or, where files have no folders (the browser),
/// choose the file it names.
pub fn gotor_dialog(s: &App, k: &Kit, layer: &mut Vec<El>) {
    use crate::nav::PendingGoToR;
    use reader_core::gotor::Outside;
    let Some(pending) = &s.pending_gotor else { return };
    let c = &k.c;
    let (key, title, body, detail, go) = match pending {
        PendingGoToR::ConfirmOutside { display_name, resolved, reason, .. } => {
            let body = match reason {
                Outside::ParentEscape => t::gotor_confirm_body_parent(display_name),
                Outside::Absolute => t::gotor_confirm_body_absolute(display_name),
                Outside::Symlink => t::gotor_confirm_body_symlink(display_name),
            };
            let path = text(resolved.display().to_string()).font(k.ty.small).color(c.text_muted).truncate_middle().grow(1.0).shrink().min_w(0.0).key("gotor-path");
            let open = Button::new(t::gotor_confirm_open()).variant(ButtonVariant::Submit).shortcut("↩").on_press(crate::nav::confirm_gotor_outside).build(k).key("gotor-open").default_button();
            ("gotor-confirm", t::gotor_confirm_title(display_name), body, path, open)
        }
        PendingGoToR::PickSandboxed { file_name, relative_hint, .. } => {
            let name = if relative_hint.is_empty() { file_name } else { relative_hint };
            let hint = text(t::gotor_sandboxed_body_hint(name)).font(k.ty.small).color(c.text_muted).wrap_anywhere().grow(1.0).shrink().min_w(0.0).key("gotor-hint");
            let pick = Button::new(t::gotor_sandboxed_pick()).variant(ButtonVariant::Submit).shortcut("↩").on_press(crate::nav::pick_gotor_sandboxed).build(k).key("gotor-pick").default_button();
            ("gotor-find", t::gotor_sandboxed_title(file_name), t::gotor_sandboxed_body().to_string(), hint, pick)
        }
    };
    let actions = row()
        .w_full()
        .padding(16.0)
        .gap(8.0)
        .child(el().grow(1.0))
        .child(Button::new(t::cancel()).variant(ButtonVariant::Ghost).on_press(crate::nav::cancel_gotor).build(k).key("gotor-cancel"))
        .child(go);
    dialog(key, title, Some(body), k)
        .width(440.0)
        .fit()
        .open(true)
        .on_close(crate::nav::cancel_gotor)
        .child(row().w_full().px(16.0).child(detail))
        .child(actions)
        .build(k, layer);
}

/// Where a popover for something on the page goes when it is asked for beside it: there, while
/// the pages' pane has room for its `wide` points on one side of the thing or the other (Rune
/// flips it to the side with room); else under it, where Rune moves it along to stay in the
/// window. Beside a thing with room on neither side (a note's bubble on a phone) Rune narrows the
/// surface to the room there is, and a body that can't narrow, a field of a set width, ran off
/// the window's edge. `anchor` is the thing's left and right edges in the window.
pub fn beside_or_under(s: &App, anchor: [f32; 2], wide: f32, beside: Placement) -> Placement {
    if fits_beside(anchor, wide, [s.canvas_at[0], s.canvas_at[0] + s.viewport[0]]) { beside } else { Placement::BottomStart }
}

/// Rune keeps an anchored surface this far inside the window (`Anchor::DEFAULT_MARGIN`), and
/// the kit's popovers stand this far off their anchors.
const POPOVER_MARGIN: f32 = 8.0;
const POPOVER_GAP: f32 = 4.0;

/// Whether `wide` points fit on one side of `anchor` (its left and right edges) within `room`
/// (a left and a right edge), margins and the gap between them counted.
fn fits_beside(anchor: [f32; 2], wide: f32, room: [f32; 2]) -> bool {
    let need = wide + POPOVER_GAP + POPOVER_MARGIN;
    room[1] - anchor[1] >= need || anchor[0] - room[0] >= need
}

/// A pill centred in the stack and lifted, as every note.
pub fn lifted(pill: El, k: &Kit) -> El {
    row().justify_center().child(k.elevate(pill, &k.elevation.floating))
}

/// The time of a pill or toast that leaves on its own (DESIGN.md: its time left as a thin line along
/// its foot, draining linearly; hover pauses it): running until `until`, or held while the pointer is
/// on it, the line draining with it. (Replace's toast.)
pub struct Countdown {
    pub until: Option<Instant>,
    life: Duration,
    left: Duration,
    line: Tween<[f32; 2]>,
}

impl Countdown {
    pub fn new(life: Duration, now: Instant) -> Self {
        Self::run(life, life, now)
    }

    fn run(life: Duration, left: Duration, now: Instant) -> Self {
        // The line's drawn span, from the share of the time left down to nothing, linearly
        // (DESIGN.md: progress moves linearly).
        let share = left.as_secs_f32() / life.as_secs_f32();
        Countdown { until: Some(now + left), life, left, line: Tween::linear([0.0, share], [0.0, 0.0], left) }
    }

    /// The pointer on it (held) or off it (running on from what was left, a wake when it's due).
    pub fn hover(&mut self, over: bool, tx: &mut Tx) {
        let now = Instant::now();
        if over {
            if let Some(until) = self.until.take() {
                self.left = until.saturating_duration_since(now);
                let share = self.left.as_secs_f32() / self.life.as_secs_f32();
                self.line = Tween::linear([0.0, share], [0.0, share], Duration::ZERO);
            }
        } else if self.until.is_none() {
            *self = Self::run(self.life, self.left, now);
            tx.wake_after(self.left);
        }
    }

    /// The time left along the foot of a pill or toast `w` wide with `radius` corners, 2 pt in the
    /// accent, draining from its end (the start's side keeps it, mirrored right to left), as the
    /// phones' pills: drawn only, its trim moving with no layout each frame, kept inside the corners.
    pub fn line(&self, key: &str, w: f32, radius: f32, k: &Kit) -> El {
        let ends = if crate::i18n::direction() == Direction::Rtl { [w, 0.0] } else { [0.0, w] };
        let shape = Shape::new().stroke_with(vec![[ends[0], 1.0], [ends[1], 1.0]], false, 2.0, LineCap::Butt, k.c.bg_accent);
        el().key(key).pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).clip_rounded(radius).child(canvas(shape).size(w, 2.0).pin(Some(0.0), None, None, Some(0.0)).live_trim(&self.line).a11y_hidden())
    }
}

/// The sidebar beside the frame: the pages (the editor's), or the outline, rune-kit's sidebar
/// with the entry the reader is in selected.
/// Whether `sidebar` shows anything: the reader asked for it and the document is open.
pub fn sidebar_open(s: &App) -> bool {
    s.sidebar && s.tab().is_some_and(|t| t.doc.is_some())
}

pub fn sidebar(s: &App, k: &Kit, dark: bool) -> Option<El> {
    sidebar_at(s, k, dark, clamp_sidebar_w(s.sidebar_w))
}

fn sidebar_at(s: &App, k: &Kit, dark: bool, side_w: f32) -> Option<El> {
    if !sidebar_open(s) {
        return None;
    }
    let tab = s.tab()?;
    // Reading mode: Contents.
    if tab.reading.on {
        return crate::reading::view::contents(s, k, dark, side_w);
    }
    // An enabled plugin's panel.
    if s.edit.panel == crate::edit::Panel::Plugins && crate::plugins::has_panels(s) {
        return Some(crate::edit::sidebar(s, k, dark, Some(crate::plugins::panel(s, k)), side_w));
    }
    // Comparing: the Changes list.
    if s.edit.panel == crate::edit::Panel::Changes && crate::compare::active(s) {
        return Some(crate::edit::sidebar(s, k, dark, Some(crate::compare::panel(s, k, dark)), side_w));
    }
    // The document's layers.
    if crate::layers::shows(s) {
        return Some(crate::edit::sidebar(s, k, dark, Some(crate::layers::panel(s, k, dark)), side_w));
    }
    // The tool palette.
    if crate::edit::tool_palette::shows(s) {
        return Some(crate::edit::sidebar(s, k, dark, Some(crate::edit::tool_palette::panel(s, k, side_w)), side_w));
    }
    // The document's search results.
    if crate::search_sidebar::shows(s) {
        return Some(crate::edit::sidebar(s, k, dark, Some(crate::search_sidebar::panel(s, k, dark)), side_w));
    }
    if !crate::edit::shows_outline(s) {
        return Some(crate::edit::sidebar(s, k, dark, None, side_w));
    }
    use crate::edit::bookmarks;
    // A generated outline under review stands in for the document's until it's used or dropped;
    // otherwise the rows listed are the folding's or the filter's (`outline::View`).
    let preview = bookmarks::preview(s);
    let rows = |s: &App| -> usize { bookmarks::preview(s).map_or_else(|| s.tab().map_or(0, |t| t.ov.shown.len()), |p| p.shown().rows.len()) };
    let mut list = Sidebar::new().label(t::outline()).virtual_rows(
        rows(s),
        |_: &App, i| format!("o{i}").into(),
        move |s: &App, i| {
            let Some(tab) = s.tab() else { return el() };
            let editable = active_editable(s);
            let k = kit(dark);
            if let Some(p) = bookmarks::preview(s) {
                let f = p.shown();
                let Some(item) = f.rows.get(i) else { return el() };
                let (page, top) = (item.page, item.top);
                // A suggestion, not the outline yet: each entry ticked to keep it, named by its title.
                let keep = Checkbox::new(!f.off[i]).label(item.title.clone()).hide_label().on_toggle(move |s: &mut App| bookmarks::toggle(s, i)).build(k);
                let mut r = SidebarRow::new(item.title.clone()).depth(item.depth.min(u8::MAX as usize) as u8).avatar(keep).on_select(move |s: &mut App, _tx: &mut Tx| {
                    if let Some(p) = page {
                        crate::nav::jump(s, |s| s.go_to_page(p, top));
                    }
                });
                if let Some(p) = page {
                    r = r.detail((p + 1).to_string());
                }
                return outline_title_help(r.build(k).key(format!("o{i}")), &item.title);
            }
            let Some(r) = tab.ov.shown.get(i).map(|&r| r as usize) else { return el() };
            let item = &tab.outline[r];
            let page = item.page;
            let go = move |s: &mut App, tx: &mut Tx| crate::outline::press(s, r, tx.mods());
            let menu = move |s: &mut App, p: PointerPress, _: &mut Tx| bookmarks::row_menu(s, r, p);
            // The picked entries, else the one picked or it's folded into.
            let picked = crate::outline::picked(s, r, bookmarks::target(s).and_then(|p| tab.ov.listed_at(p)) == Some(i));
            if tab.ov.filtering() {
                let row = outline_title_help(filtered_row(tab, r, picked, k, dark), &item.title).on_press(go);
                let row = if editable { row.on_secondary_press(menu) } else { row };
                return row.key(format!("o{i}"));
            }
            let mut row_ = SidebarRow::new(item.title.clone()).depth(item.depth.min(u8::MAX as usize) as u8).selected(picked).on_select(go);
            if tab.ov.nested {
                row_ = row_.avatar(disclosure(tab, r, k));
            }
            if let Some(p) = page {
                row_ = row_.detail((p + 1).to_string());
            }
            let renaming = editable && s.edit.ol.renaming == Some(r);
            if renaming {
                row_ = row_.renaming(&s.edit.ol.name, |s: &mut App| &mut s.edit.ol.name, |s: &mut App, _: &mut Tx| bookmarks::rename_commit(s), |s: &mut App, _: &mut Tx| bookmarks::rename_cancel(s));
            } else if editable {
                row_ = row_
                    // A double-click with Ctrl (⌘) or Shift held picks twice; it renames nothing.
                    .on_double_click(move |s: &mut App, tx: &mut Tx| {
                        if !tx.mods().cmd && !tx.mods().shift {
                            bookmarks::rename(s, r);
                        }
                    })
                    .reorder(&s.edit.ol.reorder, i, tab.ov.shown.len(), |s: &mut App| &mut s.edit.ol.reorder, bookmarks::drop_row);
            }
            let el = row_.build(k).key(format!("o{i}"));
            if renaming {
                el.chain_on_focus_within_change(|s: &mut App, within, _| {
                    if !within {
                        bookmarks::rename_cancel(s);
                    }
                })
            } else {
                let el = outline_title_help(el, &item.title);
                if editable { el.on_secondary_press(menu) } else { el }
            }
        },
    );
    let c = &k.c;
    let note = |words: String| text(words).font(k.ty.small).color(c.text_muted).wrap().w_full();
    if let Some(p) = preview {
        // Under review: one line, in the kit's section header type and greys (`SidebarHeader`),
        // with what it is, its count and, when both sources found something, the source to make
        // it from; a caption under it with what using it replaces; a hairline; then the entries
        // to keep, and the actions under them.
        let f = p.shown();
        let (total, kept) = (f.rows.len(), p.kept());
        let said = if kept == total { t::suggested_outline_entries(total as u64) } else { t::suggested_outline_kept(kept as u64, total as u64) };
        let count = if kept == total { total.to_string() } else { format!("{kept}/{total}") };
        let title = row()
            .key("outline-suggested")
            .gap(4.0)
            .center_y()
            .shrink()
            .min_w(0.0)
            .role("heading")
            .label(format!("{}, {said}", t::suggested_outline()))
            .child(text(t::suggested_outline()).font(k.ty.text_xsmall_medium).color(c.text_muted).truncate().shrink().a11y_hidden())
            .child(text(count.clone()).font(k.ty.text_xsmall_medium).color(c.text_faint).a11y_hidden());
        let mut head = row().key("outline-head").w_full().h(28.0).gap(8.0).center_y().child(title).child(el().grow(1.0));
        // The source beside the title where it fits there, else on a line of its own under it
        // (a long title, in German), never cutting the title short.
        let mut below = None;
        if p.found.len() > 1 {
            let used = rune::text::measure(&format!("{} {count}", t::suggested_outline()), &[], k.ty.text_xsmall_medium, None).0;
            let inner = (side_w - 16.0).max(0.0);
            match source_pick(p.pick, inner - used - 12.0, k) {
                Some(pick) => head = head.child(pick),
                None => below = Some(source_segments(p.pick, inner, k)),
            }
        }
        let mut block = col().key("outline-review-head").w_full().pt(4.0).gap(4.0).child(head).children(below);
        if !tab.outline.is_empty() {
            block = block.child(text(t::outline_replaces(tab.outline.len() as u64)).font(k.ty.text_xsmall).color(c.text_faint).truncate().w_full().key("outline-replaces"));
        }
        list = list.header(block).header(rune::hairline(c.border_muted).w_full().mt(6.0));
        let cancel = Button::new(t::cancel()).variant(ButtonVariant::Ghost).on_press(bookmarks::dismiss).build(k).key("outline-cancel").w_full();
        let actions = if kept > 0 {
            col().child(Button::new(t::use_outline()).variant(ButtonVariant::Submit).shortcut("↩").on_press(bookmarks::accept).build(k).key("outline-use").w_full().default_button())
        } else {
            col().gap(6.0).child(note(t::outline_none_kept().into()).key("outline-none-kept")).child(Button::new(t::keep_all_entries()).on_press(bookmarks::keep_all).build(k).key("outline-keep-all").w_full())
        };
        list = list.footer(col().key("outline-review").w_full().gap(6.0).child(actions).child(cancel));
    } else {
        let find = IconButton::new(&ic::MAGNIFYING_GLASS)
            .variant(IconButtonVariant::GhostMuted)
            .help(t::filter())
            .shortcut(crate::keymap::label("find"))
            .on_press(|s: &mut App, tx: &mut Tx| {
                if crate::outline::filtering(s) {
                    crate::outline::filter_close(s, tx)
                } else {
                    crate::outline::filter_open(s, tx)
                }
            })
            .build(k)
            .key("outline-find");
        // Folds what's listed open, else unfolds everything. Placed first in the end-aligned row so
        // hiding it while filtering (which lists by the matches) leaves no gap and moves nothing else.
        let folds = (tab.ov.nested && !tab.ov.filtering()).then(|| {
            let open = !tab.ov.any_open();
            let (icon, name) = if open { (&ic::EXPAND, t::expand_all()) } else { (&ic::COLLAPSE, t::collapse_all()) };
            IconButton::new(icon).variant(IconButtonVariant::GhostMuted).help(name).on_press(move |s: &mut App, _tx: &mut Tx| crate::outline::set_all(s, open)).build(k).key("outline-folds")
        });
        // Its tools at the end: the switch above already says Outline.
        let mut tools = row().key("outline-tools").w_full().center_y().justify_end().children(folds).child(find);
        if active_editable(s) {
            let add = IconButton::new(&ic::PLUS)
                .variant(IconButtonVariant::GhostMuted)
                .help(t::add_bookmark())
                .shortcut(crate::keymap::label("bookmark"))
                .on_press(bookmarks::add)
                .build(k)
                .key("outline-add");
            let generate = if bookmarks::generating(s) {
                busy_icon(k, ControlSize::Regular, t::generate_outline()).key("outline-generate")
            } else {
                IconButton::new(&ic::OUTLINE_LIST_CHANGELOG).variant(IconButtonVariant::GhostMuted).help(t::generate_outline()).on_press(bookmarks::generate).build(k).key("outline-generate")
            };
            tools = tools.child(generate).child(add);
        }
        list = list.header(tools);
        // A generated outline just used: said so, with Undo, until the next edit.
        if let Some(replaced) = bookmarks::applied(s) {
            let said = if replaced { t::outline_replaced() } else { t::outline_added() };
            let undo = Button::new(t::undo()).variant(ButtonVariant::Ghost).control_size(ControlSize::Small).on_press(bookmarks::undo_applied).build(k).key("outline-undo");
            list = list.header(row().key("outline-applied").w_full().gap(6.0).center_y().child(note(said.into()).grow(1.0).shrink().min_w(0.0)).child(undo));
        }
        if crate::outline::filtering(s) {
            let field = text_input(&s.edit.ol.filter, k.ty.ui)
                .key("outline-filter")
                .single_line()
                .label(t::filter_outline_label())
                .placeholder(t::filter().to_string(), c.text_faint)
                .w_full()
                .h(24.0)
                .py(2.0)
                .px(8.0)
                .radius(k.radius.md)
                .fill(c.layer_03)
                .color(c.text_base)
                .caret(c.text_base, k.selection())
                .on_edit(|s: &mut App| &mut s.edit.ol.filter)
                .on_input_change(|s: &mut App, _tx: &mut Tx| crate::outline::filter_changed(s));
            list = list.header(field);
            if tab.ov.filtering() && tab.ov.shown.is_empty() {
                list = list.header(note(t::outline_no_matches().into()).key("outline-none"));
            }
        }
        if bookmarks::generating(s) {
            list = list.header(note(t::outline_looking().into()).key("outline-busy"));
        } else if tab.outline.is_empty() {
            list = list.header(note(t::outline_empty(crate::keymap::label("bookmark"))).key("outline-empty"));
        }
    }
    // The last edit that failed (an outline that can't be made), atop the panel until the next
    // works or it's closed (DESIGN.md: errors).
    let panel = col().key("outline").w_full().grow(1.0).min_h(0.0).children(panel_error(s, k));
    Some(crate::edit::sidebar(s, k, dark, Some(panel.child(list.build(k))), side_w))
}

/// The preview's source as segments each as wide as its own label, Headings and Contents.
fn source_segments(pick: usize, max_w: f32, k: &Kit) -> El {
    let labels = [t::outline_source_headings(), t::outline_source_contents()];
    SegmentedControl::new(&labels, Some(pick)).width(Some(segments_w(&labels, k).min(max_w))).label(t::outline_source()).on_pick(|s: &mut App, i, _tx: &mut Tx| crate::edit::bookmarks::pick_source(s, i)).build(k).key("outline-source")
}

/// How wide segments are that each just hold their label: the labels in the control's type,
/// each segment's 12 of padding a side, and the groove's 2 round them.
fn segments_w(labels: &[&str], k: &Kit) -> f32 {
    let font = TextStyle { line_height: 13.0, ..k.ty.ui };
    labels.iter().map(|l| rune::text::measure(l, &[], font, None).0.ceil() + 24.0).sum::<f32>() + 4.0
}

/// The preview's source beside the header, in `room`: its segments where they fit, else a quiet
/// menu button naming the one shown; none where neither does.
fn source_pick(pick: usize, room: f32, k: &Kit) -> Option<El> {
    use crate::edit::bookmarks;
    let labels = [t::outline_source_headings(), t::outline_source_contents()];
    if segments_w(&labels, k) <= room {
        return Some(source_segments(pick, room, k));
    }
    let shown = labels[pick.min(1)].to_string();
    // The menu button's label, its chevron and the button's own padding.
    if rune::text::measure(&shown, &[], k.ty.ui, None).0 + 12.0 + 20.0 > room {
        return None;
    }
    let button = Button::new(shown.clone())
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .help(t::outline_source())
        .label_with(move |font, ink| row().gap(2.0).center_y().child(text(shown).font(font).color(ink)).child(icon(&ic::CHEVRON_DOWN, 12.0).color(ink)))
        .on_press(move |s: &mut App| {
            use crate::own_menu::{Item, Rows};
            let rows = Rows::new().item(Item::new("0", labels[0]).checked(pick == 0)).item(Item::new("1", labels[1]).checked(pick == 1)).done();
            crate::own_menu::open(s, t::outline_source(), rows, crate::own_menu::At::Under("outline-source".into()), |s, id, _| bookmarks::pick_source(s, id.parse().unwrap_or(0)));
        })
        .build(k)
        .key("outline-source");
    Some(button)
}

/// An outline row's disclosure arrow (room for one on entries without children): a click folds
/// or unfolds it, Option-click everything below it too.
fn disclosure(tab: &crate::tab::Tab, r: usize, k: &Kit) -> El {
    if !tab.ov.has_children(r) {
        return el().size(16.0, 16.0);
    }
    let open = tab.ov.open[r];
    // The file tree's chevrons, at the icons' size and ink (the filled triangles drew about
    // 4 pt, and faint): pointing along the reading direction when folded.
    let glyph = if open { &ic::CHEVRON_DOWN } else { &ic::CHEVRON_RIGHT };
    row()
        .key("disclosure")
        .size(16.0, 16.0)
        .center()
        .role("button")
        .label(if open { t::collapse() } else { t::expand() })
        .expanded(open)
        .focusable(false)
        .child(icon(glyph, 16.0).color(k.c.icon_muted).mirror_in_rtl())
        .on_press(move |s: &mut App, tx: &mut Tx| crate::outline::toggle(s, r, tx.mods().alt))
}

/// Upper bound on tooltip characters for crafted multi-KB PDF/EPUB outline titles.
const MAX_OUTLINE_TIP_CHARS: usize = 512;

/// Shows an outline or contents row's full title in a tooltip only while its `"label"` child is
/// truncated (relies on `SidebarRow` having no `subtitle`, which keeps its text at `"label"`).
/// Replaces control characters so untrusted PDF/EPUB titles cannot inject Rune's in-band tooltip
/// row (`\u{1e}`) or keycap (`\u{1f}`) delimiters, skips whitespace-only titles, and bounds
/// pathological lengths.
pub(crate) fn outline_title_help(e: El, title: &str) -> El {
    if title.trim().is_empty() {
        return e;
    }
    let has_ctrl = title.chars().any(char::is_control);
    let over_cap = title.len() > MAX_OUTLINE_TIP_CHARS && title.chars().nth(MAX_OUTLINE_TIP_CHARS).is_some();
    if !has_ctrl && !over_cap {
        return e.help_when_descendant_truncated("label", title, None);
    }
    let mut clean = String::with_capacity(title.len().min(MAX_OUTLINE_TIP_CHARS + 4));
    for (n, c) in title.chars().enumerate() {
        if n == MAX_OUTLINE_TIP_CHARS {
            clean.push('…');
            break;
        }
        clean.push(if c.is_control() { ' ' } else { c });
    }
    if clean.trim().is_empty() {
        return e;
    }
    e.help_when_descendant_truncated("label", clean, None)
}

/// A row while the outline is filtered: matches with what matched marked, their ancestors
/// dimmed for context. Pressing goes there; the filter field keeps the focus.
fn filtered_row(tab: &crate::tab::Tab, r: usize, picked: bool, k: &Kit, dark: bool) -> El {
    let c = &k.c;
    let item = &tab.outline[r];
    let hit = tab.ov.hit[r] == 2;
    let mut title = text(item.title.clone()).key("label").font(k.ty.ui).color(if hit { c.text_base } else { c.text_faint }).truncate().grow(1.0).shrink().a11y_hidden();
    if let Some((a, b)) = tab.ov.matched(&tab.outline, r) {
        let mut span = rune::Span::new(a, b);
        span.bg = Some(rune_theme_opencode::scale("amber", dark, 9).alpha(0.40));
        span.bg_pad = 1.0;
        title = title.spans(vec![span]);
    }
    let mut e = row()
        .label(item.title.clone())
        .description(if hit { t::outline_row_matches() } else { "" }.to_string())
        .role("button")
        .focusable(true)
        .press_on_return()
        .focus_ring(2.0, -2.0, c.border_focus)
        .w_full()
        .h(28.0)
        .pl(8.0 + item.depth.min(16) as f32 * 16.0)
        .pr(8.0)
        .gap(6.0)
        .center_y()
        .radius(k.radius.md)
        .preserve_focus_on_press(true)
        .child(title);
    if let Some(p) = item.page {
        e = e.child(text((p + 1).to_string()).key("detail").font(k.ty.small).color(c.text_faint).a11y_hidden());
    }
    if picked {
        e = e.fill(c.pressed);
    }
    k.interactive(e)
}

/// The frame: the raised panel the toolbar and pages sit in, ringed in the accent while a PDF
/// is dragged over the window.
pub fn frame(s: &App, k: &Kit, sidebar: bool, notes: bool, col_h: f32, content: El) -> El {
    let c = &k.c;
    // Its contents clip to its rounded corners, as OpenCode's `overflow: hidden` does: a
    // rectangular clip let the pages' square canvas paint over the corners and the ring around
    // them. On a box of its own, since `clip_rounded` on the frame would clip its shadows too.
    let inside = col()
        .key("frame-clip")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .clip_rounded(FRAME_RADIUS)
        // With no tab, or one that couldn't open (or is locked), there's nothing for the toolbar
        // to say.
        .children(s.tab().is_some_and(|t| t.error.is_none()).then(|| toolbar(s, k)))
        .children(crate::edit::crop::row_el(s, k))
        .children(crate::scan::row_el(s, k))
        .children(crate::overlay::row_el(s, k))
        // The pages: F6's `main` region, which the keyboard can land on (a click doesn't focus
        // it), the page's keys working with it focused (keymap.rs). Its ring is the frame's, over
        // the pages (an element's own ring is under its children, which the pages cover), and
        // only for the keyboard's focus, as `:focus-visible`: a click on Open… focuses the
        // button, and as the PDF opens Rune's focus rescue hands focus from it to the pages,
        // which keep the keys but show no ring. Taken as focus arrives, so the arrows and Page
        // Down that scroll the pages don't light it.
        .child(
            col()
                .role("main")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(
                    col()
                        .key("document")
                        .role("document")
                        .label(s.tab().map_or_else(|| t::open_a_pdf().to_string(), |t| t.title.clone()))
                        .focusable(true)
                        .keyboard_focus_only()
                        .no_focus_ring()
                        .on_focus_change(|s: &mut App, on: bool, tx: &mut Tx| s.document_focused = on && tx.focus_visible())
                        .w_full()
                        .grow(1.0)
                        .min_h(0.0)
                        .child(content),
                ),
        )
        .children(active_editable(s).then(|| crate::edit::markups_list::drawer(s, k, col_h)).flatten());
    let f = col()
        .key("frame")
        .grow(1.0)
        .h_full()
        .min_w(0.0)
        .ml(if sidebar { 0.0 } else { INSET })
        .mr(if notes { 0.0 } else { INSET })
        .radius(FRAME_RADIUS)
        .fill(c.bg_base)
        .child(inside)
        // Over the contents, which would paint over a border of the frame's own.
        .children((s.drop_hover || s.document_focused).then(|| el().key("drop-ring").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).radius(FRAME_RADIUS).border(2.0, c.border_focus)));
    k.elevate(f, &k.elevation.raised)
}

/// The window's body under the band: the outline (when open) beside the frame. Everything in
/// it changes at once (Deadbolt's rule): a sidebar that slid open would resize the pages, and
/// lay them out again, on every frame of the slide.
pub fn body(s: &App, k: &Kit, dark: bool, window: (f32, f32), body_y: f32, content: El) -> El {
    let open = sidebar_open(s);
    // Notes on the right (`edit::notes`), as the pages and outline are on the left.
    let notes = active_editable(s).then(|| crate::edit::notes::sidebar(s, k)).flatten();
    let width = if notes.is_some() { SIDEBAR_W } else { 0.0 };
    #[cfg(feature = "fs")]
    let (notes, width) = if let Some(panel) = crate::signatures::panel(s, k) {
        // A narrow frame cannot give up another column and still fit its toolbar.
        let side = open.then(|| sidebar_w_in(s.sidebar_w, window.0, 0.0));
        let available = viewport_in_with(window, side, false, s.large_icons, 1.0)[0];
        let w = 356.0_f32.min((window.0 - INSET * 2.0).max(0.0));
        if available - w < 460.0 {
            let sheet = col().pin(None, Some(INSET), Some(INSET), Some(INSET)).w(w).fill(k.c.layer_01).radius(FRAME_RADIUS).child(panel);
            (Some(k.elevate(sheet, &k.elevation.overlay)), 0.0)
        } else {
            (Some(panel.w(w)), w)
        }
    } else {
        (notes, width)
    };
    let side_w = if open { sidebar_w_in(s.sidebar_w, window.0, width) } else { 0.0 };
    let side = sidebar_at(s, k, dark, side_w);
    let shown = side.is_some();
    let right = width > 0.0;
    let col_h = (window.1 - body_y - INSET * 2.0 - toolbar_h(s.large_icons)).max(0.0);
    let resize = resize(s, window, shown, width, col_h);
    let edges = crate::viewer::edge_bars(s, window, body_y, right, shown.then_some(side_w));
    let grip = shown.then(|| sidebar_grip(side_w, window, width, col_h));
    // Place the grip above the sidebar and frame, yet below a floating signatures overlay sheet.
    let body = row().key("body").w_full().grow(1.0).min_h(0.0).pt(INSET).pb(INSET).instant_changes().children(side).child(frame(s, k, shown, right, col_h, content)).children(grip).children(notes).children(edges).children(resize);
    // Under Settings: Tab doesn't walk into the toolbar and pages it covers.
    if s.settings.open { body.inert() } else { body }
}

/// The sidebar's edge, dragged to widen it so long outline titles read whole; a double click
/// puts it back. The pages take their new size in the same frame as the sidebar: left to
/// `resize`'s mount, they lagged it by a frame and the drag looked jagged.
fn sidebar_grip(side_w: f32, window: (f32, f32), right_width: f32, col_h: f32) -> El {
    const GRIP: f32 = 8.0;
    let rtl = crate::i18n::direction() == Direction::Rtl;
    // Rune mirrors start/end pins under RTL, so the grip stays on the sidebar's inner edge.
    el().key("sidebar-grip")
        .pin(Some(side_w - GRIP * 0.5), Some(0.0), None, Some(0.0))
        .w(GRIP)
        .cursor(rune::Cursor::ResizeColumn)
        .role("separator")
        .label(t::mobile_resize_sidebar())
        .pointer_buttons([rune::PointerButton::Primary])
        .touch_drags_at_once()
        .touch_drag_axis(true)
        .on_drag(move |s: &mut App, d: &mut rune::Drag, tx: &mut Tx| {
            let max_w = sidebar_max_w(window.0, right_width);
            let next = match d.phase {
                rune::Phase::Down if d.clicks == 2 => {
                    d.set_data_xy([s.sidebar_w, 0.0]);
                    d.data = SIDEBAR_W;
                    Some(SIDEBAR_W)
                }
                rune::Phase::Down => {
                    d.set_data_xy([s.sidebar_w, 0.0]);
                    d.data = side_w;
                    return;
                }
                rune::Phase::Up if d.cancelled() => Some(d.data_xy()[0]),
                rune::Phase::Move | rune::Phase::Up => {
                    if max_w <= SIDEBAR_MIN_W {
                        None
                    } else {
                        let dx = if rtl { -d.dx } else { d.dx };
                        // Whole points: a sub-point move would lay the outline's titles out again for nothing.
                        let target = (d.data + dx).round().clamp(SIDEBAR_MIN_W, max_w);
                        // Skip when the effective width wouldn't change, so a click (even with
                        // slight vertical jitter) while clamped to a narrow window does not
                        // overwrite a wider saved preference; dragging back to dx == 0 still
                        // restores the start width because the effective width changed meanwhile.
                        let current = sidebar_w_in(s.sidebar_w, window.0, right_width);
                        ((target - current).abs() > f32::EPSILON).then_some(target)
                    }
                }
            };
            if let Some(next) = next && (s.sidebar_w - next).abs() > f32::EPSILON {
                s.sidebar_w = next;
                if let Some(canvas) = canvas_for(s, window, true, right_width, col_h) {
                    s.canvas = canvas;
                    crate::split::arrange_with_scale(s, Some(tx.scale()));
                }
                tx.instant();
            }
            if d.phase == rune::Phase::Up && !d.cancelled() && (s.sidebar_w - d.data_xy()[0]).abs() > f32::EPSILON {
                s.mark_dirty();
            }
        })
}

/// Why a document couldn't be opened, as a person reads it: worked out once, when it failed
/// (`Failure::of`). The engine's error itself is behind Details, and in the log (boot.rs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Missing,
    Denied,
    Folder,
    Empty,
    NotPdf,
    Damaged,
    Truncated,
    Unreadable,
    Drm,
    FormatDisabled(Option<reader_core::FormatId>),
    DamagedFormat(Option<reader_core::FormatId>),
}

impl Failure {
    /// From the engine's error (`code: message`) or a look at the file: gone, not this user's to
    /// read, a folder, empty, no PDF header in its first 1024 bytes, DRM-protected, its format
    /// turned off, cut short before any of its pages, else damaged past what the engine repairs.
    pub fn of(path: &std::path::Path, error: &str) -> Failure {
        if error.starts_with("drm_protected:") {
            return Failure::Drm;
        }
        if error.starts_with("format_disabled:") {
            return Failure::FormatDisabled(reader_core::parse_format_error_code(error).and_then(reader_core::FormatId::from_code));
        }
        if error.starts_with("invalid_document:") {
            return Failure::DamagedFormat(reader_core::parse_format_error_code(error).and_then(reader_core::FormatId::from_code));
        }
        match crate::files::probe(path) {
            crate::files::Probe::Missing => Failure::Missing,
            crate::files::Probe::Denied => Failure::Denied,
            crate::files::Probe::Folder => Failure::Folder,
            crate::files::Probe::Empty => Failure::Empty,
            crate::files::Probe::NotPdf => path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(crate::files::registered_format_for_name)
                .map_or(Failure::NotPdf, |meta| Failure::DamagedFormat(Some(meta.id))),
            crate::files::Probe::Unreadable => Failure::Unreadable,
            crate::files::Probe::Pdf if error.starts_with("io:") => Failure::Unreadable,
            crate::files::Probe::Pdf if error.starts_with("truncated:") => Failure::Truncated,
            crate::files::Probe::Pdf => Failure::Damaged,
            crate::files::Probe::Document(_) if error.starts_with("io:") => Failure::Unreadable,
            crate::files::Probe::Document(id) => Failure::DamagedFormat(Some(id)),
        }
    }

    fn words(self) -> String {
        match self {
            Failure::Missing => t::open_missing().to_string(),
            Failure::Denied => t::open_denied().to_string(),
            Failure::Folder => t::open_folder().to_string(),
            Failure::Empty => t::open_empty().to_string(),
            Failure::NotPdf => t::open_not_pdf().to_string(),
            Failure::Damaged => t::open_damaged().to_string(),
            Failure::Truncated => t::open_truncated().to_string(),
            Failure::Unreadable => t::open_unreadable().to_string(),
            Failure::Drm => t::open_drm_body().to_string(),
            Failure::FormatDisabled(Some(id)) => t::open_format_disabled(reader_core::FormatRegistry::global().display_name(id)),
            Failure::FormatDisabled(None) => t::open_format_disabled_generic().to_string(),
            Failure::DamagedFormat(Some(id)) => t::open_damaged_format(reader_core::FormatRegistry::global().display_name(id)),
            Failure::DamagedFormat(None) => t::open_damaged_document().to_string(),
        }
    }
}

/// A document that couldn't be opened, where the pages would be: its name, why in words, and the
/// engine's error under Details.
pub fn failed(tab: &crate::tab::Tab, error: &str, k: &Kit) -> El {
    let c = &k.c;
    let id = tab.id;
    let why = tab.failure.unwrap_or(Failure::Unreadable).words();
    let action = match tab.failure {
        Some(Failure::FormatDisabled(format)) => {
            let meta = format.and_then(|f| reader_core::FormatRegistry::global().all_meta().into_iter().find(|m| m.id == f));
            if let Some(meta) = meta {
                let (fid, settings_id, name) = (meta.id, meta.settings_id, meta.display_name);
                let path = tab.path.clone();
                Some(
                    Button::new(t::open_format_enable(name))
                        .variant(ButtonVariant::Submit)
                        .control_size(ControlSize::Regular)
                        .on_press(move |s: &mut App| {
                            crate::config::set_format_enabled(fid, settings_id, true);
                            if let Some(t) = s.tabs.iter_mut().find(|t| t.id == id) {
                                t.error = None;
                                t.failure = None;
                                t.details = false;
                                t.readonly_dismissed = false;
                            }
                            s.start_open(id, path.clone());
                        })
                        .build(k)
                        .key("failed-enable-format"),
                )
            } else {
                Some(
                    Button::new(t::open_format_settings())
                        .variant(ButtonVariant::Submit)
                        .control_size(ControlSize::Regular)
                        .on_press(|s: &mut App, tx: &mut Tx| crate::settings::open_at(s, crate::plugins::settings::PAGE.id, tx))
                        .build(k)
                        .key("failed-open-settings"),
                )
            }
        }
        _ => None,
    };
    let details = Button::new(if tab.details { t::open_hide_details() } else { t::open_details() })
        .variant(ButtonVariant::GhostMuted)
        .expanded(tab.details)
        .on_press(move |s: &mut App| {
            if let Some(t) = s.tabs.iter_mut().find(|t| t.id == id) {
                t.details = !t.details;
            }
        })
        .build(k)
        .key("failed-details");
    col()
        .key("failed")
        .w_full()
        .h_full()
        .center()
        .px(24.0)
        .gap(6.0)
        .child(text(t::cant_open(&tab.title)).font(TITLE).color(c.text_base).wrap_anywhere().align(rune::Align::Center).w_full().min_w(0.0).max_w(520.0))
        .child(text(why).font(k.ty.ui).color(c.text_muted).wrap().align(rune::Align::Center).w_full().min_w(0.0).max_w(420.0))
        .child(el().h(6.0))
        .children(action)
        .child(details)
        .children(tab.details.then(|| text(error.to_string()).font(k.ty.small).color(c.text_faint).wrap_anywhere().align(rune::Align::Center).w_full().min_w(0.0).max_w(520.0).key("failed-why")))
}

/// The caption buttons' symbols (Windows, frameless Linux): whichever of white and black reads
/// better over the band, as OpenCode judges it.
pub fn caption(k: &Kit) -> Color {
    if k.c.bg_deep.luminance() < 0.179 { Color::WHITE } else { Color::BLACK }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A popover asked for beside something on the page stays beside it while one side of it has
    /// the room, and goes under it when neither has: a note's bubble on a phone, which ran off the
    /// window's right edge with its field and its Done button cut.
    #[test]
    fn a_popover_goes_under_what_has_no_room_beside_it() {
        // A 280-point bubble for a 20-point marker in a 1280-point pane: room on the right.
        assert!(fits_beside([420.0, 440.0], 280.0, [0.0, 1280.0]));
        // By the pane's right edge: room on the left, where Rune flips it.
        assert!(fits_beside([1240.0, 1260.0], 280.0, [0.0, 1280.0]));
        // The marker of the user's screenshot, in a 412-point phone: room on neither side.
        assert!(!fits_beside([188.0, 208.0], 280.0, [0.0, 412.0]));
        // Just enough is enough: the bubble, the gap to its anchor, the margin Rune keeps.
        assert!(fits_beside([100.0, 120.0], 280.0, [0.0, 412.0]));
        assert!(!fits_beside([100.0, 121.0], 280.0, [0.0, 412.0]));
    }

    fn three_page_pdf() -> Vec<u8> {
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offsets = vec![0usize];
        let mut push_obj = |body: &[u8]| {
            offsets.push(pdf.len());
            pdf.extend_from_slice(body);
        };
        push_obj(b"1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n");
        push_obj(b"2 0 obj << /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >> endobj\n");
        push_obj(b"3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] >> endobj\n");
        push_obj(b"4 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] >> endobj\n");
        push_obj(b"5 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] >> endobj\n");
        let xref = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes());
        for off in &offsets[1..] {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(format!("trailer << /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", offsets.len()).as_bytes());
        pdf
    }

    fn test_app_with_outline() -> App {
        let doc = reader_core::Document::from_bytes(three_page_pdf(), None).expect("open 3-page pdf");
        let sizes = std::sync::Arc::new(doc.page_sizes_quick(&[]).0);
        let mut app = crate::app::init();
        app.viewport = [960.0, 760.0];
        app.canvas = [1200.0, 800.0];
        app.scale = 1.0;
        app.sidebar = true;
        app.edit.panel = crate::edit::Panel::Outline;
        let mut tab = crate::tab::Tab::new(1, std::path::PathBuf::from("test.pdf"));
        tab.doc = Some(doc);
        tab.outline = vec![
            crate::tab::OutlineRow { depth: 0, title: "Intro".into(), page: Some(0), top: None, open: true, action: None },
            crate::tab::OutlineRow { depth: 0, title: "Chapter 2".into(), page: Some(1), top: None, open: true, action: None },
            crate::tab::OutlineRow { depth: 0, title: "Chapter 3".into(), page: Some(2), top: None, open: true, action: None },
        ];
        tab.ov.rebuild(&tab.outline, false);
        tab.view.layout = crate::layout::Layout::new(sizes, 1.0, app.viewport, app.scale);
        tab.view.placed = true;
        tab.view.viewport = app.viewport;
        tab.view.vis = crate::tiles::vis_key(&tab.view, app.viewport, app.scale);
        app.tabs = vec![tab];
        app.active = 0;
        app
    }

    fn click(rt: &mut rune::Runtime<App>, x: f32, y: f32) {
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
    }

    fn press_key(rt: &mut rune::Runtime<App>, key: rune::Key) {
        rt.key(rune::KeyEvent { key, mods: rune::Mods::default() });
        rt.frame(1.0 / 60.0);
    }

    /// #830: clicking the Page grid toolbar button enters grid view with the button pressed, and
    /// clicking it again returns to the previous view state (Single, TwoUp, Cover, and per pane
    /// in a same-document split) and clears the pressed state.
    #[test]
    fn toolbar_page_grid_button_toggles_and_shows_pressed_state() {
        fn view(s: &App, _: &mut rune::Cx<App>) -> El {
            col().w_full().h_full().child(toolbar(s, kit(false)).w(s.canvas[0]))
        }
        fn press_grid(rt: &mut rune::Runtime<App>) {
            let (x, y) = rt.find("tool-page-grid").expect("page-grid toolbar button");
            click(rt, x, y);
        }
        fn snap(s: &App) -> (crate::layout::Arrange, f32, crate::tab::Fit, bool, [f32; 2]) {
            let v = &s.tab().unwrap().view;
            (v.layout.arrange, v.layout.zoom, v.fit, v.per_row_locked, v.scroll)
        }

        let mut app = test_app_with_outline();
        app.tool_ids = Some(vec!["page-grid".into()]);
        let mut rt = rune::Runtime::new(app, view, (1200.0, 800.0), rune::Env::new(false, 1.0));
        rt.frame(0.0);

        for (per_row, cover) in [(1u8, false), (2, false), (2, true)] {
            rt.update(|s, _| {
                crate::arrange::set(s, per_row);
                if s.tab().unwrap().view.layout.arrange.cover != cover && per_row > 1 {
                    crate::arrange::toggle_cover(s);
                }
                let vp = s.viewport;
                s.tab_mut().unwrap().view.pan([0.0, 180.0], false, vp, 1.0);
            });
            rt.frame(1.0 / 60.0);
            let before = snap(&rt.state);
            assert_eq!((before.0.per_row, before.0.cover), (per_row, cover));
            assert!(!crate::tools::pressed(&rt.state, "page-grid"));

            press_grid(&mut rt);
            assert!(crate::arrange::grid(&rt.state));
            assert!(crate::tools::pressed(&rt.state, "page-grid"));

            press_grid(&mut rt);
            assert!(!crate::arrange::grid(&rt.state));
            assert!(!crate::tools::pressed(&rt.state, "page-grid"));
            assert_eq!(snap(&rt.state), before);
        }

        // Same-document split: pane 0 stays Cover, pane 1 switches to Single, each toggles alone.
        rt.update(|s, _| {
            crate::split::toggle(s);
            crate::split::pick_this(s);
            crate::arrange::set(s, 1);
        });
        rt.frame(1.0 / 60.0);
        let pane1_before = snap(&rt.state);
        assert_eq!(pane1_before.0.per_row, 1);
        press_grid(&mut rt);
        assert!(crate::tools::pressed(&rt.state, "page-grid"));

        rt.update(|s, _| crate::split::focus(s, 0));
        rt.frame(1.0 / 60.0);
        let pane0_before = snap(&rt.state);
        assert_eq!((pane0_before.0.per_row, pane0_before.0.cover), (2, true));
        assert!(!crate::tools::pressed(&rt.state, "page-grid"));
        press_grid(&mut rt);
        assert!(crate::tools::pressed(&rt.state, "page-grid"));
        press_grid(&mut rt);
        assert_eq!(snap(&rt.state), pane0_before);

        rt.update(|s, _| crate::split::focus(s, 1));
        rt.frame(1.0 / 60.0);
        assert!(crate::tools::pressed(&rt.state, "page-grid"));
        press_grid(&mut rt);
        assert_eq!(snap(&rt.state), pane1_before);
        assert!(!crate::tools::pressed(&rt.state, "page-grid"));

        // Invoking Page grid from Reading mode over an underlying grid leaves Reading mode and
        // shows the grid (keeping its page) instead of toggling it closed; while reading, Page
        // grid does not report as pressed/shown.
        crate::config::with_test("", || {
            let cmd = crate::commands::by_id("page-grid").expect("page-grid command");
            rt.update(|s, tx| {
                crate::split::separate(s);
                cmd.run(s, tx);
                assert!(crate::arrange::grid_shown(s));
                s.go_to_page(2, None);
                s.tab_mut().unwrap().reading.on = true;
                assert!(!crate::arrange::grid_shown(s));
                assert!(!crate::tools::pressed(s, "page-grid"));
                cmd.run(s, tx);
            });
            assert!(!crate::reading::active(&rt.state));
            assert!(crate::arrange::grid_shown(&rt.state));
            assert!(crate::tools::pressed(&rt.state, "page-grid"));
            assert_eq!(rt.state.tab().unwrap().view.current, Some(2));
        });
    }

    #[test]
    fn toolbar_undo_and_redo_buttons_reverse_and_reapply_edits() {
        use crate::edit::{apply, can_redo, can_undo};
        use reader_ops::edit::Op;

        fn view(s: &App, _: &mut rune::Cx<App>) -> El {
            col()
                .w_full()
                .h_full()
                .child(toolbar(s, kit(false)).w(s.canvas[0]))
        }
        fn press(rt: &mut rune::Runtime<App>, key: &str) {
            let (x, y) = rt.find(key).expect("history button");
            click(rt, x, y);
        }
        fn widths(s: &App) -> [f32; 2] {
            let sizes = &s.tab().unwrap().view.layout.sizes;
            [sizes[0].w, sizes[1].w]
        }

        let mut rt = rune::Runtime::new(
            test_app_with_outline(),
            view,
            (1200.0, 800.0),
            rune::Env::new(false, 1.0),
        );
        rt.frame(0.0);
        // Nothing to take back or do again: neither shows (no greyed-out buttons).
        assert!(rt.find("undo").is_none() && rt.find("redo").is_none());

        // Rotate different pages so the visible page sizes identify each step.
        for page in [0, 1] {
            rt.update(|s, _| {
                let op = Op::Rotate {
                    pages: vec![page],
                    degrees: 90,
                    absolute: false,
                };
                apply(s, op).expect("rotate page");
            });
        }
        rt.frame(1.0 / 60.0);
        assert_eq!(widths(&rt.state), [800.0, 800.0]);
        assert!(can_undo(&rt.state) && !can_redo(&rt.state));
        assert!(rt.find("undo").is_some() && rt.find("redo").is_none());
        press(&mut rt, "undo");
        assert_eq!(widths(&rt.state), [800.0, 600.0]);
        assert!(can_undo(&rt.state) && can_redo(&rt.state));
        let redo_at = rt.find("redo").expect("redo");
        press(&mut rt, "undo");
        assert_eq!(widths(&rt.state), [600.0, 600.0]);
        assert!(!can_undo(&rt.state) && can_redo(&rt.state));
        // Undo gone, its place kept: Redo hasn't moved under the pointer.
        assert!(rt.find("undo").is_none() && rt.find("undo-room").is_some());
        assert_eq!(rt.find("redo"), Some(redo_at));
        press(&mut rt, "redo");
        assert_eq!(widths(&rt.state), [800.0, 600.0]);
        assert!(can_undo(&rt.state) && can_redo(&rt.state));
        press(&mut rt, "redo");
        assert_eq!(widths(&rt.state), [800.0, 800.0]);
        assert!(can_undo(&rt.state) && !can_redo(&rt.state));

        rt.update(|s, _| s.tab_mut().unwrap().reading.on = true);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("undo").is_none() && rt.find("redo").is_none());
        rt.update(|s, _| s.tab_mut().unwrap().reading.on = false);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("undo").is_some() && rt.find("redo").is_none());
        press(&mut rt, "text-box-arrow");
        assert_eq!(rt.state.own_menu.take().unwrap().item_ids(), ["fonts", "sizes", "colours", "sample-style"]);
        rt.update(|s, _| s.canvas = [380.0, 800.0]);
        rt.frame(1.0 / 60.0);
        assert!(narrow_frame(&rt.state));
        assert!(rt.find("undo").is_some());
    }

    #[test]
    fn toolbar_large_icons_toggles_from_context_menu_and_scales_toolbar() {
        crate::config::with_test("", || {
            fn view(s: &App, cx: &mut rune::Cx<App>) -> El {
                let k = kit(false);
                let mut layer = Vec::new();
                let under = match s.own_menu.as_ref().map(|o| o.at.clone()) {
                    Some(crate::own_menu::At::Under(key)) => cx.window_layout_with(key.as_str(), |r| r),
                    _ => None,
                };
                crate::own_menu::layer(s, k, under, Some(s.canvas[0]), &mut layer);
                let base = col()
                    .w_full()
                    .h_full()
                    .child(toolbar(s, k).w(s.canvas[0]))
                    .children(crate::tools::grid_el(s, k));
                rune_kit::root(base, layer)
            }
            let rect = |rt: &rune::Runtime<App>, key: &str| rt.presented(key).expect(key).0;

            let mut rt = rune::Runtime::new(test_app_with_outline(), view, (1200.0, 800.0), rune::Env::new(false, 1.0));
            rt.frame(0.0);
            assert!(!rt.state.large_icons);
            assert_eq!(rect(&rt, "toolbar")[3], TOOLBAR_H);
            let default_btn = rect(&rt, "sidebar");
            assert_eq!((default_btn[2], default_btn[3]), (28.0, 28.0));

            // Right-click empty space in the toolbar: Large icons sits beside Customize toolbar… and Show tool labels.
            let row_r = rect(&rt, "toolbar-row");
            let (rx, ry) = (row_r[0] + row_r[2] * 0.5, row_r[1] + row_r[3] * 0.5);
            rt.secondary_down(rx, ry);
            rt.secondary_up(rx, ry);
            rt.frame(1.0 / 60.0);
            assert_eq!(rt.state.own_menu.as_ref().expect("toolbar menu").item_ids(), ["customize", "labels", "large-icons"]);

            // Pick Large icons: scales toolbar height, icons (2× glyph size), buttons and active toggles, and persists.
            let (mx, my) = rt.find("own-menu-large-icons").expect("large-icons menu item");
            click(&mut rt, mx, my);
            assert!(rt.state.large_icons);
            assert_eq!(crate::config::switch("toolbar.large-icons"), Some(true));
            assert!(crate::config::problems().is_empty());
            assert_eq!(rect(&rt, "toolbar")[3], TOOLBAR_H_LARGE);
            let large_btn = rect(&rt, "sidebar");
            assert_eq!((large_btn[2], large_btn[3]), (TOOLBAR_BTN_LARGE, TOOLBAR_BTN_LARGE));
            assert_eq!(toolbar_kit(false, true).metrics.icon_button.unwrap().large.icon, TOOLBAR_ICON_LARGE);
            assert_eq!(toolbar_on_kit(false, true).metrics.icon_button.unwrap().large.icon, TOOLBAR_ICON_LARGE);
            assert_eq!(viewport_in((1200.0, 800.0), false, false, false)[1] - viewport_in((1200.0, 800.0), false, false, true)[1], TOOLBAR_H_LARGE - TOOLBAR_H);

            // An active tool keeps the large button height too.
            rt.update(|s, _| crate::edit::markup::set_tool(s, crate::edit::markup::Tool::Highlight));
            rt.frame(1.0 / 60.0);
            assert_eq!(rect(&rt, "tool-highlight")[3], TOOLBAR_BTN_LARGE);

            // Reloading config picks up toolbar.large-icons = true on a fresh App.
            let mut reloaded = test_app_with_outline();
            crate::tools::load(&mut reloaded);
            assert!(reloaded.large_icons);

            // Customize toolbar… also offers Large icons and toggling off clears the setting back to default.
            rt.update(|s, _| crate::tools::customize(s));
            rt.frame(1.0 / 60.0);
            let (cx, cy) = rt.find("tools-large-icons").expect("customizer large-icons checkbox");
            click(&mut rt, cx, cy);
            assert!(!rt.state.large_icons);
            assert_eq!(crate::config::switch("toolbar.large-icons"), None);
            assert_eq!(rect(&rt, "toolbar")[3], TOOLBAR_H);
            let restored = rect(&rt, "sidebar");
            assert_eq!((restored[2], restored[3]), (28.0, 28.0));
        });
    }

    #[test]
    fn toolbar_group_stays_centered_between_ends_in_default_and_large_icons() {
        crate::config::with_test("", || {
            fn view(s: &App, cx: &mut rune::Cx<App>) -> El {
                let k = kit(false);
                let mut layer = Vec::new();
                let under = match s.own_menu.as_ref().map(|o| o.at.clone()) {
                    Some(crate::own_menu::At::Under(key)) => cx.window_layout_with(key.as_str(), |r| r),
                    _ => None,
                };
                crate::own_menu::layer(s, k, under, Some(s.canvas[0]), &mut layer);
                rune_kit::root(col().w_full().h_full().child(toolbar(s, k).w(s.canvas[0])), layer)
            }
            fn view_rtl(s: &App, cx: &mut rune::Cx<App>) -> El {
                let k = kit(false);
                let mut layer = Vec::new();
                let under = match s.own_menu.as_ref().map(|o| o.at.clone()) {
                    Some(crate::own_menu::At::Under(key)) => cx.window_layout_with(key.as_str(), |r| r),
                    _ => None,
                };
                crate::own_menu::layer(s, k, under, Some(s.canvas[0]), &mut layer);
                rune_kit::root(col().dir(rune::Direction::Rtl).w_full().h_full().child(toolbar(s, k).w(s.canvas[0])), layer)
            }
            let rect = |rt: &rune::Runtime<App>, key: &str| rt.presented(key).expect(key).0;
            let assert_centered = |rt: &rune::Runtime<App>, last_lead: &str, ctx: &str| {
                let lead_end = rect(rt, last_lead);
                let group = rect(rt, "tool-group");
                let trail_start = rect(rt, "page-layout");
                let left_gap = group[0] - (lead_end[0] + lead_end[2]);
                let right_gap = trail_start[0] - (group[0] + group[2]);
                assert!(left_gap >= 7.5 && right_gap >= 7.5, "{ctx}: gaps too small (left={left_gap:.1}, right={right_gap:.1})");
                assert!((left_gap - right_gap).abs() <= 1.0, "{ctx}: asymmetric gaps (left={left_gap:.1}, right={right_gap:.1})");
            };
            fn a11y_node<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
                if v.get("key").and_then(|k| k.as_str()) == Some(key) {
                    return Some(v);
                }
                v.get("children")?.as_array()?.iter().find_map(|c| a11y_node(c, key))
            }
            let assert_history_a11y = |rt: &rune::Runtime<App>, undo: bool, redo: bool, ctx: &str| {
                let tree = rt.accessibility_json();
                assert!(a11y_node(&tree, "undo-room").is_none(), "{ctx}: undo-room should not be in the accessibility tree");
                assert!(a11y_node(&tree, "redo-room").is_none(), "{ctx}: redo-room should not be in the accessibility tree");
                assert_eq!(a11y_node(&tree, "undo").is_some(), undo, "{ctx}: undo button in accessibility tree");
                assert_eq!(a11y_node(&tree, "redo").is_some(), redo, "{ctx}: redo button in accessibility tree");
            };

            let mut app = test_app_with_outline();
            app.canvas = [1594.0, 1000.0];
            app.tool_ids = Some(
                ["edit-text", "highlight", "note", "draw", "text-box", "sign", "stamps", "properties", "print"]
                    .into_iter()
                    .map(String::from)
                    .collect(),
            );
            let mut rt = rune::Runtime::new(app, view, (1594.0, 1000.0), rune::Env::new(false, 1.0));
            rt.frame(0.0);

            // Default icons and Large icons both center the tool group evenly between Read and Page
            // layout, with no hidden Undo/Redo placeholders taking up empty space on a clean doc.
            assert!(rt.find("undo").is_none() && rt.find("redo").is_none() && rt.find("undo-room").is_none() && rt.find("redo-room").is_none());
            assert_centered(&rt, "reading-toggle", "default icons, no edits");
            rt.update(|s, _| s.large_icons = true);
            rt.frame(1.0 / 60.0);
            assert_centered(&rt, "reading-toggle", "large icons, no edits");

            // Showing the "Saved HH:MM" receipt inside the left spacer doesn't shift the tool group.
            let group_before_save = rect(&rt, "tool-group");
            assert_history_a11y(&rt, false, false, "no edits");
            rt.update(|s, _| crate::recovery::saved(s, 0));
            rt.frame(1.0 / 60.0);
            assert!(rt.presented("saved-receipt").is_some(), "saved-receipt should show");
            assert_eq!(rect(&rt, "tool-group")[0], group_before_save[0], "saved-receipt shifted the tool group");

            // The first edit shows Undo inside the left spacer: the tool group doesn't move.
            rt.update(|s, _| {
                crate::edit::apply(s, reader_ops::edit::Op::Rotate { pages: vec![0], degrees: 90, absolute: false }).expect("rotate");
            });
            rt.frame(1.0 / 60.0);
            assert!(rt.presented("undo").is_some() && rt.find("redo").is_none() && rt.find("undo-room").is_none() && rt.find("redo-room").is_none());
            assert_history_a11y(&rt, true, false, "first edit");
            assert_eq!(rect(&rt, "tool-group"), group_before_save, "the first edit shifted the tool group");

            // Saving while Undo is visible keeps the receipt beside Undo without overlapping or shifting.
            rt.update(|s, _| {
                if let Some(e) = s.tab_mut().unwrap().edit.editor.as_mut() {
                    e.mark_saved(false, None);
                }
                crate::recovery::saved(s, 0);
            });
            rt.frame(1.0 / 60.0);
            let u_r = rect(&rt, "undo");
            let sr = rect(&rt, "saved-receipt");
            assert!(sr[0] >= u_r[0] + u_r[2], "saved-receipt overlapped undo: undo={u_r:?}, saved={sr:?}");
            assert_eq!(rect(&rt, "tool-group"), group_before_save, "saved-receipt with undo shifted the tool group");

            // A second edit, then undo, undo again and redo: the tool group stays put and only
            // undo-room appears (a11y-hidden) when Redo is left alone so Redo stays under the pointer.
            rt.update(|s, _| {
                crate::edit::apply(s, reader_ops::edit::Op::Rotate { pages: vec![0], degrees: 90, absolute: false }).expect("second rotate");
            });
            rt.frame(1.0 / 60.0);
            assert_history_a11y(&rt, true, false, "second edit");
            assert_eq!(rect(&rt, "tool-group"), group_before_save, "the second edit shifted the tool group");
            rt.update(|s, _| crate::edit::undo(s));
            rt.frame(1.0 / 60.0);
            assert_history_a11y(&rt, true, true, "after undo");
            assert_eq!(rect(&rt, "tool-group"), group_before_save, "undo shifted the tool group");
            let redo_at = rect(&rt, "redo");
            rt.update(|s, _| crate::edit::undo(s));
            rt.frame(1.0 / 60.0);
            assert!(rt.find("undo").is_none() && rt.find("undo-room").is_some() && rt.find("redo-room").is_none());
            assert_eq!(rect(&rt, "redo"), redo_at, "second undo moved Redo under the pointer");
            assert_history_a11y(&rt, false, true, "after second undo");
            assert_eq!(rect(&rt, "tool-group"), group_before_save, "second undo shifted the tool group");
            rt.update(|s, _| crate::edit::redo(s));
            rt.frame(1.0 / 60.0);
            assert_history_a11y(&rt, true, true, "after redo");
            assert_eq!(rect(&rt, "tool-group"), group_before_save, "redo shifted the tool group");

            // Toggling Draw shows the line-width button beside Page layout without moving the tool group under the pointer.
            let group_before_draw = rect(&rt, "tool-group");
            rt.update(|s, _| crate::edit::markup::set_tool(s, crate::edit::markup::Tool::Ink));
            rt.frame(1.0 / 60.0);
            assert_eq!(rect(&rt, "tool-group")[0], group_before_draw[0], "toggling Draw shifted the tool group");
            let wb = rect(&rt, "draw-width");
            let pl = rect(&rt, "page-layout");
            assert!((pl[0] - (wb[0] + wb[2]) - 2.0).abs() <= 0.5, "draw-width gap to page-layout: wb={wb:?}, pl={pl:?}");
            rt.update(|s, _| crate::edit::markup::set_tool(s, crate::edit::markup::Tool::Select));
            rt.frame(1.0 / 60.0);

            // Right-clicking 4 pt left of tool-group (empty spacer space) opens the toolbar context menu.
            let g = rect(&rt, "tool-group");
            let row_r = rect(&rt, "toolbar-row");
            rt.secondary_down(g[0] - 4.0, row_r[1] + row_r[3] * 0.5);
            rt.secondary_up(g[0] - 4.0, row_r[1] + row_r[3] * 0.5);
            rt.frame(1.0 / 60.0);
            assert_eq!(rt.state.own_menu.take().expect("toolbar menu").item_ids(), ["customize", "labels", "large-icons"]);

            // At 900 pt with Large icons and default tools, reclaiming the asymmetric lead slack lets Draw stay on the bar.
            rt.update(|s, _| {
                s.tool_ids = None;
                s.canvas = [900.0, 800.0];
            });
            rt.frame(1.0 / 60.0);
            assert!(rt.presented("tool-draw").is_some(), "Draw should fit at 900 pt with Large icons");
            let more_r = rect(&rt, "more");
            assert!(more_r[0] + more_r[2] <= 900.0 + 0.5, "trail overflowed 900 pt bar: {more_r:?}");

            // At 360 pt with Large icons (including with Draw active), trailing controls stay intact while lead soft-clips.
            rt.update(|s, _| {
                s.canvas = [360.0, 800.0];
                crate::edit::markup::set_tool(s, crate::edit::markup::Tool::Ink);
            });
            rt.frame(1.0 / 60.0);
            assert!(narrow_frame(&rt.state));
            for key in ["draw-width", "page-layout", "zoom", "find", "more"] {
                let r = rect(&rt, key);
                assert!(r[0] >= 0.0 && r[0] + r[2] <= 360.0 + 0.5, "{key} outside 360 pt bar: {r:?}");
            }

            // Reading mode keeps lead on the left and Aa/Find/More on the right cleanly.
            rt.update(|s, _| {
                s.canvas = [1200.0, 800.0];
                s.tab_mut().unwrap().reading.on = true;
            });
            rt.frame(1.0 / 60.0);
            assert!(rt.presented("tool-group").is_none());
            assert!(rect(&rt, "more")[0] + rect(&rt, "more")[2] <= 1200.0 + 0.5);

            // In a right-to-left window the 2 pt gap between the line-width button and page layout
            // stays between them, rather than flipping to the far side of the width button.
            let mut app = test_app_with_outline();
            app.canvas = [1594.0, 1000.0];
            app.large_icons = true;
            let mut rtl = rune::Runtime::new(app, view_rtl, (1594.0, 1000.0), rune::Env::new(false, 1.0));
            rtl.frame(0.0);
            rtl.update(|s, _| crate::edit::markup::set_tool(s, crate::edit::markup::Tool::Ink));
            rtl.frame(1.0 / 60.0);
            let wb = rect(&rtl, "draw-width");
            let pl = rect(&rtl, "page-layout");
            assert!((wb[0] - (pl[0] + pl[2]) - 2.0).abs() <= 0.5, "RTL draw-width gap to page-layout: wb={wb:?}, pl={pl:?}");
            rtl.update(|s, _| crate::edit::markup::set_tool(s, crate::edit::markup::Tool::Select));
            rtl.frame(1.0 / 60.0);

            let group_before_history = rect(&rtl, "tool-group");
            assert_history_a11y(&rtl, false, false, "rtl no edits");
            rtl.update(|s, _| {
                crate::edit::apply(s, reader_ops::edit::Op::Rotate { pages: vec![0], degrees: 90, absolute: false }).expect("rtl rotate");
            });
            rtl.frame(1.0 / 60.0);
            assert_history_a11y(&rtl, true, false, "rtl first edit");
            assert_eq!(rect(&rtl, "tool-group"), group_before_history, "rtl edit shifted the tool group");
            rtl.update(|s, _| crate::edit::undo(s));
            rtl.frame(1.0 / 60.0);
            assert_history_a11y(&rtl, false, true, "rtl after undo");
            assert_eq!(rect(&rtl, "tool-group"), group_before_history, "rtl undo shifted the tool group");
            rtl.update(|s, _| crate::edit::redo(s));
            rtl.frame(1.0 / 60.0);
            assert_history_a11y(&rtl, true, false, "rtl after redo");
            assert_eq!(rect(&rtl, "tool-group"), group_before_history, "rtl redo shifted the tool group");

            // At the default 1180 pt window with default icons and labels, the saved receipt
            // truncates inside toolbar-left-space instead of clipping mid-glyph, and does not
            // shift the centered tool group.
            let mut app = test_app_with_outline();
            app.canvas = [1180.0, 860.0];
            let mut narrow = rune::Runtime::new(app, view, (1180.0, 860.0), rune::Env::new(false, 1.0));
            narrow.frame(0.0);
            let group_before_save = rect(&narrow, "tool-group");
            narrow.update(|s, _| crate::recovery::saved(s, 0));
            narrow.frame(1.0 / 60.0);
            let saved = narrow.presented("saved-receipt").expect("saved-receipt should show at 1180").0;
            let left_space = rect(&narrow, "toolbar-left-space");
            assert!(saved[0] + saved[2] <= left_space[0] + left_space[2] + 0.5, "saved-receipt outside toolbar-left-space: saved={saved:?}, space={left_space:?}");
            assert_eq!(rect(&narrow, "tool-group")[0], group_before_save[0], "saved-receipt shifted the tool group at 1180");
        });
    }

    /// The toolbar page field and inline bookmark rename must close when focus leaves them,
    /// without committing or creating a page selection; the page field also closes on Escape,
    /// Enter (after jumping), outline navigation, and scrolling to another page.
    #[test]
    fn inline_fields_close_on_blur_escape_and_navigation() {
        fn view(s: &App, _: &mut rune::Cx<App>) -> El {
            let k = kit(false);
            col()
                .w_full()
                .h_full()
                .on_key_preview(crate::keymap::dispatch)
                .child(toolbar(s, k))
                .child(
                    row()
                        .w_full()
                        .grow(1.0)
                        .children(sidebar(s, k, false))
                        .child(el().key("empty-canvas").grow(1.0).h_full()),
                )
        }

        let mut rt = rune::Runtime::new(test_app_with_outline(), view, (1200.0, 800.0), rune::Env::new(false, 1.0));
        rt.on_key = Some(crate::keymap::after);
        rt.frame(0.0);

        // 1. Click "page" button -> opens goto field; clicking away blurs & closes without committing.
        let (px, py) = rt.find("page").expect("page button");
        click(&mut rt, px, py);
        assert!(rt.state.goto_open);
        assert!(rt.find("goto").is_some());
        rt.state.goto_edit = rune::TextEdit::new("3");
        let (cx, cy) = rt.find("empty-canvas").expect("canvas");
        click(&mut rt, cx, cy);
        assert!(!rt.state.goto_open, "clicking away must close the page field");
        assert!(rt.find("page").is_some(), "page indicator must return");
        assert_eq!(rt.state.tab().unwrap().view.vis.current, 0, "blur must not commit");
        assert!(rt.state.tab().unwrap().edit.selected.is_empty(), "blur must not create a page selection");

        // 2. Escape closes without committing.
        let (px, py) = rt.find("page").expect("page button");
        click(&mut rt, px, py);
        assert!(rt.state.goto_open);
        rt.state.goto_edit = rune::TextEdit::new("3");
        press_key(&mut rt, rune::Key::Escape);
        assert!(!rt.state.goto_open, "Escape must close the page field");
        assert_eq!(rt.state.tab().unwrap().view.vis.current, 0);
        assert!(rt.state.tab().unwrap().edit.selected.is_empty());

        // 3. Enter commits the typed page and closes.
        let (px, py) = rt.find("page").expect("page button");
        click(&mut rt, px, py);
        assert!(rt.state.goto_open);
        rt.state.goto_edit = rune::TextEdit::new("3");
        press_key(&mut rt, rune::Key::Enter);
        assert!(!rt.state.goto_open, "Enter must close the page field");
        assert_eq!(rt.state.tab().unwrap().view.vis.current, 2, "Enter must jump to page 3");
        assert!(rt.state.tab().unwrap().edit.selected.is_empty());

        // 4. Clicking an outline row closes the page field and jumps without creating a page selection.
        let (px, py) = rt.find("page").expect("page button");
        click(&mut rt, px, py);
        assert!(rt.state.goto_open);
        let (ox, oy) = rt.find("o1").expect("outline row for page 2");
        click(&mut rt, ox, oy);
        assert!(!rt.state.goto_open, "picking an outline entry must close the page field");
        assert_eq!(rt.state.tab().unwrap().view.vis.current, 1);
        assert!(rt.state.tab().unwrap().edit.selected.is_empty(), "outline pick must not select pages");

        // 5. Scrolling to another page while the page field is open closes it.
        let (px, py) = rt.find("page").expect("page button");
        click(&mut rt, px, py);
        assert!(rt.state.goto_open);
        rt.state.pan(0.0, 900.0);
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.goto_open, "scrolling to another page must close the page field");
        assert_eq!(rt.state.tab().unwrap().view.vis.current, 2);

        // 6. Bookmark rename closes on blur without modifying the outline.
        let (o0x, o0y) = rt.find("o0").expect("first outline row");
        click(&mut rt, o0x, o0y);
        click(&mut rt, o0x, o0y);
        assert_eq!(rt.state.edit.ol.renaming, Some(0), "double-click must open bookmark rename");
        assert!(rt.find("rename").is_some(), "rename input must mount");
        let (cx, cy) = rt.find("empty-canvas").expect("canvas");
        click(&mut rt, cx, cy);
        assert_eq!(rt.state.edit.ol.renaming, None, "clicking away must close bookmark rename");
    }

    /// #448: outline entries picked together as file managers pick them, through the real rows:
    /// Ctrl (⌘) toggles one without going to it, Shift picks the run of rows listed (never one
    /// folded into a closed entry), Esc goes back to one, a right-click keeps the rows picked and
    /// offers to delete them all, Delete takes a parent picked with its child in one undoable
    /// edit, a drag moves every row picked, and another tab has picks of its own.
    #[test]
    fn outline_entries_picked_together_as_file_managers_pick() {
        use reader_ops::edit::outline::{Entry, Target, View as Dest};
        use rune::{Mods, PhysicalInput};
        fn view(s: &App, _: &mut rune::Cx<App>) -> El {
            let k = kit(false);
            row().w_full().h_full().on_key_preview(crate::keymap::dispatch).children(sidebar(s, k, false)).child(el().key("empty-canvas").grow(1.0).h_full())
        }
        let entry = |title: &str, page: usize, children: Vec<Entry>| Entry { title: title.into(), target: Target::Page(Dest { page, left: None, top: None, zoom: None }), open: true, children, ..Default::default() };
        let mut app = test_app_with_outline();
        // Rows 0 Intro, 1 Part, 2 and 3 its A and B, 4 End.
        let items = vec![entry("Intro", 0, vec![]), entry("Part", 1, vec![entry("A", 1, vec![]), entry("B", 2, vec![])]), entry("End", 2, vec![])];
        assert!(crate::edit::apply(&mut app, reader_ops::edit::Op::SetOutline { items }).is_some());
        let mut rt = rune::Runtime::new(app, view, (1200.0, 800.0), rune::Env::new(false, 1.0));
        rt.on_key = Some(crate::keymap::after);
        rt.frame(0.0);
        let titles = |rt: &rune::Runtime<App>| rt.state.tab().unwrap().outline.iter().map(|r| format!("{}{}", " ".repeat(r.depth), r.title)).collect::<Vec<_>>();
        let picks = |rt: &rune::Runtime<App>| crate::outline::picks(&rt.state).iter().copied().collect::<Vec<_>>();
        let page = |rt: &rune::Runtime<App>| rt.state.tab().unwrap().view.vis.current;
        let primary = if cfg!(target_os = "macos") { Mods { cmd: true, ..Mods::default() } } else { Mods { cmd: true, ctrl: true, ..Mods::default() } };
        let shift = Mods { shift: true, ..Mods::default() };
        let press = |rt: &mut rune::Runtime<App>, listed: usize, mods: Mods| {
            rt.physical_with_fallback(PhysicalInput::Modifiers(mods), None);
            let (x, y) = rt.find(&format!("o{listed}")).expect("outline row");
            click(rt, x, y);
            rt.physical_with_fallback(PhysicalInput::Modifiers(Mods::default()), None);
        };
        let right = |rt: &mut rune::Runtime<App>, listed: usize| {
            let (x, y) = rt.find(&format!("o{listed}")).expect("outline row");
            rt.secondary_down(x, y);
            rt.secondary_up(x, y);
            rt.frame(1.0 / 60.0);
            let ids = rt.state.own_menu.as_ref().map(|m| m.item_ids().into_iter().map(String::from).collect::<Vec<_>>()).unwrap_or_default();
            rt.state.own_menu = None;
            ids
        };
        let fold = |rt: &mut rune::Runtime<App>, r: usize, open: bool| {
            rt.update(|s, _| crate::outline::set(s, r, open, false));
            rt.frame(1.0 / 60.0);
        };

        // A plain click goes; Ctrl adds the next row without going, and takes one away.
        press(&mut rt, 0, Mods::default());
        assert_eq!((page(&rt), picks(&rt)), (0, Vec::<usize>::new()));
        press(&mut rt, 1, primary);
        assert_eq!((page(&rt), picks(&rt)), (0, vec![0, 1]), "Ctrl adds Part to Intro and stays on the page");
        press(&mut rt, 0, primary);
        assert_eq!(picks(&rt), vec![1], "Ctrl again takes Intro away, Part stays");
        // Shift: the run from the row last pressed (Intro), then only the rows listed.
        press(&mut rt, 4, shift);
        assert_eq!(picks(&rt), vec![0, 1, 2, 3, 4]);
        fold(&mut rt, 1, false);
        assert_eq!(picks(&rt), vec![0, 1, 4], "rows folded away are picked no more");
        press(&mut rt, 1, shift);
        assert_eq!(picks(&rt), vec![0, 1], "Shift replaces the run from the same anchor");
        press(&mut rt, 2, shift);
        assert_eq!(picks(&rt), vec![0, 1, 4], "a run over a closed entry leaves out what's folded in it");
        assert_eq!(page(&rt), 0, "picking never moved the view");
        // Esc: back to the one highlighted, the row pressed last.
        press_key(&mut rt, rune::Key::Escape);
        assert_eq!((picks(&rt), crate::edit::bookmarks::target(&rt.state)), (Vec::<usize>::new(), Some(4)));

        // A right-click on a picked row keeps them all and offers to delete them; on another row
        // it picks that one alone, without going to it.
        press(&mut rt, 0, primary);
        assert_eq!(picks(&rt), vec![0, 4]);
        assert_eq!(right(&mut rt, 0), ["delete"]);
        assert_eq!(picks(&rt), vec![0, 4], "a right-click on a picked row keeps the rows picked");
        assert_eq!(right(&mut rt, 1), ["rename", "retarget", "delete"]);
        assert_eq!((picks(&rt), crate::edit::bookmarks::target(&rt.state), page(&rt)), (Vec::<usize>::new(), Some(1), 0));

        // Another tab: picks of its own, none of this one's.
        press(&mut rt, 0, primary);
        assert_eq!(picks(&rt), vec![0, 1]);
        let mut other = test_app_with_outline().tabs.remove(0);
        other.id = 2;
        rt.state.tabs.push(other);
        rt.state.active = 1;
        rt.frame(1.0 / 60.0);
        assert_eq!(picks(&rt), Vec::<usize>::new(), "another tab's rows are other entries");
        rt.state.tabs.pop();
        rt.state.active = 0;
        rt.frame(1.0 / 60.0);
        assert_eq!(picks(&rt), vec![0, 1]);

        // Delete: Part picked with its child A, and End, as one edit; one undo brings all back.
        fold(&mut rt, 1, true);
        let all = titles(&rt);
        press(&mut rt, 1, Mods::default());
        press(&mut rt, 2, primary);
        press(&mut rt, 4, primary);
        assert_eq!(picks(&rt), vec![1, 2, 4]);
        press_key(&mut rt, rune::Key::Delete);
        assert_eq!(titles(&rt), ["Intro"]);
        rt.update(|s, _| crate::edit::undo(s));
        rt.frame(1.0 / 60.0);
        assert_eq!(titles(&rt), all, "one undo brings every row back");
        assert_eq!(picks(&rt), Vec::<usize>::new(), "after the undo the rows are other entries");

        // A drag of one row picked moves them all; a child picked with its parent goes inside it.
        press(&mut rt, 1, Mods::default());
        press(&mut rt, 2, primary);
        assert_eq!(picks(&rt), vec![1, 2]);
        rt.update(|s, _| crate::edit::bookmarks::drop_row(s, 2, 0));
        rt.frame(1.0 / 60.0);
        assert_eq!(titles(&rt), ["Part", " A", " B", "Intro", "End"]);
        assert_eq!(picks(&rt), vec![0, 1], "still picked where they landed");
        // Into a row being moved: refused, nothing changes.
        rt.update(|s, _| crate::edit::bookmarks::drop_row(s, 0, 1));
        assert_eq!(titles(&rt), ["Part", " A", " B", "Intro", "End"]);
        // Rows apart land together after the row dropped on, in their order.
        press(&mut rt, 0, Mods::default());
        press(&mut rt, 3, primary);
        assert_eq!(picks(&rt), vec![0, 3]);
        rt.update(|s, _| crate::edit::bookmarks::drop_row(s, 0, 4));
        rt.frame(1.0 / 60.0);
        assert_eq!(titles(&rt), ["End", "Part", " A", " B", "Intro"]);
        assert_eq!(picks(&rt), vec![1, 4]);
        rt.update(|s, _| crate::edit::undo(s));
        rt.update(|s, _| crate::edit::undo(s));
        rt.frame(1.0 / 60.0);
        assert_eq!(titles(&rt), all);
        // The keyboard: ↓ goes to the next row; ⇧↓ and ⇧↑ grow and shrink the run without going.
        press(&mut rt, 0, Mods::default());
        let key = |rt: &mut rune::Runtime<App>, k: rune::Key, mods: Mods| {
            rt.physical_with_fallback(PhysicalInput::Modifiers(mods), None);
            rt.key(rune::KeyEvent { key: k, mods });
            rt.frame(1.0 / 60.0);
            rt.physical_with_fallback(PhysicalInput::Modifiers(Mods::default()), None);
        };
        key(&mut rt, rune::Key::Down, Mods::default());
        assert_eq!((picks(&rt), page(&rt)), (Vec::<usize>::new(), 1));
        key(&mut rt, rune::Key::Down, shift);
        key(&mut rt, rune::Key::Down, shift);
        assert_eq!((picks(&rt), page(&rt)), (vec![1, 2, 3], 1));
        key(&mut rt, rune::Key::Up, shift);
        assert_eq!((picks(&rt), page(&rt)), (vec![1, 2], 1));
        key(&mut rt, rune::Key::Down, Mods::default());
        assert_eq!((picks(&rt), crate::edit::bookmarks::target(&rt.state)), (Vec::<usize>::new(), Some(3)), "↓ goes on from the run's end, one row again");
        // The entry highlighted folded into a closed one: Ctrl adds to the closed one, as listed.
        press(&mut rt, 2, Mods::default());
        fold(&mut rt, 1, false);
        press(&mut rt, 2, primary);
        assert_eq!(picks(&rt), vec![1, 4], "the closed entry shown highlighted, never A inside it");
        // A Shift run from an anchor folded away starts at the closed entry it's in.
        fold(&mut rt, 1, true);
        press(&mut rt, 2, Mods::default());
        fold(&mut rt, 1, false);
        press(&mut rt, 2, shift);
        assert_eq!(picks(&rt), vec![1, 4]);
        // Once the highlight follows the page, a run starts from there.
        press_key(&mut rt, rune::Key::Escape);
        rt.update(|s, _| s.go_to_page(0, None));
        rt.frame(1.0 / 60.0);
        press(&mut rt, 2, shift);
        assert_eq!(picks(&rt), vec![0, 1, 4], "from Intro, the page's entry, not A clicked before");
    }

    /// #476: a clicked outline entry used to stay highlighted wherever the reader went next.
    #[test]
    fn outline_highlight_follows_the_page_after_a_click() {
        use crate::edit::bookmarks::target;
        let mut app = test_app_with_outline();
        // A second entry on page 2, after Chapter 2.
        let t = app.tab_mut().unwrap();
        t.outline.insert(2, crate::tab::OutlineRow { depth: 0, title: "Aside".into(), page: Some(1), top: None, open: true, action: None });
        t.ov.rebuild(&t.outline, false);
        crate::outline::activate(&mut app, 1);
        assert_eq!(app.tab().unwrap().view.vis.current, 1);
        assert_eq!(target(&app), Some(1), "the clicked entry stays picked on its page");
        app.pan(0.0, 900.0);
        assert_eq!(app.tab().unwrap().view.vis.current, 2);
        assert_eq!(target(&app), Some(3), "scrolled to page 3, its entry is highlighted");
        app.go_to_page(1, None);
        assert_eq!(target(&app), Some(2), "back on page 2, the latest entry there");
    }

    /// #474: the sidebar's panel was forgotten across restarts and documents.
    #[test]
    fn sidebar_panel_kept_across_sessions_and_documents() {
        use crate::edit::{sync_panel, Panel};
        let mut app = test_app_with_outline();
        crate::edit::show_panel(&mut app, Panel::Outline);
        let json = serde_json::to_string(&app.session()).expect("session");
        let saved: crate::session::Session = serde_json::from_str(&json).expect("session read back");
        assert_eq!(saved.sidebar_panel, "outline");
        let old: crate::session::Session = serde_json::from_str(r#"{"version":1,"active":0,"sidebar":true,"tabs":[]}"#).expect("an older session");
        assert_eq!(old.sidebar_panel, "");

        let mut app = test_app_with_outline();
        crate::edit::restore_panel(&mut app, &saved.sidebar_panel);
        // A document without an outline: Pages for now, the preference kept.
        let outline = std::mem::take(&mut app.tab_mut().unwrap().outline);
        app.tab_mut().unwrap().outline_loaded = true;
        sync_panel(&mut app);
        assert_eq!((app.edit.panel, app.edit.preferred_panel), (Panel::Pages, Panel::Outline));
        // One with an outline again: Outline comes back.
        app.tab_mut().unwrap().outline = outline;
        sync_panel(&mut app);
        assert_eq!(app.edit.panel, Panel::Outline);
    }

    fn text_link_pdf() -> Vec<u8> {
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offsets = vec![0usize];
        let mut push_obj = |body: &[u8]| {
            offsets.push(pdf.len());
            pdf.extend_from_slice(body);
        };
        push_obj(b"1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n");
        push_obj(b"2 0 obj << /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >> endobj\n");
        push_obj(b"3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 600 792] /Resources << /Font << /F1 7 0 R >> >> /Contents 6 0 R /Annots [8 0 R] >> endobj\n");
        push_obj(b"4 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 600 792] >> endobj\n");
        push_obj(b"5 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 600 792] >> endobj\n");
        let content = b"BT /F1 28 Tf 72 700 Td (Hello World) Tj ET\n";
        push_obj(format!("6 0 obj << /Length {} >>\nstream\n{}\nendstream\nendobj\n", content.len(), String::from_utf8_lossy(content)).as_bytes());
        push_obj(b"7 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >> endobj\n");
        push_obj(b"8 0 obj << /Type /Annot /Subtype /Link /Rect [60 620 320 680] /Border [0 0 0] /Dest [4 0 R /Fit] >> endobj\n");
        let xref = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes());
        for off in &offsets[1..] {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(format!("trailer << /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", offsets.len()).as_bytes());
        pdf
    }

    const SCALE_WIN: (f32, f32) = (1180.0, 860.0);
    const SCALE_FRAME: f64 = 1.0 / 60.0;

    fn scale_frames(rt: &mut rune::Runtime<App>, n: usize) {
        for _ in 0..n {
            rt.frame(SCALE_FRAME);
        }
    }

    pub(crate) fn open_text_pdf(rt: &mut rune::Runtime<App>) {
        rt.update(|s, _| {
            let doc = reader_core::Document::from_bytes(text_link_pdf(), None).expect("open text pdf");
            let sizes = std::sync::Arc::new(doc.page_sizes_quick(&[]).0);
            let k = crate::app::sanitize_text_scale(s.text_scale);
            let mut tab = crate::tab::Tab::new(1, std::path::PathBuf::from("test.pdf"));
            tab.doc = Some(doc);
            tab.view.layout = crate::layout::Layout::new(sizes, 1.0 / k, s.viewport, s.scale);
            tab.view.ui_scale = k;
            tab.view.placed = true;
            tab.view.viewport = s.viewport;
            tab.view.fit = Fit::None;
            s.tabs = vec![tab];
            s.active = 0;
            s.set_zoom(1.0, None);
        });
        scale_frames(rt, 4);
    }

    fn scale_runtime(host_scale: f32, text_scale: f32) -> rune::Runtime<App> {
        let app = crate::build_headless_app(SCALE_WIN);
        let mut rt = app.headless_runtime(SCALE_WIN, rune::Env::new(false, host_scale));
        rt.frame(SCALE_FRAME);
        open_text_pdf(&mut rt);
        if (text_scale - 1.0).abs() > 1e-4 {
            rt.set_system_text_scale(text_scale);
            scale_frames(&mut rt, 4);
        }
        rt
    }

    fn assert_physical_100(rt: &rune::Runtime<App>, text_scale: f32, host_scale: f32, ctx: &str) {
        let env = rt.env();
        assert!((rt.zoom() - text_scale).abs() < 1e-3, "{ctx}: rt.zoom()={} expected {text_scale}", rt.zoom());
        assert!((env.scale - host_scale * text_scale).abs() < 1e-3, "{ctx}: env.scale={} expected {}", env.scale, host_scale * text_scale);
        let vp = rt.viewport();
        assert!((vp.0 - SCALE_WIN.0 / text_scale).abs() < 1.0, "{ctx}: rt.viewport width {} expected {}", vp.0, SCALE_WIN.0 / text_scale);
        assert!((vp.1 - SCALE_WIN.1 / text_scale).abs() < 1.0, "{ctx}: rt.viewport height {} expected {}", vp.1, SCALE_WIN.1 / text_scale);
        let tabs = rt.presented("tabs").expect("tabs").0;
        let tabs_phys = tabs[3] * env.scale;
        let want_tabs = crate::chrome::TITLEBAR_H * host_scale * text_scale.max(1.0);
        assert!((tabs_phys - want_tabs).abs() < 2.0, "{ctx}: tabs physical height {tabs_phys} expected {want_tabs}");
        let s = &rt.state;
        let tab = s.tab().expect("tab");
        let page_phys = tab.view.layout.page_rect(0).width() * env.scale;
        assert!((page_phys - 600.0 * host_scale).abs() < 2.0, "{ctx}: 100% page physical width {page_phys} expected {}", 600.0 * host_scale);
        assert!((tab.view.user_zoom() - 1.0).abs() < 1e-3, "{ctx}: user_zoom {} expected 1.0", tab.view.user_zoom());
        let render_scale = tab.view.layout.zoom * s.scale;
        assert!((render_scale - host_scale).abs() < 0.05, "{ctx}: render scale {} expected {}", render_scale, host_scale);
    }

    fn view_point_of(rt: &rune::Runtime<App>, page: usize, pt: [f32; 2]) -> (f32, f32) {
        let s = &rt.state;
        let tab = s.tab().expect("tab");
        let r = tab.view.layout.page_rect(page);
        let z = tab.view.layout.zoom;
        let x = s.canvas_at[0] + r.x0 + pt[0] * z - tab.view.scroll[0];
        let y = s.canvas_at[1] + r.y0 + pt[1] * z - tab.view.scroll[1];
        (x, y)
    }

    fn visible_top_y(rt: &rune::Runtime<App>) -> (usize, f32) {
        let s = &rt.state;
        let tab = s.tab().expect("tab");
        let (page, pt) = tab.view.layout.to_page(reader_core::Point::new(
            tab.view.scroll[0] + s.viewport[0] * 0.5,
            tab.view.scroll[1],
        ));
        (page, pt.y)
    }

    fn restore_saved_tab(rt: &mut rune::Runtime<App>, saved: &crate::session::SavedTab) {
        rt.update(|s, _| {
            let doc = reader_core::Document::from_bytes(text_link_pdf(), None).expect("restore text pdf");
            let sizes = std::sync::Arc::new(doc.page_sizes_quick(&[]).0);
            let k = crate::app::sanitize_text_scale(s.text_scale);
            let mut tab = crate::tab::Tab::new(7, std::path::PathBuf::from("restored.pdf"));
            tab.doc = Some(doc);
            tab.view.layout = crate::layout::Layout::new(sizes, 1.0 / k, s.viewport, s.scale);
            tab.view.ui_scale = k;
            tab.view.fit = Fit::parse(&saved.fit);
            tab.view.restore = Some(saved.restore());
            tab.view.placed = false;
            tab.view.viewport = s.viewport;
            s.tabs = vec![tab];
            s.active = 0;
            s.relayout();
        });
        scale_frames(rt, 4);
    }

    /// #693: interface follows GNOME / OS system text scaling while PDF page zoom stays physical.
    #[test]
    fn system_text_scale_zooms_chrome_and_keeps_page_physical_size() {
        // The fixture has selectable text at PDF (72, 700) -> top-down (72, 92), and a link
        // annotation on page 0 to page 1.
        let doc = reader_core::Document::from_bytes(text_link_pdf(), None).expect("open text+link pdf");
        let links = doc.links(0);
        assert_eq!(links.len(), 1, "page 0 should carry the link annotation");
        assert!(matches!(links[0].target, reader_core::LinkTarget::Page { page: 1, .. }), "link target: {:?}", links[0].target);

        // a/b: scales, HiDPI and crisp native page rendering.
        for (host, text) in [(1.0_f32, 1.0_f32), (1.0, 1.5), (1.0, 2.0), (1.0, 0.85), (2.0, 2.0)] {
            let mut rt = scale_runtime(host, text);
            assert_physical_100(&rt, text, host, &format!("host={host} text={text}"));
            // Tabs physically scale proportionally as text scale changes.
            let tabs_1x = scale_runtime(host, 1.0).presented("tabs").expect("tabs").0[3] * host;
            let tabs_now = rt.presented("tabs").expect("tabs").0[3] * rt.env().scale;
            let want_tabs = tabs_1x * text.max(1.0);
            assert!((tabs_now - want_tabs).abs() < 2.0, "host={host} text={text}: tabs {tabs_now} expected {want_tabs}");
            // Settled live transition too.
            rt.update(|s, _| s.set_zoom(1.0, None));
            scale_frames(&mut rt, 2);
            assert_physical_100(&rt, text, host, &format!("host={host} text={text} after set_zoom"));
        }

        // c: live transitions after panning down page 0 keep page size and the visible PDF y.
        let mut rt = scale_runtime(1.0, 1.0);
        rt.update(|s, _| {
            s.pan(0.0, 220.0);
        });
        scale_frames(&mut rt, 2);
        let (top_page, top_y) = visible_top_y(&rt);
        assert_eq!(top_page, 0, "panning should stay on page 0");
        assert!(top_y > 100.0, "panned down page 0: top PDF y={top_y}");
        for next in [2.0_f32, 1.5, 1.0] {
            rt.set_system_text_scale(next);
            scale_frames(&mut rt, 4);
            assert_physical_100(&rt, next, 1.0, &format!("live transition to {next}"));
            let (page, y) = visible_top_y(&rt);
            assert_eq!(page, 0, "transition to {next}: top page {page}");
            assert!((y - top_y).abs() <= 2.0, "transition to {next}: top PDF y {y} drifted from {top_y}");
        }

        // d: fits, zoom steps and saved-session zoom across text scales.
        let mut rt = scale_runtime(1.0, 2.0);
        rt.update(|s, _| s.fit(Fit::Width));
        scale_frames(&mut rt, 3);
        {
            let tab = rt.state.tab().expect("tab");
            assert_eq!(tab.view.fit, Fit::Width);
            assert!(tab.view.layout.page_rect(0).width() <= rt.state.viewport[0] + 1.0, "fit width exceeds viewport");
            let uz = tab.view.user_zoom();
            assert!(uz.is_finite() && (0.09..=16.1).contains(&uz), "fit width user_zoom={uz}");
        }
        rt.update(|s, _| s.fit(Fit::Page));
        scale_frames(&mut rt, 3);
        {
            let tab = rt.state.tab().expect("tab");
            assert_eq!(tab.view.fit, Fit::Page);
            let r = tab.view.layout.page_rect(0);
            assert!(r.width() <= rt.state.viewport[0] + 1.0 && r.height() <= rt.state.viewport[1] + 1.0, "fit page exceeds viewport: {r:?} vs {:?}", rt.state.viewport);
            let uz = tab.view.user_zoom();
            assert!(uz.is_finite() && (0.09..=16.1).contains(&uz), "fit page user_zoom={uz}");
        }
        rt.update(|s, _| s.set_zoom(1.0, None));
        scale_frames(&mut rt, 2);
        rt.update(|s, _| s.zoom_step(true));
        scale_frames(&mut rt, 2);
        {
            let tab = rt.state.tab().expect("tab");
            assert!((tab.view.user_zoom() - 1.25).abs() < 1e-3, "zoom_step(true) from 100% gave {}", tab.view.user_zoom());
            let page_phys = tab.view.layout.page_rect(0).width() * rt.env().scale;
            assert!((page_phys - 600.0 * 1.25).abs() < 2.0, "125% page physical width {page_phys}");
        }
        // Save 100% at 1x, restore at 2x.
        let mut rt_1x = scale_runtime(1.0, 1.0);
        rt_1x.update(|s, _| s.set_zoom(1.0, None));
        let saved_1x = rt_1x.state.session();
        assert_eq!(saved_1x.tabs.len(), 1);
        assert!((saved_1x.tabs[0].zoom - 1.0).abs() < 1e-3, "1x saved zoom {}", saved_1x.tabs[0].zoom);
        let mut restored_2x = scale_runtime(1.0, 2.0);
        restore_saved_tab(&mut restored_2x, &saved_1x.tabs[0]);
        assert_physical_100(&restored_2x, 2.0, 1.0, "restored 100% from 1x to 2x");
        // Save 100% at 2x, restore at 1x.
        restored_2x.update(|s, _| s.set_zoom(1.0, None));
        scale_frames(&mut restored_2x, 2);
        let saved_2x = restored_2x.state.session();
        assert!((saved_2x.tabs[0].zoom - 1.0).abs() < 1e-3, "2x saved zoom {}", saved_2x.tabs[0].zoom);
        let mut restored_1x = scale_runtime(1.0, 1.0);
        restore_saved_tab(&mut restored_1x, &saved_2x.tabs[0]);
        assert_physical_100(&restored_1x, 1.0, 1.0, "restored 100% from 2x to 1x");
        // A non-100% zoom saved at one text scale restores at the same physical percentage.
        restored_2x.update(|s, _| s.set_zoom(1.5, None));
        scale_frames(&mut restored_2x, 2);
        let saved_150 = restored_2x.state.session();
        assert!((saved_150.tabs[0].zoom - 1.5).abs() < 1e-3, "150% saved zoom {}", saved_150.tabs[0].zoom);
        let mut restored_150 = scale_runtime(1.0, 1.25);
        restore_saved_tab(&mut restored_150, &saved_150.tabs[0]);
        {
            let tab = restored_150.state.tab().expect("tab");
            assert!((tab.view.user_zoom() - 1.5).abs() < 1e-3, "restored 150% user_zoom {}", tab.view.user_zoom());
            let page_phys = tab.view.layout.page_rect(0).width() * restored_150.env().scale;
            assert!((page_phys - 900.0).abs() < 2.0, "restored 150% page physical width {page_phys}");
        }

        // e: pointer hit-testing at text_scale = 2.0.
        let mut rt = scale_runtime(1.0, 2.0);
        let (vw, vh) = rt.viewport();
        assert!((vw - 590.0).abs() < 1.0 && (vh - 430.0).abs() < 1.0, "2x viewport {vw}x{vh}");
        // Drag across the known text on page 0.
        let (sx, sy) = view_point_of(&rt, 0, [72.0, 84.0]);
        let (ex, ey) = view_point_of(&rt, 0, [233.0, 84.0]);
        {
            let tab = rt.state.tab().expect("tab");
            let p0 = tab.view.layout.to_page(reader_core::Point::new(tab.view.scroll[0] + sx, tab.view.scroll[1] + sy));
            let p1 = tab.view.layout.to_page(reader_core::Point::new(tab.view.scroll[0] + ex, tab.view.scroll[1] + ey));
            assert_eq!(p0.0, 0);
            assert_eq!(p1.0, 0);
        }
        rt.pointer_move(sx, sy);
        rt.pointer_down(sx, sy);
        rt.frame(SCALE_FRAME);
        rt.pointer_move(ex, ey);
        rt.frame(SCALE_FRAME);
        rt.pointer_up(ex, ey);
        rt.frame(SCALE_FRAME);
        {
            let tab = rt.state.tab().expect("tab");
            let sel = tab.view.selection.expect("drag should select text");
            assert!(!sel.is_empty(), "selection should not be empty");
            let doc = tab.doc.as_ref().expect("doc");
            let text = doc.selection_text(&sel).expect("selection text");
            assert!(text.contains("Hello"), "selected text was {text:?}");
        }
        rt.update(|s, _| {
            if let Some(t) = s.tab_mut() {
                t.view.selection = None;
            }
        });
        scale_frames(&mut rt, 2);

        // Right-click on a known PDF point: own menu opens inside the zoomed viewport.
        let (rx, ry) = view_point_of(&rt, 0, [300.0, 300.0]);
        rt.pointer_move(rx, ry);
        rt.secondary_down(rx, ry);
        rt.secondary_up(rx, ry);
        rt.frame(SCALE_FRAME);
        assert!(rt.state.own_menu.is_some(), "right-click on page should open own_menu");
        let menu_rect = rt
            .presented("own-menu-menu")
            .or_else(|| rt.presented("own-menu-content"))
            .map(|p| p.0)
            .or_else(|| rt.elements().into_iter().find(|e| !e.exiting && e.role == "menu").map(|e| e.rect))
            .expect("own_menu should present a menu surface");
        assert!(menu_rect[0] >= -0.5 && menu_rect[1] >= -0.5 && menu_rect[0] + menu_rect[2] <= vw + 0.5 && menu_rect[1] + menu_rect[3] <= vh + 0.5, "menu {menu_rect:?} outside zoomed viewport {vw}x{vh}");
        rt.key(rune::KeyEvent { key: rune::Key::Escape, mods: rune::Mods::default() });
        scale_frames(&mut rt, 2);
        assert!(rt.state.own_menu.is_none(), "Escape should close own_menu");

        // Sidebar open at 314-ish canvas points: every toolbar control stays in the window.
        rt.update(|s, _| s.sidebar = true);
        scale_frames(&mut rt, 4);
        let tb = rt.presented("toolbar").expect("toolbar").0;
        let mut seen = Vec::new();
        for e in rt.elements() {
            if e.exiting { continue; }
            let Some(key) = e.key.clone() else { continue; };
            let r = e.rect;
            if r[2] <= 0.0 || r[3] <= 0.0 || r[3] > tb[3] + 1.0 { continue; }
            let cy = r[1] + r[3] * 0.5;
            if cy < tb[1] - 1.0 || cy > tb[1] + tb[3] + 1.0 { continue; }
            if r[0] + r[2] <= tb[0] + 0.5 || r[0] >= tb[0] + tb[2] - 0.5 { continue; }
            seen.push(key.clone());
            assert!(r[0] >= tb[0] - 0.5 && r[0] + r[2] <= tb[0] + tb[2] + 0.5, "toolbar control {key} rect {r:?} outside toolbar {tb:?}");
            assert!(r[0] >= -0.5 && r[0] + r[2] <= vw + 0.5, "toolbar control {key} rect {r:?} outside window width {vw}");
        }
        assert!(seen.len() >= 4, "expected toolbar controls, saw {seen:?}");
        for key in ["sidebar", "zoom", "find", "more"] {
            let r = rt.elements().into_iter().find(|e| {
                !e.exiting
                    && e.key.as_deref() == Some(key)
                    && e.rect[2] > 0.0
                    && e.rect[3] > 0.0
                    && e.rect[3] <= tb[3] + 1.0
                    && e.rect[0] + e.rect[2] > tb[0] + 0.5
                    && e.rect[0] < tb[0] + tb[2] - 0.5
                    && e.rect[1] + e.rect[3] * 0.5 >= tb[1] - 1.0
                    && e.rect[1] + e.rect[3] * 0.5 <= tb[1] + tb[3] + 1.0
            }).unwrap_or_else(|| panic!("toolbar control {key} missing; seen {seen:?}")).rect;
            assert!(r[0] >= tb[0] - 0.5 && r[0] + r[2] <= tb[0] + tb[2] + 0.5, "toolbar control {key} rect {r:?} outside toolbar {tb:?}");
            assert!(r[0] >= -0.5 && r[0] + r[2] <= vw + 0.5, "toolbar control {key} rect {r:?} outside window width {vw}");
        }

        // About dialog fits inside the zoomed viewport.
        rt.update(crate::about::open);
        scale_frames(&mut rt, 4);
        let close_rect = rt.presented("about-close").expect("about-close").0;
        let card = rt.elements().into_iter().find(|e| !e.exiting && e.role == "dialog" && e.key.as_deref().is_some_and(|k| k.starts_with("about-"))).expect("about card");
        for (name, r) in [("about-close", close_rect), ("about card", card.rect)] {
            assert!(r[0] >= -0.5 && r[1] >= -0.5 && r[0] + r[2] <= vw + 0.5 && r[1] + r[3] <= vh + 0.5, "{name} {r:?} outside zoomed viewport {vw}x{vh}");
        }
        rt.update(|s, _| crate::about::close(s));
        scale_frames(&mut rt, 2);

        // The link annotation on page 0 still follows the pointer at 2x.
        rt.update(|s, _| {
            s.sidebar = false;
            if let Some(t) = s.tab_mut() {
                t.view.selection = None;
            }
        });
        scale_frames(&mut rt, 4);
        let (lx, ly) = view_point_of(&rt, 0, [100.0, 140.0]);
        rt.pointer_move(lx, ly);
        scale_frames(&mut rt, 2);
        rt.pointer_down(lx, ly);
        rt.pointer_up(lx, ly);
        scale_frames(&mut rt, 4);
        assert_eq!(rt.state.tab().expect("tab").view.vis.current, 1, "clicking the page 0 link at 2x should go to page 1");

        // f: a deep scroll survives live 1x -> 2x -> 1x without premature clamping.
        let mut rt = scale_runtime(1.0, 1.0);
        rt.update(|s, _| {
            let scale = s.scale;
            if let Some(t) = s.tab_mut() {
                t.view.scroll[1] = 1500.0;
                let vp = t.view.viewport;
                t.view.apply_scroll(vp, scale);
            }
        });
        scale_frames(&mut rt, 2);
        let deep = rt.state.tab().expect("tab").view.scroll[1];
        assert!((deep - 1500.0).abs() < 1.0, "deep scroll setup {deep} expected 1500");
        let (deep_page, deep_y) = visible_top_y(&rt);
        for next in [2.0_f32, 1.0] {
            rt.set_system_text_scale(next);
            scale_frames(&mut rt, 4);
            let (page, y) = visible_top_y(&rt);
            assert_eq!(page, deep_page, "deep scroll page at text_scale={next}");
            assert!((y - deep_y).abs() <= 2.0, "deep scroll PDF y at text_scale={next}: {y} drifted from {deep_y}");
            assert_physical_100(&rt, next, 1.0, &format!("deep scroll text_scale={next}"));
            if next == 1.0 {
                let now = rt.state.tab().expect("tab").view.scroll[1];
                assert!((now - deep).abs() <= 2.0, "deep scroll clamped on return to 1x: {deep} -> {now}");
            }
        }

        // g: This Document in a split copies the view's ui_scale, keeping physical 100%.
        let mut rt = scale_runtime(1.0, 2.0);
        rt.update(|s, _| crate::split::pick_this(s));
        scale_frames(&mut rt, 2);
        {
            let second = rt.state.tab().expect("tab").second.as_ref().expect("second view");
            assert!((second.ui_scale - 2.0).abs() < 1e-3, "pick_this ui_scale {} expected 2.0", second.ui_scale);
            assert!((second.user_zoom() - 1.0).abs() < 1e-2, "pick_this user_zoom {} expected 1.0", second.user_zoom());
        }

        // h: below 1.0 the titlebar follows Rune's caption-row floor, not a shrinking band.
        let rt = scale_runtime(1.0, 0.5);
        let tabs = rt.presented("tabs").expect("tabs").0;
        let tabs_phys_h = tabs[3] * rt.env().scale;
        assert!(tabs_phys_h >= crate::chrome::TITLEBAR_H - 0.5, "0.5x tabs physical height {tabs_phys_h} below {}", crate::chrome::TITLEBAR_H);
        assert!((tabs_phys_h - crate::chrome::TITLEBAR_H).abs() < 2.0, "0.5x tabs physical height {tabs_phys_h} expected {}", crate::chrome::TITLEBAR_H);
    }

    fn sidebar_nav_rect(rt: &rune::Runtime<App>) -> [f32; 4] {
        rt.elements()
            .into_iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some("sidebar") && e.role == "navigation")
            .expect("sidebar navigation column")
            .rect
    }

    /// #678: dragging the sidebar's edge resizes it within bounds in the same frame, double-click
    /// resets it, narrow viewports clamp it without crushing the frame or losing the saved width,
    /// and the width persists cleanly in the session.
    #[test]
    fn sidebar_drag_resize_clamp_reset_and_persist() {
        let win = (1200.0, 800.0);
        let app = crate::build_headless_app(win);
        let mut rt = app.headless_runtime(win, rune::Env::new(false, 1.0));
        rt.frame(SCALE_FRAME);
        open_text_pdf(&mut rt);
        rt.update(|s, _| {
            s.sidebar = true;
            s.edit.panel = crate::edit::Panel::Outline;
            if let Some(tab) = s.tab_mut() {
                tab.outline = vec![
                    crate::tab::OutlineRow {
                        depth: 0,
                        title: "A very long outline heading that used to be truncated at the fixed 260 point sidebar width".into(),
                        page: Some(0),
                        top: None,
                        open: true,
                        action: None,
                    },
                    crate::tab::OutlineRow { depth: 1, title: "Section 1.1".into(), page: Some(1), top: None, open: true, action: None },
                ];
                tab.ov.rebuild(&tab.outline, false);
            }
        });
        scale_frames(&mut rt, 3);

        // Default width and omitted from session JSON.
        assert_eq!(sidebar_nav_rect(&rt)[2], SIDEBAR_W);
        let default_json = serde_json::to_string(&rt.state.session()).expect("session json");
        assert!(!default_json.contains("sidebar_w"), "default width omitted: {default_json}");
        let old: crate::session::Session = serde_json::from_str(r#"{"version":1,"active":0,"sidebar":true,"tabs":[]}"#).expect("older session");
        assert_eq!(old.sidebar_w, None);
        assert_eq!(clamp_sidebar_w(f32::NAN), SIDEBAR_W);
        assert_eq!(clamp_sidebar_w(f32::INFINITY), SIDEBAR_W);
        assert_eq!(clamp_sidebar_w(50.0), SIDEBAR_MIN_W);
        assert_eq!(clamp_sidebar_w(9999.0), SIDEBAR_MAX_W);

        // Hovering the grip shows the column-resize cursor.
        let grip = rt.presented("sidebar-grip").expect("sidebar-grip").0;
        let (gx, gy) = (grip[0] + grip[2] * 0.5, grip[1] + grip[3] * 0.5);
        assert!((gx - SIDEBAR_W).abs() <= 0.5, "grip centered on sidebar edge: {grip:?}");
        rt.pointer_move(gx, gy);
        rt.frame(SCALE_FRAME);
        assert_eq!(rt.cursor(), rune::Cursor::ResizeColumn);

        // Drag wider: 260 -> 420, committing canvas width in the same frame as the move.
        rt.pointer_down(gx, gy);
        rt.frame(SCALE_FRAME);
        rt.pointer_move(gx + 160.3, gy);
        rt.frame(SCALE_FRAME);
        assert_eq!(rt.state.sidebar_w, 420.0, "snaps to whole points");
        assert_eq!(sidebar_nav_rect(&rt)[2], 420.0, "sidebar laid out at 420 in same frame");
        assert!((rt.state.canvas[0] - (win.0 - 420.0 - INSET)).abs() <= 0.5, "canvas resized in same frame: {:?}", rt.state.canvas);
        // Drag back to the exact starting x (dx == 0) restores 260 before releasing at 420.
        rt.pointer_move(gx, gy);
        rt.frame(SCALE_FRAME);
        assert_eq!(rt.state.sidebar_w, SIDEBAR_W);
        rt.pointer_move(gx + 160.0, gy);
        rt.frame(SCALE_FRAME);
        rt.pointer_up(gx + 160.0, gy);
        rt.frame(SCALE_FRAME);
        assert_eq!(sidebar_nav_rect(&rt)[2], 420.0);

        // Session round-trip and boot viewport guess reflect the dragged width.
        let json = serde_json::to_string(&rt.state.session()).expect("session json");
        let saved: crate::session::Session = serde_json::from_str(&json).expect("session read back");
        assert_eq!(saved.sidebar_w, Some(420.0));
        let default_guess = crate::boot::viewport_guess(true, SIDEBAR_W, Default::default());
        let wide_guess = crate::boot::viewport_guess(true, 420.0, Default::default());
        assert_eq!(default_guess[0] - wide_guess[0], 420.0 - SIDEBAR_W);

        // Drag past max -> clamped to SIDEBAR_MAX_W (640).
        let grip = rt.presented("sidebar-grip").expect("sidebar-grip").0;
        let gx = grip[0] + grip[2] * 0.5;
        rt.pointer_move(gx, gy);
        rt.pointer_down(gx, gy);
        rt.pointer_move(gx + 500.0, gy);
        rt.pointer_up(gx + 500.0, gy);
        scale_frames(&mut rt, 2);
        assert_eq!(rt.state.sidebar_w, SIDEBAR_MAX_W);
        assert_eq!(sidebar_nav_rect(&rt)[2], SIDEBAR_MAX_W);
        assert!(rt.presented("frame").expect("frame").0[2] >= SIDEBAR_MIN_FRAME_W);

        // Viewport-resize clamping: never crushes the frame, preserves preferred width.
        rt.set_viewport((700.0, 800.0), 1.0);
        scale_frames(&mut rt, 3);
        let side_700 = sidebar_nav_rect(&rt)[2];
        let frame_700 = rt.presented("frame").expect("frame").0[2];
        assert_eq!(side_700, 700.0 - INSET - SIDEBAR_MIN_FRAME_W);
        assert_eq!(frame_700, SIDEBAR_MIN_FRAME_W);
        // Click (even with slight vertical jitter) on the grip while clamped does not clobber
        // the saved 640 pt preference.
        let grip = rt.presented("sidebar-grip").expect("sidebar-grip").0;
        let gx = grip[0] + grip[2] * 0.5;
        rt.pointer_move(gx, gy);
        rt.pointer_down(gx, gy);
        rt.frame(SCALE_FRAME);
        rt.pointer_move(gx, gy + 1.0);
        rt.frame(SCALE_FRAME);
        rt.pointer_up(gx, gy + 1.0);
        rt.frame(SCALE_FRAME);
        assert_eq!(rt.state.sidebar_w, SIDEBAR_MAX_W);

        rt.set_viewport((480.0, 800.0), 1.0);
        scale_frames(&mut rt, 3);
        assert_eq!(sidebar_nav_rect(&rt)[2], SIDEBAR_MIN_W);
        assert!(rt.presented("frame").expect("frame").0[2] >= 270.0);

        // Even narrower (e.g. pinned rail or notes open at minimum window): frame stays > 0.
        rt.set_viewport((300.0, 800.0), 1.0);
        scale_frames(&mut rt, 3);
        assert!(sidebar_nav_rect(&rt)[2] > 0.0);
        assert!(rt.presented("frame").expect("frame").0[2] >= 140.0);

        rt.set_viewport((480.0, 800.0), 1.0);
        rt.update(|s, _| s.edit.nt.open = true);
        scale_frames(&mut rt, 3);
        assert!(rt.presented("frame").expect("frame").0[2] >= 100.0);
        rt.update(|s, _| s.edit.nt.open = false);

        // Growing back restores the preferred 640 pt width.
        rt.set_viewport(win, 1.0);
        scale_frames(&mut rt, 3);
        assert_eq!(sidebar_nav_rect(&rt)[2], SIDEBAR_MAX_W);

        // Drag narrower past min -> clamped to SIDEBAR_MIN_W (200).
        let grip = rt.presented("sidebar-grip").expect("sidebar-grip").0;
        let gx = grip[0] + grip[2] * 0.5;
        rt.pointer_move(gx, gy);
        rt.pointer_down(gx, gy);
        rt.pointer_move(gx - 600.0, gy);
        rt.pointer_up(gx - 600.0, gy);
        scale_frames(&mut rt, 2);
        assert_eq!(rt.state.sidebar_w, SIDEBAR_MIN_W);
        assert_eq!(sidebar_nav_rect(&rt)[2], SIDEBAR_MIN_W);

        // Double-click resets to SIDEBAR_W (260).
        rt.frame(1.0);
        let grip = rt.presented("sidebar-grip").expect("sidebar-grip").0;
        let gx = grip[0] + grip[2] * 0.5;
        rt.pointer_move(gx, gy);
        rt.pointer_down(gx, gy);
        rt.pointer_up(gx, gy);
        rt.frame(SCALE_FRAME);
        rt.pointer_down(gx, gy);
        rt.pointer_up(gx, gy);
        scale_frames(&mut rt, 2);
        assert_eq!(rt.state.sidebar_w, SIDEBAR_W);
        assert_eq!(sidebar_nav_rect(&rt)[2], SIDEBAR_W);

        // Escape mid-drag cancels and restores the width from before the drag.
        rt.frame(1.0);
        let grip = rt.presented("sidebar-grip").expect("sidebar-grip").0;
        let gx = grip[0] + grip[2] * 0.5;
        rt.pointer_move(gx, gy);
        rt.pointer_down(gx, gy);
        rt.frame(SCALE_FRAME);
        rt.pointer_move(gx + 200.0, gy);
        rt.frame(SCALE_FRAME);
        assert_eq!(rt.state.sidebar_w, 460.0);
        rt.key(rune::KeyEvent { key: rune::Key::Escape, mods: rune::Mods::default() });
        rt.frame(SCALE_FRAME);
        assert_eq!(rt.state.sidebar_w, SIDEBAR_W);
        assert_eq!(sidebar_nav_rect(&rt)[2], SIDEBAR_W);

        // Opening a wide saved sidebar while Notes is open closes Notes when < 480 pt would remain.
        rt.update(|s, _| {
            s.sidebar = false;
            s.sidebar_w = SIDEBAR_MAX_W;
            s.edit.nt.open = true;
        });
        scale_frames(&mut rt, 3);
        rt.update(|s, _| crate::edit::toggle_sidebar(s));
        scale_frames(&mut rt, 2);
        assert!(rt.state.sidebar && !rt.state.edit.nt.open, "wide sidebar closes Notes on 1200 pt window");
        assert!(rt.presented("frame").expect("frame").0[2] >= 480.0);

        // Default 260 stays untouched at 1180x860 under 2x text scale (590 logical pt).
        assert_eq!(sidebar_w_in(SIDEBAR_W, 590.0, 0.0), SIDEBAR_W);
    }

    /// #678: Pages thumbnails, Outline rows and Saved tools tiles stay inside the sidebar at both
    /// minimum and maximum widths, and the grip mirrors to the inner edge under RTL.
    #[test]
    fn sidebar_panels_fit_at_min_and_max_widths_and_rtl_grip_mirrors() {
        let win = (1200.0, 800.0);
        let app = crate::build_headless_app(win);
        let mut rt = app.headless_runtime(win, rune::Env::new(false, 1.0));
        rt.frame(SCALE_FRAME);
        open_text_pdf(&mut rt);
        rt.update(|s, _| {
            s.sidebar = true;
            s.edit.tp.enabled = true;
            if let Some(tab) = s.tab_mut() {
                tab.outline = vec![
                    crate::tab::OutlineRow {
                        depth: 0,
                        title: "A very long outline heading to verify bounds at minimum and maximum widths".into(),
                        page: Some(0),
                        top: None,
                        open: true,
                        action: None,
                    },
                    crate::tab::OutlineRow { depth: 0, title: "Second heading".into(), page: Some(1), top: None, open: true, action: None },
                ];
                tab.ov.rebuild(&tab.outline, false);
            }
        });

        for w in [SIDEBAR_MIN_W, SIDEBAR_W, SIDEBAR_MAX_W] {
            // Outline
            rt.update(|s, _| {
                s.sidebar_w = w;
                if let Some(tab) = s.tab_mut() {
                    tab.outline_loaded = true;
                }
                crate::edit::show_panel(s, crate::edit::Panel::Outline);
            });
            scale_frames(&mut rt, 3);
            let sb = sidebar_nav_rect(&rt);
            assert_eq!(sb[2], w);
            let sw = rt.presented("sidebar-switch").expect("sidebar-switch").0;
            assert!(sw[0] >= sb[0] - 0.5 && sw[0] + sw[2] <= sb[0] + sb[2] + 0.5, "switch {sw:?} outside sidebar {sb:?} at {w}");
            let outline = rt.presented("outline").expect("outline").0;
            assert!(outline[0] >= sb[0] - 0.5 && outline[0] + outline[2] <= sb[0] + sb[2] + 0.5, "outline {outline:?} outside sidebar {sb:?} at {w}");
            let row0 = rt.presented("o0").expect("outline row o0").0;
            assert!(row0[0] >= sb[0] - 0.5 && row0[0] + row0[2] <= sb[0] + sb[2] + 0.5, "o0 {row0:?} outside sidebar {sb:?} at {w}");

            // Pages (thumbnails)
            rt.update(|s, _| crate::edit::show_panel(s, crate::edit::Panel::Pages));
            scale_frames(&mut rt, 3);
            let thumbs = rt.presented("thumbs").expect("thumbs").0;
            assert!(thumbs[0] >= sb[0] - 0.5 && thumbs[0] + thumbs[2] <= sb[0] + sb[2] + 0.5, "thumbs {thumbs:?} outside sidebar {sb:?} at {w}");
            let p0 = rt.presented("p0").expect("thumb row p0").0;
            assert!(p0[0] >= sb[0] - 0.5 && p0[0] + p0[2] <= sb[0] + sb[2] + 0.5, "p0 {p0:?} outside sidebar {sb:?} at {w}");
            let thumb = rt.presented("thumb").expect("thumb").0;
            assert!(thumb[0] >= sb[0] - 0.5 && thumb[0] + thumb[2] <= sb[0] + sb[2] + 0.5, "thumb {thumb:?} outside sidebar {sb:?} at {w}");

            // Saved tools (tool palette)
            rt.update(|s, _| crate::edit::show_panel(s, crate::edit::Panel::ToolPalette));
            scale_frames(&mut rt, 3);
            let tiles: Vec<[f32; 4]> = rt
                .elements()
                .into_iter()
                .filter(|e| !e.exiting && e.key.as_deref().is_some_and(|k| k.starts_with("tool-palette-tile-") && !k.ends_with("-mode")))
                .map(|e| e.rect)
                .collect();
            assert!(!tiles.is_empty(), "expected starter tool palette tiles at {w}");
            for r in &tiles {
                assert!(r[0] >= sb[0] - 0.5 && r[0] + r[2] <= sb[0] + sb[2] + 0.5, "tile {r:?} outside sidebar {sb:?} at {w}");
            }
            if w == SIDEBAR_W {
                assert_eq!(tiles[0][2], 118.0, "default 260 pt sidebar keeps exact 118 pt tiles");
            }
        }

        // RTL: body mirrors the sidebar to the right and pins sidebar-grip to its inner (left) edge.
        let mut rtl_app = test_app_with_outline();
        rtl_app.sidebar_w = 320.0;
        let mut rtl_rt = rune::Runtime::new(
            rtl_app,
            |s: &App, cx: &mut rune::Cx<App>| {
                let k = kit(false);
                let sz = cx.window_size();
                col().dir(Direction::Rtl).w_full().h_full().child(body(s, k, false, sz, 0.0, el().w_full().h_full()))
            },
            (1000.0, 600.0),
            rune::Env::new(false, 1.0),
        );
        rtl_rt.frame(SCALE_FRAME);
        let sb = sidebar_nav_rect(&rtl_rt);
        let grip = rtl_rt.presented("sidebar-grip").expect("rtl sidebar-grip").0;
        let gx = grip[0] + grip[2] * 0.5;
        assert!((sb[0] - (1000.0 - 320.0)).abs() <= 0.5, "RTL sidebar on right: {sb:?}");
        assert!((gx - sb[0]).abs() <= 0.5, "RTL grip on sidebar's inner edge: grip={grip:?} sb={sb:?}");
    }

    /// #894: moving the pointer to the top edge of the window (y = 0.5 / 2.0) over a horizontal
    /// tab or the new-tab button switches/opens tabs directly, while keeping the visual pill inset
    /// calm and leaving empty titlebar space draggable.
    #[test]
    fn horizontal_tabs_and_new_tab_are_clickable_from_top_edge() {
        let win = (1200.0, 800.0);
        let app = crate::build_headless_app(win);
        let mut rt = app.headless_runtime(win, rune::Env::new(false, 1.0));
        rt.frame(SCALE_FRAME);
        rt.update(|s, _| {
            let mut t1 = crate::tab::Tab::new(10, std::path::PathBuf::from("alpha.pdf"));
            t1.title = "alpha.pdf".into();
            let mut t2 = crate::tab::Tab::new(11, std::path::PathBuf::from("beta.pdf"));
            t2.title = "beta.pdf".into();
            let mut t3 = crate::tab::Tab::new(12, std::path::PathBuf::from("gamma.pdf"));
            t3.title = "gamma.pdf".into();
            s.tabs = vec![t1, t2, t3];
            s.active = 0;
        });
        scale_frames(&mut rt, 3);

        let bar = rt.presented("tabs").expect("tabs bar").0;
        assert!(bar[1].abs() <= 0.5, "tab bar starts at top edge: {bar:?}");

        let tab1 = rt.presented("t-10").expect("tab 10").0;
        let tab2 = rt.presented("t-11").expect("tab 11").0;
        let tab3 = rt.presented("t-12").expect("tab 12").0;
        let plus = rt.presented("new-tab").expect("new-tab").0;

        // Clicking at y = 0.5 over inactive tab 2's horizontal center switches to tab 2.
        let t2_cx = tab2[0] + tab2[2] * 0.5;
        rt.pointer_move(t2_cx, 0.5);
        rt.pointer_down(t2_cx, 0.5);
        rt.pointer_up(t2_cx, 0.5);
        scale_frames(&mut rt, 2);
        assert_eq!(rt.state.active, 1, "click at y=0.5 over tab 2 (rect {tab2:?}) must activate tab 2");

        // Clicking at y = 2.0 over inactive tab 3's horizontal center switches to tab 3.
        let t3_cx = tab3[0] + tab3[2] * 0.5;
        rt.pointer_move(t3_cx, 2.0);
        rt.pointer_down(t3_cx, 2.0);
        rt.pointer_up(t3_cx, 2.0);
        scale_frames(&mut rt, 2);
        assert_eq!(rt.state.active, 2, "click at y=2.0 over tab 3 (rect {tab3:?}) must activate tab 3");

        // Clicking at y = 0.5 over tab 1 switches back to tab 1.
        let t1_cx = tab1[0] + tab1[2] * 0.5;
        rt.pointer_move(t1_cx, 0.5);
        rt.pointer_down(t1_cx, 0.5);
        rt.pointer_up(t1_cx, 0.5);
        scale_frames(&mut rt, 2);
        assert_eq!(rt.state.active, 0, "click at y=0.5 over tab 1 (rect {tab1:?}) must activate tab 1");

        // Clicking empty titlebar space to the right of `+` must NOT switch tabs and must still
        // act as a window-drag region.
        let empty_x = (plus[0] + plus[2] + 80.0).min(win.0 - 160.0);
        rt.pointer_move(empty_x, 0.5);
        rt.pointer_down(empty_x, 0.5);
        rt.pointer_move(empty_x + 16.0, 0.5);
        let drag_action = rt.take_titlebar_action();
        rt.pointer_up(empty_x + 16.0, 0.5);
        scale_frames(&mut rt, 2);
        assert_eq!(rt.state.active, 0, "clicking empty space to the right of tabs must not switch tabs");
        assert!(drag_action.is_some(), "dragging empty titlebar space at y=0.5 must start window drag");

        // Dragging tab 1 from y = 1.0 past tab 2 reorders tab 1 after tab 2.
        let from_x = tab1[0] + tab1[2] * 0.5;
        let to_x = tab2[0] + tab2[2] * 0.75;
        rt.pointer_move(from_x, 1.0);
        rt.pointer_down(from_x, 1.0);
        rt.frame(SCALE_FRAME);
        for step in 1..=8 {
            let x = from_x + (to_x - from_x) * (step as f32 / 8.0);
            rt.pointer_move(x, 1.0);
            rt.frame(SCALE_FRAME);
        }
        rt.pointer_up(to_x, 1.0);
        scale_frames(&mut rt, 3);
        let order: Vec<u64> = rt.state.tabs.iter().map(|t| t.id).collect();
        assert_eq!(order, vec![11, 10, 12], "dragging tab 1 from y=1.0 must reorder tabs");

        // Right-clicking tab 2 at y = 1.0 opens its context menu.
        let tab2_after = rt.presented("t-11").expect("tab 11 after reorder").0;
        let r_cx = tab2_after[0] + tab2_after[2] * 0.5;
        rt.pointer_move(r_cx, 1.0);
        rt.secondary_down(r_cx, 1.0);
        rt.secondary_up(r_cx, 1.0);
        scale_frames(&mut rt, 2);
        assert!(rt.state.own_menu.is_some(), "right-click at y=1.0 over tab must open tab menu");
        rt.key(rune::KeyEvent { key: rune::Key::Escape, mods: rune::Mods::default() });
        scale_frames(&mut rt, 2);
        assert!(rt.state.own_menu.is_none());

        // Clicking `+` at y = 0.5 opens a new Start tab.
        let plus_now = rt.presented("new-tab").expect("new-tab").0;
        let p_cx = plus_now[0] + plus_now[2] * 0.5;
        let before_n = rt.state.tabs.len();
        rt.pointer_move(p_cx, 0.5);
        rt.pointer_down(p_cx, 0.5);
        rt.pointer_up(p_cx, 0.5);
        scale_frames(&mut rt, 2);
        assert_eq!(rt.state.tabs.len(), before_n + 1, "click at y=0.5 over `+` (rect {plus_now:?}) must open a new tab");
        assert!(rt.state.tab().is_some_and(|t| t.start), "new tab opened from y=0.5 must be active Start tab");

        // Visual pills stay calmly inset at y = 8..36 (28 pt tall), aligned with leading controls.
        let pill_rect = rt.presented("t-11/tab-pill").expect("tab 11 visual pill").0;
        assert!((pill_rect[1] - 8.0).abs() <= 0.5 && (pill_rect[3] - TAB_PILL_H).abs() <= 0.5, "visual tab pill must remain 28 pt tall at y=8: {pill_rect:?}");
        let plus_pill = rt.presented("new-tab/new-tab-pill").expect("new-tab visual pill").0;
        assert!((plus_pill[1] - 8.0).abs() <= 0.5 && (plus_pill[3] - TAB_PILL_H).abs() <= 0.5, "visual + pill must remain 28 pt tall at y=8: {plus_pill:?}");

        // Hovering at y = 0.5 over an inactive tab hovers that tab without moving downward.
        let hover_tab = rt.presented("t-11").expect("tab 11").0;
        rt.pointer_move(hover_tab[0] + hover_tab[2] * 0.5, 0.5);
        rt.frame(SCALE_FRAME);
        assert_eq!(rt.state.tab_drag.hovered(), Some("11"), "hovering at y=0.5 must hover tab 11");

        // Double-clicking empty titlebar space at y = 0.5 requests zoom/maximize without switching tabs.
        let active_before_dbl = rt.state.active;
        let plus_after = rt.presented("new-tab").expect("new-tab after adding start tab").0;
        let empty_x2 = (plus_after[0] + plus_after[2] + 80.0).min(win.0 - 160.0);
        rt.pointer_move(empty_x2, 0.5);
        rt.pointer_down(empty_x2, 0.5);
        rt.pointer_up(empty_x2, 0.5);
        rt.frame(SCALE_FRAME);
        rt.pointer_down(empty_x2, 0.5);
        let dbl_action = rt.take_titlebar_action();
        rt.pointer_up(empty_x2, 0.5);
        scale_frames(&mut rt, 2);
        assert_eq!(rt.state.active, active_before_dbl, "double-clicking empty titlebar space must not switch tabs");
        assert!(matches!(dbl_action, Some(rune::TitlebarAction::DoubleClick)), "double-clicking empty space at y=0.5 must trigger titlebar double-click: {dbl_action:?}");

        // Middle-clicking a tab at y = 1.0 closes it.
        let tab3_now = rt.presented("t-12").expect("tab 12").0;
        let m_cx = tab3_now[0] + tab3_now[2] * 0.5;
        let count_before_mid = rt.state.tabs.len();
        rt.pointer_move(m_cx, 1.0);
        rt.button_down(m_cx, 1.0, rune::PointerButton::Middle);
        rt.button_up(m_cx, 1.0, rune::PointerButton::Middle);
        scale_frames(&mut rt, 2);
        assert_eq!(rt.state.tabs.len(), count_before_mid - 1, "middle-click at y=1.0 must close tab");
        assert!(rt.state.tabs.iter().all(|t| t.id != 12), "tab 12 must be closed");

        // Clicking the tab's close button closes it.
        let t10 = rt.presented("t-10").expect("tab 10").0;
        rt.pointer_move(t10[0] + t10[2] * 0.5, 22.0);
        rt.frame(SCALE_FRAME);
        let close_btn = rt.presented("tab-close-10").expect("close button for tab 10").0;
        let count_before_x = rt.state.tabs.len();
        rt.pointer_move(close_btn[0] + close_btn[2] * 0.5, close_btn[1] + close_btn[3] * 0.5);
        rt.pointer_down(close_btn[0] + close_btn[2] * 0.5, close_btn[1] + close_btn[3] * 0.5);
        rt.pointer_up(close_btn[0] + close_btn[2] * 0.5, close_btn[1] + close_btn[3] * 0.5);
        scale_frames(&mut rt, 2);
        assert_eq!(rt.state.tabs.len(), count_before_x - 1, "clicking close button must close tab 10");
        assert!(rt.state.tabs.iter().all(|t| t.id != 10), "tab 10 must be closed");

        // Text scales (0.85x, 1.5x, 2.0x): top-edge clicks still switch tabs.
        for scale in [0.85_f32, 1.5, 2.0] {
            let mut srt = scale_runtime(1.0, scale);
            srt.update(|s, _| {
                let mut t1 = crate::tab::Tab::new(30, std::path::PathBuf::from("one.pdf"));
                t1.title = "one.pdf".into();
                let mut t2 = crate::tab::Tab::new(31, std::path::PathBuf::from("two.pdf"));
                t2.title = "two.pdf".into();
                s.tabs = vec![t1, t2];
                s.active = 0;
            });
            scale_frames(&mut srt, 3);
            let r2 = srt.presented("t-31").expect("scaled tab 31").0;
            assert!(r2[1].abs() <= 0.5, "scale {scale}: tab 31 hit box must start at y=0: {r2:?}");
            let cx = r2[0] + r2[2] * 0.5;
            srt.pointer_move(cx, 0.5);
            srt.pointer_down(cx, 0.5);
            srt.pointer_up(cx, 0.5);
            scale_frames(&mut srt, 2);
            assert_eq!(srt.state.active, 1, "scale {scale}: click at y=0.5 must switch to tab 31");
        }

        // Leading-inset titlebar (traffic lights, row_pad = TOP_ROW_PAD): tab hit box reaches y=0
        // while visual pill and leading menu button stay aligned below TOP_ROW_PAD.
        // Passing height = 0.0 keeps caption_row == false on Linux so this always exercises TOP_ROW_PAD.
        let mut mac_app = crate::app::init();
        let mut m1 = crate::tab::Tab::new(40, std::path::PathBuf::from("a.pdf"));
        m1.title = "a.pdf".into();
        let mut m2 = crate::tab::Tab::new(41, std::path::PathBuf::from("b.pdf"));
        m2.title = "b.pdf".into();
        mac_app.tabs = vec![m1, m2];
        mac_app.active = 0;
        let mut mac_rt = rune::Runtime::new(
            mac_app,
            |s: &App, _: &mut rune::Cx<App>| {
                let k = kit(false);
                col().w_full().h_full().child(tab_bar(s, k, rune::ChromeInsets::new(74.0, 0.0, 0.0), Some(800.0)))
            },
            (1000.0, 120.0),
            rune::Env::new(false, 1.0),
        );
        mac_rt.frame(SCALE_FRAME);
        let mac_t2 = mac_rt.presented("t-41").expect("mac tab 41").0;
        let mac_pill = mac_rt.presented("t-41/tab-pill").expect("mac tab 41 pill").0;
        let mac_menu = mac_rt.presented("app-menu").expect("mac menu").0;
        assert!(mac_t2[1].abs() <= 0.5, "mac insets: tab hit box must start at y=0: {mac_t2:?}");
        assert!((mac_pill[1] - mac_menu[1]).abs() <= 0.5, "mac insets: visual pill y={} must align with menu button y={}", mac_pill[1], mac_menu[1]);
        let mcx = mac_t2[0] + mac_t2[2] * 0.5;
        mac_rt.pointer_move(mcx, 0.5);
        mac_rt.pointer_down(mcx, 0.5);
        mac_rt.pointer_up(mcx, 0.5);
        scale_frames(&mut mac_rt, 2);
        assert_eq!(mac_rt.state.active, 1, "mac insets: click at y=0.5 must switch to tab 41");

        // RTL layout: clicking at y = 0.5 over the inactive tab switches cleanly.
        let mut rtl_app = crate::app::init();
        let mut r1 = crate::tab::Tab::new(50, std::path::PathBuf::from("rtl1.pdf"));
        r1.title = "rtl1.pdf".into();
        let mut r2 = crate::tab::Tab::new(51, std::path::PathBuf::from("rtl2.pdf"));
        r2.title = "rtl2.pdf".into();
        rtl_app.tabs = vec![r1, r2];
        rtl_app.active = 0;
        let mut rtl_rt = rune::Runtime::new(
            rtl_app,
            |s: &App, _: &mut rune::Cx<App>| {
                let k = kit(false);
                col().dir(Direction::Rtl).w_full().h_full().child(tab_bar(s, k, rune::ChromeInsets::default(), Some(800.0)))
            },
            (1000.0, 120.0),
            rune::Env::new(false, 1.0),
        );
        rtl_rt.frame(SCALE_FRAME);
        let rt1 = rtl_rt.presented("t-50").expect("rtl tab 50").0;
        let rt2 = rtl_rt.presented("t-51").expect("rtl tab 51").0;
        assert!(rt1[0] > rt2[0], "RTL tab 50 ({rt1:?}) must sit to the right of tab 51 ({rt2:?})");
        assert!(rt2[1].abs() <= 0.5, "RTL tab 51 hit box must start at y=0: {rt2:?}");
        let rcx = rt2[0] + rt2[2] * 0.5;
        rtl_rt.pointer_move(rcx, 0.5);
        rtl_rt.pointer_down(rcx, 0.5);
        rtl_rt.pointer_up(rcx, 0.5);
        scale_frames(&mut rtl_rt, 2);
        assert_eq!(rtl_rt.state.active, 1, "RTL: click at y=0.5 must switch to tab 51");

        // Grouped tabs: expanded group paints a single group-accent bar (never duplicated on the
        // outer full-height slot), and a collapsed group emits no stray separator before the next tab.
        let mut grp_app = crate::app::init();
        let mut g1 = crate::tab::Tab::new(60, std::path::PathBuf::from("g1.pdf"));
        g1.title = "g1.pdf".into();
        let mut g2 = crate::tab::Tab::new(61, std::path::PathBuf::from("g2.pdf"));
        g2.title = "g2.pdf".into();
        g2.group = Some(1);
        let mut g3 = crate::tab::Tab::new(62, std::path::PathBuf::from("g3.pdf"));
        g3.title = "g3.pdf".into();
        let mut g4 = crate::tab::Tab::new(63, std::path::PathBuf::from("g4.pdf"));
        g4.title = "g4.pdf".into();
        grp_app.tabs = vec![g1, g2, g3, g4];
        grp_app.active = 3;
        grp_app.tab_groups = vec![reader_core::tabs::TabGroup { id: 1, name: "Grp".into(), color: 0, collapsed: false }];
        let mut grp_rt = rune::Runtime::new(
            grp_app,
            |s: &App, _: &mut rune::Cx<App>| {
                let k = kit(false);
                col().w_full().h_full().child(tab_bar(s, k, rune::ChromeInsets::default(), Some(800.0)))
            },
            (1000.0, 120.0),
            rune::Env::new(false, 1.0),
        );
        grp_rt.frame(SCALE_FRAME);
        let accent_count = grp_rt.elements().into_iter().filter(|e| !e.exiting && e.key.as_deref() == Some("group-accent")).count();
        assert_eq!(accent_count, 1, "expanded grouped tab must render exactly one group-accent bar");
        grp_rt.update(|s, _| s.tab_groups[0].collapsed = true);
        scale_frames(&mut grp_rt, 2);
        assert!(grp_rt.presented("t-62/tab-separator").is_none(), "tab immediately after a collapsed group must have no stray separator");

        // Vertical tabs mode keeps working with zero regression.
        rt.update(|s, _| s.tab_layout.vertical = true);
        scale_frames(&mut rt, 3);
        assert!(rt.presented("tab-rail").is_some(), "vertical tab rail must mount cleanly");
    }

    #[test]
    fn switch_kit_keeps_legible_contrast_and_bright_knob_across_all_theme_colours() {
        for colour in 0..=crate::theme_color::ALL.len() {
            crate::theme_color::with_test(colour, || {
                for dark in [false, true] {
                    let sk = switch_kit(dark);
                    let on_track = sk.c.bg_accent;
                    let off_track = sk.c.layer_04;
                    let knob_on = sk.c.knob_on;

                    // Checked knob must stay bright so Rune's white depth sheen (`depth_top`)
                    // never creates an inverted white-to-dark metallic gradient.
                    assert!(
                        knob_on.luminance() >= 0.85,
                        "colour {colour} dark={dark}: knob_on luminance {} must stay bright (got {})",
                        knob_on.luminance(),
                        knob_on.hex(),
                    );

                    // WCAG 1.4.11 non-text contrast (>= 3:1) between checked track and knob.
                    let track_knob = on_track.contrast(knob_on);
                    assert!(
                        track_knob >= 3.0,
                        "colour {colour} dark={dark}: ON track {} vs knob {} contrast {track_knob:.2} < 3.0",
                        on_track.hex(),
                        knob_on.hex(),
                    );

                    // Checked track must remain clearly distinguishable from the unchecked track
                    // and from the Settings card surface (`layer_01`).
                    assert_ne!(
                        on_track.hex(),
                        off_track.hex(),
                        "colour {colour} dark={dark}: ON track must differ from OFF track",
                    );
                    if colour == 0 && dark {
                        let on_vs_off = on_track.contrast(off_track);
                        assert!(
                            on_vs_off >= 3.0,
                            "Black & white dark ON track {} vs OFF track {} contrast {on_vs_off:.2} < 3.0",
                            on_track.hex(),
                            off_track.hex(),
                        );
                        let track_card = on_track.contrast(sk.c.layer_01);
                        assert!(
                            track_card >= 3.0,
                            "Black & white dark ON track {} vs card {} contrast {track_card:.2} < 3.0",
                            on_track.hex(),
                            sk.c.layer_01.hex(),
                        );
                    }
                }
            });
        }
    }

    fn announcement_rt() -> rune::Runtime<App> {
        crate::init_headless_process();
        let size = (1180.0, 860.0);
        crate::build_headless_app(size).headless_runtime(size, rune::Env::new(false, 1.0))
    }

    fn push_pdf_tab(rt: &mut rune::Runtime<App>, id: u64, title: &str) {
        let doc = reader_core::Document::from_bytes(three_page_pdf(), None).expect("open test pdf");
        let sizes = std::sync::Arc::new(doc.page_sizes_quick(&[]).0);
        let title = title.to_string();
        rt.update(move |s, _| {
            s.viewport = [960.0, 760.0];
            s.scale = 1.0;
            s.canvas = [1200.0, 800.0];
            s.text_scale = 1.0;
            let mut tab = crate::tab::Tab::new(id, std::path::PathBuf::from(format!("{title}.pdf")));
            tab.title = title;
            tab.doc = Some(doc);
            tab.view.layout = crate::layout::Layout::new(sizes, 1.0, s.viewport, s.scale);
            tab.view.fit = crate::tab::Fit::None;
            tab.view.placed = true;
            tab.view.viewport = s.viewport;
            tab.view.vis = crate::tiles::vis_key(&tab.view, s.viewport, s.scale);
            s.tabs.push(tab);
            s.active = s.tabs.len() - 1;
        });
    }

    #[test]
    fn system_increased_contrast_selects_high_kits_and_restores_base() {
        crate::theme_color::with_test(0, || {
            set_increased_contrast(false);
            fn view(_: &App, cx: &mut rune::Cx<App>) -> El {
                set_increased_contrast(cx.system_increased_contrast() || cx.system_contrast().is_some());
                let k = kit(false);
                col().w_full().h_full().fill(k.c.bg_base).child(text("x").font(k.ty.ui).color(k.c.text_muted))
            }
            let base = kit(true);
            assert!(!base.is_increased_contrast());
            let (base_muted, base_border) = (base.c.text_muted, base.c.border_base);
            let mut rt = rune::Runtime::new(crate::app::init_headless(), view, (400.0, 300.0), rune::Env::new(false, 1.0));
            rt.frame(0.0);
            assert!(!increased_contrast());
            assert_eq!(kit(true).c.text_muted, base_muted);

            rt.set_system_increased_contrast(true);
            rt.frame(1.0 / 60.0);
            let high = kit(true);
            assert!(increased_contrast());
            assert!(high.is_increased_contrast());
            assert_ne!(high.c.text_muted, base_muted);
            assert_ne!(high.c.border_base, base_border);
            assert!(
                high.text_short_of_floor().is_empty(),
                "increased-contrast kit still short of WCAG floors: {:?}",
                high.text_short_of_floor()
            );

            rt.set_system_increased_contrast(false);
            rt.frame(1.0 / 60.0);
            let back = kit(true);
            assert!(!increased_contrast());
            assert!(!back.is_increased_contrast());
            assert_eq!(back.c.text_muted, base_muted);
            assert_eq!(back.c.border_base, base_border);
            set_increased_contrast(false);
        });
    }

    #[test]
    fn announces_document_open_tab_switch_and_close_once() {
        let mut rt = announcement_rt();
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.take_announcements().is_empty(), "launch is silent");

        push_pdf_tab(&mut rt, 1, "alpha");
        rt.frame(0.05);
        assert_eq!(rt.take_announcements(), vec![("alpha".to_string(), rune::LiveRegion::Polite)]);
        rt.frame(0.05);
        assert!(rt.take_announcements().is_empty(), "an open document is announced once, without page/zoom spam");

        push_pdf_tab(&mut rt, 2, "beta");
        rt.frame(0.05);
        assert_eq!(rt.take_announcements(), vec![("beta".to_string(), rune::LiveRegion::Polite)]);

        rt.update(|s, _| {
            s.tabs.clear();
            s.active = 0;
        });
        rt.frame(0.05);
        assert_eq!(rt.take_announcements(), vec![(t::open_a_pdf().to_string(), rune::LiveRegion::Polite)]);
    }

    #[test]
    fn announces_page_turns_immediately_then_settles_rapid_turns() {
        let mut rt = announcement_rt();
        push_pdf_tab(&mut rt, 1, "pages");
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.take_announcements().is_empty());

        rt.update(|s, _| s.tab_mut().unwrap().view.vis.current = 1);
        rt.frame(0.05);
        assert_eq!(
            rt.take_announcements(),
            vec![(t::mobile_page_of_count(2, 3), rune::LiveRegion::Polite)]
        );

        rt.update(|s, _| s.tab_mut().unwrap().view.vis.current = 2);
        rt.frame(0.05);
        assert!(rt.take_announcements().is_empty(), "a rapid turn inside the settle window waits");
        rt.frame(0.05);
        assert!(rt.take_announcements().is_empty(), "still settling");
        rt.frame(0.20);
        assert_eq!(
            rt.take_announcements(),
            vec![(t::mobile_page_of_count(3, 3), rune::LiveRegion::Polite)]
        );
    }

    #[test]
    fn announces_zoom_changes_with_settle_throttle() {
        let mut rt = announcement_rt();
        push_pdf_tab(&mut rt, 1, "zoom");
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.take_announcements().is_empty());
        // Past the post-open settle window, where layout/fit changes stay silent.
        rt.frame(0.3);

        rt.update(|s, _| s.zoom_step(true));
        rt.frame(0.05);
        let zoom_msg = |pct: u32| format!("{} {}", t::zoom(), t::zoom_percent(pct));
        assert_eq!(rt.take_announcements(), vec![(zoom_msg(125), rune::LiveRegion::Polite)]);

        rt.update(|s, _| s.zoom_step(true));
        rt.frame(0.05);
        rt.update(|s, _| s.zoom_step(true));
        rt.frame(0.05);
        assert!(rt.take_announcements().is_empty(), "rapid zoom steps settle to one announcement");
        rt.frame(0.30);
        assert_eq!(rt.take_announcements(), vec![(zoom_msg(200), rune::LiveRegion::Polite)]);
    }

    #[test]
    fn announces_search_results_and_steps_once_each() {
        let mut rt = announcement_rt();
        push_pdf_tab(&mut rt, 1, "search");
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.take_announcements().is_empty());

        rt.update(|s, _| {
            s.search_open = true;
            let t = s.tab_mut().unwrap();
            t.search.query = "needle".into();
            t.search.done = false;
            t.search.pages.insert(0, 2);
        });
        rt.frame(0.05);
        assert!(rt.take_announcements().is_empty(), "unfinished search stays quiet");

        rt.update(|s, _| {
            let t = s.tab_mut().unwrap();
            t.search.done = true;
            t.search.current = None;
        });
        rt.frame(0.05);
        assert_eq!(
            rt.take_announcements(),
            vec![(t::mobile_match_total(2), rune::LiveRegion::Polite)]
        );

        rt.update(|s, _| s.tab_mut().unwrap().search.current = Some((0, 0)));
        rt.frame(0.05);
        assert_eq!(
            rt.take_announcements(),
            vec![(t::mobile_match_count(1, 2), rune::LiveRegion::Polite)]
        );
        rt.frame(0.05);
        assert!(rt.take_announcements().is_empty(), "unchanged match does not repeat");

        rt.update(|s, _| s.tab_mut().unwrap().search.current = Some((0, 1)));
        rt.frame(0.05);
        assert_eq!(
            rt.take_announcements(),
            vec![(t::mobile_match_count(2, 2), rune::LiveRegion::Polite)]
        );

        rt.update(|s, _| {
            let t = s.tab_mut().unwrap();
            t.search.query = "absent".into();
            t.search.pages.clear();
            t.search.current = None;
            t.search.done = true;
        });
        rt.frame(0.05);
        assert_eq!(
            rt.take_announcements(),
            vec![(t::find_no_matches().to_string(), rune::LiveRegion::Polite)]
        );
        rt.frame(0.05);
        assert!(rt.take_announcements().is_empty());
    }

    #[test]
    fn undo_and_redo_announce_only_when_history_moves() {
        crate::init_headless_process();
        let mut rt = rune::Runtime::new(
            test_app_with_outline(),
            |_: &App, _: &mut rune::Cx<App>| col(),
            (1200.0, 800.0),
            rune::Env::new(false, 1.0),
        );
        fn poll(rt: &mut rune::Runtime<App>) {
            rt.update(|s, tx| {
                crate::app::poll(s, 1.0, tx);
            });
        }
        rt.frame(0.0);
        poll(&mut rt);
        let _ = rt.take_announcements();

        rt.update(crate::commands::undo);
        poll(&mut rt);
        assert!(rt.take_announcements().is_empty(), "nothing to undo stays silent");

        crate::edit::apply(&mut rt.state, reader_ops::edit::Op::Rotate { pages: vec![0], degrees: 90, absolute: false }).expect("rotate");
        poll(&mut rt);
        assert!(rt.take_announcements().is_empty(), "an edit revises the document without re-announcing its title");
        rt.update(crate::commands::undo);
        poll(&mut rt);
        assert_eq!(rt.take_announcements(), vec![(t::undo().to_string(), rune::LiveRegion::Polite)]);

        rt.update(crate::commands::redo);
        poll(&mut rt);
        assert_eq!(rt.take_announcements(), vec![(t::redo().to_string(), rune::LiveRegion::Polite)]);

        rt.update(crate::commands::redo);
        poll(&mut rt);
        assert!(rt.take_announcements().is_empty(), "nothing to redo stays silent");
    }
}
