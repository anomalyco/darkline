//! Settings' pages besides Keyboard shortcuts: General, Appearance (app appearance, theme colour,
//! tab position, page appearance and custom colours), Text recognition (automatic recognition,
//! and models on Windows and Linux), Troubleshooting (debug logs, the log file) and About.

use super::{Page, Settings, section, setting};
use crate::app::App;
use reader_core::{PageAppearance, PageTheme, contrast_ratio, format_contrast_floor, format_hex_rgb, improve_ink_contrast, is_hex_draft_valid, parse_hex_rgb, parse_hex_rgb_exact};
use reader_i18n::t;
use rune::{Align, Color, Cursor, El, Key, KeyEvent, TextStyle, Tx, col, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, SegmentedControl, Switch, TextInput};
use rune_theme_opencode::icons as ic;

#[cfg(feature = "fs")]
pub(super) const SIGNATURES: Page = Page { id: "signatures", title: t::settings_signatures, icon: &ic::SHIELD, shown: |_| true, view: signatures };
pub(super) const GENERAL: Page = Page { id: "general", title: t::general, icon: &ic::SLIDERS, shown: |_| true, view: general };
pub(super) const APPEARANCE: Page = Page { id: "appearance", title: t::mobile_appearance, icon: &ic::APPEARANCE, shown: |_| true, view: appearance };
pub(super) const TEXT_RECOGNITION: Page = Page { id: "text-recognition", title: t::ocr_models, icon: &ic::OUTLINE_TEXT, shown: |_| cfg!(any(feature = "ocr-native", target_arch = "wasm32")), view: text_recognition };
pub(super) const TROUBLESHOOTING: Page = Page { id: "troubleshooting", title: t::troubleshooting, icon: &ic::HELP, shown: |_| true, view: troubleshooting };
pub(super) const ABOUT: Page = Page { id: "about", title: t::about_back, icon: &ic::INFO, shown: |_| true, view: about };

/// What showing a file is called here (as the tab's menu says it).
pub(crate) fn reveal_words() -> &'static str {
    match () {
        _ if cfg!(target_os = "macos") => t::reveal_finder(),
        _ if cfg!(target_os = "windows") => t::reveal_explorer(),
        _ => t::reveal_folder(),
    }
}

/// A path as the platform writes it for people: `~/Library/…` on macOS and Linux, `%APPDATA%\…`
/// on Windows (where `~` means nothing), else whole.
fn shown(path: &std::path::Path) -> String {
    let sep = std::path::MAIN_SEPARATOR;
    let (var, name) = if cfg!(windows) { ("APPDATA", "%APPDATA%") } else { ("HOME", "~") };
    let base = std::env::var_os(var).map(std::path::PathBuf::from);
    match base.as_deref().and_then(|b| path.strip_prefix(b).ok()) {
        Some(rest) => format!("{name}{sep}{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// The default PDF reader: whether it's this app, else the button that makes it so (and what
/// came of it). Not shown where this copy can't be chosen.
#[cfg(all(feature = "fs", not(feature = "mas")))]
fn default_app(k: &Kit) -> Option<El> {
    use crate::default_app::{Note, Status, state};
    let (status, busy, note) = state();
    let about = |words: String, color| text(words).font(k.ty.small).color(color).wrap().w_full();
    let (about, button) = match (status?, note) {
        (Status::Unavailable, _) => return None,
        (Status::Default, _) => (about(t::default_app_is(crate::brand::NAME), k.c.text_muted), false),
        (Status::Other, Some(Note::Failed(why))) => (about(t::default_app_failed(crate::brand::NAME, why), k.c.danger.fg), true),
        (Status::Other, Some(Note::Choose)) => (about(t::default_app_choose(crate::brand::NAME), k.c.text_muted), true),
        // Windows: why the button opens its settings rather than setting it.
        (Status::Other, None) => (about(if cfg!(windows) { t::default_app_other_windows() } else { t::default_app_other() }.to_string(), k.c.text_muted), true),
    };
    // A running action keeps its button, with a spinner.
    let control = button.then(|| {
        let b = Button::new(t::default_app_set()).control_size(ControlSize::Regular);
        let b = if busy { b.variant(ButtonVariant::Loading) } else { b.variant(ButtonVariant::Neutral).on_press(crate::default_app::set) };
        b.build(k).key("default-app-set")
    });
    Some(super::setting_with(k, "default-app", t::default_app(), Some(about), control))
}

/// Windows and Linux: text recognition's models, fetched when a scan first needs them, or here.
#[cfg(all(any(windows, target_os = "linux"), feature = "ocr-native"))]
fn ocr_models(k: &Kit) -> Option<El> {
    use crate::ocr_models::{Status, start, status};
    let button = |label: String| Button::new(label).variant(ButtonVariant::Neutral).control_size(ControlSize::Regular).on_press(|_: &mut App| start()).build(k).key("ocr-models-get");
    let (about, control) = match status() {
        Status::Ready => (t::ocr_models_about().to_string(), text(t::ocr_models_ready()).font(k.ty.ui).color(k.c.text_muted)),
        Status::Missing => (t::ocr_models_about().to_string(), button(t::ocr_models_download().to_string())),
        // A running action keeps its button, with a spinner and how far it is.
        Status::Downloading(n) => (t::ocr_models_about().to_string(), Button::new(t::ocr_models_percent(Status::percent(n))).variant(ButtonVariant::Loading).control_size(ControlSize::Regular).build(k).key("ocr-models-get")),
        Status::Failed(why) => (t::ocr_models_row_failed(why), button(t::ocr_models_try_again().to_string())),
    };
    let color = if matches!(status(), Status::Failed(_)) { k.c.danger.fg } else { k.c.text_muted };
    Some(super::setting_with(k, "ocr-models", t::ocr_models_row_title(), Some(text(about).font(k.ty.small).color(color).wrap().w_full()), Some(control)))
}

#[cfg(not(all(any(windows, target_os = "linux"), feature = "ocr-native")))]
fn ocr_models(_: &Kit) -> Option<El> {
    None
}

/// Signatures settings: the EU Trusted List check and any saved cloud signing providers.
#[cfg(feature = "fs")]
fn signatures(s: &App, k: &Kit) -> El {
    use crate::signatures::{EutlError, cancel_eutl, eutl_date_text, eutl_status, refresh_eutl, set_eutl_enabled};
    let status = eutl_status(s);
    let on = status.enabled;
    let switch = Switch::new(on)
        .label(t::sig_eutl_toggle())
        .hide_label()
        .on_toggle(move |s: &mut App| set_eutl_enabled(s, !on))
        .build(crate::chrome::switch_kit(k.dark))
        .key("settings-eutl-toggle");
    let mut about = col()
        .w_full()
        .gap(4.0)
        .child(text(t::sig_eutl_about()).font(k.ty.small).color(k.c.text_muted).wrap_anywhere().w_full().min_w(0.0));
    if let Some(error) = status.error {
        let words = match error {
            EutlError::Failed => t::sig_eutl_failed().to_string(),
            EutlError::FailedCached => t::sig_eutl_failed_cached().to_string(),
        };
        about = about.child(crate::chrome::inline_error("settings-eutl-error", words, k).w_full());
        if error == EutlError::Failed {
            about = about.child(
                Button::new(t::sig_eutl_try_again())
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Regular)
                    .on_press(|s: &mut App| set_eutl_enabled(s, true))
                    .build(k)
                    .key("settings-eutl-try-again"),
            );
        }
    }
    let mut rows = vec![super::setting_with(k, "settings-eutl", t::sig_eutl_toggle(), Some(about), Some(switch))];
    if status.busy {
        rows.push(
            row().py(12.0)
                .key("settings-eutl-busy")
                .w_full()
                .gap(8.0)
                .center_y()
                .child(rune_kit::Spinner::new().size(14.0).color(crate::chrome::progress(k, k.c.text_muted)).build(k))
                .child(text(t::sig_eutl_downloading()).font(k.ty.small).color(k.c.text_muted).grow(1.0).min_w(0.0).wrap())
                .child(
                    Button::new(t::cancel())
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Regular)
                        .on_press(cancel_eutl)
                        .build(k)
                        .key("settings-eutl-cancel"),
                ),
        );
    } else if status.enabled {
        let mut info = col().gap(4.0).grow(1.0).min_w(0.0).shrink();
        if let Some(meta) = &status.meta {
            info = info.child(
                text(t::sig_eutl_updated(eutl_date_text(meta.updated_at)))
                    .font(k.ty.small)
                    .color(k.c.text_muted)
                    .w_full()
                    .wrap(),
            );
            info = info.child(
                text(t::sig_eutl_partial(meta.territories_ok.to_string(), meta.territories_total.to_string()))
                    .font(k.ty.small)
                    .color(k.c.text_muted)
                    .w_full()
                    .wrap(),
            );
        } else {
            info = info.child(text(t::sig_eutl_not_downloaded()).font(k.ty.small).color(k.c.text_muted).w_full().wrap());
        }
        rows.push(
            row().py(12.0)
                .key("settings-eutl-status")
                .w_full()
                .gap(8.0)
                .center_y()
                .child(info)
                .child(
                    Button::new(t::sig_eutl_update())
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Regular)
                        .on_press(refresh_eutl)
                        .build(k)
                        .key("settings-eutl-update"),
                ),
        );
    }
    let allow_non_doc = crate::signatures::allow_non_document_certs();
    let non_doc_switch = Switch::new(allow_non_doc)
        .label(t::settings_non_doc_certs())
        .hide_label()
        .on_toggle(move |_: &mut App| crate::signatures::set_allow_non_document_certs(!allow_non_doc))
        .build(crate::chrome::switch_kit(k.dark))
        .key("settings-non-doc-certs-toggle");
    let signing_rows = vec![setting(
        k,
        "settings-non-doc-certs",
        t::settings_non_doc_certs(),
        Some(t::settings_non_doc_certs_about()),
        Some(non_doc_switch),
    )];
    col().w_full().gap(24.0)
        .child(section(k, "signatures", Some(t::settings_verification()), rows))
        .child(section(k, "signatures-signing", Some(t::settings_signing()), signing_rows))
        .child(super::providers::section(s, k))
}

fn general(s: &App, k: &Kit) -> El {
    let language = Button::new(crate::i18n::choice_name())
        .variant(ButtonVariant::Neutral)
        .control_size(ControlSize::Regular)
        .on_press(crate::i18n::menu)
        .build(k)
        .key("language");
    let mut rows = vec![setting(k, "language", t::language(), Some(t::language_about()), Some(language))];
    #[cfg(all(feature = "fs", not(feature = "mas")))]
    rows.extend(default_app(k));
    // The browser reopens no tabs (session::load_web): the switch is where a launch does.
    #[cfg(feature = "fs")]
    rows.push(reopen(k));
    // OS-only: a browser page cannot quit the browser, so closing the last tab stays on the start
    // screen on wasm32 (see docs/plans.md and Needs::Quit in commands.rs).
    #[cfg(not(target_arch = "wasm32"))]
    rows.push(close_on_last_tab(k));
    rows.push(recent_files(k));
    rows.push(smooth_scroll(k));
    // ⌘ is a Mac's (a browser there too): elsewhere Ctrl + wheel zooms, and is also a pinch.
    if rune::KeyPlatform::current() == rune::KeyPlatform::Mac {
        rows.push(command_scroll_zoom(k));
    }
    rows.push(arrow_key_navigation(k));
    #[cfg(feature = "printing")]
    {
        use crate::print::Orientation;
        let auto = Orientation::configured() == Orientation::Auto;
        let switch = Switch::new(auto)
            .label(t::print_auto_orientation())
            .hide_label()
            .on_toggle(move |_: &mut App| Orientation::set_auto(!auto))
            .build(crate::chrome::switch_kit(k.dark))
            .key("print-auto-orientation-switch");
        rows.push(setting(k, "print-auto-orientation", t::print_auto_orientation(), None, Some(switch)));
    }
    // Off unless switched on: it writes the person's files without their asking each time.
    let auto_save = Switch::new(crate::edit::autosave::enabled())
        .label(t::auto_save())
        .hide_label()
        .on_toggle(|_: &mut App| crate::config::set(crate::edit::autosave::SETTING, (!crate::edit::autosave::enabled()).then_some(true)))
        .build(crate::chrome::switch_kit(k.dark))
        .key("auto-save-switch");
    rows.push(setting(k, "auto-save", t::auto_save(), Some(t::auto_save_about()), Some(auto_save)));
    rows.push(settings_file(s, k));
    // Active content: document scripts, embedded audio/video, and interactive 3D (all on by default).
    let mut active = vec![crate::js::setting(s, k), crate::media::setting(s, k), crate::scene3d::setting(s, k)];
    if crate::scene3d::enabled() {
        let auto_3d = Switch::new(crate::scene3d::opens_automatically())
            .label(t::settings_3d_open())
            .hide_label()
            .on_toggle(|_: &mut App| crate::scene3d::set_opens_automatically(!crate::scene3d::opens_automatically()))
            .build(crate::chrome::switch_kit(k.dark))
            .key("open-3d-switch");
        active.push(setting(k, "open-3d", t::settings_3d_open(), Some(t::settings_3d_open_about()), Some(auto_3d)));
    }
    let page = col()
        .w_full()
        .gap(24.0)
        .child(section(k, "general", None, rows))
        .child(section(k, "active-content", Some(t::settings_active_content()), active));
    page.children(crate::synctex::settings(s, k))
        .children(crate::updater::view::settings(s, k))
        .child(crate::edit::stamping::settings(s, k))
}

/// Whether a launch brings back the tabs left open (session.rs).
#[cfg(feature = "fs")]
fn reopen(k: &Kit) -> El {
    let on = crate::session::reopens();
    let switch = Switch::new(on)
        .label(t::settings_reopen())
        .hide_label()
        .on_toggle(move |s: &mut App| crate::session::set_reopens(s, !on))
        .build(crate::chrome::switch_kit(k.dark))
        .key("reopen-documents-switch");
    setting(k, "reopen-documents", t::settings_reopen(), Some(t::settings_reopen_about()), Some(switch))
}

/// Whether closing the last open tab quits the app instead of showing the start screen (app.rs).
#[cfg(not(target_arch = "wasm32"))]
fn close_on_last_tab(k: &Kit) -> El {
    let on = crate::app::close_app_on_last_tab();
    let switch = Switch::new(on)
        .label(t::settings_close_on_last_tab())
        .hide_label()
        .on_toggle(move |_: &mut App| crate::app::set_close_app_on_last_tab(!on))
        .build(crate::chrome::switch_kit(k.dark))
        .key("close-app-on-last-tab-switch");
    setting(k, "close-app-on-last-tab", t::settings_close_on_last_tab(), Some(t::settings_close_on_last_tab_about()), Some(switch))
}

/// Whether notched mouse-wheel steps glide smoothly into place (app.rs).
fn smooth_scroll(k: &Kit) -> El {
    let on = crate::app::smooth_scroll();
    let switch = Switch::new(on)
        .label(t::settings_smooth_scroll())
        .hide_label()
        .on_toggle_tx(move |s: &mut App, tx: &mut Tx| crate::app::set_smooth_scroll(s, !on, tx))
        .build(crate::chrome::switch_kit(k.dark))
        .key("smooth-scroll-switch");
    setting(k, "smooth-scroll", t::settings_smooth_scroll(), Some(t::settings_smooth_scroll_about()), Some(switch))
}

/// Whether ⌘ and a scroll zoom rather than scroll (app.rs).
fn command_scroll_zoom(k: &Kit) -> El {
    let on = crate::app::command_scroll_zoom();
    let switch = Switch::new(on)
        .label(t::settings_command_scroll_zoom())
        .hide_label()
        .on_toggle(move |_: &mut App| crate::app::set_command_scroll_zoom(!on))
        .build(crate::chrome::switch_kit(k.dark))
        .key("command-scroll-zoom-switch");
    setting(k, "command-scroll-zoom", t::settings_command_scroll_zoom(), Some(t::settings_command_scroll_zoom_about()), Some(switch))
}

/// Whether Up and Down glide and Left and Right turn the page (app.rs).
fn arrow_key_navigation(k: &Kit) -> El {
    let on = crate::app::arrow_key_navigation();
    let switch = Switch::new(on)
        .label(t::settings_arrow_keys())
        .hide_label()
        .on_toggle(move |_: &mut App| crate::app::set_arrow_key_navigation(!on))
        .build(crate::chrome::switch_kit(k.dark))
        .key("arrow-key-navigation-switch");
    setting(k, "arrow-key-navigation", t::settings_arrow_keys(), Some(t::settings_arrow_keys_about()), Some(switch))
}

/// Whether the files closed last are kept and shown (recents.rs).
fn recent_files(k: &Kit) -> El {
    let on = crate::recents::enabled();
    let switch = Switch::new(on)
        .label(t::settings_recent_files())
        .hide_label()
        .on_toggle(move |s: &mut App| crate::recents::set_enabled(s, !on))
        .build(crate::chrome::switch_kit(k.dark))
        .key("recent-files-switch");
    setting(k, "recent-files", t::settings_recent_files(), Some(t::settings_recent_files_about()), Some(switch))
}

/// Tabs across the top or down the side, a choice that applies at once.
fn tab_position(s: &App, k: &Kit) -> El {
    let labels = [t::tabs_on_top(), t::tabs_on_side()];
    let side = usize::from(s.tab_layout.vertical);
    let control = SegmentedControl::new(&labels, Some(side))
        .fit()
        .label(t::tab_position())
        .on_pick(|s: &mut App, i, tx: &mut Tx| {
            if (i == 1) != s.tab_layout.vertical {
                crate::groups::toggle_vertical(s, tx);
            }
        })
        .build(k)
        .key("tab-position");
    setting(k, "tab-position", t::tab_position(), None, Some(control))
}

fn appearance(s: &App, k: &Kit) -> El {
    let app_card = vec![crate::appearance::setting(k), crate::theme_color::setting(k), tab_position(s, k)];
    let mut page_rows = vec![page_appearance_row(s, k)];
    if show_page_colours(s) {
        page_rows.push(page_colours_row(s, k));
    }
    page_rows.push(keep_image_colours_row(s, k));
    col()
        .w_full()
        .gap(24.0)
        .child(section(k, "appearance", None, app_card))
        .child(section(k, "pages", Some(t::pages()), page_rows))
}

fn show_page_colours(s: &App) -> bool {
    s.page_prefs.appearance == PageAppearance::Custom || s.any_tab_uses_custom() || s.settings.custom_colours_open
}

fn page_appearance_name(choice: PageAppearance) -> &'static str {
    match choice {
        PageAppearance::FollowApp => t::page_appearance_follow_app(),
        PageAppearance::Original => t::page_appearance_original(),
        PageAppearance::Sepia => t::page_appearance_sepia(),
        PageAppearance::Sage => t::page_appearance_sage(),
        PageAppearance::Dark => t::page_appearance_dark(),
        PageAppearance::Custom => t::page_appearance_custom(),
    }
}

/// The full-width 3×2 grid (2×3 below about 360 pt of card width) of page appearance tiles.
fn page_appearance_row(s: &App, k: &Kit) -> El {
    let inner = if s.viewport[0] > 0.0 { (s.viewport[0] - 64.0).max(0.0) } else { 696.0 };
    let cols = if inner < 360.0 { 2 } else { 3 };
    let mut grid = col().key("page-appearance").role("radiogroup").label(t::page_appearance()).gap(8.0).focus_group().w_full();
    for chunk in PageAppearance::ALL.chunks(cols) {
        let tiles = chunk.iter().map(|&choice| page_appearance_tile(s, k, choice)).collect::<Vec<_>>();
        grid = grid.child(row().w_full().gap(8.0).items_stretch().children(tiles));
    }
    col()
        .key("set-page-appearance")
        .w_full()
        .py(12.0)
        .gap(12.0)
        .child(
            col()
                .w_full()
                .gap(2.0)
                .child(text(t::page_appearance()).font(k.ty.ui_medium).color(k.c.text_strong).role("heading").level(2))
                .child(text(t::page_appearance_about()).font(k.ty.small).color(k.c.text_muted).wrap_anywhere().w_full().min_w(0.0)),
        )
        .child(grid)
}

fn page_appearance_tile(s: &App, k: &Kit, choice: PageAppearance) -> El {
    let on = s.page_prefs.appearance == choice;
    let name = page_appearance_name(choice);
    let preview = match choice {
        PageAppearance::FollowApp => follow_app_preview(k),
        _ => {
            let (paper, ink) = page_appearance_colours(s, choice);
            solid_page_preview(paper, ink, k)
        }
    };
    col()
        .key(format!("page-appearance-{}", choice.id()))
        .role("radio")
        .checked(on)
        .label(name)
        .focusable(true)
        .press_on_return()
        .focus_selected(on)
        .cursor(Cursor::Pointer)
        .grow(1.0)
        .min_w(0.0)
        .gap(4.0)
        .child(
            el()
                .w_full()
                .padding(4.0)
                .radius(12.0)
                .border(2.0, if on { k.c.text_base } else { Color::TRANSPARENT })
                .child(preview),
        )
        .child(
            text(name)
                .font(if on { k.ty.small_medium } else { k.ty.small })
                .color(k.c.text_base)
                .wrap()
                .align(Align::Center)
                .w_full()
                .a11y_hidden(),
        )
        .on_press(move |s: &mut App, tx: &mut Tx| {
            tx.instant();
            s.set_page_appearance(choice);
        })
}

fn page_appearance_colours(s: &App, choice: PageAppearance) -> ([u8; 3], [u8; 3]) {
    match choice {
        PageAppearance::FollowApp | PageAppearance::Original => ([255, 255, 255], [0, 0, 0]),
        PageAppearance::Sepia => (PageTheme::SEPIA_PAPER, PageTheme::SEPIA_INK),
        PageAppearance::Sage => (PageTheme::SAGE_PAPER, PageTheme::SAGE_INK),
        PageAppearance::Dark => (PageTheme::DARK_PAPER, PageTheme::DARK_INK),
        PageAppearance::Custom => (s.page_prefs.custom_paper, s.page_prefs.custom_ink),
    }
}

fn solid_page_preview(paper: [u8; 3], ink: [u8; 3], k: &Kit) -> El {
    el()
        .w_full()
        .h(48.0)
        .radius(8.0)
        .border(1.0, if k.dark { k.c.border_strong } else { k.c.border_base })
        .clip_rounded(8.0)
        .fill(Color::srgb_u8(paper[0], paper[1], paper[2]))
        .center()
        .child(
            text(t::page_theme_sample())
                .font(TextStyle::new(16.0, 560.0))
                .color(Color::srgb_u8(ink[0], ink[1], ink[2]))
                .a11y_hidden(),
        )
}

fn follow_app_preview(k: &Kit) -> El {
    let sample = t::page_theme_sample();
    let mut chars = sample.chars();
    let first = chars.next();
    let second = chars.next();
    let (left, right) = match (first, second) {
        (Some(a), Some(b)) if chars.next().is_none() => (a.to_string(), b.to_string()),
        _ => (sample.to_string(), sample.to_string()),
    };
    let half = |paper: [u8; 3], ink: [u8; 3], glyph: String| {
        el()
            .grow(1.0)
            .h_full()
            .fill(Color::srgb_u8(paper[0], paper[1], paper[2]))
            .center()
            .child(
                text(glyph)
                    .font(TextStyle::new(16.0, 560.0))
                    .color(Color::srgb_u8(ink[0], ink[1], ink[2]))
                    .a11y_hidden(),
            )
    };
    row()
        .w_full()
        .h(48.0)
        .radius(8.0)
        .border(1.0, if k.dark { k.c.border_strong } else { k.c.border_base })
        .clip_rounded(8.0)
        .child(half([255, 255, 255], [0, 0, 0], left))
        .child(half(PageTheme::DARK_PAPER, PageTheme::DARK_INK, right))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HexField {
    Paper,
    Ink,
}

impl HexField {
    fn edit(self, settings: &Settings) -> &rune::TextEdit {
        match self {
            Self::Paper => &settings.paper_hex,
            Self::Ink => &settings.ink_hex,
        }
    }

    fn edit_mut(self, settings: &mut Settings) -> &mut rune::TextEdit {
        match self {
            Self::Paper => &mut settings.paper_hex,
            Self::Ink => &mut settings.ink_hex,
        }
    }

    fn error(self, settings: &Settings) -> bool {
        match self {
            Self::Paper => settings.paper_error,
            Self::Ink => settings.ink_error,
        }
    }

    fn set_error(self, settings: &mut Settings, on: bool) {
        match self {
            Self::Paper => settings.paper_error = on,
            Self::Ink => settings.ink_error = on,
        }
    }

    fn last_valid(self, s: &App) -> [u8; 3] {
        match self {
            Self::Paper => s.page_prefs.custom_paper,
            Self::Ink => s.page_prefs.custom_ink,
        }
    }
}

fn swatch_name(i: usize) -> &'static str {
    match i {
        0 => t::page_colours_cream(),
        1 => t::page_colours_soft_green(),
        2 => t::page_colours_pale_blue(),
        3 => t::page_colours_warm_dark(),
        4 => t::page_colours_dark_slate(),
        _ => t::page_colours_black(),
    }
}

fn page_colours_row(s: &App, k: &Kit) -> El {
    let current = (s.page_prefs.custom_paper, s.page_prefs.custom_ink);
    let swatches = PageTheme::CUSTOM_SWATCHES.iter().enumerate().map(|(i, &(paper, ink))| {
        let on = current == (paper, ink);
        let name = swatch_name(i);
        el()
            .key(format!("page-colour-swatch-{i}"))
            .role("radio")
            .checked(on)
            .label(name)
            .help(name)
            .focusable(true)
            .press_on_return()
            .focus_selected(on)
            .cursor(Cursor::Pointer)
            .padding(4.0)
            .radius(22.0)
            .border(2.0, if on { k.c.text_base } else { Color::TRANSPARENT })
            .child(
                el()
                    .size(32.0, 32.0)
                    .radius(16.0)
                    .fill(Color::srgb_u8(paper[0], paper[1], paper[2]))
                    .border(1.0, if k.dark { k.c.border_strong } else { k.c.border_base })
                    .center()
                    .child(el().size(10.0, 10.0).radius(5.0).fill(Color::srgb_u8(ink[0], ink[1], ink[2]))),
            )
            .on_press(move |s: &mut App, tx: &mut Tx| {
                s.set_custom_page_colours(paper, ink, true);
                tx.instant();
            })
    });
    let swatches = row()
        .key("page-colour-swatches")
        .role("radiogroup")
        .label(t::page_colours())
        .gap(4.0)
        .focus_group()
        .flex_wrap()
        .children(swatches);
    let fields = row().key("page-colour-fields").w_full().gap(24.0).items_start().child(colour_field(s, k, HexField::Paper)).child(colour_field(s, k, HexField::Ink));
    let mut body = col()
        .key("set-page-colours")
        .w_full()
        .py(12.0)
        .gap(12.0)
        .child(text(t::page_colours()).font(k.ty.ui_medium).color(k.c.text_strong).role("heading").level(2))
        .child(swatches)
        .child(fields);
    if s.settings.paper_error || s.settings.ink_error {
        body = body.child(
            crate::chrome::inline_error("page-colours-invalid", t::page_colours_invalid().to_string(), k).w_full(),
        );
    }
    if let Some(warning) = contrast_warning(s, k) {
        body = body.child(warning);
    }
    body
}

fn colour_field(s: &App, k: &Kit, field: HexField) -> El {
    let (label, input_key, swatch_key) = match field {
        HexField::Paper => (t::page_colours_paper(), "page-paper-input", "page-paper-swatch"),
        HexField::Ink => (t::page_colours_text(), "page-ink-input", "page-ink-swatch"),
    };
    let rgb = field.last_valid(s);
    let swatch = el()
        .key(swatch_key)
        .size(20.0, 20.0)
        .radius(10.0)
        .fill(Color::srgb_u8(rgb[0], rgb[1], rgb[2]))
        .border(1.0, if k.dark { k.c.border_strong } else { k.c.border_base })
        .a11y_hidden();
    let input = TextInput::new(field.edit(&s.settings))
        .label(label)
        .width(Some(112.0))
        .dir(rune::Direction::Ltr)
        .invalid(field.error(&s.settings))
        .text_style(TextStyle { size: 13.0, ..k.ty.mono })
        .autocorrect(false)
        .spellcheck(false)
        .on_edit(move |s: &mut App| match field {
            HexField::Paper => &mut s.settings.paper_hex,
            HexField::Ink => &mut s.settings.ink_hex,
        })
        .on_change(move |s: &mut App, tx: &mut Tx| colour_changed(s, tx, field))
        .on_submit(move |s: &mut App, tx: &mut Tx| colour_commit(s, tx, field))
        .on_blur(move |s: &mut App, tx: &mut Tx| colour_commit(s, tx, field))
        .on_key_preview(move |s: &mut App, ev: &KeyEvent, tx: &mut Tx| colour_key(s, ev, tx, field))
        .build(k)
        .key(input_key);
    col()
        .key(format!("page-colour-{}-field", if field == HexField::Paper { "paper" } else { "ink" }))
        .gap(6.0)
        .min_w(0.0)
        .child(
            row()
                .gap(6.0)
                .center_y()
                .child(text(label).font(k.ty.small_medium).color(k.c.text_muted))
                .child(swatch),
        )
        .child(input)
}

fn colour_changed(s: &mut App, tx: &mut Tx, field: HexField) {
    let text = field.edit(&s.settings).text.clone();
    if !is_hex_draft_valid(&text) {
        field.set_error(&mut s.settings, true);
        tx.instant();
        return;
    }
    field.set_error(&mut s.settings, false);
    if let Some(rgb) = parse_hex_rgb_exact(&text) {
        let (paper, ink) = match field {
            HexField::Paper => (rgb, s.page_prefs.custom_ink),
            HexField::Ink => (s.page_prefs.custom_paper, rgb),
        };
        s.set_custom_page_colours(paper, ink, false);
    }
    tx.instant();
}

fn colour_commit(s: &mut App, tx: &mut Tx, field: HexField) {
    let text = field.edit(&s.settings).text.clone();
    match parse_hex_rgb(&text) {
        Some(rgb) => {
            let (paper, ink) = match field {
                HexField::Paper => (rgb, s.page_prefs.custom_ink),
                HexField::Ink => (s.page_prefs.custom_paper, rgb),
            };
            s.set_custom_page_colours(paper, ink, true);
            field.set_error(&mut s.settings, false);
            let normalized = format_hex_rgb(field.last_valid(s));
            if field.edit(&s.settings).text != normalized {
                field.edit_mut(&mut s.settings).replace_text(normalized);
            }
            tx.instant();
        }
        None => {
            field.set_error(&mut s.settings, true);
            tx.instant();
        }
    }
}

fn colour_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx, field: HexField) -> bool {
    if ev.key == Key::Escape {
        let last = field.last_valid(s);
        field.edit_mut(&mut s.settings).replace_text(format_hex_rgb(last));
        field.set_error(&mut s.settings, false);
        tx.instant();
        true
    } else {
        false
    }
}

fn contrast_warning(s: &App, k: &Kit) -> Option<El> {
    if s.settings.paper_error || s.settings.ink_error {
        return None;
    }
    let (paper, ink) = (s.page_prefs.custom_paper, s.page_prefs.custom_ink);
    let ratio = contrast_ratio(paper, ink);
    if ratio >= PageTheme::MIN_CONTRAST {
        return None;
    }
    let improve = Button::new(t::page_colours_improve())
        .variant(ButtonVariant::Neutral)
        .control_size(ControlSize::Regular)
        .on_press(|s: &mut App, tx: &mut Tx| {
            let paper = s.page_prefs.custom_paper;
            let ink = s.page_prefs.custom_ink;
            let ink = improve_ink_contrast(paper, ink);
            s.set_custom_page_colours(paper, ink, true);
            tx.instant();
        })
        .build(k)
        .key("page-colours-improve");
    Some(
        row()
            .key("page-colours-low-contrast")
            .w_full()
            .gap(8.0)
            .center_y()
            .child(icon(&ic::CIRCLE_EXCLAMATION, 14.0).color(k.c.text_muted))
            .child(
                text(t::page_colours_low_contrast(format_contrast_floor(ratio)))
                    .font(k.ty.small.features(crate::chrome::TNUM))
                    .color(k.c.text_muted)
                    .wrap()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0),
            )
            .child(improve),
    )
}

fn keep_image_colours_row(s: &App, k: &Kit) -> El {
    let keep = s.page_prefs.keep_images;
    let switch = Switch::new(keep)
        .label(t::keep_image_colours())
        .hide_label()
        .on_toggle(move |s: &mut App| s.set_keep_image_colours(!keep))
        .build(crate::chrome::switch_kit(k.dark))
        .key("keep-image-colours-switch");
    setting(k, "keep-image-colours", t::keep_image_colours(), Some(t::keep_image_colours_about()), Some(switch))
}

/// The settings file: where it is, Show, Import… and Export…, and under it what in the file is
/// ignored (an entry kept as it is, or the whole file while it doesn't read).
fn settings_file(s: &App, k: &Kit) -> El {
    let button = |label: &str, key: &str, f: fn(&mut App, &mut Tx)| Button::new(label.to_string()).variant(ButtonVariant::Neutral).control_size(ControlSize::Regular).on_press(f).build(k).key(key);
    let mut buttons = rune::row().gap(8.0);
    // Show in folder where there's a folder (the browser gives the app none).
    if crate::config::path().is_some() {
        buttons = buttons.child(button(reveal_words(), "settings-file-show", |_, tx| {
            if let Some(f) = crate::config::ensure()
                && let Err(e) = tx.reveal_path(&f)
            {
                tracing::warn!("can't show {}: {e:?}", f.display());
            }
        }));
    }
    let buttons = buttons
        .child(button(t::settings_file_import(), "settings-file-import", import))
        .child(button(t::settings_file_export(), "settings-file-export", export));
    let mut about = rune::col().w_full().gap(4.0).child(text(t::settings_file_about()).font(k.ty.small).color(k.c.text_muted).wrap().w_full());
    if let Some(p) = crate::config::path() {
        // A path reads left to right in every language (right to left its "~/" landed at the end),
        // on one line cut in the middle (DESIGN.md): wrapped, it broke mid-name over two or three
        // lines. Copying and its tooltip keep it whole.
        let path = shown(&p);
        about = about.child(text(path.clone()).font(k.ty.small).color(k.c.text_muted).truncate_middle().help(path).selectable(true).selection_copy_html(|_| None).w_full().dir(rune::Direction::Ltr));
    }
    let storage_note = crate::store::unavailable().then(|| t::settings_storage_unavailable_about().to_string());
    for p in storage_note.into_iter().chain(s.settings.file_note.iter().cloned()).chain(crate::config::problems()).chain(crate::keymap::problems()) {
        about = about.child(text(p).font(k.ty.small).color(k.c.danger.fg).wrap_anywhere().w_full().min_w(0.0));
    }
    super::setting_with(k, "settings-file", t::settings_file(), Some(about), Some(buttons))
}

fn import(_: &mut App, tx: &mut Tx) {
    let options = rune::FileDialogOptions { title: t::settings_file_import_title().into(), ..Default::default() }.filter("TOML", &["toml"]);
    crate::files::ask_open(tx, options, |s: &mut App, paths, _tx| {
        let Some(from) = paths.first() else { return };
        let before = crate::app::agents_prefs();
        let text = crate::files::read_text(from);
        crate::files::release(from);
        s.settings.file_note = match text.map_err(|e| e.to_string()).and_then(|text| crate::config::import(&text)) {
            Ok(()) => {
                crate::app::apply_config(s, before);
                None
            }
            Err(why) => Some(t::settings_file_import_failed(from.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), why)),
        };
    });
}

fn export(_: &mut App, tx: &mut Tx) {
    let options = rune::FileDialogOptions { title: t::settings_file_export_title().into(), file_name: Some(crate::config::FILE.into()), ..Default::default() }.filter("TOML", &["toml"]);
    crate::files::ask_save(tx, options, |s: &mut App, to, _tx| {
        s.settings.file_note = crate::files::write(&to, crate::config::export().as_bytes()).err().map(t::settings_file_export_failed);
    });
}

fn troubleshooting(_: &App, k: &Kit) -> El {
    let switch = Switch::new(reader_log::debug())
        .label(t::debug_logs())
        .hide_label()
        .on_toggle(|_: &mut App| crate::logs::set_debug(!reader_log::debug()))
        .build(crate::chrome::switch_kit(k.dark))
        .key("debug-logs-switch");
    let file = reader_log::file();
    let show = Button::new(reveal_words())
        .variant(ButtonVariant::Neutral)
        .control_size(ControlSize::Regular)
        .on_press(|_: &mut App, tx: &mut Tx| {
            if let Some(f) = reader_log::file() {
                tracing::debug!("showing {} in the file manager", f.display());
                if let Err(e) = tx.reveal_path(f) {
                    tracing::warn!("can't show {}: {e:?}", f.display());
                }
            }
        })
        .build(k)
        .key("show-logs");
    let where_ = file.map_or_else(|| t::log_not_written().to_string(), shown);
    // Show in folder once there's a file to show (DESIGN.md: no greyed-out buttons).
    let log = super::setting_with(k, "logs", t::log_file(), Some(text(where_).font(k.ty.small).color(k.c.text_muted).wrap_anywhere().selectable(true).w_full()), file.is_some().then_some(show));
    let mut rows = vec![setting(k, "debug-logs", t::debug_logs(), Some(t::debug_logs_about()), Some(switch))];
    // The browser has no log file: its log is the console (logs.rs).
    if cfg!(feature = "fs") {
        rows.push(log);
    }
    section(k, "troubleshooting", None, rows)
}

fn text_recognition(_: &App, k: &Kit) -> El {
    let on = crate::ocr::auto_enabled();
    let switch = Switch::new(on)
        .label(t::ocr_auto())
        .hide_label()
        .on_toggle(move |s: &mut App| crate::ocr::set_auto_enabled(s, !on))
        .build(crate::chrome::switch_kit(k.dark))
        .key("auto-ocr-switch");
    let mut rows = vec![setting(k, "auto-ocr", t::ocr_auto(), Some(t::ocr_auto_about()), Some(switch))];
    rows.extend(ocr_models(k));
    section(k, "text-recognition", None, rows)
}

/// The About card's front, laid out for the page (`about::page`).
fn about(s: &App, k: &Kit) -> El {
    crate::about::page(s, k)
}

#[cfg(test)]
mod tests {
    use super::*;
    use reader_core::PagePreset;

    /// Active-content switches (document scripts, audio/video, 3D models) are grouped in Settings
    /// ▸ General, default to on, persist through `config.rs`, and gate active features cleanly.
    #[test]
    fn active_content_settings_default_on_and_gate_features() {
        let mut app = crate::app::init();
        crate::config::with_test("version = 1\n", || {
            crate::js::reread(&mut app);
            assert!(crate::js::enabled(&app), "scripts default on");
            assert!(crate::media::enabled(), "media defaults on");
            assert!(crate::scene3d::enabled(), "3D models default on");
            assert!(!crate::scene3d::opens_automatically(), "3D auto-open defaults off");
        });

        // Turning each off through config disables it and suppresses 3D auto-open.
        crate::config::with_test("version = 1\nscripts = false\nmedia = false\nmodels-3d = false\nopen-3d-automatically = true\n", || {
            crate::js::reread(&mut app);
            crate::media::reread(&mut app);
            crate::scene3d::reread(&mut app);
            assert!(!crate::js::enabled(&app));
            assert!(!crate::media::enabled());
            assert!(!crate::scene3d::enabled());
            assert!(!crate::scene3d::opens_automatically(), "3D auto-open must stay off while 3D models are off");
            assert!(!crate::media::click(&mut app, 0, [0.0, 0.0]));
            assert!(!crate::scene3d::click(&mut app, 0, [0.0, 0.0]));

            // Settings ▸ General mounts all three active-content switches.
            fn view(s: &App, _: &mut rune::Cx<App>) -> El {
                general(s, crate::chrome::kit(false))
            }
            let mut rt = rune::Runtime::new(app, view, (900.0, 800.0), rune::Env::new(false, 1.0));
            rt.frame(0.0);
            assert!(rt.find("scripts-switch").is_some());
            assert!(rt.find("media-switch").is_some());
            assert!(rt.find("models-3d-switch").is_some());
            assert!(rt.find("open-3d-switch").is_none(), "auto-open hidden while 3D models are off");
            // Beside them, the launch's and the recent files' switches (#529, #522), plus
            // quit-on-last-tab (desktop only, #740) and smooth scrolling (#735).
            assert_eq!(rt.find("reopen-documents-switch").is_some(), cfg!(feature = "fs"));
            assert_eq!(rt.find("close-app-on-last-tab-switch").is_some(), !cfg!(target_arch = "wasm32"));
            assert!(rt.find("recent-files-switch").is_some());
            assert!(rt.find("smooth-scroll-switch").is_some());
            assert!(rt.find("arrow-key-navigation-switch").is_some());
        });
    }

    /// #740 & #735: `close-app-on-last-tab` (default off) and `smooth-scroll` (default on)
    /// default cleanly when absent, round-trip through `settings.toml`, drop back out when
    /// returned to their defaults, and flag wrong-typed values in `config::problems()`.
    #[test]
    fn close_on_last_tab_and_smooth_scroll_config_round_trip() {
        let mut app = crate::app::init_headless();
        let mut tx = rune::Tx::default();
        crate::config::with_test("version = 1\n", || {
            assert!(!crate::app::close_app_on_last_tab());
            assert!(crate::app::smooth_scroll());
            assert!(crate::config::problems().is_empty());

            #[cfg(not(target_arch = "wasm32"))]
            crate::app::set_close_app_on_last_tab(true);
            crate::app::set_smooth_scroll(&mut app, false, &mut tx);
            let saved = crate::config::export();
            #[cfg(not(target_arch = "wasm32"))]
            assert!(saved.contains("close-app-on-last-tab = true"), "{saved}");
            assert!(saved.contains("smooth-scroll = false"), "{saved}");

            crate::config::with_test(&saved, || {
                assert_eq!(crate::app::close_app_on_last_tab(), !cfg!(target_arch = "wasm32"));
                assert!(!crate::app::smooth_scroll());
                assert!(crate::config::problems().is_empty());

                // Returning to defaults removes the entries from settings.toml.
                #[cfg(not(target_arch = "wasm32"))]
                crate::app::set_close_app_on_last_tab(false);
                crate::app::set_smooth_scroll(&mut app, true, &mut tx);
                let cleared = crate::config::export();
                assert!(!cleared.contains("close-app-on-last-tab"), "{cleared}");
                assert!(!cleared.contains("smooth-scroll"), "{cleared}");
            });
        });

        crate::config::with_test("version = 1\nclose-app-on-last-tab = 1\nsmooth-scroll = \"no\"\n", || {
            assert!(!crate::app::close_app_on_last_tab());
            assert!(crate::app::smooth_scroll());
            assert_eq!(crate::config::problems().len(), 2);
        });
    }

    /// Arrow key navigation (`arrow-key-navigation`, default off) defaults cleanly when absent,
    /// round-trips through settings.toml, drops back out at its default, and flags a wrong-typed value.
    #[test]
    fn arrow_key_navigation_config_round_trip() {
        crate::config::with_test("version = 1\n", || {
            assert!(!crate::app::arrow_key_navigation());
            assert!(crate::config::problems().is_empty());
            crate::app::set_arrow_key_navigation(true);
            assert!(crate::app::arrow_key_navigation());
            let saved = crate::config::export();
            crate::config::with_test(&saved, || {
                assert_eq!(crate::config::switch(crate::app::ARROW_KEY_NAVIGATION), Some(true));
                assert!(crate::app::arrow_key_navigation());
                crate::app::set_arrow_key_navigation(false);
                let cleared = crate::config::export();
                crate::config::with_test(&cleared, || {
                    assert_eq!(crate::config::switch(crate::app::ARROW_KEY_NAVIGATION), None);
                    assert!(!crate::app::arrow_key_navigation());
                });
            });
        });
        crate::config::with_test("version = 1\narrow-key-navigation = \"yes\"\n", || {
            assert!(!crate::app::arrow_key_navigation());
            assert_eq!(crate::config::problems().len(), 1);
        });
    }

    /// Allowing non-document signing certificates (`signatures.allow-non-document-certs`, default
    /// off) defaults cleanly when absent, round-trips through settings.toml, drops back out at its
    /// default (including the empty `[signatures]` table), and flags a wrong-typed value.
    #[cfg(feature = "fs")]
    #[test]
    fn allow_non_document_certs_config_round_trip() {
        crate::config::with_test("version = 1\n", || {
            assert!(!crate::signatures::allow_non_document_certs());
            assert!(crate::config::problems().is_empty());
            crate::signatures::set_allow_non_document_certs(true);
            assert!(crate::signatures::allow_non_document_certs());
            let saved = crate::config::export();
            assert!(saved.contains("allow-non-document-certs = true"), "{saved}");
            crate::config::with_test(&saved, || {
                assert_eq!(crate::config::switch("signatures.allow-non-document-certs"), Some(true));
                assert!(crate::signatures::allow_non_document_certs());
                crate::signatures::set_allow_non_document_certs(false);
                let cleared = crate::config::export();
                assert!(!cleared.contains("signatures"), "{cleared}");
                crate::config::with_test(&cleared, || {
                    assert_eq!(crate::config::switch("signatures.allow-non-document-certs"), None);
                    assert!(!crate::signatures::allow_non_document_certs());
                });
            });
        });
        crate::config::with_test("version = 1\n[signatures]\nallow-non-document-certs = \"yes\"\n", || {
            assert!(!crate::signatures::allow_non_document_certs());
            assert_eq!(crate::config::problems().len(), 1);
        });
    }

    /// Settings ▸ Text recognition shows on every `ocr-native` platform (including macOS), mounts
    /// the automatic text recognition switch, and hides model-download controls on macOS where
    /// Vision is built in.
    #[test]
    fn text_recognition_page_shows_auto_switch_and_platform_models() {
        let mut app = crate::app::init_headless();
        assert_eq!((TEXT_RECOGNITION.shown)(&app), cfg!(any(feature = "ocr-native", target_arch = "wasm32")));
        crate::config::with_test("version = 1\n", || {
            assert!(crate::ocr::auto_enabled());
            crate::ocr::set_auto_enabled(&mut app, false);
            assert!(!crate::ocr::auto_enabled());
            let saved = crate::config::export();
            assert!(saved.contains("auto-ocr = false"), "{saved}");

            crate::config::with_test(&saved, || {
                assert!(!crate::ocr::auto_enabled(), "round-trips through settings.toml");
                fn view(s: &App, _: &mut rune::Cx<App>) -> El {
                    text_recognition(s, crate::chrome::kit(false))
                }
                let mut rt = rune::Runtime::new(app, view, (900.0, 800.0), rune::Env::new(false, 1.0));
                rt.frame(0.0);
                assert!(rt.find("auto-ocr-switch").is_some());
                let expect_models = cfg!(all(any(windows, target_os = "linux"), feature = "ocr-native"));
                assert_eq!(rt.find("set-ocr-models").is_some(), expect_models);
            });
        });
    }

    fn app_with_tab() -> App {
        let mut app = crate::app::init_headless();
        let theme = app.default_page_theme();
        let mut tab = crate::tab::Tab::new_themed(1, std::path::PathBuf::from("test.pdf"), theme);
        tab.second = Some(crate::tab::new_view(theme));
        app.tabs = vec![tab];
        app.active = 0;
        app
    }

    #[test]
    fn app_appearance_persists_and_resolves_dark() {
        crate::config::with_test("version = 1\n", || {
            let mut app = crate::app::init_headless();
            let mut tx = rune::Tx::default();
            crate::appearance::set(&mut app, 1, &mut tx);
            let saved = crate::config::export();
            assert!(saved.contains("appearance = \"light\""), "{saved}");
            assert_eq!(crate::appearance::index(), 1);
            assert!(!crate::appearance::dark(true), "forced Light wins on a dark OS");
            assert!(!crate::appearance::dark(false));

            crate::appearance::set(&mut app, 2, &mut tx);
            let saved = crate::config::export();
            assert!(saved.contains("appearance = \"dark\""), "{saved}");
            assert!(crate::appearance::dark(false));

            crate::appearance::set(&mut app, 0, &mut tx);
            let saved = crate::config::export();
            assert!(!saved.contains("appearance"), "System is omitted: {saved}");
            assert!(crate::appearance::dark(true));
            assert!(!crate::appearance::dark(false));
            assert!(crate::config::problems().is_empty());
        });
    }

    #[test]
    fn follow_app_page_appearance_tracks_app_appearance() {
        crate::config::with_test("version = 1\npage-theme = \"follow-app\"\n", || {
            let mut app = app_with_tab();
            let mut tx = rune::Tx::default();
            assert_eq!(app.page_theme(), PageTheme::Original);
            app.set_system_dark(true);
            assert_eq!(app.page_theme(), PageTheme::Night);
            // Forced Light keeps Follow app pages light while the OS is dark.
            crate::appearance::set(&mut app, 1, &mut tx);
            assert_eq!(app.page_theme(), PageTheme::Original);
            // Light <-> Dark flips live.
            crate::appearance::set(&mut app, 2, &mut tx);
            assert_eq!(app.page_theme(), PageTheme::Night);
            crate::appearance::set(&mut app, 0, &mut tx);
            assert_eq!(app.page_theme(), PageTheme::Night);
            app.set_system_dark(false);
            assert_eq!(app.page_theme(), PageTheme::Original);
            app.set_system_dark(true);
            assert_eq!(app.page_theme(), PageTheme::Night);
            assert_eq!(app.tabs[0].second.as_ref().unwrap().page_theme, PageTheme::Night);
            assert!(app.tabs[0].page_theme_override.is_none());
        });
    }

    #[test]
    fn legacy_dark_pages_falls_back_and_saving_original_clears_it() {
        crate::config::with_test("version = 1\ndark-pages = true\n", || {
            assert!(crate::config::problems().is_empty(), "{:?}", crate::config::problems());
            let mut app = app_with_tab();
            assert_eq!(app.page_prefs.appearance, PageAppearance::Dark);
            assert!(app.page_theme().is_dark());
            app.set_page_appearance(PageAppearance::Original);
            let saved = crate::config::export();
            assert!(!saved.contains("dark-pages"), "legacy switch cleared in one save: {saved}");
            assert!(!saved.contains("page-theme"), "Original is omitted: {saved}");
            assert_eq!(app.page_theme(), PageTheme::Original);
            assert!(crate::config::problems().is_empty());
        });
    }

    #[test]
    fn page_preset_overrides_pin_and_default_follows_global() {
        crate::config::with_test("version = 1\npage-theme = \"follow-app\"\n", || {
            let mut app = app_with_tab();
            let mut tx = rune::Tx::default();
            app.set_system_dark(true);
            assert_eq!(app.page_theme(), PageTheme::Night);
            app.set_page_preset(0, Some(PagePreset::Dark));
            assert_eq!(app.tabs[0].page_theme_override, Some(PagePreset::Dark));
            // Picking Dark while Follow app is dark pins it, even when the app flips Light.
            crate::appearance::set(&mut app, 1, &mut tx);
            assert_eq!(app.page_theme(), PageTheme::Night);
            assert_eq!(app.tabs[0].page_theme_override, Some(PagePreset::Dark));
            // Changing the global default never clears an explicit override.
            app.set_page_appearance(PageAppearance::Sepia);
            assert_eq!(app.tabs[0].page_theme_override, Some(PagePreset::Dark));
            assert_eq!(app.page_theme(), PageTheme::Night);
            assert_eq!(app.tabs[0].second.as_ref().unwrap().page_theme, PageTheme::Night);
            // Use default clears it and follows the new default in both panes.
            app.set_page_preset(0, None);
            assert_eq!(app.tabs[0].page_theme_override, None);
            assert_eq!(app.page_theme(), PageTheme::Sepia);
            assert_eq!(app.tabs[0].second.as_ref().unwrap().page_theme, PageTheme::Sepia);
            // Unrelated config reload preserves the override.
            app.set_page_preset(0, Some(PagePreset::Sage));
            crate::config::set("theme-color", Some("rose"));
            app.apply_page_theme_default();
            assert_eq!(app.tabs[0].page_theme_override, Some(PagePreset::Sage));
            assert_eq!(app.page_theme(), PageTheme::Sage);
            // The shortcut no-ops when already the same polarity...
            app.set_dark_pages(0, false);
            assert_eq!(app.tabs[0].page_theme_override, Some(PagePreset::Sage));
            // ...and clears the override when its result equals the default.
            app.set_page_appearance(PageAppearance::Original);
            app.set_page_preset(0, Some(PagePreset::Dark));
            app.set_dark_pages(0, true);
            assert_eq!(app.tabs[0].page_theme_override, Some(PagePreset::Dark), "already dark is a no-op");
            app.set_dark_pages(0, false);
            assert_eq!(app.tabs[0].page_theme_override, None);
            assert_eq!(app.page_theme(), PageTheme::Original);
            assert_eq!(app.tabs[0].second.as_ref().unwrap().page_theme, PageTheme::Original);
            // Default dark: Original override cleared by turning pages dark.
            app.set_page_appearance(PageAppearance::Dark);
            app.set_page_preset(0, Some(PagePreset::Original));
            assert!(!app.page_theme().is_dark());
            app.set_dark_pages(0, true);
            assert_eq!(app.tabs[0].page_theme_override, None);
            assert_eq!(app.page_theme(), PageTheme::Night);
            assert_eq!(app.tabs[0].second.as_ref().unwrap().page_theme, PageTheme::Night);
        });
    }

    #[test]
    fn change_page_colours_opens_settings_without_changing_page_appearance() {
        crate::config::with_test("version = 1\npage-theme = \"sepia\"\n", || {
            let mut app = crate::app::init_headless();
            let mut tx = rune::Tx::default();
            assert_eq!(app.page_prefs.appearance, PageAppearance::Sepia);
            crate::settings::open_page_colours(&mut app, &mut tx);
            assert!(app.settings.open);
            assert_eq!(app.settings.page_id(), "appearance");
            assert!(app.settings.custom_colours_open);
            assert_eq!(app.page_prefs.appearance, PageAppearance::Sepia);
            assert_eq!(app.settings.paper_hex.text, format_hex_rgb(app.page_prefs.custom_paper));
            let saved = crate::config::export();
            assert!(!saved.contains("page-theme = \"custom\""), "{saved}");
            crate::settings::close(&mut app);
            assert!(!app.settings.custom_colours_open);
            assert!(!app.settings.open);
        });
    }

    #[test]
    fn custom_page_colours_hex_rules_contrast_and_keep_images() {
        crate::config::with_test("version = 1\n", || {
            let mut app = app_with_tab();
            let mut tx = rune::Tx::default();
            app.set_page_appearance(PageAppearance::Custom);
            // #RGB is not applied live (no pink flash), and expands on commit.
            app.settings.paper_hex.replace_text("#F6E");
            colour_changed(&mut app, &mut tx, HexField::Paper);
            assert!(!app.settings.paper_error);
            assert_eq!(app.page_prefs.custom_paper, PageTheme::DEFAULT_CUSTOM_PAPER);
            colour_commit(&mut app, &mut tx, HexField::Paper);
            assert_eq!(app.page_prefs.custom_paper, [0xFF, 0x66, 0xEE]);
            assert_eq!(app.settings.paper_hex.text, "#FF66EE");
            assert!(!app.settings.paper_error);
            // Six digits apply live.
            app.settings.paper_hex.replace_text("#112233");
            colour_changed(&mut app, &mut tx, HexField::Paper);
            assert_eq!(app.page_prefs.custom_paper, [0x11, 0x22, 0x33]);
            // Impossible digits and too many digits are flagged immediately.
            app.settings.paper_hex.replace_text("#11223G");
            colour_changed(&mut app, &mut tx, HexField::Paper);
            assert!(app.settings.paper_error);
            app.settings.paper_hex.replace_text("#1122334");
            colour_changed(&mut app, &mut tx, HexField::Paper);
            assert!(app.settings.paper_error);
            assert_eq!(app.page_prefs.custom_paper, [0x11, 0x22, 0x33], "invalid keeps last valid");
            app.settings.paper_hex.replace_text("#112233");
            colour_changed(&mut app, &mut tx, HexField::Paper);
            assert!(!app.settings.paper_error);
            // Escape restores the last valid value.
            app.settings.paper_hex.replace_text("#BAD");
            colour_changed(&mut app, &mut tx, HexField::Paper);
            let esc = KeyEvent { key: Key::Escape, mods: rune::Mods::default() };
            assert!(colour_key(&mut app, &esc, &mut tx, HexField::Paper));
            assert_eq!(app.settings.paper_hex.text, "#112233");
            assert!(!app.settings.paper_error);
            // The text field follows the same rules.
            app.settings.ink_hex.replace_text("#abc");
            colour_changed(&mut app, &mut tx, HexField::Ink);
            assert_eq!(app.page_prefs.custom_ink, PageTheme::DEFAULT_CUSTOM_INK);
            colour_commit(&mut app, &mut tx, HexField::Ink);
            assert_eq!(app.page_prefs.custom_ink, [0xAA, 0xBB, 0xCC]);
            assert_eq!(app.settings.ink_hex.text, "#AABBCC");
            // Low contrast shows the neutral warning and Improve contrast fixes it.
            let (paper, ink) = ([0x77, 0x77, 0x77], [0x88, 0x88, 0x88]);
            app.set_custom_page_colours(paper, ink, true);
            assert!(contrast_ratio(paper, ink) < PageTheme::MIN_CONTRAST);
            assert!(contrast_warning(&app, crate::chrome::kit(false)).is_some());
            let fixed = improve_ink_contrast(paper, ink);
            app.set_custom_page_colours(paper, fixed, true);
            assert!(contrast_ratio(paper, app.page_prefs.custom_ink) >= PageTheme::MIN_CONTRAST);
            assert!(contrast_warning(&app, crate::chrome::kit(false)).is_none());
            assert_eq!(app.settings.ink_hex.text, format_hex_rgb(app.page_prefs.custom_ink));
            // The warning hides while a field is invalid.
            app.set_custom_page_colours(paper, ink, true);
            app.settings.paper_error = true;
            assert!(contrast_warning(&app, crate::chrome::kit(false)).is_none());
            app.settings.paper_error = false;
            // Keep image colours toggles the dark theme's image handling in both panes.
            app.set_page_preset(0, Some(PagePreset::Dark));
            app.set_keep_image_colours(false);
            assert!(!app.page_prefs.keep_images);
            assert!(crate::config::export().contains("preserve-images = false"));
            assert_eq!(app.page_theme(), PageTheme::NightInverted);
            assert_eq!(app.tabs[0].second.as_ref().unwrap().page_theme, PageTheme::NightInverted);
            app.set_keep_image_colours(true);
            assert!(app.page_prefs.keep_images);
            assert!(!crate::config::export().contains("preserve-images"));
            assert_eq!(app.page_theme(), PageTheme::Night);
            assert_eq!(app.tabs[0].second.as_ref().unwrap().page_theme, PageTheme::Night);
        });
    }

    #[test]
    fn appearance_page_mounts_tiles_custom_colours_and_keep_images() {
        crate::config::with_test("version = 1\n", || {
            let app = app_with_tab();
            fn view(s: &App, _: &mut rune::Cx<App>) -> El {
                appearance(s, crate::chrome::kit(false))
            }
            let mut rt = rune::Runtime::new(app, view, (900.0, 1000.0), rune::Env::new(false, 1.0));
            rt.frame(0.0);
            assert!(rt.find("appearance-choice").is_some());
            assert!(rt.find("theme-colours").is_some());
            assert!(rt.find("tab-position").is_some());
            for choice in PageAppearance::ALL {
                assert!(rt.find(&format!("page-appearance-{}", choice.id())).is_some(), "{}", choice.id());
            }
            assert!(rt.find("set-page-colours").is_none());
            assert!(rt.find("keep-image-colours-switch").is_some());
        });
    }
}