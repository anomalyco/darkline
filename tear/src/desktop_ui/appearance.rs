//! Settings ▸ Appearance and the per-tab Page appearance submenu, driven through the real Rune UI:
//! app appearance (System/Light/Dark) and simulated OS dark-mode changes, global page appearance
//! and custom colours (swatches, six-digit live apply, #RGB commit/blur, invalid-hex preservation
//! with stable layout, low-contrast warning and Improve contrast), Keep image colours, per-tab
//! overrides across tabs and same-document split panes, and Change page colours… opening Settings
//! without changing the global default. Every state checked here is read from the live app.
//!
//! Planted faults (mutating runtime state, never the checks): `desktop-ui-follow-app-raw-os`
//! resolves Follow app with raw OS dark after an app/OS appearance change; `desktop-ui-override-bleed`
//! bleeds a per-tab override to the other tabs (and clears pinned overrides on a global change);
//! `desktop-ui-change-colours-mutates-default` changes the global page appearance to Custom when
//! Change page colours… opens Settings; `desktop-ui-invalid-hex-applied` replaces the custom
//! colour with [0, 0, 0] after an invalid hex entry; `desktop-ui-improve-contrast-noop` restores
//! the low-contrast ink after Improve contrast is pressed.

use super::{Action, Model, Rt, Snap, key, mod_key, settle};
use crate::ui_geometry;
use reader_core::{PageAppearance, PagePreset, PageTheme, contrast_ratio, format_hex_rgb, improve_ink_contrast};
use reader_desktop::rune::{Key, KeyEvent, Mods};
use serde::{Deserialize, Serialize};
use tear_host::Choice;

pub const BUG_FOLLOW_RAW_OS: &str = "desktop-ui-follow-app-raw-os";
pub const BUG_OVERRIDE_BLEED: &str = "desktop-ui-override-bleed";
pub const BUG_CHANGE_COLOURS: &str = "desktop-ui-change-colours-mutates-default";
pub const BUG_INVALID_HEX: &str = "desktop-ui-invalid-hex-applied";
pub const BUG_IMPROVE_NOOP: &str = "desktop-ui-improve-contrast-noop";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AppM {
    #[default]
    System,
    Light,
    Dark,
}

impl AppM {
    pub fn from_index(i: u8) -> Option<Self> {
        match i {
            0 => Some(Self::System),
            1 => Some(Self::Light),
            2 => Some(Self::Dark),
            _ => None,
        }
    }
    pub fn index(self) -> usize {
        match self {
            Self::System => 0,
            Self::Light => 1,
            Self::Dark => 2,
        }
    }
    pub fn config_value(self) -> Option<&'static str> {
        match self {
            Self::System => None,
            Self::Light => Some("light"),
            Self::Dark => Some("dark"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PageAppM {
    FollowApp,
    #[default]
    Original,
    Sepia,
    Sage,
    Dark,
    Custom,
}

impl PageAppM {
    pub fn from_index(i: u8) -> Option<Self> {
        match i {
            0 => Some(Self::FollowApp),
            1 => Some(Self::Original),
            2 => Some(Self::Sepia),
            3 => Some(Self::Sage),
            4 => Some(Self::Dark),
            5 => Some(Self::Custom),
            _ => None,
        }
    }
    pub fn id(self) -> &'static str {
        match self {
            Self::FollowApp => "follow-app",
            Self::Original => "original",
            Self::Sepia => "sepia",
            Self::Sage => "sage",
            Self::Dark => "dark",
            Self::Custom => "custom",
        }
    }
    pub fn to_core(self) -> PageAppearance {
        match self {
            Self::FollowApp => PageAppearance::FollowApp,
            Self::Original => PageAppearance::Original,
            Self::Sepia => PageAppearance::Sepia,
            Self::Sage => PageAppearance::Sage,
            Self::Dark => PageAppearance::Dark,
            Self::Custom => PageAppearance::Custom,
        }
    }
    pub fn from_core(p: PageAppearance) -> Self {
        match p {
            PageAppearance::FollowApp => Self::FollowApp,
            PageAppearance::Original => Self::Original,
            PageAppearance::Sepia => Self::Sepia,
            PageAppearance::Sage => Self::Sage,
            PageAppearance::Dark => Self::Dark,
            PageAppearance::Custom => Self::Custom,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PresetM {
    Original,
    Sepia,
    Sage,
    Dark,
    Custom,
}

impl PresetM {
    pub fn from_index(i: u8) -> Option<Self> {
        match i {
            0 => Some(Self::Original),
            1 => Some(Self::Sepia),
            2 => Some(Self::Sage),
            3 => Some(Self::Dark),
            4 => Some(Self::Custom),
            _ => None,
        }
    }
    pub fn to_core(self) -> PagePreset {
        match self {
            Self::Original => PagePreset::Original,
            Self::Sepia => PagePreset::Sepia,
            Self::Sage => PagePreset::Sage,
            Self::Dark => PagePreset::Dark,
            Self::Custom => PagePreset::Custom,
        }
    }
}

/// The live app's appearance and page-theme state after a step, read from the app itself.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AppSnap {
    pub appearance_index: usize,
    pub appearance_dark_env: bool,
    pub app_dark: bool,
    pub system_dark: bool,
    pub env_system_dark: bool,
    pub observed_system_dark: bool,
    pub default_theme_bits: u64,
    pub page_theme_bits: u64,
    pub page_appearance: String,
    pub custom_paper: [u8; 3],
    pub custom_ink: [u8; 3],
    pub keep_images: bool,
    pub cfg_appearance: Option<String>,
    pub cfg_page_theme: Option<String>,
    pub cfg_page_paper: Option<String>,
    pub cfg_page_ink: Option<String>,
    pub cfg_preserve_images: Option<bool>,
    pub cfg_dark_pages: Option<bool>,
    pub cfg_problems: Vec<String>,
    pub cfg_export: String,
    pub cfg_file: Option<String>,
}

pub fn app_snap(rt: &Rt) -> AppSnap {
    let s = &rt.state;
    let env_dark = rt.env().system_dark;
    AppSnap {
        appearance_index: reader_desktop::appearance::index(),
        appearance_dark_env: reader_desktop::appearance::dark(env_dark),
        app_dark: s.app_dark(),
        system_dark: s.system_dark,
        env_system_dark: env_dark,
        observed_system_dark: s.observed_system_dark.get(),
        default_theme_bits: s.default_page_theme().to_bits(),
        page_theme_bits: s.page_theme().to_bits(),
        page_appearance: s.page_prefs.appearance.id().to_string(),
        custom_paper: s.page_prefs.custom_paper,
        custom_ink: s.page_prefs.custom_ink,
        keep_images: s.page_prefs.keep_images,
        cfg_appearance: reader_desktop::config::string("appearance"),
        cfg_page_theme: reader_desktop::config::string("page-theme"),
        cfg_page_paper: reader_desktop::config::string("page-paper"),
        cfg_page_ink: reader_desktop::config::string("page-ink"),
        cfg_preserve_images: reader_desktop::config::switch("preserve-images"),
        cfg_dark_pages: reader_desktop::config::switch("dark-pages"),
        cfg_problems: reader_desktop::config::problems(),
        cfg_export: reader_desktop::config::export(),
        cfg_file: reader_desktop::config::path().and_then(|p| std::fs::read_to_string(p).ok()),
    }
}

pub fn app_dark(m: &Model) -> bool {
    match m.app_appearance {
        AppM::System => m.system_dark,
        AppM::Light => false,
        AppM::Dark => true,
    }
}

pub fn resolve_theme(m: &Model, preset: Option<PresetM>) -> PageTheme {
    match preset {
        Some(p) => p.to_core().resolve(m.custom_paper, m.custom_ink, m.keep_images),
        None => m.page_appearance.to_core().resolve(app_dark(m), m.custom_paper, m.custom_ink, m.keep_images),
    }
}

pub fn default_theme(m: &Model) -> PageTheme {
    resolve_theme(m, None)
}

fn err<T>(name: &str, msg: impl std::fmt::Display) -> Result<T, String> {
    Err(format!("{name}: {msg}"))
}

fn input_key(field: u8) -> &'static str {
    if field == 0 { "page-paper-input" } else { "page-ink-input" }
}

fn hex_text(rgb: [u8; 3]) -> String {
    format_hex_rgb(rgb)
}

const HEX6: [[[u8; 3]; 3]; 2] = [
    // paper: live six digits, #RGB on Return, #RGB on blur
    [[0xE8, 0xEE, 0xF4], [0xFF, 0x66, 0xEE], [0x99, 0xCC, 0x55]],
    // ink
    [[0x1A, 0x2A, 0x3A], [0x22, 0x44, 0x66], [0x33, 0x55, 0x77]],
];

const HEX3: [[&str; 2]; 2] = [["#F6E", "#9C5"], ["#246", "#357"]];

const INVALID: [&str; 4] = ["#12G", "zzzzzz", "#12345", ""];

const LOW_PAIRS: [([u8; 3], [u8; 3]); 2] = [([0xF0, 0xE8, 0xD8], [0xC8, 0xBF, 0xA8]), ([0x88, 0x88, 0x88], [0x99, 0x99, 0x99])];

fn predict_hex(m: &mut Model, field: u8, kind: u8) -> Result<(), String> {
    if field > 1 {
        return err("desktop-ui/appearance", format!("no hex field {field}"));
    }
    let f = field as usize;
    match kind {
        0 | 1 | 2 | 3..=6 => {
            // 0 is a six-digit live value; 1/2 are #RGB commits that expand; 3..6 end with a fix.
            let rgb = if kind == 1 { HEX6[f][1] } else if kind == 2 { HEX6[f][2] } else { HEX6[f][0] };
            if field == 0 {
                m.custom_paper = rgb;
            } else {
                m.custom_ink = rgb;
            }
        }
        _ => return err("desktop-ui/appearance", format!("no hex kind {kind}")),
    }
    Ok(())
}

pub fn predict(m: &mut Model, a: &Action) -> Result<(), String> {
    match a {
        Action::AppAppearance { choice } => {
            m.app_appearance = AppM::from_index(*choice).ok_or_else(|| format!("no app appearance {choice}"))?;
        }
        Action::SystemDark { dark } => m.system_dark = *dark,
        Action::PageAppearance { choice } => {
            m.page_appearance = PageAppM::from_index(*choice).ok_or_else(|| format!("no page appearance {choice}"))?;
        }
        Action::KeepImages => m.keep_images = !m.keep_images,
        Action::Swatch { index } => {
            let pair = PageTheme::CUSTOM_SWATCHES.get(*index as usize).copied().ok_or_else(|| format!("no swatch {index}"))?;
            m.custom_paper = pair.0;
            m.custom_ink = pair.1;
        }
        Action::Hex { field, kind } => predict_hex(m, *field, *kind)?,
        Action::ImproveContrast { variant } => {
            let (paper, ink) = LOW_PAIRS.get(*variant as usize).copied().ok_or_else(|| format!("no low-contrast pair {variant}"))?;
            if contrast_ratio(paper, ink) >= PageTheme::MIN_CONTRAST {
                return err("desktop-ui/appearance", "low-contrast pair is not below 4.5:1");
            }
            let fixed = improve_ink_contrast(paper, ink);
            if fixed == ink {
                return err("desktop-ui/appearance", "Improve contrast would not change the ink");
            }
            m.custom_paper = paper;
            m.custom_ink = fixed;
        }
        Action::PageOverride { preset } | Action::SplitOverride { preset } => {
            let split = matches!(a, Action::SplitOverride { .. });
            let t = m.tabs.get_mut(m.active).ok_or("no active tab")?;
            if t.start || t.path.is_empty() {
                return err("desktop-ui/appearance", "no document for a per-tab override");
            }
            t.page_override = match preset {
                Some(i) => Some(PresetM::from_index(*i).ok_or_else(|| format!("no preset {i}"))?),
                None => None,
            };
            if split {
                // split::pick_this builds a fresh second view and swap/separate keeps that view,
                // whose navigation history is empty.
                t.back.clear();
                t.forward.clear();
            }
        }
        Action::ChangeColours => {}
        _ => return err("desktop-ui/appearance", "not an appearance action"),
    }
    Ok(())
}

pub fn verify(m: &Model, s: &Snap) -> Result<(), super::Failure> {
    let a = &s.app;
    let want_index = m.app_appearance.index();
    if a.appearance_index != want_index {
        return Err(super::fail("appearance/index", format!("appearance::index() is {}, the model expects {want_index} ({:?})", a.appearance_index, m.app_appearance)));
    }
    let want_dark = app_dark(m);
    if a.app_dark != want_dark || a.appearance_dark_env != want_dark {
        return Err(super::fail("appearance/dark", format!("app_dark {} and appearance::dark(env {}) {} , the model expects {want_dark} (app {:?}, OS {})", a.app_dark, a.env_system_dark, a.appearance_dark_env, m.app_appearance, m.system_dark)));
    }
    if a.system_dark != m.system_dark || a.env_system_dark != m.system_dark || a.observed_system_dark != m.system_dark {
        return Err(super::fail("appearance/os-dark", format!("OS dark app {} env {} observed {}, the model expects {}", a.system_dark, a.env_system_dark, a.observed_system_dark, m.system_dark)));
    }
    let want_default = default_theme(m).to_bits();
    if a.default_theme_bits != want_default {
        return Err(super::fail("appearance/default-theme", format!("default page theme {:#x}, the model expects {:#x} (appearance {:?}, app dark {want_dark}, custom {:?}/{:?} keep {})", a.default_theme_bits, want_default, m.page_appearance, m.custom_paper, m.custom_ink, m.keep_images)));
    }
    let want_page = match m.active_tab() {
        Some(t) => resolve_theme(m, t.page_override),
        None => default_theme(m),
    };
    if a.page_theme_bits != want_page.to_bits() {
        return Err(super::fail("appearance/page-theme", format!("page_theme() {:#x}, the model expects {:#x}", a.page_theme_bits, want_page.to_bits())));
    }
    if a.page_appearance != m.page_appearance.id() {
        return Err(super::fail("appearance/page-appearance", format!("global page appearance {}, the model expects {}", a.page_appearance, m.page_appearance.id())));
    }
    if a.custom_paper != m.custom_paper || a.custom_ink != m.custom_ink {
        return Err(super::fail("appearance/custom-colours", format!("custom paper #{:02X}{:02X}{:02X} ink #{:02X}{:02X}{:02X}, the model expects #{:02X}{:02X}{:02X} / #{:02X}{:02X}{:02X}", a.custom_paper[0], a.custom_paper[1], a.custom_paper[2], a.custom_ink[0], a.custom_ink[1], a.custom_ink[2], m.custom_paper[0], m.custom_paper[1], m.custom_paper[2], m.custom_ink[0], m.custom_ink[1], m.custom_ink[2])));
    }
    if a.keep_images != m.keep_images {
        return Err(super::fail("appearance/keep-images", format!("keep image colours {}, the model expects {}", a.keep_images, m.keep_images)));
    }
    let want_cfg_app = m.app_appearance.config_value().map(str::to_string);
    if a.cfg_appearance != want_cfg_app {
        return Err(super::fail("appearance/config-appearance", format!("settings.toml appearance {:?}, the model expects {:?}", a.cfg_appearance, want_cfg_app)));
    }
    let want_cfg_pt = (m.page_appearance != PageAppM::Original).then(|| m.page_appearance.id().to_string());
    if a.cfg_page_theme != want_cfg_pt {
        return Err(super::fail("appearance/config-page-theme", format!("settings.toml page-theme {:?}, the model expects {:?}", a.cfg_page_theme, want_cfg_pt)));
    }
    let want_cfg_paper = (m.custom_paper != PageTheme::DEFAULT_CUSTOM_PAPER).then(|| format_hex_rgb(m.custom_paper));
    if a.cfg_page_paper != want_cfg_paper {
        return Err(super::fail("appearance/config-page-paper", format!("settings.toml page-paper {:?}, the model expects {:?}", a.cfg_page_paper, want_cfg_paper)));
    }
    let want_cfg_ink = (m.custom_ink != PageTheme::DEFAULT_CUSTOM_INK).then(|| format_hex_rgb(m.custom_ink));
    if a.cfg_page_ink != want_cfg_ink {
        return Err(super::fail("appearance/config-page-ink", format!("settings.toml page-ink {:?}, the model expects {:?}", a.cfg_page_ink, want_cfg_ink)));
    }
    let want_cfg_keep = (!m.keep_images).then_some(false);
    if a.cfg_preserve_images != want_cfg_keep {
        return Err(super::fail("appearance/config-preserve-images", format!("settings.toml preserve-images {:?}, the model expects {:?}", a.cfg_preserve_images, want_cfg_keep)));
    }
    if a.cfg_dark_pages.is_some() {
        return Err(super::fail("appearance/config-legacy-dark-pages", format!("legacy dark-pages remains {:?}", a.cfg_dark_pages)));
    }
    if !a.cfg_problems.is_empty() {
        return Err(super::fail("appearance/config-problems", format!("settings.toml has problems: {:?}", a.cfg_problems)));
    }
    let persisted_something = want_cfg_app.is_some() || want_cfg_pt.is_some() || want_cfg_paper.is_some() || want_cfg_ink.is_some() || want_cfg_keep.is_some();
    // config::export() renders an empty document as "version = 1\n", while save() writes an empty
    // file for an empty document; accept both default spellings, but require the disk file to
    // match whenever anything is persisted or the file exists (so reverting keys clears them).
    let disk_matches = if a.cfg_export == "version = 1\n" {
        matches!(a.cfg_file.as_deref(), Some("") | Some("version = 1\n"))
    } else {
        a.cfg_file.as_deref() == Some(a.cfg_export.as_str())
    };
    if (persisted_something || a.cfg_file.is_some()) && !disk_matches {
        return Err(super::fail("appearance/config-persisted", format!("settings.toml on disk {:?} differs from the config document {:?}", a.cfg_file, a.cfg_export)));
    }
    for (got, want) in s.tabs.iter().zip(&m.tabs) {
        let want_override = want.page_override.map(|p| p.to_core());
        let got_override = match got.page_override.as_deref() {
            None => None,
            Some(s) => Some(PagePreset::parse(s).ok_or_else(|| super::fail("appearance/tab-override", format!("tab {} has unrecognized page override {s:?}", got.id)))?),
        };
        if got_override != want_override {
            return Err(super::fail("appearance/tab-override", format!("tab {} override {:?}, the model expects {:?}", got.id, got.page_override, want.page_override)));
        }
        let expected = resolve_theme(m, want.page_override).to_bits();
        if got.theme_bits != expected {
            return Err(super::fail("appearance/tab-theme", format!("tab {} theme {:#x} (override {:?}), the model expects {:#x} (override {:?}, global {:?}, custom {:?}/{:?} keep {}, app dark {})", got.id, got.theme_bits, got.page_override, expected, want.page_override, m.page_appearance, m.custom_paper, m.custom_ink, m.keep_images, want_dark)));
        }
        if let Some(second) = got.second_theme_bits
            && second != expected
        {
            return Err(super::fail("appearance/tab-second-theme", format!("tab {} split pane theme {:#x}, the model expects {:#x}", got.id, second, expected)));
        }
    }
    Ok(())
}

pub(super) fn element_shown(rt: &Rt, key: &str) -> bool {
    rt.elements().into_iter().any(|e| !e.exiting && e.opacity > 0.01 && e.key.as_deref() == Some(key) && e.rect[2] > 1.0 && e.rect[3] > 1.0 && e.rect.iter().all(|v| v.is_finite()))
}

fn rect_of(rt: &Rt, key: &str) -> Result<[f32; 4], String> {
    rt.presented(key).map(|(r, _)| r).ok_or_else(|| format!("{key} is not presented"))
}

fn settings_scroll(rt: &mut Rt, y: f32) -> Result<(), String> {
    rt.update(|_, tx| tx.scroll_to_instant("settings-scroll", 0.0, y));
    settle(rt);
    Ok(())
}

fn settings_top(rt: &mut Rt) -> Result<(), String> {
    settings_scroll(rt, 0.0)
}

fn settings_bottom(rt: &mut Rt) -> Result<(), String> {
    let max = rt.scroll_max_f64("settings-scroll").map(|(_, y)| y as f32).unwrap_or(0.0);
    if max > 0.0 { settings_scroll(rt, max)?; }
    Ok(())
}

/// Scroll Settings just enough to bring `key` clear of the sticky page header and into view,
/// rather than clamping at the scroll end where a small content-height change would move it.
pub(super) fn ensure_key_visible(rt: &mut Rt, key: &str) -> Result<(), String> {
    for attempt in 0..10 {
        let rect = {
            let elems = rt.elements();
            elems.iter().find(|e| !e.exiting && e.key.as_deref() == Some(key)).map(|e| e.rect).ok_or_else(|| format!("{key} is not mounted in Settings"))?
        };
        let vp = rt.presented("settings-scroll").map(|(r, _)| r).ok_or("settings-scroll is not presented")?;
        let off_y = rt.scroll_offset_f64("settings-scroll").map(|(_, y)| y as f32).unwrap_or(0.0);
        let top = vp[1] + 96.0;
        let bottom = vp[1] + vp[3] - 16.0;
        if rect[1] >= top && rect[1] + rect[3] <= bottom {
            return Ok(());
        }
        if attempt == 9 {
            return Err(format!("{key} stayed outside the visible Settings scroll after 10 tries (rect {rect:?}, viewport {vp:?}, offset {off_y:.1})"));
        }
        let delta = if rect[1] < top { rect[1] - top } else { (rect[1] + rect[3]) - bottom };
        let target = (off_y + delta).max(0.0);
        rt.update(|_, tx| tx.scroll_to_instant("settings-scroll", 0.0, target));
        settle(rt);
    }
    Err(format!("{key} could not be brought into view"))
}

fn open_settings_appearance(rt: &mut Rt) -> Result<(), String> {
    if !rt.state.settings.open {
        mod_key(rt, ',');
        settle(rt);
    }
    if !rt.state.settings.open {
        return Err("Settings did not open with mod+comma".into());
    }
    if rt.state.settings.page_id() != "appearance" {
        rt.try_click("settings-nav-appearance").map_err(|e| format!("settings-nav-appearance: {e}"))?;
        settle(rt);
    }
    if rt.state.settings.page_id() != "appearance" {
        return Err(format!("Settings opened on {:?}, not appearance", rt.state.settings.page_id()));
    }
    settings_top(rt)?;
    ui_geometry::require_clean(rt, "appearance/settings/default")?;
    Ok(())
}

pub(super) fn close_settings(rt: &mut Rt) -> Result<(), String> {
    if rt.state.settings.open {
        rt.try_click("settings-back").map_err(|e| format!("settings-back: {e}"))?;
        settle(rt);
    }
    if rt.state.settings.open {
        return Err("settings-back did not close Settings".into());
    }
    Ok(())
}

fn require_custom_editor(rt: &mut Rt) -> Result<(), String> {
    settings_top(rt)?;
    if !element_shown(rt, "set-page-colours") {
        return Err("the Custom page colours editor is not shown".into());
    }
    Ok(())
}

fn replace_hex(rt: &mut Rt, field: u8, text: &str) -> Result<(), String> {
    let key = input_key(field);
    ensure_key_visible(rt, key)?;
    let (r, _) = rt.presented(key).ok_or_else(|| format!("{key} is not presented"))?;
    let (x, y) = (r[0] + r[2] - 4.0, r[1] + r[3] * 0.5);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
    let focused_inside = {
        let elems = rt.elements();
        let mut cur = elems.iter().position(|e| e.focused && !e.exiting);
        let mut ok = false;
        while let Some(i) = cur {
            if elems[i].key.as_deref() == Some(key) {
                ok = true;
                break;
            }
            cur = elems[i].parent;
        }
        ok
    };
    if !focused_inside {
        let f = rt.core().focused_key().map(|k| k.to_string()).unwrap_or_default();
        return Err(format!("clicking {key} did not focus its editor (focus {f:?})"));
    }
    for _ in 0..10 {
        rt.key(KeyEvent { key: Key::Backspace, mods: Mods::default() });
    }
    for ch in text.chars() {
        rt.key(KeyEvent { key: Key::Text(ch.to_string()), mods: Mods::default() });
    }
    settle(rt);
    Ok(())
}

fn plant_follow_raw_os(rt: &mut Rt, bug: Option<&str>) {
    if bug != Some(BUG_FOLLOW_RAW_OS) {
        return;
    }
    let prefs = rt.state.page_prefs;
    if prefs.appearance != PageAppearance::FollowApp {
        return;
    }
    let effective = rt.state.app_dark();
    let raw = rt.state.system_dark;
    if effective == raw {
        return;
    }
    let theme = prefs.appearance.resolve(raw, prefs.custom_paper, prefs.custom_ink, prefs.keep_images);
    for tab in &mut rt.state.tabs {
        if tab.page_theme_override.is_none() {
            tab.view.page_theme = theme;
            if let Some(v) = &mut tab.second {
                v.page_theme = theme;
            }
        }
    }
}

fn plant_override_bleed(rt: &mut Rt, bug: Option<&str>, preset: Option<PagePreset>) {
    if bug != Some(BUG_OVERRIDE_BLEED) {
        return;
    }
    let active = rt.state.active;
    let prefs = rt.state.page_prefs;
    let app_dark = rt.state.app_dark();
    for (i, tab) in rt.state.tabs.iter_mut().enumerate() {
        if i == active {
            continue;
        }
        if tab.page_theme_override != preset {
            tab.page_theme_override = preset;
            tab.apply_page_theme_prefs(prefs, app_dark);
        }
    }
}

fn plant_override_bleed_global(rt: &mut Rt, bug: Option<&str>) {
    if bug != Some(BUG_OVERRIDE_BLEED) {
        return;
    }
    let prefs = rt.state.page_prefs;
    let app_dark = rt.state.app_dark();
    for tab in &mut rt.state.tabs {
        if tab.page_theme_override.is_some() {
            tab.page_theme_override = None;
            tab.apply_page_theme_prefs(prefs, app_dark);
        }
    }
}

fn plant_invalid_hex(rt: &mut Rt, bug: Option<&str>, field: u8) {
    if bug != Some(BUG_INVALID_HEX) {
        return;
    }
    let paper = rt.state.page_prefs.custom_paper;
    let ink = rt.state.page_prefs.custom_ink;
    let current = if field == 0 { paper } else { ink };
    let bug_colour = if current == [0, 0, 0] { [0xFF, 0x00, 0xFF] } else { [0, 0, 0] };
    if field == 0 {
        rt.state.set_custom_page_colours(bug_colour, ink, false);
    } else {
        rt.state.set_custom_page_colours(paper, bug_colour, false);
    }
}

fn plant_improve_noop(rt: &mut Rt, bug: Option<&str>, paper: [u8; 3], old_ink: [u8; 3]) {
    if bug == Some(BUG_IMPROVE_NOOP) {
        rt.state.set_custom_page_colours(paper, old_ink, true);
    }
}

pub fn act_app_appearance(rt: &mut Rt, choice: u8, bug: Option<&str>) -> Result<(), String> {
    AppM::from_index(choice).ok_or_else(|| format!("no app appearance {choice}"))?;
    open_settings_appearance(rt)?;
    settings_top(rt)?;
    let key = format!("appearance-choice/segment{choice}");
    rt.try_click(&key).map_err(|e| format!("{key}: {e}"))?;
    settle(rt);
    if reader_desktop::appearance::index() != choice as usize {
        return Err(format!("picking {key} left appearance::index() at {}", reader_desktop::appearance::index()));
    }
    if rt.state.settings.page_id() != "appearance" {
        return Err("picking app appearance left the appearance page".into());
    }
    ui_geometry::require_clean(rt, &format!("appearance/settings/app={choice}"))?;
    let max = rt.scroll_max_f64("settings-scroll").map(|(_, y)| y as f32).unwrap_or(0.0);
    if max > 0.0 {
        settings_scroll(rt, max)?;
        ui_geometry::require_clean(rt, &format!("appearance/settings/app={choice}/bottom"))?;
    }
    plant_follow_raw_os(rt, bug);
    close_settings(rt)?;
    Ok(())
}

pub fn act_system_dark(rt: &mut Rt, dark: bool, bug: Option<&str>) -> Result<(), String> {
    rt.set_system_dark(dark);
    settle(rt);
    if rt.env().system_dark != dark {
        return Err(format!("runtime env system_dark {} after setting {dark}", rt.env().system_dark));
    }
    if rt.state.system_dark != dark || rt.state.observed_system_dark.get() != dark {
        return Err(format!("app system_dark {} observed {} after OS dark {dark}", rt.state.system_dark, rt.state.observed_system_dark.get()));
    }
    plant_follow_raw_os(rt, bug);
    Ok(())
}

fn ui_pick_page_appearance(rt: &mut Rt, want: PageAppM) -> Result<(), String> {
    open_settings_appearance(rt)?;
    settings_top(rt)?;
    let key = format!("page-appearance-{}", want.id());
    rt.try_click(&key).map_err(|e| format!("{key}: {e}"))?;
    settle(rt);
    if rt.state.page_prefs.appearance != want.to_core() {
        return Err(format!("picking {key} left global page appearance {:?}", rt.state.page_prefs.appearance));
    }
    ui_geometry::require_clean(rt, &format!("appearance/settings/page={}", want.id()))?;
    settings_bottom(rt)?;
    ui_geometry::require_clean(rt, &format!("appearance/settings/page={}/bottom", want.id()))?;
    if want == PageAppM::Custom && !element_shown(rt, "set-page-colours") {
        return Err("picking Custom did not show the custom page colours editor".into());
    }
    close_settings(rt)?;
    Ok(())
}

pub fn act_page_appearance(rt: &mut Rt, choice: u8, bug: Option<&str>) -> Result<(), String> {
    let want = PageAppM::from_index(choice).ok_or_else(|| format!("no page appearance {choice}"))?;
    ui_pick_page_appearance(rt, want)?;
    plant_follow_raw_os(rt, bug);
    plant_override_bleed_global(rt, bug);
    Ok(())
}

pub fn act_keep_images(rt: &mut Rt, bug: Option<&str>) -> Result<(), String> {
    let before = rt.state.page_prefs.keep_images;
    open_settings_appearance(rt)?;
    ensure_key_visible(rt, "keep-image-colours-switch")?;
    if !element_shown(rt, "keep-image-colours-switch") {
        return Err("the Keep image colours switch is not shown".into());
    }
    rt.try_click("keep-image-colours-switch").map_err(|e| format!("keep-image-colours-switch: {e}"))?;
    settle(rt);
    if rt.state.page_prefs.keep_images == before {
        return Err("Keep image colours switch did not toggle".into());
    }
    ui_geometry::require_clean(rt, "appearance/settings/keep-images")?;
    plant_follow_raw_os(rt, bug);
    close_settings(rt)?;
    Ok(())
}

pub fn act_swatch(rt: &mut Rt, index: u8, bug: Option<&str>) -> Result<(), String> {
    let (paper, ink) = PageTheme::CUSTOM_SWATCHES.get(index as usize).copied().ok_or_else(|| format!("no swatch {index}"))?;
    open_settings_appearance(rt)?;
    require_custom_editor(rt)?;
    let key = format!("page-colour-swatch-{index}");
    ensure_key_visible(rt, &key)?;
    rt.try_click(&key).map_err(|e| format!("{key}: {e}"))?;
    settle(rt);
    if rt.state.page_prefs.custom_paper != paper || rt.state.page_prefs.custom_ink != ink {
        return Err(format!("swatch {index} left custom colours {:?}/{:?}, expected {paper:?}/{ink:?}", rt.state.page_prefs.custom_paper, rt.state.page_prefs.custom_ink));
    }
    ui_geometry::require_clean(rt, &format!("appearance/settings/swatch-{index}"))?;
    plant_follow_raw_os(rt, bug);
    close_settings(rt)?;
    Ok(())
}

pub fn act_hex(rt: &mut Rt, field: u8, kind: u8, bug: Option<&str>) -> Result<(), String> {
    if field > 1 {
        return Err(format!("no hex field {field}"));
    }
    if kind > 6 {
        return Err(format!("no hex kind {kind}"));
    }
    let f = field as usize;
    let text = input_key(field);
    open_settings_appearance(rt)?;
    require_custom_editor(rt)?;
    ui_geometry::require_clean(rt, &format!("appearance/settings/hex/{field}/{kind}/open"))?;
    match kind {
        0 => {
            let rgb = HEX6[f][0];
            let value = hex_text(rgb);
            replace_hex(rt, field, &value)?;
            let got = if field == 0 { rt.state.page_prefs.custom_paper } else { rt.state.page_prefs.custom_ink };
            if got != rgb {
                return Err(format!("typing {value} into {text} live-applied {got:?}, expected {rgb:?}"));
            }
            if element_shown(rt, "page-colours-invalid") {
                return Err("valid six-digit hex showed the invalid error".into());
            }
            ui_geometry::require_clean(rt, &format!("appearance/settings/hex/{field}/live-six"))?;
        }
        1 | 2 => {
            let rgb = HEX6[f][kind as usize];
            let short = HEX3[f][(kind - 1) as usize];
            let last_paper = rt.state.page_prefs.custom_paper;
            let last_ink = rt.state.page_prefs.custom_ink;
            replace_hex(rt, field, short)?;
            let before = (rt.state.page_prefs.custom_paper, rt.state.page_prefs.custom_ink);
            if before != (last_paper, last_ink) {
                return Err(format!("#RGB {short} in {text} applied before commit: {before:?} vs {:?}", (last_paper, last_ink)));
            }
            if element_shown(rt, "page-colours-invalid") {
                return Err(format!("#RGB {short} showed the invalid error"));
            }
            if kind == 1 {
                key(rt, Key::Enter, Mods::default());
                settle(rt);
            } else {
                let other = input_key(1 - field);
                rt.try_click(other).map_err(|e| format!("blur to {other}: {e}"))?;
                settle(rt);
            }
            let got = if field == 0 { rt.state.page_prefs.custom_paper } else { rt.state.page_prefs.custom_ink };
            if got != rgb {
                return Err(format!("#RGB {short} in {text} (kind {kind}) expanded to {got:?}, expected {rgb:?}"));
            }
            if element_shown(rt, "page-colours-invalid") {
                return Err(format!("#RGB {short} commit showed the invalid error"));
            }
            ui_geometry::require_clean(rt, &format!("appearance/settings/hex/{field}/rgb-{kind}"))?;
        }
        _ => {
            let invalid = INVALID[(kind - 3) as usize];
            let last_paper = rt.state.page_prefs.custom_paper;
            let last_ink = rt.state.page_prefs.custom_ink;
            ensure_key_visible(rt, "page-paper-input")?;
            ensure_key_visible(rt, "page-ink-input")?;
            let before_paper = rect_of(rt, "page-paper-input")?;
            let before_ink = rect_of(rt, "page-ink-input")?;
            replace_hex(rt, field, invalid)?;
            if kind >= 5 {
                // Five digits and the empty draft are valid drafts until Return commits them.
                key(rt, Key::Enter, Mods::default());
                settle(rt);
            }
            plant_invalid_hex(rt, bug, field);
            let got = (rt.state.page_prefs.custom_paper, rt.state.page_prefs.custom_ink);
            if got != (last_paper, last_ink) {
                return Err(format!("invalid hex {invalid:?} in {text} changed custom colours to {:?}, last valid was {:?}", got, (last_paper, last_ink)));
            }
            if !element_shown(rt, "page-colours-invalid") {
                return Err(format!("invalid hex {invalid:?} in {text} did not show page-colours-invalid"));
            }
            let after_paper = rect_of(rt, "page-paper-input")?;
            let after_ink = rect_of(rt, "page-ink-input")?;
            for (name, before, after) in [("paper", before_paper, after_paper), ("ink", before_ink, after_ink)] {
                if (0..4).any(|i| (before[i] - after[i]).abs() > 0.05) {
                    return Err(format!("invalid hex {invalid:?} in {text} shifted the {name} input: {before:?} -> {after:?}"));
                }
            }
            ui_geometry::require_clean(rt, &format!("appearance/settings/hex/{field}/invalid-{kind}"))?;
            let fix = hex_text(HEX6[f][0]);
            replace_hex(rt, field, &fix)?;
            let got = if field == 0 { rt.state.page_prefs.custom_paper } else { rt.state.page_prefs.custom_ink };
            if got != HEX6[f][0] {
                return Err(format!("fixing invalid hex with {fix} left {got:?}"));
            }
            if element_shown(rt, "page-colours-invalid") {
                return Err("the invalid hex error did not clear after valid hex".into());
            }
            ui_geometry::require_clean(rt, &format!("appearance/settings/hex/{field}/fixed"))?;
        }
    }
    plant_follow_raw_os(rt, bug);
    close_settings(rt)?;
    Ok(())
}

pub fn act_improve_contrast(rt: &mut Rt, variant: u8, bug: Option<&str>) -> Result<(), String> {
    let (paper, old_ink) = LOW_PAIRS.get(variant as usize).copied().ok_or_else(|| format!("no low-contrast pair {variant}"))?;
    let fixed = improve_ink_contrast(paper, old_ink);
    open_settings_appearance(rt)?;
    require_custom_editor(rt)?;
    replace_hex(rt, 0, &hex_text(paper))?;
    if rt.state.page_prefs.custom_paper != paper {
        return Err("typing the low-contrast paper did not apply".into());
    }
    replace_hex(rt, 1, &hex_text(old_ink))?;
    if rt.state.page_prefs.custom_ink != old_ink {
        return Err("typing the low-contrast ink did not apply".into());
    }
    ensure_key_visible(rt, "page-colours-improve")?;
    if element_shown(rt, "page-colours-invalid") {
        return Err("the low-contrast pair showed the invalid error".into());
    }
    if !element_shown(rt, "page-colours-low-contrast") || !element_shown(rt, "page-colours-improve") {
        return Err("a low-contrast pair did not show the warning and Improve contrast button".into());
    }
    ui_geometry::require_clean(rt, &format!("appearance/settings/low-contrast-{variant}"))?;
    rt.try_click("page-colours-improve").map_err(|e| format!("page-colours-improve: {e}"))?;
    settle(rt);
    plant_improve_noop(rt, bug, paper, old_ink);
    if rt.state.page_prefs.custom_paper != paper {
        return Err(format!("Improve contrast changed the paper {:?} -> {:?}", paper, rt.state.page_prefs.custom_paper));
    }
    if rt.state.page_prefs.custom_ink != fixed {
        return Err(format!("Improve contrast left ink {:?}, expected {:?}", rt.state.page_prefs.custom_ink, fixed));
    }
    let ratio = contrast_ratio(paper, rt.state.page_prefs.custom_ink);
    if ratio < PageTheme::MIN_CONTRAST {
        return Err(format!("Improve contrast left ratio {ratio:.2} below {}", PageTheme::MIN_CONTRAST));
    }
    if element_shown(rt, "page-colours-low-contrast") || element_shown(rt, "page-colours-improve") {
        return Err("the low-contrast warning stayed after Improve contrast".into());
    }
    ui_geometry::require_clean(rt, &format!("appearance/settings/improved-{variant}"))?;
    plant_follow_raw_os(rt, bug);
    close_settings(rt)?;
    Ok(())
}

fn open_more_page_appearance(rt: &mut Rt) -> Result<(), String> {
    if rt.state.custom.menu.is_none() {
        rt.try_click("more").map_err(|e| format!("more: {e}"))?;
        settle(rt);
    }
    if rt.state.custom.menu != Some("more") {
        return Err(format!("the More menu is open on {:?}", rt.state.custom.menu));
    }
    if !rt.state.custom.page_appearance_open {
        rt.try_click("more-page-appearance").map_err(|e| format!("more-page-appearance: {e}"))?;
        settle(rt);
    }
    if !rt.state.custom.page_appearance_open {
        return Err("More ▸ Page appearance submenu did not open".into());
    }
    if !element_shown(rt, "more-page-appearance-default") {
        return Err("More ▸ Page appearance submenu has no Use default row".into());
    }
    ui_geometry::require_clean(rt, "more/page-appearance")?;
    Ok(())
}

fn expected_core_preset(preset: Option<u8>) -> Result<Option<PagePreset>, String> {
    match preset {
        Some(i) => Ok(Some(PresetM::from_index(i).ok_or_else(|| format!("no preset {i}"))?.to_core())),
        None => Ok(None),
    }
}

fn resolved_for(rt: &Rt, preset: Option<PagePreset>) -> PageTheme {
    rt.state.page_prefs.resolve(preset, rt.state.app_dark())
}

pub fn act_page_override(rt: &mut Rt, preset: Option<u8>, bug: Option<&str>) -> Result<(), String> {
    let core = expected_core_preset(preset)?;
    let active = rt.state.active;
    let tab = rt.state.tab().ok_or("no active tab")?;
    if tab.start || tab.doc.is_none() {
        return Err("no document for a per-tab page override".into());
    }
    open_more_page_appearance(rt)?;
    let key = match core {
        None => "more-page-appearance-default".to_string(),
        Some(p) => format!("more-page-appearance-{}", p.id()),
    };
    rt.try_click(&key).map_err(|e| format!("{key}: {e}"))?;
    settle(rt);
    if rt.state.custom.menu.is_some() || rt.state.custom.page_appearance_open {
        return Err("the More menu stayed open after picking a page appearance".into());
    }
    let tab = &rt.state.tabs[active];
    if tab.page_theme_override != core {
        return Err(format!("picking {key} left override {:?}, expected {core:?}", tab.page_theme_override));
    }
    let want = resolved_for(rt, core);
    if tab.view.page_theme != want {
        return Err(format!("picking {key} left tab theme {:?}, expected {want:?}", tab.view.page_theme));
    }
    if let Some(v) = &tab.second
        && v.page_theme != want
    {
        return Err(format!("picking {key} left split pane theme {:?}, expected {want:?}", v.page_theme));
    }
    plant_follow_raw_os(rt, bug);
    plant_override_bleed(rt, bug, core);
    ui_geometry::require_clean(rt, "more/page-override")?;
    Ok(())
}

fn check_split_theme(rt: &Rt, active: usize, expected: PageTheme, label: &str) -> Result<(), String> {
    let tab = rt.state.tabs.get(active).ok_or_else(|| format!("{label}: no active tab"))?;
    if tab.view.page_theme != expected {
        return Err(format!("{label}: main pane {:?}, expected {expected:?}", tab.view.page_theme));
    }
    let second = tab.second.as_ref().ok_or_else(|| format!("{label}: split second pane vanished"))?;
    if second.page_theme != expected {
        return Err(format!("{label}: second pane {:?}, expected {expected:?}", second.page_theme));
    }
    Ok(())
}

pub fn act_split_override(rt: &mut Rt, preset: Option<u8>, bug: Option<&str>) -> Result<(), String> {
    let core = expected_core_preset(preset)?;
    let active = rt.state.active;
    let tab = rt.state.tab().ok_or("no active tab")?;
    if tab.start || tab.doc.is_none() {
        return Err("no document for a split pane override".into());
    }
    reader_desktop::split::separate(&mut rt.state);
    settle(rt);
    reader_desktop::split::toggle(&mut rt.state);
    reader_desktop::split::pick_this(&mut rt.state);
    settle(rt);
    let id = rt.state.tabs[active].id;
    if rt.state.tab().map(|t| t.id) != Some(id) || rt.state.tabs[active].second.is_none() {
        return Err("same-document split did not create tab.second".into());
    }
    let before_override = rt.state.tabs[active].page_theme_override;
    let before_theme = resolved_for(rt, before_override);
    check_split_theme(rt, active, before_theme, "split/initial")?;
    open_more_page_appearance(rt)?;
    let key = match core {
        None => "more-page-appearance-default".to_string(),
        Some(p) => format!("more-page-appearance-{}", p.id()),
    };
    rt.try_click(&key).map_err(|e| format!("{key}: {e}"))?;
    settle(rt);
    if rt.state.custom.menu.is_some() || rt.state.custom.page_appearance_open {
        return Err("the More menu stayed open after picking a split page appearance".into());
    }
    let want = resolved_for(rt, core);
    let tab = &rt.state.tabs[active];
    if tab.page_theme_override != core {
        return Err(format!("picking {key} in a split left override {:?}, expected {core:?}", tab.page_theme_override));
    }
    check_split_theme(rt, active, want, "split/selected")?;
    // While the split is open, a real global change must update both panes when unpinned and
    // leave both pinned panes untouched when pinned; restore the global state before closing.
    let before_pa = rt.state.page_prefs.appearance;
    let before_os = rt.state.system_dark;
    if core.is_none() {
        let prefs = rt.state.page_prefs;
        let app_d = rt.state.app_dark();
        let current = prefs.resolve(None, app_d);
        let flip = [PageAppM::Original, PageAppM::Sepia, PageAppM::Sage, PageAppM::Dark]
            .into_iter()
            .find(|c| {
                let pc = c.to_core();
                pc != before_pa && pc.resolve(app_d, prefs.custom_paper, prefs.custom_ink, prefs.keep_images) != current
            })
            .ok_or("no differing global page appearance to flip to in the split")?;
        ui_pick_page_appearance(rt, flip)?;
        let flipped = resolved_for(rt, None);
        if flipped == want {
            return Err("flipping the global page appearance did not change the unpinned split theme".into());
        }
        check_split_theme(rt, active, flipped, "split/unpinned/global-flip")?;
        if rt.state.page_prefs.appearance == PageAppearance::FollowApp {
            rt.set_system_dark(!before_os);
            settle(rt);
            let os_theme = resolved_for(rt, None);
            check_split_theme(rt, active, os_theme, "split/unpinned/os-flip")?;
            rt.set_system_dark(before_os);
            settle(rt);
            check_split_theme(rt, active, flipped, "split/unpinned/os-restore")?;
        }
        ui_pick_page_appearance(rt, PageAppM::from_core(before_pa))?;
        check_split_theme(rt, active, want, "split/unpinned/global-restore")?;
    } else {
        let flip = if before_pa == PageAppearance::Original { PageAppM::Sepia } else { PageAppM::Original };
        ui_pick_page_appearance(rt, flip)?;
        check_split_theme(rt, active, want, "split/pinned/global-flip")?;
        rt.set_system_dark(!before_os);
        settle(rt);
        check_split_theme(rt, active, want, "split/pinned/os-flip")?;
        rt.set_system_dark(before_os);
        settle(rt);
        check_split_theme(rt, active, want, "split/pinned/os-restore")?;
        ui_pick_page_appearance(rt, PageAppM::from_core(before_pa))?;
        check_split_theme(rt, active, want, "split/pinned/global-restore")?;
    }
    plant_follow_raw_os(rt, bug);
    plant_override_bleed(rt, bug, core);
    ui_geometry::require_clean(rt, "more/split-override")?;
    reader_desktop::split::separate(&mut rt.state);
    settle(rt);
    if rt.state.split.is_some() || rt.state.tabs[active].second.is_some() {
        return Err("closing the same-document split left second/split behind".into());
    }
    Ok(())
}

pub fn act_change_colours(rt: &mut Rt, bug: Option<&str>) -> Result<(), String> {
    let tab = rt.state.tab().ok_or("no active tab")?;
    if tab.start || tab.doc.is_none() {
        return Err("no document for Change page colours…".into());
    }
    let before = rt.state.page_prefs.appearance;
    let before_cfg = reader_desktop::config::string("page-theme");
    open_more_page_appearance(rt)?;
    rt.try_click("more-page-appearance-change-colours").map_err(|e| format!("more-page-appearance-change-colours: {e}"))?;
    settle(rt);
    if !rt.state.settings.open {
        return Err("Change page colours… did not open Settings".into());
    }
    if rt.state.settings.page_id() != "appearance" {
        return Err(format!("Change page colours… opened Settings on {:?}", rt.state.settings.page_id()));
    }
    if rt.state.custom.menu.is_some() || rt.state.custom.page_appearance_open {
        return Err("Change page colours… left the More menu open".into());
    }
    if !element_shown(rt, "set-page-colours") {
        return Err("Change page colours… did not show the custom page colours editor".into());
    }
    if bug == Some(BUG_CHANGE_COLOURS) {
        rt.state.set_page_appearance(PageAppearance::Custom);
        settle(rt);
    }
    if rt.state.page_prefs.appearance != before {
        return Err(format!("Change page colours… changed the global page appearance {:?} -> {:?}", before, rt.state.page_prefs.appearance));
    }
    if reader_desktop::config::string("page-theme") != before_cfg {
        return Err("Change page colours… changed the persisted page-theme".into());
    }
    ui_geometry::require_clean(rt, "appearance/change-colours")?;
    settings_bottom(rt)?;
    ui_geometry::require_clean(rt, "appearance/change-colours/bottom")?;
    plant_follow_raw_os(rt, bug);
    close_settings(rt)?;
    Ok(())
}

pub fn choices(m: &Model, _seed: u64, _steps: u32) -> Vec<Choice<Action>> {
    use Action::*;
    let mut c = Vec::new();
    let editor_visible = m.page_appearance == PageAppM::Custom || m.tabs.iter().any(|t| t.page_override == Some(PresetM::Custom));
    let mixing = m.page_appearance == PageAppM::FollowApp;
    let pinned = m.tabs.iter().any(|t| t.page_override.is_some());
    for i in 0..3u8 {
        let mut w = if mixing && m.app_appearance.index() != i as usize { 5 } else { 2 };
        if pinned {
            w += 2;
        }
        c.push(Choice::exact(AppAppearance { choice: i }).weight(w));
    }
    for dark in [true, false] {
        let mut w = if mixing && m.system_dark != dark { 6 } else { 2 };
        if pinned {
            w += 2;
        }
        c.push(Choice::exact(SystemDark { dark }).weight(w));
    }
    for i in 0..6u8 {
        let p = PageAppM::from_index(i).expect("page appearance index");
        let mut w = 2;
        if p == PageAppM::FollowApp && !mixing {
            w += 3;
        }
        if p == PageAppM::Custom && !editor_visible {
            w += 2;
        }
        if pinned {
            w += 1;
        }
        if p == m.page_appearance {
            w = 1;
        }
        c.push(Choice::exact(PageAppearance { choice: i }).weight(w));
    }
    c.push(Choice::exact(KeepImages).weight(2));
    if editor_visible {
        for i in 0..6u8 {
            c.push(Choice::exact(Swatch { index: i }).weight(1));
        }
        for field in 0..2u8 {
            for kind in 0..=6u8 {
                let w = if kind <= 2 { 1 } else { 2 };
                c.push(Choice::exact(Hex { field, kind }).weight(w));
            }
        }
        for variant in 0..2u8 {
            c.push(Choice::exact(ImproveContrast { variant }).weight(2));
        }
    }
    let doc = m.active_tab().is_some_and(|t| !t.start && !t.path.is_empty());
    if doc {
        let active_pinned = m.active_tab().is_some_and(|t| t.page_override.is_some());
        c.push(Choice::exact(PageOverride { preset: None }).weight(if active_pinned { 2 } else { 1 }));
        for i in 0..5u8 {
            let current = m.active_tab().is_some_and(|t| t.page_override == PresetM::from_index(i));
            let mut w = if current { 1 } else { 2 };
            if !active_pinned {
                w += 1;
            }
            c.push(Choice::exact(PageOverride { preset: Some(i) }).weight(w));
        }
        c.push(Choice::exact(SplitOverride { preset: None }).weight(1));
        for i in 0..5u8 {
            c.push(Choice::exact(SplitOverride { preset: Some(i) }).weight(1));
        }
        if m.page_appearance != PageAppM::Custom {
            c.push(Choice::exact(ChangeColours).weight(3));
        }
    }
    c
}
