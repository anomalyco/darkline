//! Settings (⌘, on macOS, Ctrl+, elsewhere): a screen over the window below its titlebar, as
//! OpenCode's (Rune's `features/settings`), simpler: the rail of pages beside the open page,
//! centred. At 1008 pt and wider a 256 pt rail and a 728 pt page column, 24 pt gutters; from 800
//! the rail narrows to 240; narrower, a bar with Back and the page menu. The whole screen scrolls,
//! the rail holding at its top. Esc or Back returns to the document as it was (it stays built
//! underneath); nothing is built while Settings is closed.
//!
//! A page is one [`Page`] in [`GROUPS`]: its id (the last page open is remembered by it), its
//! name and icon in the rail, whether it shows here, and what draws its body ([`section`] and
//! [`setting`] make rows that look like the rest).

mod keys;
mod pages;
#[cfg(feature = "fs")]
mod providers;
#[cfg(feature = "fs")]
pub(crate) use providers::poll_provider;

use crate::app::App;
use reader_i18n::t;
use rune::{Color, El, Icon, KeyEvent, ScrollSpec, TextEdit, TextStyle, Tx, col, el, icon, row, text};
use rune_kit::{Kit, ScrollBar};
use rune_theme_opencode::icons as ic;

pub(crate) use pages::reveal_words;

/// A page of Settings.
pub struct Page {
    /// Its id: what the last page open is remembered by, and its rail item's key.
    pub id: &'static str,
    /// Its name in the rail and over its body, in the interface's language.
    pub title: fn() -> &'static str,
    pub icon: &'static Icon,
    /// Whether it shows (a page with nothing to set on this platform doesn't).
    pub shown: fn(&App) -> bool,
    /// Its body, under its title: sections of rows (`section`, `setting`).
    pub view: fn(&App, &Kit) -> El,
}

/// The rail's pages, group by group (an empty group leaves no gap).
static GROUPS: &[&[Page]] = &[
    &[pages::GENERAL, pages::APPEARANCE, #[cfg(all(feature = "agents", not(feature = "mas")))] crate::sounds::SETTINGS, keys::PAGE],
    #[cfg(all(feature = "agents", not(feature = "mas")))]
    &[crate::agents::SETTINGS],
    &[crate::plugins::settings::PAGE, pages::TEXT_RECOGNITION, #[cfg(feature = "fs")] pages::SIGNATURES, pages::TROUBLESHOOTING],
    &[pages::ABOUT],
];

#[derive(Default)]
pub struct Settings {
    pub open: bool,
    card_width: std::cell::Cell<f32>,
    #[cfg(feature = "fs")]
    provider: Option<providers::Draft>,
    /// The page open (and opened next time); none: the first.
    page: Option<&'static str>,
    /// The shortcuts' search field.
    search: TextEdit,
    /// The command whose new chord is being typed.
    recording: Option<&'static str>,
    /// Under that command: why a chord was refused, or whose it is (to swap).
    notice: Option<Notice>,
    /// Under the settings file: why an import or export failed.
    pub(crate) file_note: Option<String>,
    /// The custom page colours editor is showing (Change page colours…, or the global choice).
    pub(crate) custom_colours_open: bool,
    /// The custom paper and text hex drafts.
    pub(crate) paper_hex: TextEdit,
    pub(crate) ink_hex: TextEdit,
    pub(crate) paper_error: bool,
    pub(crate) ink_error: bool,
    /// Whether the colour drafts were filled from the preferences at least once.
    pub(crate) page_colours_synced: bool,
}

struct Notice {
    id: &'static str,
    text: String,
    /// The other command holding the chord, and the chord.
    swap: Option<(&'static str, rune::Chord)>,
}

impl Settings {
    /// The page to remember (`Session::settings_page`).
    pub fn page_id(&self) -> String {
        self.page.unwrap_or_default().to_string()
    }

    /// A chord being typed for a command (the keymap's Recording layer).
    pub fn recording(&self) -> bool {
        self.recording.is_some()
    }

    /// The page remembered, if it's still one.
    pub fn restore(&mut self, id: &str) {
        self.page = all().find(|p| p.id == id).map(|p| p.id);
    }

    /// Fill the custom colour drafts from the preferences without disturbing an errored field
    /// unless `force` is set (opening or closing Settings, or picking a swatch).
    pub(crate) fn sync_page_colours(&mut self, paper: [u8; 3], ink: [u8; 3], force: bool) {
        if force || !self.page_colours_synced || !self.paper_error {
            self.paper_hex.replace_text(reader_core::format_hex_rgb(paper));
            self.paper_error = false;
        }
        if force || !self.page_colours_synced || !self.ink_error {
            self.ink_hex.replace_text(reader_core::format_hex_rgb(ink));
            self.ink_error = false;
        }
        self.page_colours_synced = true;
    }
}

fn all() -> impl Iterator<Item = &'static Page> {
    GROUPS.iter().flat_map(|g| g.iter())
}

/// The pages that show, in order.
fn shown(s: &App) -> Vec<&'static Page> {
    all().filter(|p| (p.shown)(s)).collect()
}

/// Width inside a Settings card on this viewport (the page column less its 16 pt gutters).
pub(crate) fn content_width(s: &App) -> f32 {
    s.settings.card_width.get()
}

fn settings_content_width(width: f32) -> f32 {
    if width <= 0.0 {
        return 692.0;
    }
    let page = if width < 800.0 {
        (width - 32.0).max(0.0)
    } else {
        let row = (width - 48.0).min(1008.0);
        let (rail, margin) = if width >= 1008.0 { (256.0, 28.0) } else { (240.0, 0.0) };
        (row - rail - margin).clamp(0.0, 728.0)
    };
    (page - 32.0).max(0.0)
}

/// The page open: the one remembered, if it shows, else the first.
fn current(s: &App) -> &'static Page {
    let list = shown(s);
    s.settings.page.and_then(|id| list.iter().find(|p| p.id == id).copied()).or(list.first().copied()).unwrap_or(&pages::GENERAL)
}

fn nav_key(p: &Page) -> String {
    format!("settings-nav-{}", p.id)
}

/// ⌘, (Ctrl+,): opens Settings on the page last open, the keyboard on its rail item; again, closes it.
pub fn open(s: &mut App, tx: &mut Tx) {
    if s.settings.open {
        leave(s, tx);
        return;
    }
    s.settings.open = true;
    s.settings.sync_page_colours(s.page_prefs.custom_paper, s.page_prefs.custom_ink, true);
    crate::edit::stamping::settings_opened(s);
    crate::synctex::settings_opened(s);
    crate::default_app::refresh();
    // OpenCode and the sounds, for the agents' pages.
    #[cfg(all(feature = "agents", not(feature = "mas")))]
    {
        crate::agents::opencode::refresh();
        s.sounds.load();
    }
    tx.scroll_to_instant("settings-scroll", 0.0, 0.0);
    focus_page(s, tx);
}

/// View ▸ Page appearance ▸ Change page colours…: Settings on Appearance with the custom colour
/// editor showing, without changing the global page appearance.
pub fn open_page_colours(s: &mut App, tx: &mut Tx) {
    s.settings.custom_colours_open = true;
    s.settings.sync_page_colours(s.page_prefs.custom_paper, s.page_prefs.custom_ink, true);
    open_at(s, pages::APPEARANCE.id, tx);
}

/// Keyboard shortcuts (the ≡ menu, the app menu, Ctrl+?): Settings open on that page, the keyboard
/// in its search.
pub fn open_shortcuts(s: &mut App, tx: &mut Tx) {
    open_at(s, keys::PAGE.id, tx);
}

/// Settings open on page `id` (Connect OpenCode's Open settings).
pub fn open_at(s: &mut App, id: &'static str, tx: &mut Tx) {
    if s.settings.open {
        if !go(s, id, tx) && current(s).id == keys::PAGE.id {
            tx.scroll_to_instant("settings-scroll", 0.0, 0.0);
        }
        focus_page(s, tx);
    } else {
        s.settings.page = Some(id);
        open(s, tx);
    }
}

/// Where the keyboard goes as a page opens: Keyboard shortcuts' search (type to filter, ↓ into
/// the list), else the page's rail item.
fn focus_page(s: &App, tx: &mut Tx) {
    if current(s).id == keys::PAGE.id {
        tx.focus_when_shown("shortcuts-search", false);
    } else {
        tx.focus(nav_key(current(s)), false);
    }
}

/// Esc, Back or ⌘, again: back to the document with nothing focused, its keys the document's,
/// as a new window starts (focus fell to the window's last control, ⋯).
pub fn leave(s: &mut App, tx: &mut Tx) {
    close(s);
    tx.blur();
}

pub fn close(s: &mut App) {
    s.settings.open = false;
    #[cfg(feature = "fs")]
    { s.settings.provider = None; }
    s.settings.custom_colours_open = false;
    s.settings.recording = None;
    s.settings.notice = None;
    s.settings.sync_page_colours(s.page_prefs.custom_paper, s.page_prefs.custom_ink, true);
}

/// A key while a chord is being typed: the chord, or Esc to stop (`keys::record`).
pub fn record(s: &mut App, e: &KeyEvent, tx: &mut Tx) -> bool {
    keys::record(s, e, tx)
}

/// Settings is open on Keyboard shortcuts.
pub fn on_shortcuts(s: &App) -> bool {
    s.settings.open && current(s).id == keys::PAGE.id
}

/// A shortcut's notice (refused, or whose it is) shows under its row.
pub fn notice_open(s: &App) -> bool {
    s.settings.notice.is_some()
}

pub fn cancel_notice(s: &mut App) {
    s.settings.notice = None;
}

/// Return while a shortcut's notice offers Swap: swap (the notice's default).
pub fn swap_offered(s: &App) -> bool {
    keys::swap_offered(s)
}

pub fn swap(s: &mut App) {
    keys::swap_now(s);
}

/// ↑ and ↓ in the shortcuts' list (`keys::step`).
pub fn step_shortcut(s: &mut App, tx: &mut Tx, forward: bool) {
    keys::step(s, tx, forward);
}

fn go(s: &mut App, id: &'static str, tx: &mut Tx) -> bool {
    let before = current(s).id;
    s.settings.page = Some(id);
    let changed = current(s).id != before;
    s.mark_dirty();
    // Agents shows OpenCode as it is now (it may have been updated or restarted meanwhile).
    #[cfg(all(feature = "agents", not(feature = "mas")))]
    if id == crate::agents::SETTINGS.id {
        crate::agents::opencode::refresh();
    }
    s.settings.recording = None;
    s.settings.notice = None;
    if changed {
        #[cfg(feature = "fs")]
        { s.settings.provider = None; }
        tx.scroll_to_instant("settings-scroll", 0.0, 0.0);
    }
    tx.instant();
    changed
}

/// ↑ and ↓ on the rail: the page before or after, opened, the keyboard on it.
pub fn step(s: &mut App, tx: &mut Tx, forward: bool) {
    let list = shown(s);
    let at = list.iter().position(|p| p.id == current(s).id).unwrap_or(0) as isize;
    let next = list[(at + if forward { 1 } else { -1 }).clamp(0, list.len() as isize - 1) as usize];
    if next.id != current(s).id {
        go(s, next.id, tx);
    }
    tx.focus(nav_key(next), true);
}

const TAB: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0);

fn title_style(k: &Kit) -> TextStyle {
    TextStyle { size: 20.0, weight: 600.0, tracking: -0.2, ..k.ty.ui_medium }.lh(28.0)
}

fn nav_item(s: &App, k: &Kit, p: &'static Page) -> El {
    let on = current(s).id == p.id;
    let ink = if on { k.c.text_strong } else { k.c.text_muted };
    let id = p.id;
    row()
        .key(nav_key(p))
        .role("tab")
        .label((p.title)())
        .focusable(true)
        .focus_selected(on)
        .w_full()
        .h(28.0)
        .px(6.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .fill(if on { k.c.layer_03 } else { Color::TRANSPARENT })
        .hover_fill(if on { k.c.layer_03 } else { k.c.hover })
        .cursor(rune::Cursor::Pointer)
        .on_press(move |s: &mut App, tx: &mut Tx| {
            if go(s, id, tx) {
                focus_page(s, tx);
            }
        })
        .child(icon(p.icon, 16.0).color(ink))
        .child(text((p.title)()).font(TAB).color(ink).truncate())
}

/// Back to the document (Esc too).
fn back(k: &Kit) -> El {
    row()
        .key("settings-back")
        .role("button")
        .label(t::back())
        .help(format!("{} Esc", t::back()))
        .focusable(true)
        .h(28.0)
        .px(6.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .self_start()
        .cursor(rune::Cursor::Pointer)
        .hover_fill(k.c.hover)
        .on_press(leave)
        .child(icon(&ic::ARROW_LEFT, 16.0).mirror_in_rtl().color(k.c.icon_muted))
        .child(text(t::back()).font(TAB).color(k.c.text_muted))
}

/// The rail: Back, then the pages, group by group.
fn rail(s: &App, k: &Kit) -> El {
    let mut list = col().key("settings-nav-list").role("tablist").label(t::settings()).orientation(rune::Orientation::Vertical).focus_group().w_full().gap(16.0);
    for (g, group) in GROUPS.iter().enumerate() {
        let items: Vec<El> = group.iter().filter(|p| (p.shown)(s)).map(|p| nav_item(s, k, p)).collect();
        if !items.is_empty() {
            list = list.child(col().key(format!("settings-nav-group-{g}")).w_full().gap(4.0).children(items));
        }
    }
    col().key("settings-nav").w_full().gap(28.0).child(back(k)).child(list)
}

/// The narrow layout's page menu: the open page's name, opening the list of pages.
fn page_menu(s: &App, k: &Kit) -> El {
    row()
        .key("settings-page-menu")
        .role("button")
        .label((current(s).title)())
        .focusable(true)
        .h(28.0)
        .px(11.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_muted)
        .hover_fill(k.c.hover)
        .cursor(rune::Cursor::Pointer)
        .on_press(|s: &mut App| {
            use crate::own_menu::{At, Item, Rows};
            let open = current(s).id;
            let mut rows = Rows::new();
            for group in GROUPS.iter() {
                for p in group.iter().filter(|p| (p.shown)(s)) {
                    rows = rows.item(Item::new(p.id, (p.title)()).icon(p.icon).checked(p.id == open));
                }
                rows = rows.group();
            }
            crate::own_menu::open(s, (current(s).title)(), rows.done(), At::Under("settings-page-menu".into()), |s, picked, tx| {
                if let Some(p) = all().find(|p| p.id == picked) {
                    go(s, p.id, tx);
                }
            });
        })
        .child(text((current(s).title)()).font(TAB).color(k.c.text_strong))
        .child(icon(&ic::CHEVRON_DOWN, 16.0).color(k.c.icon_muted))
}

/// The open page: its title, holding at the top as its body scrolls under it, then its body.
fn page(s: &App, k: &Kit, narrow: bool) -> El {
    let p = current(s);
    let band = col()
        .key("settings-page-header")
        .w_full()
        .pt(if narrow { 16.0 } else { 48.0 })
        .pb(8.0)
        .fill(k.c.bg_deep)
        .sticky_top(0.0)
        .child(text((p.title)()).font(title_style(k)).color(k.c.text_strong));
    col()
        .key(format!("settings-page-{}", p.id))
        .role("tabpanel")
        .label((p.title)())
        .w_full()
        .child(band)
        .child(col().key("settings-page-body").w_full().gap(32.0).pt(16.0).pb(80.0).child((p.view)(s, k)))
}

/// The screen, below the titlebar, when Settings is open: `size` is the window's.
pub fn screen(s: &App, k: &Kit, (width, height): (f32, f32), layer: &mut Vec<El>) {
    if !s.settings.open {
        return;
    }
    s.settings.card_width.set(settings_content_width(width));
    let top = crate::chrome::titlebar_h(s.observed_text_scale.get());
    let scroll = |inner: El| col().key("settings-scroll").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).child(inner).scroll_bar(k);
    let narrow = width > 0.0 && width < 800.0;
    let body = if narrow {
        let bar = row()
            .key("settings-bar")
            .w_full()
            .px(16.0)
            .py(8.0)
            .center_y()
            .justify_between()
            .border_sides([0.0, 0.0, 1.0, 0.0], k.c.border_muted)
            .child(back(k))
            .child(page_menu(s, k));
        col().w_full().h_full().child(bar).child(scroll(row().w_full().px(16.0).child(page(s, k, true))))
    } else {
        let wide = width <= 0.0 || width >= 1008.0;
        let (rail_w, pad_start, pad_end, margin) = if wide { (256.0, 0.0, 12.0, 28.0) } else { (240.0, 16.0, 24.0, 0.0) };
        let side = col().key("settings-rail").w(rail_w).pt(50.0).pb(48.0).pl(pad_start).pr(pad_end).sticky_top(0.0).child(rail(s, k));
        let main = col().key("settings-main").grow(1.0).shrink().min_w(0.0).max_w(728.0).ml(margin).child(page(s, k, false));
        col().w_full().h_full().child(scroll(row().w_full().px(24.0).justify_center().child(row().w_full().max_w(1056.0 - 48.0).items_start().child(side).child(main))))
    };
    layer.push(
        el().key("settings-screen")
            .role("region")
            .label(t::settings())
            .absolute(0.0, top)
            .w_full()
            .h((height - top).max(0.0))
            .fill(k.c.bg_deep)
            .child(body),
    );
}

/// A section of a page: its title (if any) over a card of rows.
pub fn section(k: &Kit, key: &str, title: Option<&str>, rows: Vec<El>) -> El {
    col()
        .key(format!("settings-section-{key}"))
        .w_full()
        .gap(12.0)
        .children(title.map(|t| text(t.to_owned()).font(k.ty.ui_medium).color(k.c.text_strong)))
        .child(card(k, key, rows))
}

/// Rows in a card: a raised layer with a faint ring, a hairline between rows.
pub fn card(k: &Kit, key: &str, rows: Vec<El>) -> El {
    let n = rows.len();
    let mut c = col().key(format!("settings-card-{key}")).w_full().px(16.0).radius(8.0).fill(k.c.layer_01).border(1.0, k.c.border_muted);
    for (i, r) in rows.into_iter().enumerate() {
        c = c.child(r);
        if i + 1 < n {
            c = c.child(el().w_full().h(1.0).fill(k.c.border_muted));
        }
    }
    c
}

/// A row: its label over what it does, the control at its end.
pub fn setting(k: &Kit, key: &str, label: &str, about: Option<&str>, control: Option<El>) -> El {
    setting_with(k, key, label, about.map(|a| text(a.to_owned()).font(k.ty.small).color(k.c.text_muted).wrap_anywhere().w_full().min_w(0.0)), control)
}

/// [`setting`] with what it does already drawn (a colour of its own, a path cut in the middle).
pub fn setting_with(k: &Kit, key: &str, label: &str, about: Option<El>, control: Option<El>) -> El {
    setting_titled(
        key,
        text(label.to_owned()).font(k.ty.ui_medium).color(k.c.text_strong).wrap_anywhere().w_full().min_w(0.0),
        about,
        control,
    )
}

/// [`setting_with`], its title an element (a name with a tag beside it).
pub fn setting_titled(key: &str, title: El, about: Option<El>, control: Option<El>) -> El {
    setting_marked(key, None, title, about, control)
}

/// [`setting_titled`] with a mark before its words (an app's logo), centred on them.
pub fn setting_marked(key: &str, mark: Option<El>, title: El, about: Option<El>, control: Option<El>) -> El {
    rune::row()
        .key(format!("set-{key}"))
        .w_full()
        .min_h(56.0)
        .py(12.0)
        .gap(16.0)
        .center_y()
        .flex_wrap()
        .children(mark)
        .child(col().key("words").gap(2.0).grow(1.0).flex_basis(140.0).shrink().min_w(140.0).child(title).children(about))
        .children(control)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    fn headless(size: (f32, f32)) -> Runtime<App> {
        let mut rt = crate::build_headless_app(size).headless_runtime(size, Env::new(false, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt
    }

    fn pump(rt: &mut Runtime<App>) {
        for _ in 0..2 {
            rt.frame(1.0 / 60.0);
        }
    }

    fn assert_in_viewport(rt: &Runtime<App>, key: &str) {
        let (vp, _) = rt.presented("settings-scroll").expect("settings-scroll visible");
        let (el, _) = rt.presented(key).unwrap_or_else(|| panic!("{key} presented"));
        assert!(
            el[1] >= vp[1] && el[1] + el[3] <= vp[1] + vp[3],
            "{key} ({el:?}) should sit inside settings-scroll viewport ({vp:?})"
        );
    }

    #[test]
    fn narrow_settings_keep_the_appearance_label_clear_of_its_picker() {
        let mut rt = headless((480.0, 360.0));
        rt.set_system_text_scale(1.5);
        pump(&mut rt);
        rt.update(|s, tx| open_at(s, pages::APPEARANCE.id, tx));
        pump(&mut rt);
        let picker = rt.presented("appearance-choice").unwrap().0;
        let label = rt.elements().into_iter().find(|e| e.path.contains("/set-appearance-choice/words/") && e.text.is_some()).unwrap();
        let [x, y, w, h] = label.rect;
        assert!(!label.text_cut && (x + w <= picker[0] || y + h <= picker[1]), "{:?} overlaps {picker:?}", label.rect);
        assert_in_viewport(&rt, "appearance-choice");
    }

    #[test]
    fn switching_settings_pages_resets_scroll_to_top() {
        // Desktop layout (1024 x 650): scroll down General, then switch via the rail.
        let mut rt = headless((1024.0, 650.0));
        rt.update(open);
        pump(&mut rt);
        assert_eq!(current(&rt.state).id, pages::GENERAL.id);

        let max_y = rt.scroll_max_f64("settings-scroll").expect("general scroll max").1;
        assert!(max_y > 100.0, "General page should scroll at 1024x650 (max_y={max_y})");
        rt.update(|_, tx| tx.scroll_to_bottom_instant("settings-scroll"));
        pump(&mut rt);
        let scrolled = rt.scroll_offset_f64("settings-scroll").expect("scrolled offset").1;
        assert!(scrolled > 100.0, "General page should be scrolled down (y={scrolled})");

        // Switch to Keyboard shortcuts via the rail: must land at top with search field visible.
        rt.try_click("settings-nav-shortcuts").expect("click Keyboard shortcuts in rail");
        pump(&mut rt);
        assert_eq!(current(&rt.state).id, keys::PAGE.id);
        let y = rt.scroll_offset_f64("settings-scroll").expect("shortcuts scroll offset").1;
        assert_eq!(y, 0.0, "Keyboard shortcuts must open at scroll top (got y={y})");
        assert_in_viewport(&rt, "shortcuts-search");

        // Scroll down Keyboard shortcuts and switch to Plugins and About via the rail.
        let sc_max = rt.scroll_max_f64("settings-scroll").expect("shortcuts scroll max").1;
        assert!(sc_max > 100.0, "Keyboard shortcuts should scroll at 1024x650 (max_y={sc_max})");
        rt.update(|_, tx| tx.scroll_to_bottom_instant("settings-scroll"));
        pump(&mut rt);
        assert!(rt.scroll_offset_f64("settings-scroll").expect("shortcuts scrolled").1 > 100.0);

        rt.try_click("settings-nav-plugins").expect("click Plugins in rail");
        pump(&mut rt);
        assert_eq!(current(&rt.state).id, crate::plugins::settings::PAGE.id);
        let y = rt.scroll_offset_f64("settings-scroll").expect("plugins scroll offset").1;
        assert_eq!(y, 0.0, "Plugins must open at scroll top (got y={y})");

        // Scroll back on General and switch to About.
        rt.try_click("settings-nav-general").expect("click General in rail");
        pump(&mut rt);
        rt.update(|_, tx| tx.scroll_to_bottom_instant("settings-scroll"));
        pump(&mut rt);
        assert!(rt.scroll_offset_f64("settings-scroll").expect("general scrolled").1 > 100.0);

        rt.try_click("settings-nav-about").expect("click About in rail");
        pump(&mut rt);
        assert_eq!(current(&rt.state).id, pages::ABOUT.id);
        let y = rt.scroll_offset_f64("settings-scroll").expect("about scroll offset").1;
        assert_eq!(y, 0.0, "About must open at scroll top (got y={y})");

        // Clicking the already-active page in the rail or stepping past an end keeps scroll position.
        rt.try_click("settings-nav-general").expect("return to General");
        pump(&mut rt);
        rt.update(|_, tx| tx.scroll_to_bottom_instant("settings-scroll"));
        pump(&mut rt);
        let kept = rt.scroll_offset_f64("settings-scroll").expect("general kept scroll").1;
        assert!(kept > 100.0);
        rt.try_click("settings-nav-general").expect("re-click active General");
        pump(&mut rt);
        assert_eq!(
            rt.scroll_offset_f64("settings-scroll").expect("re-click scroll").1,
            kept,
            "clicking the already-open page in the rail must keep scroll position"
        );
        rt.update(|s, tx| step(s, tx, false));
        pump(&mut rt);
        assert_eq!(
            rt.scroll_offset_f64("settings-scroll").expect("step-before-first scroll").1,
            kept,
            "stepping before the first page must keep scroll position"
        );

        // open_at to a different page resets scroll; open_shortcuts resets even when already on Shortcuts.
        rt.update(|s, tx| open_at(s, crate::plugins::settings::PAGE.id, tx));
        pump(&mut rt);
        assert_eq!(current(&rt.state).id, crate::plugins::settings::PAGE.id);
        assert_eq!(rt.scroll_offset_f64("settings-scroll").expect("open_at plugins scroll").1, 0.0);
        assert_in_viewport(&rt, "plugins-top");

        rt.update(open_shortcuts);
        pump(&mut rt);
        rt.update(|_, tx| tx.scroll_to_bottom_instant("settings-scroll"));
        pump(&mut rt);
        assert!(rt.scroll_offset_f64("settings-scroll").expect("shortcuts scrolled again").1 > 100.0);
        rt.update(open_shortcuts);
        pump(&mut rt);
        assert_eq!(rt.scroll_offset_f64("settings-scroll").expect("re-invoked shortcuts scroll").1, 0.0);
        assert_in_viewport(&rt, "shortcuts-search");

        // Re-clicking active Shortcuts keeps scroll position while cancelling any chord recording.
        rt.update(|s, tx| {
            s.settings.recording = Some("next-page");
            tx.scroll_to_instant("settings-scroll", 0.0, 500.0);
        });
        pump(&mut rt);
        let sc_kept = rt.scroll_offset_f64("settings-scroll").expect("shortcuts kept scroll").1;
        assert_eq!(sc_kept, 500.0);
        rt.try_click("settings-nav-shortcuts").expect("re-click active Shortcuts");
        pump(&mut rt);
        assert!(!rt.state.settings.recording(), "re-clicking active Shortcuts cancels recording");
        assert_eq!(
            rt.scroll_offset_f64("settings-scroll").expect("re-click shortcuts scroll").1,
            sc_kept,
            "re-clicking active Shortcuts keeps scroll position"
        );

        // Closing and reopening Settings starts at scroll top (both same-frame and across frames).
        rt.update(|s, tx| {
            leave(s, tx);
            open(s, tx);
        });
        pump(&mut rt);
        assert_eq!(rt.scroll_offset_f64("settings-scroll").expect("same-frame reopened scroll").1, 0.0);
        assert_in_viewport(&rt, "shortcuts-search");

        rt.update(|_, tx| tx.scroll_to_bottom_instant("settings-scroll"));
        pump(&mut rt);
        assert!(rt.scroll_offset_f64("settings-scroll").expect("before close scroll").1 > 100.0);
        rt.update(leave);
        pump(&mut rt);
        rt.update(open);
        pump(&mut rt);
        assert_eq!(rt.scroll_offset_f64("settings-scroll").expect("reopened scroll").1, 0.0);
        assert_in_viewport(&rt, "shortcuts-search");

        // Narrow layout (< 800 pt): scroll down General, then switch via the page menu.
        let mut rt = headless((640.0, 650.0));
        rt.update(open);
        pump(&mut rt);
        assert_eq!(current(&rt.state).id, pages::GENERAL.id);
        rt.update(|_, tx| tx.scroll_to_bottom_instant("settings-scroll"));
        pump(&mut rt);
        let narrow_kept = rt.scroll_offset_f64("settings-scroll").expect("narrow general scrolled").1;
        assert!(narrow_kept > 100.0);

        // Picking the already-active page in the narrow page menu keeps scroll position.
        rt.try_click("settings-page-menu").expect("open narrow page menu");
        pump(&mut rt);
        rt.try_click("own-menu-general").expect("re-pick active General from page menu");
        pump(&mut rt);
        assert_eq!(
            rt.scroll_offset_f64("settings-scroll").expect("narrow same-page scroll").1,
            narrow_kept
        );

        // Picking another page in the narrow page menu resets scroll to 0 and shows the search bar.
        rt.try_click("settings-page-menu").expect("open narrow page menu");
        pump(&mut rt);
        rt.try_click("own-menu-shortcuts").expect("pick Keyboard shortcuts from page menu");
        pump(&mut rt);
        assert_eq!(current(&rt.state).id, keys::PAGE.id);
        let y = rt.scroll_offset_f64("settings-scroll").expect("narrow shortcuts scroll offset").1;
        assert_eq!(y, 0.0, "narrow page menu switch must open at scroll top (got y={y})");
        assert_in_viewport(&rt, "shortcuts-search");
    }
}
