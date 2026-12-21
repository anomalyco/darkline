//! The running Omarchy theme, when this Linux desktop has one: the palette in
//! `$XDG_STATE_HOME/omarchy/current/theme/colors.toml` (`~/.local/state/...` otherwise), which
//! Omarchy rewrites whenever the person picks a theme. `READER_OMARCHY_THEME` names another file
//! for previews and checks.
//!
//! The kit is built from OpenCode's tokens, so this module maps Omarchy's palette onto the
//! semantic roles in `rune_kit::Palette`: surfaces from the background and mixes of it toward
//! the foreground, borders from `muted`, ink from `foreground`, meaning from `accent`, and the
//! four state roles from the ANSI colours. Only the appearance the current theme has is
//! overridden; the opposite appearance keeps the built-in kit. `reload` notices edits to the
//! file (polled once a second on Omarchy and on window focus), bumps `generation` so cached kits
//! rebuild, and returns true so the window knows to redraw and, with auto dark pages on, switch
//! open documents to the new default.

#[cfg(all(target_os = "linux", feature = "fs"))]
mod imp {
    use crate::brand;
    use rune::Color;
    use rune_kit::{Kit, StateColors};
    use std::path::PathBuf;
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};
    use toml_edit::{DocumentMut, Item};

    #[derive(Clone, Copy)]
    struct Theme {
        dark: bool,
        bg: Color,
        bg_deep: Color,
        fg: Color,
        accent: Color,
        muted: Color,
        layer_01: Color,
        layer_02: Color,
        layer_03: Color,
        layer_04: Color,
        text_muted: Color,
        text_faint: Color,
        border_weak: Color,
        border_base: Color,
        border_strong: Color,
        knob: Color,
        red: Color,
        yellow: Color,
        green: Color,
        blue: Color,
    }

    struct State {
        initialized: bool,
        present: bool,
        path: Option<PathBuf>,
        text: Option<String>,
        theme: Option<Theme>,
        generation: u64,
    }

    fn state() -> &'static Mutex<State> {
        static STATE: OnceLock<Mutex<State>> = OnceLock::new();
        STATE.get_or_init(|| {
            Mutex::new(State { initialized: false, present: false, path: None, text: None, theme: None, generation: 0 })
        })
    }

    fn lock() -> std::sync::MutexGuard<'static, State> {
        state().lock().unwrap_or_else(|e| e.into_inner())
    }

    fn theme_path() -> Option<PathBuf> {
        if let Some(path) = std::env::var_os(brand::env_var("OMARCHY_THEME")).filter(|p| !p.is_empty()) {
            return Some(PathBuf::from(path));
        }
        let state = std::env::var_os("XDG_STATE_HOME")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state")))?;
        Some(state.join("omarchy/current/theme/colors.toml"))
    }

    fn mix(from: Color, to: Color, t: f32) -> Color {
        let ch = |a: f32, b: f32| {
            let a = rune::color::srgb_encode(a);
            let b = rune::color::srgb_encode(b);
            rune::color::srgb_decode(a + (b - a) * t)
        };
        Color { r: ch(from.r, to.r), g: ch(from.g, to.g), b: ch(from.b, to.b), a: from.a }
    }

    fn parse(text: &str) -> Result<Theme, String> {
        let doc = text.parse::<DocumentMut>().map_err(|e| e.to_string())?;
        let text_value = |key: &str| {
            doc.get(key).and_then(Item::as_str).map(str::trim).filter(|s| !s.is_empty())
        };
        let color = |key: &str| text_value(key).and_then(rune::color::hex);
        let background = color("background").ok_or("colors.toml has no background")?;
        let foreground = color("foreground").ok_or("colors.toml has no foreground")?;
        let dark = match text_value("mode") {
            Some("dark") => true,
            Some("light") => false,
            _ => background.luminance() < 0.5,
        };
        let accent = color("accent").or_else(|| color("blue")).unwrap_or(foreground);
        let muted = color("muted")
            .or_else(|| color("selection"))
            .or_else(|| color("selection_background"))
            .unwrap_or_else(|| mix(background, foreground, if dark { 0.16 } else { 0.18 }));
        let bg_deep = color("darker_background").or_else(|| color("dark_background")).unwrap_or_else(|| {
            if dark {
                mix(background, Color::BLACK, 0.35)
            } else {
                mix(background, Color::BLACK, 0.03)
            }
        });
        let layers = if dark { [0.06, 0.10, 0.14, 0.20] } else { [0.04, 0.07, 0.10, 0.16] };
        let drawer = |key: &str, fallback: Color| color(key).or_else(|| color(&format!("bright_{key}"))).unwrap_or(fallback);
        Ok(Theme {
            dark,
            bg: background,
            bg_deep,
            fg: foreground,
            accent,
            muted,
            layer_01: mix(background, foreground, layers[0]),
            layer_02: mix(background, foreground, layers[1]),
            layer_03: mix(background, foreground, layers[2]),
            layer_04: mix(background, foreground, layers[3]),
            text_muted: mix(foreground, background, 0.30),
            text_faint: mix(foreground, background, 0.45),
            border_weak: mix(background, foreground, if dark { 0.06 } else { 0.04 }),
            border_base: mix(muted, foreground, 0.25),
            border_strong: mix(muted, foreground, 0.55),
            knob: mix(foreground, background, 0.20),
            red: drawer("red", foreground),
            yellow: drawer("yellow", foreground),
            green: drawer("green", foreground),
            blue: drawer("blue", foreground),
        })
    }

    pub fn available() -> bool {
        ensure_loaded();
        lock().theme.is_some()
    }

    pub fn dark() -> Option<bool> {
        ensure_loaded();
        lock().theme.map(|t| t.dark)
    }

    pub fn applies(dark: bool) -> bool {
        ensure_loaded();
        lock().theme.is_some_and(|t| t.dark == dark)
    }

    fn present() -> bool {
        lock().present
    }

    pub fn generation() -> u64 {
        ensure_loaded();
        lock().generation
    }

    fn ensure_loaded() {
        if !lock().initialized {
            reload();
        }
    }

    fn apply_theme(k: &mut Kit, t: Theme) {
        let c = &mut k.c;
        let bg = t.bg;
        let fg = t.fg;
        let accent = t.accent;
        let state = |color: Color| StateColors {
            bg: mix(bg, color, 0.16),
            fg: mix(color, fg, 0.25),
            border: mix(bg, color, 0.35),
            icon: color,
        };
        let palette = &mut *c;
        palette.page = bg;
        palette.bg_base = bg;
        palette.bg_deep = t.bg_deep;
        palette.layer_01 = t.layer_01;
        palette.layer_02 = t.layer_02;
        palette.layer_03 = t.layer_03;
        palette.layer_04 = t.layer_04;
        palette.bg_button_neutral = t.layer_01;
        palette.bg_icon_button_contrast = accent;
        palette.submit_highlight = Color::WHITE.alpha(0.2);
        palette.submit_fg = bg;
        palette.submit_icon = bg;
        palette.bg_inverse = fg;
        palette.bg_contrast = fg;
        palette.text_base = fg;
        palette.text_muted = t.text_muted;
        palette.text_faint = t.text_faint;
        palette.text_inverse = bg;
        palette.text_contrast = bg;
        palette.text_accent = accent;
        palette.icon_base = fg;
        palette.icon_muted = t.text_muted;
        palette.icon_faint = t.text_faint;
        palette.icon_inverse = bg;
        palette.icon_contrast = bg;
        palette.icon_accent = accent;
        palette.border_muted = t.muted;
        palette.border_base = t.border_base;
        palette.border_strong = t.border_strong;
        palette.border_focus = accent;
        palette.bg_accent = accent;
        palette.knob = t.knob;
        palette.knob_on = bg;
        palette.success = state(t.green);
        palette.warning = state(t.yellow);
        palette.danger = state(t.red);
        palette.info = state(t.blue);
        palette.surface_base = bg;
        palette.surface_weak = t.layer_01;
        palette.surface_hover = t.layer_01;
        palette.surface_raised = t.layer_01;
        palette.surface_raised_base = t.layer_01;
        palette.surface_raised_hover = t.layer_02;
        palette.surface_float = t.layer_02;
        palette.surface_disabled = t.layer_01;
        palette.border_weak = t.border_weak;
        palette.border_hover = t.border_base;
        palette.border_active = accent;
        palette.border_disabled = t.muted;
        palette.text_strong = fg;
        palette.text_weak = t.text_muted;
        palette.text_invert_strong = bg;
        palette.icon_weaker = t.text_faint;
        palette.std_border = t.border_base;
        palette.std_icon = fg;
        palette.std_icon_invert = bg;
        palette.std_icon_strong = fg;
        palette.std_text = fg;
    }

    pub fn apply_kit(k: &mut Kit, dark: bool) -> bool {
        ensure_loaded();
        let Some(theme) = lock().theme.filter(|t| t.dark == dark) else { return false };
        apply_theme(k, theme);
        true
    }

    /// Reads `colors.toml`; true when its contents changed since the last read (including the
    /// first load and a removed file), after updating `generation` and logging the switch.
    pub fn reload() -> bool {
        let path = theme_path();
        let text = path.as_ref().and_then(|p| std::fs::read_to_string(p).ok());
        let mut st = lock();
        if st.initialized && st.text == text {
            return false;
        }
        let first = !st.initialized;
        let changed;
        match text.as_deref() {
            Some(text) => match parse(text) {
                Ok(theme) => {
                    changed = st.theme.map(|old| old.dark) != Some(theme.dark) || first || st.text.as_deref() != Some(text);
                    st.theme = Some(theme);
                    st.generation = st.generation.wrapping_add(1);
                    tracing::info!("using Omarchy theme ({} mode)", if theme.dark { "dark" } else { "light" });
                }
                Err(why) => {
                    if let Some(path) = &path {
                        tracing::warn!("{}: {why}; using the built-in theme", path.display());
                    }
                    changed = st.theme.is_some();
                    st.theme = None;
                    if changed {
                        st.generation = st.generation.wrapping_add(1);
                    }
                }
            },
            None => {
                changed = st.theme.is_some();
                st.theme = None;
                if changed {
                    st.generation = st.generation.wrapping_add(1);
                }
            }
        }
        st.present = path.as_ref().is_some_and(|p| p.exists());
        st.path = path;
        st.text = text;
        st.initialized = true;
        changed
    }

    /// Polls the theme file at most once a second, waking the window while one is present.
    pub fn poll(tx: &mut rune::Tx) -> bool {
        static LAST: Mutex<Option<Instant>> = Mutex::new(None);
        let now = Instant::now();
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let due = last.is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(1));
        if !due {
            if present() {
                let elapsed = last.map_or(Duration::ZERO, |t| now.saturating_duration_since(t));
                tx.wake_after(Duration::from_secs(1).saturating_sub(elapsed));
            }
            return false;
        }
        *last = Some(now);
        let changed = reload();
        if present() {
            tx.wake_after(Duration::from_secs(1));
        }
        changed
    }
}

#[cfg(not(all(target_os = "linux", feature = "fs")))]
mod imp {
    use rune_kit::Kit;

    pub fn available() -> bool {
        false
    }
    pub fn dark() -> Option<bool> {
        None
    }
    pub fn applies(_dark: bool) -> bool {
        false
    }
    pub fn generation() -> u64 {
        0
    }
    pub fn apply_kit(_k: &mut Kit, _dark: bool) -> bool {
        false
    }
    pub fn reload() -> bool {
        false
    }
    pub fn poll(_tx: &mut rune::Tx) -> bool {
        false
    }
}

pub use imp::{applies, apply_kit, available, dark, generation, poll, reload};
