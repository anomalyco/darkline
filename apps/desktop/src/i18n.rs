//! The interface's language: the words come from `reader-i18n` (`reader_i18n::t`), one function
//! per message of `crates/i18n/locales/en.ftl`. Settings'
//! choice, else the system's, at launch; a new choice applies at once: the next view is in it,
//! Rune's own words (field menus, the macOS standard menus, caption buttons) with it, and on
//! macOS the menu bar is sent again.

use crate::app::App;
use crate::brand;
use reader_i18n::{Language, t};
use rune::{Direction, Label, Tx};
use std::sync::atomic::{AtomicU8, Ordering};

/// Settings' choice in the settings file: a language's tag; none follows the system.
const KEY: &str = "language";

/// Settings' choice: 0 follows the system, else 1 + the language's place in `Language::all`.
static CHOSEN: AtomicU8 = AtomicU8::new(0);

/// The language being worked out on a thread (`start`), for `init`.
static PENDING: std::sync::Mutex<Option<std::thread::JoinHandle<Picked>>> = std::sync::Mutex::new(None);

/// Settings' choice, and the language in use.
type Picked = (Option<Language>, Language);

fn pick_now() -> Picked {
    let chosen = crate::config::string(KEY).as_deref().and_then(Language::from_tag);
    (chosen, resolve(chosen))
}

/// First thing in `main`: Settings' choice, else the system's languages (`READER_LANGUAGE=de`
/// overrides both, for captures and checks), worked out on a thread. macOS's first
/// `NSLocale.preferredLanguages` takes 2–3 ms, which now overlaps the rest of the launch.
pub fn start() {
    let handle = std::thread::Builder::new().name("language".into()).spawn(pick_now);
    *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = handle.ok();
}

/// Before anything shows words (the menu bar is the first): the language `start` worked out
/// (on the spot if it didn't run), in use from here on.
pub fn init() {
    // The browser: a locale `boot.js` fetched beside app_bg.wasm is installed before the first
    // words are drawn, so a German or Japanese start never flashes English.
    #[cfg(target_arch = "wasm32")]
    install_preloaded();
    let pending = PENDING.lock().unwrap_or_else(|e| e.into_inner()).take();
    let (chosen, language) = pending.and_then(|h| h.join().ok()).unwrap_or_else(pick_now);
    CHOSEN.store(chosen.map_or(0, place), Ordering::Relaxed);
    apply(language);
    #[cfg(target_arch = "wasm32")]
    fetch_locale(language);
    rune::set_labels(label);
}

/// The browser: `boot.js`'s locale blob, if it has arrived by now.
#[cfg(target_arch = "wasm32")]
fn install_preloaded() {
    if let Some((tag, bytes)) = crate::web_assets::preloaded_locale()
        && reader_i18n::install_locale(&tag, &bytes).is_err()
    {
        tracing::warn!("the preloaded {tag} locale could not be read; the interface stays English");
    }
}

/// The browser: fetch `l`'s words (`locales/<tag>.bin`) beside the page and switch to them, if it
/// is still the language Settings (or the system) asks for when they arrive. A failed or offline
/// fetch leaves English in place, as a page without the file always showed.
#[cfg(target_arch = "wasm32")]
fn fetch_locale(l: Language) {
    if l == Language::ENGLISH || l.is_loaded() {
        return;
    }
    let tag = l.tag();
    let url = format!("locales/{tag}.bin");
    wasm_bindgen_futures::spawn_local(async move {
        match crate::web_assets::fetch_bytes(&url).await {
            Some(bytes) => match reader_i18n::install_locale(tag, &bytes) {
                Ok(_) => {
                    if resolve(chosen()) == l {
                        apply(l);
                        crate::menu::refresh();
                    }
                    crate::boot::wake();
                }
                Err(e) => tracing::warn!("the {tag} locale ({url}) could not be read: {e}"),
            },
            None => tracing::warn!("the {tag} locale ({url}) could not be fetched; the interface stays English"),
        }
    });
}

/// The browser: the interface's language's blob landed after the first frame (`web_assets`).
#[cfg(target_arch = "wasm32")]
pub(crate) fn reapply_loaded() {
    let l = Language::current();
    if l != Language::ENGLISH && l.is_loaded() {
        apply(l);
        crate::menu::refresh();
    }
}

fn place(l: Language) -> u8 {
    Language::all().position(|x| x == l).map_or(0, |i| i as u8 + 1)
}

/// Settings' choice; `None` follows the system.
pub fn chosen() -> Option<Language> {
    CHOSEN.load(Ordering::Relaxed).checked_sub(1).and_then(|i| Language::all().nth(i as usize))
}

fn resolve(chosen: Option<Language>) -> Language {
    let forced = std::env::var(brand::env_var("LANGUAGE")).ok().and_then(|tag| Language::from_tag(&tag));
    forced.or(chosen).unwrap_or_else(|| reader_i18n::pick(reader_i18n::system_languages().iter().map(String::as_str)))
}

fn apply(l: Language) {
    l.set();
    rune::labels::set_locale(l.tag());
    rune::labels::set_direction(direction());
}

/// A range of numbers, "1–15", kept left to right in every language (an isolate): in a
/// right-to-left line the bidi algorithm turned it to "15–1". Every range shown goes through here.
pub fn range(first: impl std::fmt::Display, last: impl std::fmt::Display) -> String {
    format!("\u{2066}{first}–{last}\u{2069}")
}

/// The way the interface's language reads: the window lays out in it (the pages keep theirs).
pub fn direction() -> Direction {
    if Language::current().rtl() { Direction::Rtl } else { Direction::Ltr }
}

/// Settings picked `chosen` (`None`: the system's language): saved, and in use from the next view.
pub fn choose(chosen: Option<Language>) {
    crate::config::set(KEY, chosen.map(|l| l.tag()));
    use_chosen(chosen);
}

/// `chosen` in use from the next view, as the settings file has it now (`choose`, or the file
/// edited while the app ran).
pub fn use_chosen(chosen: Option<Language>) {
    CHOSEN.store(chosen.map_or(0, place), Ordering::Relaxed);
    let l = resolve(chosen);
    tracing::info!("interface language {}", l.tag());
    apply(l);
    #[cfg(target_arch = "wasm32")]
    fetch_locale(l);
    // macOS: the menu bar again, in the new language.
    crate::menu::refresh();
}

/// The language the settings file names now (`config::reload`).
pub fn reread() {
    let chosen = crate::config::string(KEY).as_deref().and_then(Language::from_tag);
    if chosen != self::chosen() {
        use_chosen(chosen);
    }
}

/// What Settings' Language button says.
pub fn choice_name() -> String {
    match chosen() {
        Some(l) => l.name().to_string(),
        None => t::language_system_is(Language::current().name()),
    }
}

/// Settings' Language menu: the system's, then every language in its own name.
pub fn menu(s: &mut App, _tx: &mut Tx) {
    use crate::own_menu::{At, Item, Rows};
    let chosen = chosen();
    let mut rows = Rows::new().item(Item::new("system", t::language_system()).checked(chosen.is_none())).group();
    for l in Language::all() {
        rows = rows.item(Item::new(l.tag(), l.name()).checked(chosen == Some(l)));
    }
    crate::own_menu::open(s, t::language_system(), rows.done(), At::Under("language".into()), |_, picked, _| match picked {
        "system" => choose(None),
        tag => choose(Language::from_tag(tag)),
    });
}

/// A keycap as the interface's language names it (off macOS, where keys have words): Rune's
/// English word for it in, the language's out (`Ctrl` is `Strg` in German). Rune asks for it
/// (`Label::Key`) for every keycap it writes, menus' and `Shortcut::menu_keycaps`.
pub fn keycap(cap: &str) -> &str {
    match cap {
        "Ctrl" => t::key_ctrl(),
        "Alt" => t::key_alt(),
        "Shift" => t::key_shift(),
        "Super" => t::key_super(),
        "Win" => t::key_win(),
        "Space" => t::key_space(),
        "Return" => t::key_return(),
        "Tab" => t::key_tab(),
        "Esc" => t::key_esc(),
        "Backspace" => t::key_backspace(),
        "Delete" => t::key_delete(),
        "Ins" => t::key_insert(),
        "Home" => t::key_home(),
        "End" => t::key_end(),
        "Page Up" => t::key_page_up(),
        "Page Down" => t::key_page_down(),
        "Left" => t::key_left(),
        "Right" => t::key_right(),
        "Up" => t::key_up(),
        "Down" => t::key_down(),
        other => other,
    }
}

/// Rune's own words, in the interface's language.
fn label(l: Label<'_>) -> Option<String> {
    let words: &str = match l {
        Label::Cut => t::cut(),
        Label::Copy => t::copy(),
        Label::Paste => t::paste(),
        Label::SelectAll => t::select_all(),
        Label::Undo => t::undo(),
        Label::Redo => t::redo(),
        Label::LearnSpelling => t::learn_spelling(),
        Label::NoGuesses => t::no_guesses(),
        Label::Spellcheck => t::spellcheck(),
        Label::SpellcheckLanguages => t::spellcheck_languages(),
        Label::Menu(name) => Some(crate::menu::menu_name(name)).filter(|n| !n.is_empty())?,
        Label::Minimize => t::minimize(),
        Label::Maximize => t::maximize(),
        Label::Restore => t::restore(),
        Label::Zoom => t::window_zoom(),
        Label::Close => t::close(),
        Label::BringAllToFront => t::bring_all_to_front(),
        Label::StartDictation => t::start_dictation(),
        Label::EmojiAndSymbols => t::emoji_and_symbols(),
        Label::About(app) => return Some(t::about_app(app)),
        Label::Services => t::services(),
        Label::Hide(app) => return Some(t::hide_app(app)),
        Label::HideOthers => t::hide_others(),
        Label::ShowAll => t::show_all(),
        Label::Quit(app) => return Some(t::quit_app(app)),
        Label::MoreNestedLines(n) => return Some(t::more_nested_lines(n as u64)),
        Label::OpenLink => t::open_link(),
        Label::CopyLink => t::copy_link(),
        Label::SaveImageAs => t::save_image_as(),
        Label::CopyImage => t::copy_image(),
        Label::CopyImageAddress => t::copy_image_address(),
        Label::Key(word) => match keycap(word) {
            same if same == word => return None,
            named => named,
        },
        Label::Clear => t::clear(),
        Label::CloseTab => t::close_tab(),
        Label::ZoomIn => t::zoom_in_help(),
        Label::ZoomOut => t::zoom_out_help(),
        Label::ContextMenu => t::sys_context_menu(),
        Label::Working => t::sys_working(),
        Label::NeedsAttention => t::sys_needs_attention(),
        Label::Unread => t::sys_unread(),
        Label::Failed => t::sys_failed(),
        Label::Loading => t::sys_loading(),
        Label::Search(None) => t::sys_search(),
        Label::Search(Some(name)) => return Some(t::sys_search_named(name)),
        Label::ZoomToFit => t::sys_zoom_to_fit(),
        _ => return None,
    };
    Some(words.to_owned())
}
