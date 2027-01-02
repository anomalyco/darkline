//! Every action the person can take, in one table (`all`): its id, its words, the layer its
//! keys work in, its default keys on macOS, Windows and Linux, what it runs and when it can, and
//! where it shows (a menu, the palette, the toolbar). The menus (`menu.rs`), the palette,
//! toolbar tooltips and Settings read it; `keymap.rs` turns key presses into its commands.

use crate::app::App;
use crate::edit::bookmarks;
use crate::keymap::{Keys, Layer, per, same};
use crate::tab::Fit;
use reader_core::{FormatCapabilities, PagePreset};
use reader_i18n::{Msg, msg, t};
use rune::{Icon, Tx};
use rune_theme_opencode::icons as ic;
use std::sync::{Mutex, OnceLock};

/// What a command is called.
#[derive(Clone, Copy)]
enum Title {
    Msg(Msg),
    /// Show tab n, by its place.
    Tab(u8),
    /// Theme colour n (0: Auto; `theme_color`).
    Colour(u8),
    /// App appearance n (0: System, 1: Light, 2: Dark; `appearance`).
    AppAppearance(u8),
    /// Switch the tab strip between the top and the side.
    Vertical,
    /// Collapse or expand the vertical tab rail.
    TabRail,
    /// Collapse or expand the current tab's group.
    TabGroup,
}

/// What a build can do that another can't (Cargo.toml's features, and the browser). A command
/// that needs what the build left out isn't in it: in no menu, toolbar, palette, keys or Settings
/// (`all`), and the pages' menus ask `built` for theirs. DESIGN.md: no greyed or do-nothing items.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Needs {
    Scanner,
    Printing,
    Agents,
    /// A release build, which checks for updates (src/updater).
    Updates,
    /// An app of its own to quit: not a page in the browser, which closes it (Quit would stop
    /// the page's app and leave it frozen).
    Quit,
    /// Text recognition in either the desktop app (src/ocr.rs) or the browser (src/ocr_web.rs).
    Ocr,
    /// A desktop's own text recognition (src/ocr.rs), for a page the person asks to recognise whole.
    NativeOcr,
    /// The browser's Google Drive files (src/drive).
    Drive,
    /// A local filesystem (not the browser's in-memory files).
    Fs,
    /// Desktop native peer windows; on `wasm32` the browser manages its own windows and tabs,
    /// see `docs/plans.md`.
    MultiWindow,
}

impl Needs {
    const fn built(self) -> bool {
        match self {
            Needs::Updates => crate::updater::BUILT,
            Needs::Scanner => cfg!(feature = "scanner"),
            Needs::Printing => cfg!(feature = "printing"),
            Needs::Agents => cfg!(all(feature = "agents", not(feature = "mas"))),
            Needs::Quit => !cfg!(target_arch = "wasm32"),
            Needs::Ocr => cfg!(any(feature = "ocr-native", target_arch = "wasm32")),
            Needs::NativeOcr => cfg!(feature = "ocr-native"),
            Needs::Drive => cfg!(target_arch = "wasm32"),
            Needs::Fs => cfg!(feature = "fs"),
            Needs::MultiWindow => !cfg!(target_arch = "wasm32"),
        }
    }
}

/// What kind of document a command applies to: fixed for the opened document's format and
/// capabilities, independent of transient state such as jump history or page count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DocKind {
    /// Any document (or no document when `enabled` allows it).
    Any,
    /// An editable PDF (`d.is_editable()`).
    Editable,
    /// A PDF document (`d.is_pdf()`).
    Pdf,
    /// A document whose format supports OCR (`d.capabilities().supports_ocr()`).
    Ocr,
    /// A non-PDF document that can convert to PDF.
    Convertible,
    /// A document that can be printed directly or after conversion to PDF.
    Printable,
}

impl DocKind {
    fn supports(self, d: &reader_core::Document) -> bool {
        match self {
            Self::Any => true,
            Self::Editable => d.is_editable(),
            Self::Pdf => d.is_pdf(),
            Self::Ocr => d.capabilities().supports_ocr(),
            Self::Convertible => !d.is_pdf() && d.capabilities().can_convert_to_pdf(),
            Self::Printable => d.is_pdf() || d.capabilities().can_convert_to_pdf(),
        }
    }
}

/// One command, or a separator in a menu (no action).
pub struct Command {
    /// The menu it's in ("" for none: its keys, the palette and Settings reach it).
    menu: &'static str,
    title: Title,
    /// Its name in Settings and the settings file: the tool id, else the title as a slug.
    id: &'static str,
    /// Where its keys work.
    layer: Layer,
    /// Its default chords on macOS, Windows and Linux (`keymap.rs`).
    keys: Keys,
    /// Chords the system runs it by itself (macOS's app menu ⌘Q, Windows' Alt+F4): shown in the
    /// palette, the ≡ menu and Settings, read-only there, never heard by the keymap.
    system: Keys,
    action: Option<fn(&mut App, &mut Tx)>,
    /// Commands in lower layers it stands in for while its layer is open (the thumbnails' ⌘A for
    /// Select all): the conflict test lets them share a key.
    instead_of: &'static [&'static str],
    /// It still hears its keys under a dialog, a menu or Settings (Settings, All commands, Quit).
    always: bool,
    /// It runs when its key is let go, not pressed (Space, which pans while held).
    release: bool,
    /// It's the window's menu for what's selected, so it answers the system's menu keys
    /// (Shift+F10, the Menu key), which the reserved list keeps from every other command.
    menu_key: bool,
    /// In the palette: every command in a menu, and those that say so.
    palette: bool,
    /// In a submenu of `menu` (File ▸ Export): its title. Neighbouring entries with the same
    /// one share it.
    sub: Option<Msg>,
    /// Its full name where the submenu's isn't beside it (Settings, tooltips): "Export as Text".
    long: Option<Msg>,
    /// macOS: right after this standard item (`selectAll:`, after Rune's Edit items; `copy:`)
    /// instead of the menu's end.
    after: Option<&'static str>,
    /// Only in the pop-up: on macOS these are Rune's standard items or the app menu's.
    popup_only: bool,
    /// macOS: in the app menu (after About) instead of `menu`, which places it in the pop-up.
    app_menu: bool,
    /// About: the app menu's first item on macOS (`MenuItem::about`), titled with the app's name.
    about: bool,
    /// Its id and icon in the toolbar's tool group (`tools::DEFAULT`, or the person's own list).
    pub tool: Option<(&'static str, &'static Icon)>,
    /// A tool that leaves reading mode as it is (`Command::run`).
    over_reading: bool,
    /// What kind of document this command applies to (`DocKind::Any` when unrestricted).
    doc_kind: DocKind,
    /// Whether it can run now; always when unset.
    enabled: Option<fn(&App) -> bool>,
    /// What the build must do for it to be there at all.
    needs: Option<Needs>,
    /// Extra words the palette matches it by, besides its name: synonyms and forms.
    keywords: Option<Msg>,
}

fn item(menu: &'static str, title: Msg, keys: Keys, action: fn(&mut App, &mut Tx)) -> Command {
    Command { keys, ..plain(menu, title, action) }
}

/// A command whose title changes with the window's state.
fn dynamic(menu: &'static str, title: Title, action: fn(&mut App, &mut Tx)) -> Command {
    Command { title, ..plain(menu, Msg::EMPTY, action) }
}

fn dynamic_item(menu: &'static str, title: Title, keys: Keys, action: fn(&mut App, &mut Tx)) -> Command {
    Command { keys, ..dynamic(menu, title, action) }
}

fn plain(menu: &'static str, title: Msg, action: fn(&mut App, &mut Tx)) -> Command {
    Command {
        menu,
        title: Title::Msg(title),
        id: "",
        layer: Layer::Global,
        keys: Keys::NONE,
        system: Keys::NONE,
        action: Some(action),
        instead_of: &[],
        always: false,
        release: false,
        menu_key: false,
        palette: !menu.is_empty(),
        sub: None,
        long: None,
        after: None,
        popup_only: false,
        app_menu: false,
        about: false,
        tool: None,
        over_reading: false,
        doc_kind: DocKind::Any,
        enabled: None,
        needs: None,
        keywords: None,
    }
}

/// A command in no menu: its keys in `layer`, and Settings.
fn key(layer: Layer, title: Msg, keys: Keys, action: fn(&mut App, &mut Tx)) -> Command {
    Command { layer, ..item("", title, keys, action) }
}

fn separator(menu: &'static str) -> Command {
    Command { action: None, ..plain(menu, Msg::EMPTY, |_, _| {}) }
}

/// File's Save and Save as on a Google Drive file's tab in the browser (`drive::menu_title`).
fn drive_title(_m: Msg) -> Option<&'static str> {
    #[cfg(target_arch = "wasm32")]
    if let Some(title) = crate::drive::menu_title(_m) {
        return Some(title);
    }
    None
}

/// Save as (Drive)… for the active tab: a Google Drive file the person may change, or any
/// document once Drive is connected in this browser (src/drive).
fn drive_save_as_offered(_s: &App) -> bool {
    #[cfg(target_arch = "wasm32")]
    if _s.tab().is_some_and(|t| t.doc.is_some() && crate::drive::save_as_offered(&t.path)) {
        return true;
    }
    false
}

/// Google Drive is connected in this browser (a token kept, src/drive).
fn drive_connected(_s: &App) -> bool {
    #[cfg(target_arch = "wasm32")]
    if crate::drive::connected() {
        return true;
    }
    false
}

fn drive_disconnect(_s: &mut App, _: &mut Tx) {
    #[cfg(target_arch = "wasm32")]
    crate::drive::disconnect(_s);
}

/// Save as…; on a Google Drive file's tab in the browser, Download…: a copy on the device, the
/// tab staying on the Drive file.
fn save_as(s: &mut App, tx: &mut Tx) {
    #[cfg(target_arch = "wasm32")]
    if s.tab().is_some_and(|t| crate::drive::on_drive(&t.path)) {
        crate::edit::download_copy(s, tx);
        return;
    }
    crate::edit::save_as_dialog(s, tx);
}

/// Save as's chords, in the browser (`web`) or the app: ⇧⌘S on macOS, Ctrl+Shift+S elsewhere,
/// with Shift+Alt+S beside it off macOS (as Dark pages' and Split view's go there). In a browser
/// off macOS Shift+Alt+S comes first: Edge keeps Ctrl+Shift+S for its Web Capture on Windows and
/// Linux, so the page never hears it there (other browsers pass it on: it stays as the second).
/// Ctrl+Alt+S would be AltGr+S on Windows, which types on many layouts (`keymap.rs`); F12 is
/// Outline on Windows and the browser's developer tools.
pub const fn save_as_keys(web: bool) -> Keys {
    if web { per("mod+shift+s", "shift+alt+s, ctrl+shift+s", "shift+alt+s, ctrl+shift+s") } else { per("mod+shift+s", "ctrl+shift+s, shift+alt+s", "ctrl+shift+s, shift+alt+s") }
}

/// The Edit tool's chords. In a browser off macOS Shift+Alt+E comes first, as Save as's does:
/// Firefox opens its network tools with Ctrl+Shift+E there, before the page hears it.
const fn edit_page_keys(web: bool) -> Keys {
    if web { per("ctrl+cmd+e", "shift+alt+e, ctrl+shift+e", "shift+alt+e, ctrl+shift+e") } else { per("ctrl+cmd+e", "ctrl+shift+e", "ctrl+shift+e") }
}

fn drive_save_as(_s: &mut App, _: &mut Tx) {
    #[cfg(target_arch = "wasm32")]
    crate::drive::save_as(_s);
}

fn has_document(s: &App) -> bool {
    s.tab().is_some_and(|t| t.doc.is_some())
}

/// Whether the open document is an editable PDF (the only kind editing acts on).
pub fn has_editable_document(s: &App) -> bool {
    s.tab().and_then(|t| t.doc.as_ref()).is_some_and(|d| DocKind::Editable.supports(d))
}

/// Whether the open document can reflow its text (reading mode's column).
pub fn has_reflowable_document(s: &App) -> bool {
    s.tab().and_then(|t| t.doc.as_ref()).is_some_and(|d| d.capabilities().is_reflowable())
}

/// Whether the open document is not a PDF and can be converted to one.
pub fn can_convert_to_pdf(s: &App) -> bool {
    s.tab().and_then(|t| t.doc.as_ref()).is_some_and(|d| DocKind::Convertible.supports(d))
}

/// Whether the open document is a PDF (PDF-only inspectors and extractors).
pub fn has_pdf_document(s: &App) -> bool {
    s.tab().and_then(|t| t.doc.as_ref()).is_some_and(|d| DocKind::Pdf.supports(d))
}

/// Whether the open document can have text recognised (its format supports OCR).
pub fn has_ocr_candidate(s: &App) -> bool {
    s.tab().and_then(|t| t.doc.as_ref()).is_some_and(|d| DocKind::Ocr.supports(d))
}

/// Whether the open document has at least one recognised OCR page layer ready to embed.
pub fn has_ocr_layer(s: &App) -> bool {
    s.tab().and_then(|t| t.doc.as_ref()).is_some_and(|d| DocKind::Ocr.supports(d) && (0..d.page_count()).any(|p| d.ocr_page(p).is_some()))
}

/// Whether the open document supports signatures (inspecting and verifying them).
pub fn has_signatures_document(s: &App) -> bool {
    s.tab().and_then(|t| t.doc.as_ref()).is_some_and(|d| d.capabilities().contains(FormatCapabilities::SIGNATURES))
}

/// Whether the open document can be printed, as it is or converted to PDF first.
pub fn can_print_document(s: &App) -> bool {
    s.tab().and_then(|t| t.doc.as_ref()).is_some_and(|d| DocKind::Printable.supports(d))
}

/// The per-tab page appearance menu shows with a document, outside reading and presentation.
fn page_appearance_available(s: &App) -> bool {
    has_document(s) && !reading(s) && !crate::present::is_active(s)
}

fn app_appearance_id(n: u8) -> &'static str {
    match n {
        0 => "system",
        1 => "light",
        _ => "dark",
    }
}

fn app_appearance_name(n: u8) -> &'static str {
    match n {
        0 => t::mobile_appearance_system(),
        1 => t::mobile_appearance_light(),
        _ => t::mobile_appearance_dark(),
    }
}

/// Presenting shows the document's pages: there must be at least one.
fn presentable(s: &App) -> bool {
    s.tab().and_then(|t| t.doc.as_ref()).is_some_and(|d| d.page_count() > 0)
}

fn reading(s: &App) -> bool {
    s.tab().is_some_and(|t| t.reading.shows())
}

/// Copy takes the pages' selection, out of sight while reading: there the key reaches the
/// column's own selection (Rune copies it).
fn copies_pages(s: &App) -> bool {
    crate::export::has_selection(s) && !reading(s)
}

/// While reading, the column's selection as Markdown, not the pages'.
fn copy_markdown(s: &mut App, tx: &mut Tx) {
    match crate::reading::copy::selected(s) {
        Some(sel) => crate::reading::copy::copy_markdown(s, &sel, tx),
        None => s.copy_markdown(),
    }
}

/// While reading, all of the column's text (reading/view.rs's one selection), not the pages'.
fn select_all(s: &mut App, tx: &mut Tx) {
    if reading(s) {
        // Its copy is the whole document's (reading/copy.rs).
        if let Some(t) = s.tab_mut() {
            t.reading.all.on = true;
        }
        tx.select_all_text("reading-rows");
    } else {
        s.select_all();
    }
}

impl Command {
    /// A tool for the toolbar: it acts on the open document, so it waits for one.
    fn tool(self, id: &'static str, icon: &'static Icon) -> Self {
        Self { tool: Some((id, icon)), enabled: Some(has_document), layer: Layer::Document, ..self }
    }
    /// A tool that changes the document: a read-only document leaves it out.
    fn edit_tool(self, id: &'static str, icon: &'static Icon) -> Self {
        Self { tool: Some((id, icon)), doc_kind: DocKind::Editable, layer: Layer::Document, ..self }
    }
    /// A command in the document layer that changes the document.
    fn edit_doc(self) -> Self {
        Self { layer: Layer::Document, doc_kind: DocKind::Editable, ..self }
    }
    /// A tool for the toolbar whose dialog has nothing to do with the page in view: reading mode
    /// stays as it is under it.
    fn pinned(self, id: &'static str, icon: &'static Icon) -> Self {
        Self { over_reading: true, ..self.tool(id, icon) }
    }
    /// `pinned` for tools that change the document: a read-only document leaves them out.
    fn edit_pinned(self, id: &'static str, icon: &'static Icon) -> Self {
        Self { over_reading: true, ..self.edit_tool(id, icon) }
    }
    /// `pinned`, with no document open too.
    fn pinned_always(self, id: &'static str, icon: &'static Icon) -> Self {
        Self { tool: Some((id, icon)), over_reading: true, ..self }
    }
    /// Restricts this command to documents whose format and capabilities match `doc_kind`.
    fn for_doc(self, doc_kind: DocKind) -> Self {
        Self { doc_kind, ..self }
    }
    /// Enabled only while `f` says so.
    fn when(self, f: fn(&App) -> bool) -> Self {
        Self { enabled: Some(f), ..self }
    }
    /// Its keys work while a document is open, and it can run only then (the palette and the ≡
    /// menu leave it out without one), unless `when` says more.
    fn doc(self) -> Self {
        Self { layer: Layer::Document, enabled: self.enabled.or(Some(has_document)), ..self }
    }
    fn layer_(self, layer: Layer) -> Self {
        Self { layer, ..self }
    }
    fn id_(self, id: &'static str) -> Self {
        Self { id, ..self }
    }
    fn keywords_(mut self, k: Msg) -> Self {
        self.keywords = Some(k);
        self
    }
    fn instead(self, ids: &'static [&'static str]) -> Self {
        Self { instead_of: ids, ..self }
    }
    fn always_(self) -> Self {
        Self { always: true, ..self }
    }
    /// In the palette too, though in no menu.
    fn listed(self) -> Self {
        Self { palette: true, ..self }
    }
    fn menu_key(self) -> Self {
        Self { menu_key: true, ..self }
    }
    pub fn is_menu_key(&self) -> bool {
        self.menu_key
    }
    fn on_release_(self) -> Self {
        Self { release: true, ..self }
    }
    pub fn long_title(&self) -> Option<&'static str> {
        self.long.map(|m| m.text())
    }
    /// The shorter label used in a submenu. The palette accepts both names.
    pub(crate) fn submenu_title(&self) -> Option<&'static str> {
        match self.id {
            "new-from-scanner" => Some(t::insert_scanner()),
            "create-pdf-from-images" => Some(t::menu_from_images()),
            "save-as-pdfa" => Some(t::menu_pdfa()),
            "save-as-pdf" => Some(t::menu_print_pdf()),
            _ => None,
        }
    }
    pub fn title(&self) -> &'static str {
        match self.title {
            _ if self.about => crate::about::title(),
            Title::Msg(m) if m == msg::WHATS_NEW => whats_new_title(),
            // Restart to update, or Download update, once there's one (updater/view.rs).
            Title::Msg(m) if m == msg::CHECK_FOR_UPDATES => crate::updater::view::menu_title(),
            // On a Google Drive file's tab in the browser, Save (Drive) and Download… (src/drive).
            Title::Msg(m) => drive_title(m).unwrap_or_else(|| m.text()),
            Title::Vertical => msg::SWITCH_VERTICAL_TABS.text(),
            Title::TabRail => msg::COLLAPSE_TAB_RAIL.text(),
            Title::TabGroup => msg::COLLAPSE_TAB_GROUP.text(),
            Title::Tab(_) | Title::Colour(_) | Title::AppAppearance(_) => "",
        }
    }
    /// Its title in `s`: the tabs, rail and group commands say what picking them does now.
    pub fn title_for(&self, s: &App) -> &'static str {
        match self.title {
            Title::Vertical if s.tab_layout.vertical => msg::SWITCH_HORIZONTAL_TABS.text(),
            Title::Vertical => msg::SWITCH_VERTICAL_TABS.text(),
            Title::TabRail if s.tab_layout.pinned => msg::COLLAPSE_TAB_RAIL.text(),
            Title::TabRail => msg::EXPAND_TAB_RAIL.text(),
            Title::TabGroup if current_group_collapsed(s) => msg::EXPAND_TAB_GROUP.text(),
            Title::TabGroup => msg::COLLAPSE_TAB_GROUP.text(),
            _ => self.title(),
        }
    }
    /// What Settings, the palette and tooltips call it, without the menu's ellipsis.
    pub fn name(&self) -> String {
        match (self.long, self.title) {
            (Some(l), _) => l.text().to_string(),
            (None, Title::Tab(n)) => t::show_tab_n(n),
            (None, Title::Colour(n)) => t::theme_colour_named(crate::theme_color::name(n.into())),
            (None, Title::AppAppearance(n)) => t::app_appearance_named(app_appearance_name(n)),
            (None, Title::Msg(m)) if self.id.starts_with("page-appearance-") => {
                if self.id == "page-appearance-change-colours" {
                    return t::page_appearance_change_colours().trim_end_matches('…').trim_end().to_string();
                }
                let name = match self.id {
                    "page-appearance-default" => t::page_appearance_use_default(),
                    "page-appearance-original" => t::page_appearance_original(),
                    "page-appearance-sepia" => t::page_appearance_sepia(),
                    "page-appearance-sage" => t::page_appearance_sage(),
                    "page-appearance-dark" => t::page_appearance_dark(),
                    "page-appearance-custom" => t::page_appearance_custom(),
                    _ => m.text(),
                };
                t::page_appearance_named(name)
            }
            (None, Title::Vertical | Title::TabRail | Title::TabGroup) => self.title().trim_end_matches('…').trim_end().to_string(),
            // German sets a space before it ("Signieren …").
            (None, Title::Msg(_)) => self.title().trim_end_matches('…').trim_end().to_string(),
        }
    }
    /// Its name in `s`, for titles that change with the window's state.
    pub fn name_for(&self, s: &App) -> String {
        match self.title {
            Title::Vertical | Title::TabRail | Title::TabGroup if self.long.is_none() => self.title_for(s).trim_end_matches('…').trim_end().to_string(),
            _ => self.name(),
        }
    }
    pub fn id(&self) -> &'static str {
        self.id
    }
    pub fn keywords(&self) -> Option<&'static str> {
        self.keywords.map(Msg::text)
    }
    pub fn layer(&self) -> Layer {
        self.layer
    }
    pub fn instead_of(&self) -> &'static [&'static str] {
        self.instead_of
    }
    pub fn always(&self) -> bool {
        self.always
    }
    pub fn on_release(&self) -> bool {
        self.release
    }
    pub fn in_palette(&self) -> bool {
        self.palette
    }
    /// In a menu (the macOS menu bar or the ≡ pop-up).
    pub fn is_placed(&self) -> bool {
        !self.menu.is_empty()
    }
    /// A command, not a separator.
    pub fn is_command(&self) -> bool {
        self.action.is_some()
    }
    pub fn default_keys(&self) -> Keys {
        self.keys
    }
    pub fn system_keys(&self) -> Keys {
        self.system
    }
    /// The system's to run on this platform: shown read-only, never set here.
    fn system_(self, keys: Keys) -> Self {
        Self { system: keys, ..self }
    }
    pub fn menu(&self) -> &'static str {
        self.menu
    }
    pub fn sub(&self) -> Option<Msg> {
        self.sub
    }
    pub fn after(&self) -> Option<&'static str> {
        self.after
    }
    pub fn action(&self) -> Option<fn(&mut App, &mut Tx)> {
        self.action
    }
    pub fn is_app_menu(&self) -> bool {
        self.app_menu
    }
    pub fn is_about(&self) -> bool {
        self.about
    }
    /// Where it lives, as the palette says it: its submenu, else its menu, else its scope.
    pub fn place(&self) -> String {
        match self.sub {
            Some(sub) => sub.text().to_string(),
            None if self.menu.is_empty() => self.layer.scope().name().to_string(),
            None => crate::menu::menu_name(self.menu).to_string(),
        }
    }
    /// Where it is, beside its name: its submenu, or its menu when the submenu's name is its own
    /// (Split view ▸ Toggle split view reads "Split view", in View).
    pub fn group(&self) -> String {
        match self.place() {
            p if p == self.name() => crate::menu::menu_name(self.menu).to_string(),
            p => p,
        }
    }
    pub fn is_popup_only(&self) -> bool {
        self.popup_only
    }
    pub fn is_enabled(&self, s: &App) -> bool {
        let doc_ok = match self.doc_kind {
            DocKind::Any => true,
            kind => s.tab().and_then(|t| t.doc.as_ref()).is_some_and(|d| kind.supports(d)),
        };
        doc_ok && self.enabled.is_none_or(|f| f(s))
    }
    /// Whether this command applies to the active document's format and capabilities (returns
    /// `true` when no document is open, matching toolbar customizer and empty-shell defaults).
    /// Unlike [`Self::is_enabled`], this ignores transient state (such as empty jump history)
    /// so read-only toolbars keep applicable tools mounted in place instead of shifting layout.
    pub(crate) fn applies_to_document(&self, s: &App) -> bool {
        match self.doc_kind {
            DocKind::Any => true,
            kind => s.tab().and_then(|t| t.doc.as_ref()).is_none_or(|d| kind.supports(d)),
        }
    }
    pub fn run(&self, s: &mut App, tx: &mut Tx) {
        if let Some(action) = self.action
            && self.is_enabled(s)
        {
            // A page tool while reading (its shortcut, a menu, the palette): the pages first,
            // as on iOS and Android, where the tools are.
            if self.tool.is_some() && !self.over_reading {
                crate::reading::leave(s);
            }
            action(s, tx);
        }
    }
    fn after_standard(self) -> Self {
        Self { after: Some("selectAll:"), ..self }
    }
    /// macOS: right after the standard item with this AppKit action.
    fn after_(self, action: &'static str) -> Self {
        Self { after: Some(action), ..self }
    }
    /// In submenu `sub`, called `long` where the submenu isn't beside it.
    fn sub_(self, sub: Msg, long: Msg) -> Self {
        Self { sub: Some(sub), long: Some(long), ..self }
    }
    /// In submenu `sub`, keeping its own name instead of the submenu's.
    fn sub_only(self, sub: Msg) -> Self {
        Self { sub: Some(sub), ..self }
    }
    fn needs(self, needs: Needs) -> Self {
        Self { needs: Some(needs), ..self }
    }
    fn popup_only_(self) -> Self {
        Self { popup_only: true, ..self }
    }
    fn app_menu_(self) -> Self {
        Self { app_menu: true, ..self }
    }
    fn about_(self) -> Self {
        Self { about: true, app_menu: true, ..self }
    }
}

/// Every command, built once.
pub fn all() -> &'static [Command] {
    static ALL: OnceLock<Vec<Command>> = OnceLock::new();
    ALL.get_or_init(|| {
        let mut list = table();
        for c in list.iter_mut().filter(|c| c.action.is_some() && c.id.is_empty()) {
            c.id = match (c.tool, c.sub, c.title) {
                (Some((id, _)), _, _) => id,
                (None, Some(sub), Title::Msg(m)) => Box::leak(slug(&format!("{} {}", sub.english(), m.english())).into_boxed_str()),
                (None, None, Title::Msg(m)) => Box::leak(slug(m.english()).into_boxed_str()),
                (_, _, Title::Vertical | Title::TabRail | Title::TabGroup) => unreachable!("dynamic commands name their ids"),
                (_, _, Title::Tab(n)) => Box::leak(format!("show-tab-{n}").into_boxed_str()),
                (_, _, Title::Colour(n)) => Box::leak(format!("theme-colour-{}", crate::theme_color::id(n.into())).into_boxed_str()),
                (_, _, Title::AppAppearance(n)) => Box::leak(format!("app-appearance-{}", app_appearance_id(n)).into_boxed_str()),
            };
        }
        let (list, out): (Vec<Command>, Vec<Command>) = list.into_iter().partition(|c| c.needs.is_none_or(Needs::built));
        let _ = LEFT_OUT.set(out.iter().map(|c| c.id).collect());
        if out.is_empty() { list } else { tidy(list) }
    })
}

/// The ids of the commands this build left out (`Needs`).
static LEFT_OUT: OnceLock<Vec<&'static str>> = OnceLock::new();

/// Whether the command `id` is in this build: false for one that needs what it left out. The
/// pages' menus (edit/page_commands.rs) go by it.
pub fn built(id: &str) -> bool {
    all();
    !LEFT_OUT.get().is_some_and(|out| out.contains(&id))
}

/// The table with commands taken out: in each menu, a separator with nothing kept before it, or
/// nothing after it, or right after another, goes. A menu's items needn't sit together in the
/// table, and commands in no menu (`key`'s) don't count.
fn tidy(list: Vec<Command>) -> Vec<Command> {
    let mut gone = vec![false; list.len()];
    // Per menu: whether an item is kept yet, and the separator waiting for the next item.
    let mut menus: Vec<(&'static str, bool, Option<usize>)> = Vec::new();
    for (i, c) in list.iter().enumerate().filter(|(_, c)| !c.menu.is_empty()) {
        let k = menus.iter().position(|m| m.0 == c.menu).unwrap_or_else(|| {
            menus.push((c.menu, false, None));
            menus.len() - 1
        });
        let (_, items, waiting) = &mut menus[k];
        if c.action.is_some() {
            *items = true;
            *waiting = None;
        } else if !*items || waiting.is_some() {
            gone[i] = true;
        } else {
            *waiting = Some(i);
        }
    }
    for i in menus.into_iter().filter_map(|m| m.2) {
        gone[i] = true;
    }
    list.into_iter().zip(gone).filter(|(_, g)| !g).map(|(c, _)| c).collect()
}

/// "Go to page…" as "go-to-page".
fn slug(title: &str) -> String {
    let words: Vec<String> = title.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase).collect();
    words.join("-")
}

/// Like About, the command needs a static title. Keep just one per language.
fn whats_new_title() -> &'static str {
    static TITLES: Mutex<Vec<(reader_i18n::Language, &'static str)>> = Mutex::new(Vec::new());
    let lang = reader_i18n::Language::current();
    let mut titles = TITLES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, title)) = titles.iter().find(|(l, _)| *l == lang) {
        return title;
    }
    let title: &'static str = Box::leak(t::whats_new_in(crate::releases::current().version).into_boxed_str());
    titles.push((lang, title));
    title
}

/// The command with id `id`.
pub fn by_id(id: &str) -> Option<&'static Command> {
    all().iter().find(|c| c.action.is_some() && c.id == id)
}

/// The command standing for a tool id.
pub fn tool(id: &str) -> Option<&'static Command> {
    all().iter().find(|c| c.tool.is_some_and(|(t, _)| t == id))
}

// ---- Actions that live nowhere else ----

pub fn open_dialog(tx: &mut Tx) {
    let options = crate::files::open_document_options(true);
    crate::files::ask_open(tx, options, |s: &mut App, paths, _tx| {
        for p in paths {
            s.open_path(p);
        }
    });
}

pub fn open_search(s: &mut App, tx: &mut Tx) {
    if crate::overlay::active(s) || s.tab().is_none_or(|t| t.doc.is_none()) {
        return;
    }
    s.stop_key_scroll();
    s.search_open = true;
    let q = s.tab().map(|t| t.search.next.as_ref().map_or(&t.search.query, |(n, _)| &n.query).clone());
    if let Some(q) = q
        && s.search_edit.text != q
    {
        s.search_edit = rune::TextEdit::new(q);
    }
    tx.focus("search", false);
}

pub fn close_search(s: &mut App) {
    s.search_open = false;
    crate::edit::replace::dismiss(s);
    // The sidebar's Search panel keeps its results while the floating Find bar closes.
    if crate::search_sidebar::visible(s) {
        return;
    }
    if let Some(tab) = s.tab_mut() {
        tab.search.stop();
        tab.search = Default::default();
    }
    s.search_edit = rune::TextEdit::new("");
    s.search_sidebar.invalidate();
}

fn active_revision(s: &App) -> Option<u64> {
    s.tab().and_then(|t| t.edit.editor.as_ref()).map(|e| e.doc.revision())
}

/// Edit ▸ Undo, announced politely when the document's history actually moved.
pub fn undo(s: &mut App, tx: &mut Tx) {
    let before = active_revision(s);
    crate::edit::undo(s);
    if before.is_some() && active_revision(s) != before {
        tx.announce(t::undo(), rune::LiveRegion::Polite);
    }
}

/// Edit ▸ Redo, announced politely when the document's history actually moved.
pub fn redo(s: &mut App, tx: &mut Tx) {
    let before = active_revision(s);
    crate::edit::redo(s);
    if before.is_some() && active_revision(s) != before {
        tx.announce(t::redo(), rune::LiveRegion::Polite);
    }
}

pub fn open_goto(s: &mut App, tx: &mut Tx) {
    if s.tab().is_none_or(|t| t.doc.is_none()) {
        return;
    }
    s.goto_open = true;
    s.goto_edit = rune::TextEdit::new("");
    tx.focus("goto", false);
}

/// The go-to-page field's Return: the page typed, and the field closes.
fn goto_typed(s: &mut App) {
    if let Ok(p) = s.goto_edit.text.trim().parse::<usize>()
        && p >= 1
    {
        // While reading, the column's page (its first block), as the phones go; it stayed on the
        // page it was at, the pages moving out of sight.
        let reading = crate::reading::active(s);
        crate::nav::jump(s, move |s| if reading { crate::reading::go(s, p - 1, None) } else { s.go_to_page(p - 1, None) });
    }
    s.goto_open = false;
}

fn step_tab(s: &mut App, forward: bool) {
    // One document split against itself: its other pane first.
    if crate::split::step(s, forward) {
        return;
    }
    let n = s.tabs.len();
    if n > 1 {
        let next = if forward { (s.active + 1) % n } else { (s.active + n - 1) % n };
        s.activate(next);
    }
}

/// Another tab, or another pane of a split, to go to.
fn more_than_one(s: &App) -> bool {
    s.tabs.len() > 1 || crate::split::shown(s)
}

/// Tab `i` by its place, `usize::MAX` for the last.
fn show_tab(s: &mut App, i: usize) {
    let i = i.min(s.tabs.len().saturating_sub(1));
    if i < s.tabs.len() {
        s.activate(i);
    }
}

/// A screen of the page view, or of reading mode's column.
fn screen(s: &mut App, tx: &mut Tx, down: bool) {
    if crate::reading::active(s) {
        tx.scroll_page("reading", if down { 1 } else { -1 });
        return;
    }
    if s.overlay.active {
        return;
    }
    let allow_glide = crate::keymap::can_key_glide(s, tx);
    let glide = allow_glide && crate::app::smooth_scroll() && !s.reduced_motion.get();
    if let Some(target_y) = fitted_screen_target(s, down, glide) {
        s.key_scroll_to_y(target_y, tx.clock(), allow_glide);
    } else {
        let h = (s.viewport[1] - 40.0).max(0.0);
        s.key_scroll_step(0.0, if down { h } else { -h }, tx.clock(), allow_glide);
    }
    if s.tab().is_some_and(|t| t.view.key_scrolling()) {
        tx.wake_after(std::time::Duration::ZERO);
    }
}

/// The usual 40-point overlap drifts out of alignment in Fit Page. Returns the next
/// row's actual target scroll coordinate, keeping the overlap if a taller page would skip content.
fn fitted_screen_target(s: &App, down: bool, glide: bool) -> Option<f32> {
    let view = &s.tab()?.view;
    if view.fit != Fit::Page || view.layout.arrange.grid() || s.overlay.active {
        return None;
    }
    if !s.viewport[1].is_finite() || s.viewport[1] <= 0.0 {
        return None;
    }
    let scale = if s.scale.is_finite() { s.scale.max(0.1) } else { 1.0 };
    let maxy = (view.layout.height - s.viewport[1]).max(0.0);
    // Rapid page steps during an in-flight glide step on from where the glide is heading,
    // not from where the page still sits.
    let base_y = if glide {
        view.key_scroll_to()
            .map(|to| to[1])
            .filter(|&to| if down { to >= view.scroll[1] } else { to <= view.scroll[1] })
            .unwrap_or(view.scroll[1])
    } else {
        view.scroll[1]
    };
    let mut row = view.layout.row_of(view.current_page_at(base_y, s.viewport));
    loop {
        let target = if down { row.end } else { row.start.checked_sub(1)? };
        let target_y = view.layout.row_tops.get(target)? - crate::layout::GAP;
        let dy = target_y - base_y;
        let signed = if down { dy } else { -dy };
        if !signed.is_finite() || signed > s.viewport[1] {
            return None;
        }
        if signed > 0.0 {
            // Mixed-height rows can make the current page's forward probe skip a
            // row, and fractional DPI snapping can round a move back to where it
            // started. Only take a step whose snapped result actually progresses
            // in the requested direction; otherwise keep walking to the next row
            // instead of scrolling backward or deadlocking.
            let base_snapped = (base_y.clamp(0.0, maxy) * scale).round() / scale;
            let snapped = (target_y.clamp(0.0, maxy) * scale).round() / scale;
            if if down { snapped > base_snapped } else { snapped < base_snapped } {
                return Some(target_y.clamp(0.0, maxy));
            }
        }
        row = view.layout.row_of(target);
    }
}

/// The document's first or last page, in the pages or reading mode's column.
fn end(s: &mut App, last: bool) {
    if crate::reading::active(s) {
        let n = s.tab().and_then(|t| t.doc.as_ref()).map_or(0, |d| d.page_count().saturating_sub(1));
        if last { crate::reading::go(s, n, Some(f32::MAX)) } else { crate::reading::go(s, 0, None) }
    } else {
        let n = s.tab().map(|t| t.view.layout.len().saturating_sub(1)).unwrap_or(0);
        s.go_to_page(if last { n } else { 0 }, None);
    }
}

/// The page before or after the current one, in the pages or reading mode's column.
fn by_page(s: &mut App, next: bool) {
    if s.overlay.active {
        let to = if next { s.overlay.page.saturating_add(1) } else { s.overlay.page.saturating_sub(1) };
        crate::overlay::set_page(s, to);
        return;
    }
    let viewport = s.viewport;
    let Some(tab) = s.tab() else { return };
    let n = tab.view.layout.len();
    if n == 0 {
        return;
    }
    let reading = crate::reading::active(s);
    let now = if reading { crate::reading::current_page(s).unwrap_or(0) } else { tab.view.current_page(viewport) };
    // Side by side, a row at a time: the row's other page is at the same scroll, so a step of one stays put.
    let spread = !reading && !tab.view.layout.arrange.grid();
    let row = if spread { tab.view.layout.row_of(now) } else { now..now + 1 };
    let to = if spread {
        let layout = &tab.view.layout;
        let target = if next {
            // At the last row, stay put: never step to the trailing page beside it.
            if row.end >= n {
                return;
            }
            layout.row_of(row.end)
        } else {
            layout.row_of(row.start.saturating_sub(1))
        };
        // Shorter pages in a mixed-height spread are vertically centred; pick the highest top so
        // go_to lands on the row top (matching fitted_screen) instead of clipping its taller mate.
        target.clone().min_by(|&a, &b| layout.tops[a].total_cmp(&layout.tops[b])).unwrap_or(target.start)
    } else if next {
        (now + 1).min(n - 1)
    } else {
        now.saturating_sub(1)
    };
    if reading { crate::reading::go(s, to, None) } else { s.go_to_page(to, None) }
}

/// Interleaving takes two pages or more.
fn two_selected(s: &App) -> bool {
    crate::edit::page_commands::count(s) >= 2
}

/// The page view's own keys: not in reading mode or the revision overlay, which have their own
/// scroll views.
fn on_pages(s: &App) -> bool {
    !crate::reading::active(s) && !s.overlay.active
}

/// A line's scroll by the arrows.
const LINE: f32 = 48.0;

/// A line scroll by an arrow key or its command. A real key press holds its axis for the
/// keyboard scroll physics; a palette, menu or direct call steps once and settles.
fn scroll_arrow(s: &mut App, tx: &mut Tx, axis: usize, dir: i8) {
    if s.key_trigger.is_some() {
        s.key_scroll_press(axis, dir, LINE, tx.key_repeat(), tx.clock(), crate::keymap::can_key_scroll(s, tx));
    } else {
        let d = if axis == 0 { (f32::from(dir) * LINE, 0.0) } else { (0.0, f32::from(dir) * LINE) };
        s.key_scroll_step(d.0, d.1, tx.clock(), crate::keymap::can_key_glide(s, tx));
    }
    if s.tab().is_some_and(|t| t.view.key_scrolling()) {
        tx.wake_after(std::time::Duration::ZERO);
    }
}

/// Up or Down: a line, gliding smoothly when Smooth scrolling is on (the approved exception
/// recorded in `DESIGN.md`; Reduce Motion or `smooth-scroll = false` lands it at once).
fn line(s: &mut App, tx: &mut Tx, down: bool) {
    scroll_arrow(s, tx, 1, if down { 1 } else { -1 });
}

/// Left or Right: a line across, or the page before or after with `arrow-key-navigation` on.
fn across(s: &mut App, tx: &mut Tx, right: bool) {
    // The thumbnails and the notes list have their own navigation; Left and Right pan there.
    let paging = crate::app::arrow_key_navigation() && !tx.focus_within("thumbs") && !tx.focus_within("notes-list");
    if paging {
        // Pages set right to left: the next one lies to the left (single-page or spread).
        let r2l = s.tab_mut().is_some_and(crate::tab::Tab::right_to_left);
        by_page(s, right != r2l);
    } else {
        scroll_arrow(s, tx, 0, if right { 1 } else { -1 });
    }
}

/// The active tab's group id, when that group exists.
fn current_group(s: &App) -> Option<u64> {
    let group = s.tab()?.group?;
    s.tab_groups.iter().any(|g| g.id == group).then_some(group)
}

/// Whether the active tab's group is collapsed.
fn current_group_collapsed(s: &App) -> bool {
    current_group(s).and_then(|id| s.tab_groups.iter().find(|g| g.id == id)).is_some_and(|g| g.collapsed)
}

fn table() -> Vec<Command> {
    use Layer::*;
    #[allow(unused_mut)]
    let mut list = vec![
        // A Start tab, as the tab strip's +: its recent files, Open… and a place to drop PDFs.
        item("File", msg::MOBILE_NEW_TAB, same("mod+t"), |s, _| s.new_start_tab(None)).id_("new-tab"),
        // Multiple peer windows are desktop only; the browser manages its own windows (docs/plans.md).
        item("File", msg::NEW_WINDOW, same("mod+n"), |s, tx| { crate::windows::new_window(s, tx); }).id_("new-window").always_().needs(Needs::MultiWindow),
        plain("File", msg::SCAN_NEW, crate::scan::new_document).needs(Needs::Scanner).id_("new-from-scanner").sub_only(msg::MENU_NEW),
        plain("File", msg::CREATE_PDF_FROM_IMAGES, crate::edit::split_merge::create_from_images).pinned_always("create-pdf-from-images", &crate::toolbox::FROM_IMAGES).sub_only(msg::MENU_NEW),
        plain("File", msg::MERGE_PDFS, crate::edit::split_merge::open_merge).pinned_always("merge-pdfs", &crate::toolbox::MERGE).sub_only(msg::MENU_NEW),
        item("File", msg::OPEN, same("mod+o"), |_, tx| open_dialog(tx)),
        // The files closed last, a submenu the menus fill (`menu.rs`); from the palette or a key,
        // the ≡ menu opens on it.
        plain("File", msg::OPEN_RECENT, crate::chrome::open_recent).when(|s| !s.recent.is_empty()),
        item("File", msg::CLOSE_TAB, same("mod+w"), |s, tx| {
            // Split: the focused pane (only its view, for one document split against itself).
            if crate::split::close_focused(s) {
                s.flush_quit(tx);
                return;
            }
            let i = s.active;
            s.close_tab(i);
            s.flush_quit(tx);
        })
        .when(|s| !s.tabs.is_empty()),
        item("File", msg::CLOSE_WINDOW, same("mod+shift+w"), crate::windows::close_current_window).id_("close-window").needs(Needs::MultiWindow),
        separator("File"),
        item("File", msg::SAVE, same("mod+s"), crate::edit::save_command).edit_doc(),
        // The browser's Google Drive: a new file in Drive, from a Drive file's tab (where Save is
        // Save (Drive) and Save as a download, `drive_title`; a file the person can only view has
        // Save do this) or, once Drive is connected, from any document.
        plain("File", msg::DRIVE_MENU_SAVE_AS, drive_save_as).when(drive_save_as_offered).edit_doc().needs(Needs::Drive),
        // In All commands while Drive is connected: forgets its kept sign-in.
        plain("", msg::DRIVE_DISCONNECT, drive_disconnect).listed().when(drive_connected).needs(Needs::Drive),
        item("File", msg::SAVE_AS, save_as_keys(cfg!(target_arch = "wasm32")), save_as).edit_doc(),
        // Renaming moves the file in place on disk; the browser holds opened files in page memory
        // without a filesystem path to rename (see docs/plans.md).
        plain("File", msg::RENAME_FILE, crate::rename::open_command).id_("rename-file").when(crate::rename::can_rename).doc().needs(Needs::Fs),
        plain("File", msg::SAVE_REPAIRED_COPY, crate::repair::save_copy_dialog).when(crate::repair::is_repaired).edit_doc(),
        // Text recognition: the page in view whole when it draws an image (desktop), every
        // scanned page in the document, and saving a copy with the invisible text layer embedded
        // (both desktop and browser).
        plain("Tools", msg::OCR_RECOGNIZE_PAGE, |s, _| crate::ocr::recognize_page(s)).keywords_(msg::KW_OCR_PAGE).for_doc(DocKind::Ocr).when(crate::ocr::can_recognize_page).doc().needs(Needs::NativeOcr),
        plain("Tools", msg::OCR_RECOGNIZE_ALL, |s, _| crate::ocr::recognize_all(s)).pinned("recognise-all-pages", &crate::toolbox::RECOGNISE).keywords_(msg::KW_OCR_ALL).for_doc(DocKind::Ocr).needs(Needs::Ocr),
        plain("File", msg::OCR_SAVE_SEARCHABLE, crate::ocr::save_searchable_pdf).edit_pinned("save-searchable-pdf", &crate::toolbox::SEARCHABLE).keywords_(msg::KW_OCR_SAVE).when(has_ocr_layer).needs(Needs::Ocr),
        separator("File"),
        plain("File", msg::CONVERT_TO_PDF, crate::export::convert_to_pdf).id_("convert-to-pdf").pinned("convert-to-pdf", &crate::toolbox::TO_PDF).for_doc(DocKind::Convertible),
        plain("File", msg::EXPORT_MARKDOWN, |s, _| crate::export::open(s, crate::export::Kind::Markdown)).sub_(msg::EXPORT, msg::EXPORT_AS_MARKDOWN).pinned("export-markdown", &crate::toolbox::TO_MARKDOWN),
        plain("File", msg::EXPORT_TEXT, |s, _| crate::export::open(s, crate::export::Kind::Text)).sub_(msg::EXPORT, msg::EXPORT_AS_TEXT).pinned("export-text", &crate::toolbox::TO_TEXT),
        plain("File", msg::EXPORT_WORD, |s, _| crate::export::open(s, crate::export::Kind::Word)).sub_(msg::EXPORT, msg::EXPORT_AS_WORD).pinned("export-word", &crate::toolbox::TO_WORD),
        plain("File", msg::EXPORT_EXCEL, |s, _| crate::export::open(s, crate::export::Kind::Excel)).sub_(msg::EXPORT, msg::EXPORT_AS_EXCEL).pinned("export-excel", &crate::toolbox::TO_EXCEL),
        separator("File").sub_only(msg::EXPORT),
        plain("File", msg::EXPORT_PAGE_IMAGES, |s, _| crate::image_export::open_pages(s)).sub_(msg::EXPORT, msg::EXPORT_AS_IMAGES).id_("export-images").tool("export-images", &ic::PHOTO).when(has_document).doc(),
        plain("File", msg::EXPORT_EMBEDDED_IMAGES, |s, _| crate::image_export::open_embedded(s)).sub_(msg::EXPORT, msg::EXPORT_AS_EMBEDDED_IMAGES).pinned("export-embedded-images", &crate::toolbox::EMBEDDED_IMAGES).for_doc(DocKind::Pdf),
        separator("File").sub_only(msg::EXPORT),
        plain("File", msg::MEASURE_EXPORT_CSV_MENU, crate::edit::measure::export_csv_dialog).sub_(msg::EXPORT, msg::MEASURE_EXPORT_CSV).id_("export-takeoff-csv").edit_tool("export-takeoff-csv", &crate::toolbox::TAKEOFF_CSV),
        plain("File", msg::MARKUPS_EXPORT_SUMMARY_MENU, crate::edit::markups_list::export_summary_dialog).sub_(msg::EXPORT, msg::MARKUPS_EXPORT_SUMMARY).id_("export-markup-summary").edit_tool("export-markup-summary", &crate::toolbox::MARKUP_SUMMARY),
        separator("File").sub_only(msg::EXPORT),
        plain("File", msg::SAVE_AS_PDFA, crate::edit::pdfa::open).edit_pinned("save-as-pdfa", &crate::toolbox::PDFA).keywords_(msg::KW_PDFA).sub_only(msg::EXPORT),
        plain("File", msg::SAVE_AS_PDF, crate::print::save_as_pdf).for_doc(DocKind::Pdf).doc().needs(Needs::Printing).id_("save-as-pdf").sub_only(msg::EXPORT),
        item("File", msg::PROPERTIES, per("mod+i", "alt+enter", "alt+enter"), |s, tx| crate::edit::document::pick(s, "properties", tx)).tool("properties", &ic::INFO).for_doc(DocKind::Pdf),
        separator("File").needs(Needs::Printing),
        item("File", msg::PRINT, same("mod+p"), crate::print::open).tool("print", &crate::tools::PRINTER).for_doc(DocKind::Printable).needs(Needs::Printing),
        plain("File", msg::PRINT_ALL_TABS, crate::print::open_all).pinned_always("print-all-tabs", &crate::toolbox::PRINT_TABS).keywords_(msg::KW_PRINT_ALL_TABS).when(crate::print::has_printable_tabs).needs(Needs::Printing),
        separator("File").popup_only_(),
        // Titled "About <the app>" (`about::title`); its words here give it the id `about`.
        plain("File", msg::ABOUT_BACK, crate::about::open).about_(),
        plain("File", msg::WHATS_NEW, crate::whats_new::open).app_menu_().id_("whats-new"),
        plain("File", msg::CHECK_FOR_UPDATES, crate::updater::view::menu_action).app_menu_().needs(Needs::Updates),
        item("File", msg::SETTINGS_MENU, same("mod+comma"), crate::settings::open).app_menu_().always_(),
        // Settings ▸ Keyboard shortcuts. Off macOS Ctrl+?, as GNOME's apps; none on macOS, where ⇧⌘?
        // is the system's.
        item("File", msg::SHORTCUTS_TITLE, per("", "ctrl+shift+slash", "ctrl+shift+slash"), crate::settings::open_shortcuts).app_menu_().always_(),
        separator("File").app_menu_(),
        // macOS: the app menu's own ⌘Q; Windows: Alt+F4, the window's.
        item("File", if cfg!(target_os = "windows") { msg::EXIT } else { msg::QUIT }, per("", "", "ctrl+q"), |_, tx| tx.request_quit()).popup_only_().always_().system_(per("cmd+q", "alt+f4", "")).needs(Needs::Quit),
        item("Edit", msg::UNDO, same("mod+z"), undo).popup_only_().for_doc(DocKind::Editable).when(crate::edit::can_undo),
        // Off macOS both redo chords word-processors give it work (Ctrl+Y as Word's and
        // Notepad's, Ctrl+Shift+Z as most editors'); macOS keeps ⇧⌘Z alone.
        item("Edit", msg::REDO, per("mod+shift+z", "ctrl+y, ctrl+shift+z", "ctrl+y, ctrl+shift+z"), redo).popup_only_().for_doc(DocKind::Editable).when(crate::edit::can_redo),
        separator("Edit").popup_only_(),
        item("Edit", msg::COPY, same("mod+c"), |s, _| s.copy()).popup_only_().when(copies_pages),
        item("Edit", msg::COPY_AS_MARKDOWN, per("mod+alt+c", "ctrl+shift+c", "ctrl+shift+c"), copy_markdown).after_("copy:").when(|s| copies_pages(s) || crate::reading::copy::selected(s).is_some()).doc(),
        item("Edit", msg::TAKE_SNAPSHOT, per("ctrl+cmd+4", "ctrl+shift+a", "ctrl+shift+a"), |s, _| crate::snapshot::open(s)).after_("copy:").id_("take-snapshot").tool("snapshot", &crate::tools::SNAPSHOT).when(has_document).doc(),
        // A text box copied here (edit/text_box.rs), else an image on the page in view
        // (edit/picture.rs). ⌘V reads the clipboard on purpose, so an image kept here pastes even
        // when the system's clipboard reads back nothing; the browser serves ⌘V with its own paste
        // event instead (Rune's root paste: no permission prompt). A focused field takes ⌘V first
        // either way.
        #[cfg(not(target_arch = "wasm32"))]
        item("Edit", msg::PASTE, same("mod+v"), crate::edit::text_box::paste_command).popup_only_().for_doc(DocKind::Editable).when(crate::edit::picture::pastes),
        #[cfg(target_arch = "wasm32")]
        plain("Edit", msg::PASTE, crate::edit::text_box::paste_command).popup_only_().system_(same("mod+v")).for_doc(DocKind::Editable).when(crate::edit::picture::pastes),
        item("Edit", msg::SELECT_ALL, same("mod+a"), select_all).popup_only_().when(has_document),
        plain("Edit", msg::SELECT_ODD_PAGES, |s, _| crate::edit::split_merge::select_parity(s, true)).after_("selectAll:").id_("select-odd-pages").edit_doc(),
        plain("Edit", msg::SELECT_EVEN_PAGES, |s, _| crate::edit::split_merge::select_parity(s, false)).after_("selectAll:").id_("select-even-pages").edit_doc(),
        separator("Edit").after_standard(),
        item("Edit", msg::FIND_MENU, same("mod+f"), open_search).after_standard().doc().id_("find").sub_only(msg::FIND),
        // Off macOS Ctrl+H is Reading mode's (below); Ctrl+Shift+F, free, instead.
        item("Edit", msg::REPLACE_MENU, per("cmd+alt+f", "ctrl+shift+f", "ctrl+shift+f"), crate::edit::replace::toggle).after_standard().edit_doc().id_("replace").sub_only(msg::FIND),
        item("Edit", msg::FIND_NEXT, per("mod+g", "f3", "ctrl+g"), |s, _| s.next_hit(true)).after_standard().doc().id_("find-next").sub_only(msg::FIND),
        item("Edit", msg::FIND_PREVIOUS, per("mod+shift+g", "shift+f3", "ctrl+shift+g"), |s, _| s.next_hit(false)).after_standard().doc().id_("find-previous").sub_only(msg::FIND),
        // Edit ▸ Mark up: every markup tool a command, with a shortcut (off macOS no Ctrl+Alt, see
        // keymap.rs; Linux keeps Ctrl+Shift+U for typing a character by its code).
        item("Edit", msg::MARKUP_HIGHLIGHT, per("ctrl+cmd+h", "ctrl+shift+h", "ctrl+shift+h"), |s, _| crate::edit::markup::command(s, crate::edit::markup::Tool::Highlight)).after_standard().edit_tool("highlight", &crate::edit::markup::HIGHLIGHT).sub_(msg::MARK_UP, msg::MARKUP_HIGHLIGHT),
        item("Edit", msg::MARKUP_UNDERLINE, per("ctrl+cmd+u", "ctrl+shift+u", "ctrl+shift+l"), |s, _| crate::edit::markup::command(s, crate::edit::markup::Tool::Underline)).after_standard().edit_tool("underline", &crate::edit::markup::UNDERLINE).sub_(msg::MARK_UP, msg::MARKUP_UNDERLINE),
        item("Edit", msg::MARKUP_STRIKE_THROUGH, per("ctrl+cmd+s", "ctrl+shift+x", "ctrl+shift+x"), |s, _| crate::edit::markup::command(s, crate::edit::markup::Tool::StrikeOut)).after_standard().edit_tool("strike-through", &crate::edit::markup::STRIKE).sub_(msg::MARK_UP, msg::MARKUP_STRIKE_THROUGH),
        item("Edit", msg::MARKUP_NOTE, per("ctrl+cmd+n", "ctrl+shift+m", "ctrl+shift+m"), |s, _| crate::edit::markup::command(s, crate::edit::markup::Tool::Note)).after_standard().edit_tool("note", &ic::COMMENT).sub_(msg::MARK_UP, msg::ADD_NOTE),
        item("Edit", msg::DRAW, per("ctrl+cmd+d", "ctrl+shift+d", "ctrl+shift+d"), |s, _| crate::edit::markup::command(s, crate::edit::markup::Tool::Ink)).after_standard().edit_tool("draw", &ic::PENCIL_LINE).sub_(msg::MARK_UP, msg::DRAW),
        item("Edit", msg::TEXT_BOX, per("ctrl+cmd+t", "ctrl+shift+t", "ctrl+shift+t"), |s, _| crate::edit::markup::command(s, crate::edit::markup::Tool::TextBox)).after_standard().edit_tool("text-box", &ic::OUTLINE_TEXT).sub_(msg::MARK_UP, msg::ADD_TEXT_BOX),
        item("Edit", msg::MARKUP_FORMAT_PAINTER, per("ctrl+cmd+y", "ctrl+shift+y", "ctrl+shift+y"), |s, _| crate::edit::markup::command(s, crate::edit::markup::Tool::FormatPainter)).after_standard().edit_tool("format-painter", &crate::edit::markup::FORMAT_PAINTER).sub_(msg::MARK_UP, msg::MARKUP_FORMAT_PAINTER).keywords_(msg::KW_FORMAT_PAINTER),
        item("Edit", msg::MARKUP_REDACT, per("shift+cmd+r", "ctrl+shift+r", "ctrl+shift+r"), |s, _| crate::edit::markup::command(s, crate::edit::markup::Tool::Redact)).after_standard().edit_tool("redact", &crate::edit::markup::REDACT).sub_(msg::MARK_UP, msg::MARKUP_REDACT),
        item("Edit", msg::EDIT_PAGE, edit_page_keys(cfg!(target_arch = "wasm32")), |s, _| crate::edit::markup::command(s, crate::edit::markup::Tool::Text)).after_standard().edit_tool("edit-text", &crate::edit::text_edit::ICON).sub_(msg::MARK_UP, msg::EDIT_PAGE_LONG),
        item("Edit", msg::MEASURE_TOOL, per("ctrl+cmd+m", "shift+alt+m", "shift+alt+m"), |s, _| crate::edit::measure::open(s)).after_standard().id_("measure").edit_tool("measure", &crate::edit::measure::ICON).sub_(msg::MARK_UP, msg::MEASURE_TOOL).keywords_(msg::MEASURE_KEYWORDS).doc(),
        plain("Edit", msg::ADD_IMAGE, crate::edit::picture::add_dialog).after_standard().edit_tool("image", &ic::PHOTO),
        // Native only: these need the local MCP connection and the system URL handler.
        #[cfg(all(feature = "agents", not(feature = "mas")))]
        plain("", msg::AGENTS_ASK_PDF, crate::agents::handoff::document).listed().id_("ask-opencode").when(crate::agents::handoff::available).needs(Needs::Agents),
        #[cfg(all(feature = "agents", not(feature = "mas")))]
        plain("", msg::AGENTS_ASK_SELECTION, crate::agents::handoff::selection).listed().id_("ask-opencode-selection").when(crate::agents::handoff::selected).needs(Needs::Agents),
        item("Edit", msg::AGENTS_STOP_MENU, same("mod+period"), |s, _| crate::agents::stop(s)).after_standard().when(crate::agents::working).needs(Needs::Agents),
        plain("Edit", msg::AGENTS_RESUME_MENU, |s, _| crate::agents::resume(s)).after_standard().when(crate::agents::stopped_now).needs(Needs::Agents),
        // Reading mode (Page | Text): the same id, reading-mode, on every platform. Off macOS
        // Ctrl+H, as on Android's hardware keyboards (Ctrl+Alt is AltGr).
        item("View", msg::READING_MODE, per("mod+alt+r", "ctrl+h", "ctrl+h"), |s, _| crate::nav::jump(s, crate::reading::toggle)).when(|s| has_document(s) && !has_reflowable_document(s)).doc(),
        item("View", msg::MOBILE_TEXT_OPTIONS, Keys::NONE, crate::book_style::toggle_and_focus).id_("text-options").when(has_reflowable_document).doc(),
        item("View", msg::USE_DARK_PAGES, per("mod+shift+d", "shift+alt+d", "shift+alt+d"), |s, tx| {
            tx.instant();
            s.set_dark_pages(s.active, !s.dark_pages());
        }).id_("dark-pages").when(page_appearance_available).doc(),
        // Per-tab page appearance: one radio group with exactly one checkmark; picking a preset
        // always pins it, Use default unpins. Change page colours… opens Settings and changes no
        // preset. Keep image colours is global and lives in Settings (and the palette).
        plain("View", msg::PAGE_APPEARANCE_USE_DEFAULT, |s, tx| {
            tx.instant();
            s.set_page_preset(s.active, None);
        }).sub_only(msg::PAGE_APPEARANCE).id_("page-appearance-default").when(page_appearance_available).doc(),
        separator("View").sub_only(msg::PAGE_APPEARANCE),
        plain("View", msg::PAGE_APPEARANCE_ORIGINAL, |s, tx| {
            tx.instant();
            s.set_page_preset(s.active, Some(PagePreset::Original));
        }).sub_only(msg::PAGE_APPEARANCE).id_("page-appearance-original").when(page_appearance_available).doc(),
        plain("View", msg::PAGE_APPEARANCE_SEPIA, |s, tx| {
            tx.instant();
            s.set_page_preset(s.active, Some(PagePreset::Sepia));
        }).sub_only(msg::PAGE_APPEARANCE).id_("page-appearance-sepia").when(page_appearance_available).doc(),
        plain("View", msg::PAGE_APPEARANCE_SAGE, |s, tx| {
            tx.instant();
            s.set_page_preset(s.active, Some(PagePreset::Sage));
        }).sub_only(msg::PAGE_APPEARANCE).id_("page-appearance-sage").when(page_appearance_available).doc(),
        plain("View", msg::PAGE_APPEARANCE_DARK, |s, tx| {
            tx.instant();
            s.set_page_preset(s.active, Some(PagePreset::Dark));
        }).sub_only(msg::PAGE_APPEARANCE).id_("page-appearance-dark").when(page_appearance_available).doc(),
        plain("View", msg::PAGE_APPEARANCE_CUSTOM, |s, tx| {
            tx.instant();
            s.set_page_preset(s.active, Some(PagePreset::Custom));
        }).sub_only(msg::PAGE_APPEARANCE).id_("page-appearance-custom").when(page_appearance_available).doc(),
        separator("View").sub_only(msg::PAGE_APPEARANCE),
        plain("View", msg::PAGE_APPEARANCE_CHANGE_COLOURS, crate::settings::open_page_colours).sub_only(msg::PAGE_APPEARANCE).id_("page-appearance-change-colours").when(page_appearance_available),
        // Global, so in the palette and Settings only (not the per-tab submenu).
        plain("", msg::KEEP_IMAGE_COLOURS, |s, tx| {
            tx.instant();
            s.set_keep_image_colours(!s.page_prefs.keep_images);
        }).listed().id_("keep-image-colours"),
        // ⌘+ and ⌘− are these while reading (`App::zoom_step`).
        plain("View", msg::READING_BIGGER, |s, _| crate::reading::bigger(s)).when(crate::reading::active).layer_(Reading).id_("bigger-text").sub_only(msg::MOBILE_TEXT_SIZE),
        plain("View", msg::READING_SMALLER, |s, _| crate::reading::smaller(s)).when(crate::reading::active).layer_(Reading).id_("smaller-text").sub_only(msg::MOBILE_TEXT_SIZE),
        // Full screen, one page at a time, with the document's transitions (src/present.rs).
        item("View", msg::PRESENT, per("mod+alt+p", "f5", "f5"), crate::present::enter).when(presentable).doc(),
        separator("View"),
        // ⌘= too, as in browsers: on a US layout the + key types = without Shift. "mod+plus" is
        // that key with Shift, a + key of its own (German) and the keypad's.
        item("View", msg::ZOOM_IN, same("mod+plus, mod+equal"), |s, _| s.zoom_step(true)).doc(),
        item("View", msg::ZOOM_OUT, same("mod+minus"), |s, _| s.zoom_step(false)).doc(),
        item("View", msg::FIT_WIDTH, per("mod+0", "ctrl+2", "ctrl+0"), |s, _| s.fit(Fit::Width)).doc(),
        item("View", msg::FIT_PAGE, per("mod+alt+0", "ctrl+0", "ctrl+alt+0"), |s, _| s.fit(Fit::Page)).doc(),
        separator("View"),
        item("View", msg::AUTOMATIC_LAYOUT, per("ctrl+cmd+0", "ctrl+5", "ctrl+shift+0"), |s, _| crate::arrange::set_auto(s)).doc().id_("automatic-layout").sub_only(msg::MENU_LAYOUT),
        item("View", msg::SINGLE_PAGE, per("ctrl+cmd+1", "ctrl+6", "ctrl+shift+1"), |s, _| crate::arrange::set(s, 1)).tool("single-page", &crate::arrange::SINGLE).sub_only(msg::MENU_LAYOUT),
        item("View", msg::TWO_PAGES, per("ctrl+cmd+2", "ctrl+7", "ctrl+shift+2"), |s, _| crate::arrange::set(s, 2)).tool("two-pages", &crate::arrange::TWO).sub_only(msg::MENU_LAYOUT),
        // pinned so toggle_grid sees Reading mode before leaving it and shows an underlying grid
        // instead of toggling it closed.
        item("View", msg::PAGE_GRID, per("ctrl+cmd+3", "ctrl+8", "ctrl+shift+3"), |s, _| crate::arrange::toggle_grid(s)).pinned("page-grid", &crate::arrange::GRID).sub_only(msg::MENU_LAYOUT),
        separator("View").sub_only(msg::MENU_LAYOUT),
        plain("View", msg::COVER_PAGE_ALONE, |s, _| crate::arrange::toggle_cover(s)).tool("cover-page", &crate::arrange::COVER).sub_only(msg::MENU_LAYOUT),
        plain("View", msg::RIGHT_TO_LEFT, |s, _| crate::arrange::toggle_r2l(s)).tool("right-to-left", &crate::arrange::R2L).sub_only(msg::MENU_LAYOUT),
        item("View", msg::GO_TO_PAGE, per("mod+alt+g", "ctrl+shift+n", "ctrl+l"), open_goto).doc().id_("go-to-page").sub_only(msg::MENU_GO),
        item("View", msg::BACK, per("mod+bracketleft", "alt+left", "alt+left"), |s, _| crate::nav::back(s)).tool("back", &ic::ARROW_LEFT).when(crate::nav::can_back).sub_only(msg::MENU_GO),
        item("View", msg::FORWARD, per("mod+bracketright", "alt+right", "alt+right"), |s, _| crate::nav::forward(s)).tool("forward", &ic::ARROW_RIGHT).when(crate::nav::can_forward).sub_only(msg::MENU_GO),
        separator("View"),
        item("View", msg::TOGGLE_SIDEBAR, per("mod+alt+1", "f4", "f9"), |s, _| crate::edit::toggle_sidebar(s)).doc().id_("toggle-sidebar").sub_only(msg::SIDEBAR),
        separator("View").sub_only(msg::SIDEBAR),
        item("View", msg::PAGES, per("mod+alt+2", "", "ctrl+alt+2"), |s, _| crate::edit::show_panel(s, crate::edit::Panel::Pages)).doc().id_("pages").sub_only(msg::SIDEBAR),
        item("View", msg::OUTLINE, per("mod+alt+3", "f12", "ctrl+alt+3"), |s, _| crate::edit::show_panel(s, crate::edit::Panel::Outline)).doc().id_("outline").sub_only(msg::SIDEBAR),
        item("View", msg::SEARCH_RESULTS, per("mod+alt+8", "ctrl+shift+7", "ctrl+alt+8"), crate::search_sidebar::open).doc().id_("search-sidebar").sub_only(msg::SIDEBAR),
        // Only for a document with layers, as Next change only while comparing.
        item("View", msg::LAYERS, per("mod+alt+5", "ctrl+shift+6", "ctrl+alt+5"), |s, _| crate::layers::show(s)).when(crate::layers::available).doc().id_("layers").sub_only(msg::SIDEBAR),
        item("View", msg::TOOL_PALETTE_TITLE, per("mod+alt+6", "ctrl+shift+8", "ctrl+alt+6"), |s, _| crate::edit::tool_palette::toggle(s)).id_("tool-palette").edit_tool("tool-palette", &crate::edit::tool_palette::ICON).keywords_(msg::TOOL_PALETTE_KEYWORDS).doc().sub_only(msg::SIDEBAR),
        #[cfg(feature = "fs")]
        plain("View", msg::SIGNATURES_TITLE, |s, _| crate::signatures::open(s)).when(has_signatures_document).doc().id_("signatures").sub_only(msg::SIDEBAR),
        #[cfg(not(feature = "fs"))]
        plain("View", msg::WEB_SIGN_VERIFY, |s, _| crate::signatures::open(s)).when(has_signatures_document).doc().id_("signatures").sub_only(msg::SIDEBAR),
        item("View", msg::NOTES, per("mod+alt+4", "ctrl+shift+4", "ctrl+alt+4"), |s, _| crate::edit::notes::toggle(s)).edit_doc().id_("notes").sub_only(msg::SIDEBAR),
        item("View", msg::MARKUPS_TITLE, per("mod+alt+7", "ctrl+shift+9", "ctrl+alt+7"), |s, _| crate::edit::markups_list::toggle(s)).id_("markups").edit_tool("markups", &crate::toolbox::MARKUPS).keywords_(msg::MARKUPS_KEYWORDS).doc().sub_only(msg::SIDEBAR),
        item("View", msg::SHOW_NOTES, per("shift+mod+alt+4", "ctrl+shift+5", "ctrl+alt+shift+4"), |s, _| crate::edit::notes::toggle_markers(s)).edit_doc().id_("show-notes").sub_only(msg::NOTES),
        item("View", msg::NEXT_NOTE, per("mod+alt+k", "ctrl+alt+pagedown", "ctrl+alt+pagedown"), |s, _| crate::edit::notes::step(s, true)).edit_doc().id_("next-note").sub_only(msg::NOTES),
        item("View", msg::PREVIOUS_NOTE, per("shift+mod+alt+k", "ctrl+alt+pageup", "ctrl+alt+pageup"), |s, _| crate::edit::notes::step(s, false)).edit_doc().id_("previous-note").sub_only(msg::NOTES),
        separator("View"),
        // Tab strip position and tab groups. The titles of the toggles follow the window's state
        // (`title_for`), so the menu and the palette always say what picking one does now.
        dynamic_item("View", Title::Vertical, same("mod+shift+v"), crate::groups::toggle_vertical).id_("toggle-vertical-tabs").sub_only(msg::TABS),
        dynamic("View", Title::TabRail, |s, _| crate::groups::toggle_pin(s)).id_("toggle-tab-rail").sub_only(msg::TABS).when(|s| s.tab_layout.vertical),
        plain("View", msg::NEW_TAB_GROUP, |s, _| {
            if let Some(id) = s.tab().map(|t| t.id) {
                crate::groups::new_group(s, id);
            }
        })
        .id_("new-tab-group")
        .sub_only(msg::TABS)
        .when(|s| s.tab().is_some()),
        dynamic("View", Title::TabGroup, |s, _| {
            if let Some(group) = current_group(s) {
                crate::groups::toggle_group(s, group);
            }
        })
        .id_("toggle-tab-group")
        .sub_only(msg::TABS)
        .when(|s| current_group(s).is_some()),
        plain("View", msg::REMOVE_FROM_GROUP, |s, _| {
            if let Some(id) = s.tab().map(|t| t.id) {
                crate::groups::set_group(s, id, None);
            }
        })
        .id_("remove-from-group")
        .sub_only(msg::TABS)
        .when(|s| s.tab().is_some_and(|t| t.group.is_some())),
        item("View", msg::TOGGLE_SPLIT_VIEW, per("mod+alt+n", "shift+alt+n", "shift+alt+n"), |s, _| crate::split::toggle(s)).tool("split-view", &ic::SPLIT).sub_(msg::SPLIT_VIEW, msg::SPLIT_VIEW),
        plain("View", msg::SYNC_SCROLLING, |s, _| crate::split::toggle_sync(s)).sub_(msg::SPLIT_VIEW, msg::SYNC_SCROLLING).when(crate::split::two),
        plain("View", msg::MATCH_PAGES, |s, _| crate::split::match_pages(s)).sub_(msg::SPLIT_VIEW, msg::MATCH_PAGES).when(crate::split::two),
        plain("View", msg::SWAP_SIDES, |s, _| crate::split::swap_sides(s)).sub_(msg::SPLIT_VIEW, msg::SWAP_SIDES).when(|s| crate::split::two(s) && !s.split.as_ref().is_some_and(|sp| sp.choosing())),
        // The menu bar can't retitle an item: both, the one for the other arrangement enabled.
        plain("View", msg::STACK_TOP_AND_BOTTOM, |s, _| crate::split::toggle_stacked(s)).sub_(msg::SPLIT_VIEW, msg::STACK_TOP_AND_BOTTOM).when(|s| crate::split::two(s) && !s.split.as_ref().is_some_and(|sp| sp.stacked)),
        plain("View", msg::SIDE_BY_SIDE, |s, _| crate::split::toggle_stacked(s)).sub_(msg::SPLIT_VIEW, msg::SIDE_BY_SIDE).when(|s| crate::split::two(s) && s.split.as_ref().is_some_and(|sp| sp.stacked)),
        plain("View", msg::SEPARATE_VIEWS, |s, _| crate::split::separate(s)).sub_(msg::SPLIT_VIEW, msg::SEPARATE_VIEWS).when(crate::split::shown),
        plain("View", msg::CLOSE_PANE, |s, _| {
            crate::split::close_focused(s);
        })
        .sub_(msg::SPLIT_VIEW, msg::CLOSE_PANE)
        .when(crate::split::two),
        plain("View", msg::COMPARE_WITH, |s, _| crate::split::compare_with(s)).sub_(msg::COMPARE, msg::COMPARE_WITH).id_("split-view-compare-with").when(has_document),
        plain("View", msg::OVERLAY_COMMAND, crate::overlay::open_picker).sub_(msg::COMPARE, msg::OVERLAY_COMMAND).id_("overlay-with").edit_tool("overlay-with", &crate::toolbox::OVERLAY).keywords_(msg::OVERLAY_KEYWORDS).doc(),
        item("View", msg::NEXT_CHANGE, per("mod+alt+down", "f7", "f7"), |s, _| crate::compare::next(s)).when(crate::compare::active).doc().id_("next-change").sub_only(msg::COMPARE),
        item("View", msg::PREVIOUS_CHANGE, per("mod+alt+up", "shift+f7", "shift+f7"), |s, _| crate::compare::previous(s)).when(crate::compare::active).doc().id_("previous-change").sub_only(msg::COMPARE),
        plain("View", msg::STOP_COMPARING, |s, _| crate::compare::stop(s)).when(crate::compare::active).doc().id_("stop-comparing").sub_only(msg::COMPARE),
        separator("View"),
        plain("View", msg::CUSTOMIZE_TOOLBAR, |s, _| crate::tools::customize(s)).when(has_document),
        item("View", msg::ALL_COMMANDS, same("mod+shift+p, mod+k"), crate::palette::open).always_(),
        item("Pages", msg::ROTATE_LEFT, per("mod+l", "ctrl+left", "ctrl+left"), |s, _| crate::edit::rotate(s, -90)).edit_tool("rotate-left", &crate::tools::ROTATE_LEFT),
        item("Pages", msg::ROTATE_RIGHT, per("mod+r", "ctrl+right", "ctrl+right"), |s, _| crate::edit::rotate(s, 90)).edit_tool("rotate-right", &ic::OUTLINE_ROTATE_CLOCKWISE),
        separator("Pages"),
        // The page commands (edit/page_commands.rs, which builds the pages' menus by these ids): on
        // the selection, the pages-selected layer (Rotate's keys stay the document's, since it
        // turns the page in view with nothing selected); into a gap or on the document, the
        // document's (an insert with no gap pointed at goes where `page_commands::insert_gap` says).
        plain("Pages", msg::INSERT_BLANK_PAGE, |s, _| crate::edit::insert_blank(s)).edit_doc().id_("insert-blank-page").sub_only(msg::MENU_INSERT),
        // ⇧⌘I, Ctrl+Shift+I off macOS: the chord PDF editors commonly give it.
        item("Pages", msg::INSERT_FROM_FILE, same("mod+shift+i"), crate::edit::insert_dialog).edit_tool("insert", &crate::tools::INSERT).sub_only(msg::MENU_INSERT),
        plain("Pages", msg::SCAN_INSERT, crate::scan::insert).edit_tool("scan", &crate::scan::SCANNER).needs(Needs::Scanner).sub_only(msg::MENU_INSERT),
        plain("Pages", msg::REPLACE_PAGES_COMMAND, crate::edit::replace_pages::open).id_("replace-pages").edit_tool("replace-pages", &crate::toolbox::REPLACE_PAGES).keywords_(msg::REPLACE_PAGES_KEYWORDS).doc(),
        plain("Pages", msg::DUPLICATE_PAGES, |s, _| crate::edit::duplicate(s)).layer_(PagesSelected).for_doc(DocKind::Editable),
        plain("Pages", msg::REVERSE_PAGES, |s, _| crate::edit::split_merge::reverse_pages(s)).edit_pinned("reverse-pages", &crate::tools::REVERSE).when(|s| s.tab().is_some_and(|t| t.view.layout.len() >= 2)).doc(),
        plain("Pages", msg::EXTRACT_PAGES, crate::edit::extract_dialog).edit_tool("extract", &crate::tools::EXTRACT).layer_(PagesSelected),
        plain("Pages", msg::SPLIT_PDF, crate::edit::split_merge::open_split).id_("split").edit_tool("split", &crate::tools::SPLIT_PAGES).when(|s| s.tab().is_some_and(|t| t.view.layout.len() >= 2)).doc(),
        separator("Pages"),
        plain("Pages", msg::CROP, crate::edit::crop::open).edit_tool("crop", &crate::edit::crop::ICON),
        plain("Pages", msg::PAGE_SIZE, crate::edit::crop::open_size).edit_pinned("page-size", &crate::toolbox::PAGE_SIZE),
        plain("Pages", msg::ADD_MARGINS_CMD, crate::edit::crop::open_margins).edit_pinned("add-margins", &crate::toolbox::ADD_MARGINS).keywords_(msg::KW_MARGINS).sub_only(msg::MENU_MARGINS),
        plain("Pages", msg::CROP_TRIM_MARGINS, |s, _| crate::edit::crop::trim_margins_direct(s)).edit_pinned("trim-margins", &crate::toolbox::TRIM_MARGINS).sub_only(msg::MENU_MARGINS),
        plain("Pages", msg::ARRANGE_ON_SHEETS, |s, tx| crate::edit::impose::open(s, crate::edit::impose::Mode::NUp, tx)).edit_pinned("arrange-on-sheets", &crate::toolbox::SHEETS).keywords_(msg::KW_ARRANGE),
        plain("Pages", msg::MAKE_BOOKLET_CMD, |s, tx| crate::edit::impose::open(s, crate::edit::impose::Mode::Booklet, tx)).edit_pinned("make-booklet", &crate::toolbox::BOOKLET).keywords_(msg::KW_ARRANGE),
        separator("Pages"),
        plain("Pages", msg::HEADER_FOOTER, |s, tx| crate::edit::document::pick(s, "header-footer", tx)).edit_tool("header-footer", &crate::tools::HEADER_FOOTER).keywords_(msg::KW_HEADER_FOOTER).doc(),
        plain("Pages", msg::NUMBER_PAGES, |s, tx| crate::edit::document::pick(s, "number", tx)).edit_tool("number", &crate::tools::NUMBER),
        // Destructive items last, after a separator (DESIGN.md). ⌫ while pages are selected, in
        // the sidebar or the grid.
        separator("Pages"),
        item("Pages", msg::DELETE_PAGES, same("backspace, delete"), crate::edit::pages::delete_selected).layer_(PagesSelected).for_doc(DocKind::Editable).when(crate::edit::page_commands::deletable),
        item("Bookmarks", msg::ADD_BOOKMARK, same("mod+d"), |s, _| bookmarks::add(s)).edit_tool("bookmark", &ic::PLUS),
        // Return, ⌫, Tab and ⇧Tab while the outline has the keyboard.
        item("Bookmarks", msg::RENAME_BOOKMARK, same("enter"), |s, _| {
            if let Some(i) = bookmarks::listed_target(s) {
                bookmarks::rename(s, i);
            }
        })
        .for_doc(DocKind::Editable)
        .when(bookmarks::has_bookmark)
        .layer_(Outline),
        plain("Bookmarks", msg::SET_BOOKMARK_TO_CURRENT_VIEW, |s, _| bookmarks::retarget(s)).when(bookmarks::has_bookmark).edit_doc(),
        separator("Bookmarks"),
        item("Bookmarks", msg::INDENT_BOOKMARK, same("tab"), |s, _| bookmarks::indent(s)).for_doc(DocKind::Editable).when(bookmarks::has_bookmark).layer_(Outline),
        item("Bookmarks", msg::OUTDENT_BOOKMARK, same("shift+tab"), |s, _| bookmarks::outdent(s)).for_doc(DocKind::Editable).when(bookmarks::has_bookmark).layer_(Outline),
        separator("Bookmarks"),
        plain("Bookmarks", msg::EXPAND_ALL, |s, _| crate::outline::set_all(s, true)).when(crate::outline::has_folds).doc(),
        plain("Bookmarks", msg::COLLAPSE_ALL, |s, _| crate::outline::set_all(s, false)).when(crate::outline::has_folds).doc(),
        item("Bookmarks", msg::FILTER_OUTLINE, same("mod+f"), crate::outline::filter_open).when(has_document).layer_(Outline).instead(&["find"]),
        separator("Bookmarks"),
        plain("Bookmarks", msg::GENERATE_OUTLINE, |s, _| bookmarks::generate(s)).edit_tool("outline-generate", &ic::OUTLINE_LIST_CHANGELOG),
        plain("Bookmarks", msg::GENERATE_OUTLINE_FROM_CONTENTS, |s, _| bookmarks::generate_from(s, reader_core::outline::GenerateFrom::Toc)).edit_doc(),
        plain("Bookmarks", msg::GENERATE_OUTLINE_FROM_HEADINGS, |s, _| bookmarks::generate_from(s, reader_core::outline::GenerateFrom::Headings)).edit_doc(),
        plain("Bookmarks", msg::USE_GENERATED_OUTLINE, |s, _| bookmarks::accept(s)).when(|s| bookmarks::preview(s).is_some()).edit_doc(),
        plain("Bookmarks", msg::DISCARD_GENERATED_OUTLINE, |s, _| bookmarks::dismiss(s)).when(|s| bookmarks::preview(s).is_some()).edit_doc(),
        separator("Bookmarks"),
        item("Bookmarks", msg::DELETE_BOOKMARK, same("backspace, delete"), |s, _| bookmarks::delete(s)).for_doc(DocKind::Editable).when(bookmarks::has_bookmark).layer_(Outline),
        separator("Tools"),
        item("Tools", msg::SIGN, per("ctrl+cmd+k", "ctrl+shift+k", "ctrl+shift+k"), |s, _| crate::edit::sign::start(s)).edit_tool("sign", &crate::edit::sign::SIGN),
        #[cfg(feature = "fs")]
        plain("Tools", msg::CERT_COMMAND, |s, _| crate::edit::sign::certificate::open(s)).edit_doc(),
        #[cfg(not(feature = "fs"))]
        plain("Tools", msg::CERT_COMMAND, |s, _| crate::signatures::sign(s)).edit_doc(),
        item("Tools", msg::STAMPS, per("ctrl+cmd+j", "ctrl+shift+j", "ctrl+shift+j"), |s, _| crate::edit::stamping::start(s)).edit_tool("stamps", &crate::edit::stamping::ICON),
        plain("Tools", msg::FIND_FORM_FIELDS, crate::edit::find_fields::open).edit_tool("find-form-fields", &crate::toolbox::FORM_FIELDS).keywords_(msg::KW_FORM_FIELDS),
        plain("Tools", msg::STAMP, |s, tx| crate::edit::document::pick(s, "stamp", tx)).edit_tool("stamp", &crate::tools::STAMP),
        plain("Tools", msg::REMOVE_WATERMARKS, crate::edit::watermarks::open).edit_pinned("remove-watermarks", &crate::toolbox::NO_WATERMARK).keywords_(msg::KW_WATERMARKS),
        separator("Tools"),
        plain("Tools", msg::REDUCE_FILE_SIZE, |s, tx| crate::edit::document::pick(s, "reduce", tx)).edit_tool("reduce", &crate::tools::REDUCE).keywords_(msg::KW_SIZE).sub_only(msg::TOOLS_PROTECT),
        plain("Tools", msg::SHOW_SIZE_BREAKDOWN, |s, tx| crate::edit::document::open_reduce(s, 0, false, tx)).edit_pinned("show-size-breakdown", &crate::toolbox::SIZE_BREAKDOWN).keywords_(msg::KW_SIZE).sub_only(msg::TOOLS_PROTECT),
        plain("Tools", msg::SAVE_FAST_WEB_VIEW_COPY, |s, tx| crate::edit::document::open_reduce(s, 0, true, tx)).edit_pinned("save-fast-web-view-copy", &crate::toolbox::FAST_WEB).keywords_(msg::KW_FAST_WEB).sub_only(msg::TOOLS_PROTECT),
        plain("Tools", msg::CONVERT_TO_GREYSCALE, crate::edit::greyscale::open).edit_pinned("convert-to-greyscale", &crate::toolbox::GREYSCALE).keywords_(msg::KW_GREYSCALE).sub_only(msg::TOOLS_PROTECT),
        plain("Tools", msg::FLATTEN_FORMS_AND_MARKUP, crate::edit::flatten::open).id_("flatten-forms-and-markup").edit_tool("flatten", &crate::tools::FLATTEN).when(crate::edit::flatten::can_flatten).doc().sub_only(msg::TOOLS_PROTECT),
        separator("Tools").sub_only(msg::TOOLS_PROTECT),
        plain("Tools", msg::ENCRYPT, |s, tx| crate::edit::document::pick(s, "encrypt", tx)).edit_tool("encrypt", &ic::LOCK).sub_only(msg::TOOLS_PROTECT),
        plain("Tools", msg::RESTRICT_PERMISSIONS_CMD, crate::edit::document::open_encrypt_restrict).edit_pinned("restrict-permissions", &ic::CIRCLE_BAN_SIGN).sub_only(msg::TOOLS_PROTECT),
        plain("Tools", msg::REMOVE_METADATA_CMD, |s, tx| crate::edit::document::open_properties_tab(s, crate::edit::document::PropsTab::Info, true, tx)).edit_pinned("remove-metadata", &crate::toolbox::NO_METADATA).sub_only(msg::TOOLS_PROTECT),
        plain("Tools", msg::SHOW_SECURITY, |s, tx| crate::edit::document::open_properties_tab(s, crate::edit::document::PropsTab::Security, false, tx)).pinned("show-security", &ic::SHIELD).for_doc(DocKind::Pdf).sub_only(msg::TOOLS_INSPECT),
        plain("Tools", msg::SHOW_FONTS, |s, tx| crate::edit::document::open_properties_tab(s, crate::edit::document::PropsTab::Fonts, false, tx)).pinned("show-fonts", &crate::toolbox::FONTS).for_doc(DocKind::Pdf).sub_only(msg::TOOLS_INSPECT),
        plain("Tools", msg::SHOW_ATTACHMENTS, |s, tx| crate::edit::document::open_properties_tab(s, crate::edit::document::PropsTab::Attachments, false, tx)).pinned("show-attachments", &crate::tools::PAPERCLIP).for_doc(DocKind::Pdf).sub_only(msg::TOOLS_INSPECT),
        plain("Tools", msg::SHOW_PAGE_BOXES, |s, tx| crate::edit::document::open_properties_tab(s, crate::edit::document::PropsTab::Pages, false, tx)).pinned("show-page-boxes", &crate::toolbox::PAGE_BOXES).for_doc(DocKind::Pdf).sub_only(msg::TOOLS_INSPECT),
        plain("Tools", msg::SHOW_COLOUR_SPACES, |s, tx| crate::edit::document::open_properties_section(s, crate::edit::document::PropsTab::Pages, crate::edit::document::PropsSection::Colour, tx)).pinned("show-colour-spaces", &crate::toolbox::COLOUR_SPACES).for_doc(DocKind::Pdf).sub_only(msg::TOOLS_INSPECT),
        plain("Tools", msg::SHOW_ANNOTATION_COUNTS, |s, tx| crate::edit::document::open_properties_section(s, crate::edit::document::PropsTab::Pages, crate::edit::document::PropsSection::Annotations, tx)).pinned("show-annotation-counts", &crate::toolbox::ANNOTATION_COUNTS).for_doc(DocKind::Pdf).sub_only(msg::TOOLS_INSPECT),
        plain("Tools", msg::SHOW_HIDDEN_TEXT, |s, tx| crate::edit::document::open_properties_section(s, crate::edit::document::PropsTab::Pages, crate::edit::document::PropsSection::HiddenText, tx)).pinned("show-hidden-text", &ic::OUTLINE_EYE_SLASH).for_doc(DocKind::Pdf).sub_only(msg::TOOLS_INSPECT),
        plain("Tools", msg::CHECK_ACCESSIBILITY, |s, tx| crate::edit::accessibility::open(s, crate::edit::accessibility::Pane::Findings, tx)).id_("check-accessibility").edit_tool("check-accessibility", &crate::tools::ACCESSIBILITY).keywords_(msg::CHECK_ACCESSIBILITY_WORDS).doc(),
        plain("Tools", msg::REPAIR_ACCESSIBILITY, |s, tx| crate::edit::accessibility::open(s, crate::edit::accessibility::Pane::Repair, tx)).edit_pinned("repair-accessibility", &ic::CHECKLIST).keywords_(msg::REPAIR_ACCESSIBILITY_WORDS),
        separator("Tools"),
        plain("Tools", msg::ALL_TOOLS, crate::toolbox::toggle).pinned(crate::toolbox::ID, &crate::toolbox::TOOLBOX),
        separator("Window"),
        item("Window", msg::SHOW_NEXT_TAB, same("ctrl+tab"), |s, _| step_tab(s, true)).when(more_than_one),
        item("Window", msg::SHOW_PREVIOUS_TAB, same("ctrl+shift+tab"), |s, _| step_tab(s, false)).when(more_than_one),
        separator("Window").needs(Needs::MultiWindow),
        plain("Window", msg::MOVE_TAB_TO_NEW_WINDOW, crate::windows::move_active_to_new_window).id_("move-tab-to-new-window").when(more_than_one).needs(Needs::MultiWindow),
        // A submenu of the other open windows in the menus (`menu.rs`); from the palette or a key,
        // opens a picker menu under the titlebar's menu button.
        plain("Window", msg::MOVE_TAB_TO_WINDOW, crate::windows::open_move_picker).id_("move-tab-to-window").when(|s| !s.tabs.is_empty() && s.windows.count() > 1).needs(Needs::MultiWindow),
        plain("", msg::SWITCH_WINDOW, crate::windows::open_switch_picker).listed().id_("switch-window").when(|s| s.windows.count() > 1).needs(Needs::MultiWindow),
        // ---- In no menu: the keys that move around and work in a part of the window ----
        // A tab by its place: ⌘1–8 and ⌘9 for the last, as browsers; Alt on Windows, as
        // SumatraPDF, where Ctrl+0 and Ctrl+2 fit the page.
        key(Global, msg::SHOW_LAST_TAB, per("mod+9", "alt+9", "mod+9"), |s, _| show_tab(s, usize::MAX)),
        // The ≡ menu, as a menu bar's key opens it on Windows and Linux (a tap of Alt too:
        // keymap::after); macOS has the system's menu bar, which Ctrl+F2 reaches.
        key(Global, msg::MAIN_MENU, per("", "f10", "f10"), |s, tx| crate::chrome::open_menu(s, tx, true)).id_("menu").system_(per("ctrl+f2", "", "")),
        // The page view: arrows by a line, Page Up and Down and Space by a screen (Space pans
        // while held, so it pages when let go), Home and End to the ends; ⌘↑ and ⌘↓ on macOS
        // (Safari, Finder).
        key(Document, msg::SCROLL_UP, same("up"), |s, tx| line(s, tx, false)).when(on_pages),
        key(Document, msg::SCROLL_DOWN, same("down"), |s, tx| line(s, tx, true)).when(on_pages),
        key(Document, msg::SCROLL_LEFT, same("left"), |s, tx| across(s, tx, false)).when(on_pages),
        key(Document, msg::SCROLL_RIGHT, same("right"), |s, tx| across(s, tx, true)).when(on_pages),
        key(Document, msg::PREVIOUS_SCREEN, same("pageup, shift+space"), |s, tx| screen(s, tx, false)),
        key(Document, msg::NEXT_SCREEN, same("pagedown"), |s, tx| screen(s, tx, true)),
        key(Document, msg::NEXT_SCREEN_OR_PAN, same("space"), |s, tx| screen(s, tx, true)).on_release_().id_("next-screen-or-pan"),
        // Off macOS Ctrl+Home and Ctrl+End too (Evince); a page at a time with ⌥↑ and
        // ⌥↓ (Preview), Ctrl+Page Up and Down elsewhere (Evince).
        key(Document, msg::FIRST_PAGE, per("home, mod+up", "home, ctrl+home", "home, ctrl+home"), |s, _| end(s, false)),
        key(Document, msg::LAST_PAGE, per("end, mod+down", "end, ctrl+end", "end, ctrl+end"), |s, _| end(s, true)),
        key(Document, msg::PREVIOUS_PAGE, per("alt+up", "ctrl+pageup", "ctrl+pageup"), |s, _| by_page(s, false)),
        key(Document, msg::NEXT_PAGE, per("alt+down", "ctrl+pagedown", "ctrl+pagedown"), |s, _| by_page(s, true)),
        // The selection's page commands in no menu bar menu (the pages' menus have them).
        key(PagesSelected, msg::PAGES_INTERLEAVE, Keys::NONE, |s, _| crate::edit::interleave::interleave(s, crate::edit::interleave::Order::Interleave)).for_doc(DocKind::Editable).when(two_selected).listed().id_("interleave"),
        key(PagesSelected, msg::PAGES_INTERLEAVE_REVERSED, Keys::NONE, |s, _| crate::edit::interleave::interleave(s, crate::edit::interleave::Order::BacksReversed)).for_doc(DocKind::Editable).when(two_selected).listed().id_("interleave-reversed"),
        key(PagesSelected, msg::PAGES_DEINTERLEAVE, Keys::NONE, |s, _| crate::edit::interleave::interleave(s, crate::edit::interleave::Order::Deinterleave)).for_doc(DocKind::Editable).when(two_selected).listed().id_("deinterleave"),
        key(PagesSelected, msg::RESCAN_SELECTED_PAGES, Keys::NONE, crate::scan::rescan).for_doc(DocKind::Editable).listed().id_("rescan-pages").needs(Needs::Scanner),
        // The selection's menu from the keyboard, under its last line: the system's menu keys on
        // Windows and Linux (macOS has none for a window's content; the palette has it).
        key(TextSelection, msg::SELECTION_MENU, per("", "shift+f10, contextmenu", "shift+f10, contextmenu"), crate::chrome::selection_menu).when(crate::export::has_selection).listed().menu_key().id_("selection-menu"),
        // Reading mode's selection has its own (reading/copy.rs), under its last line.
        key(Reading, msg::SELECTION_MENU, per("", "shift+f10, contextmenu", "shift+f10, contextmenu"), |s, _| crate::reading::copy::menu_under_selection(s)).when(|s| crate::reading::copy::selected(s).is_some()).listed().menu_key().id_("reading-selection-menu"),
        // The page grid: arrows by a cell (mirrored right to left), Return opens the page.
        // Reading mode's image viewer: the document's pictures in reading order (← and → as they
        // lie, mirrored right to left; Space and Shift+Space onward and back), zoom, save, copy.
        key(ImageViewer, msg::IMAGE_LEFT, same("left"), |s, _| crate::reading::images::left(s)),
        key(ImageViewer, msg::IMAGE_RIGHT, same("right"), |s, _| crate::reading::images::right(s)),
        key(ImageViewer, msg::IMAGE_NEXT, same("space"), |s, _| crate::reading::images::step(s, 1)),
        key(ImageViewer, msg::IMAGE_PREVIOUS, same("shift+space"), |s, _| crate::reading::images::step(s, -1)),
        key(ImageViewer, msg::IMAGE_FIRST, same("home"), |s, _| crate::reading::images::first(s)),
        key(ImageViewer, msg::IMAGE_LAST, same("end"), |s, _| crate::reading::images::last(s)),
        key(ImageViewer, msg::ZOOM_IN, same("mod+plus, mod+equal, plus, equal"), crate::reading::images::zoom_in).id_("image-zoom-in"),
        key(ImageViewer, msg::ZOOM_OUT, same("mod+minus, minus"), crate::reading::images::zoom_out).id_("image-zoom-out"),
        key(ImageViewer, msg::IMAGE_FIT, same("mod+0, 0"), crate::reading::images::fit).id_("image-fit"),
        key(ImageViewer, msg::IMAGE_SAVE, same("mod+s"), crate::reading::images::save).id_("image-save"),
        key(ImageViewer, msg::IMAGE_COPY, same("mod+c"), crate::reading::images::copy).id_("image-copy"),
        // Presenting: the arrows, Space and Return turn the page (Esc leaves; its layer's), P
        // pauses the automatic advance. In no menu, Settings and the HUD's buttons name them.
        key(Presentation, msg::NEXT_SLIDE, same("space, right, down, pagedown, enter"), |s, tx| crate::present::step_event(s, tx, reader_core::PresentationEvent::Next)).id_("present-next"),
        key(Presentation, msg::PREVIOUS_SLIDE, same("left, up, pageup, backspace"), |s, tx| crate::present::step_event(s, tx, reader_core::PresentationEvent::Prev)).id_("present-prev"),
        key(Presentation, msg::FIRST_PAGE, same("home"), |s, tx| crate::present::step_event(s, tx, reader_core::PresentationEvent::First)).id_("present-first"),
        key(Presentation, msg::LAST_PAGE, same("end"), |s, tx| crate::present::step_event(s, tx, reader_core::PresentationEvent::Last)).id_("present-last"),
        key(Presentation, msg::PAUSE_AUTO_ADVANCE, same("p"), |s, tx| crate::present::step_event(s, tx, reader_core::PresentationEvent::TogglePause)).id_("present-toggle-pause"),
        // A video or sound playing, its keys while it has the keyboard (one Tab stop) or nothing
        // does: Space plays or pauses, ← and → seek 5 s, M mutes, F fills the window; Esc is its
        // layer's (`keymap::Layer::escape`). The pointer's controls are on its bar.
        key(Media, msg::MEDIA_PLAY_OR_PAUSE, same("space"), crate::media::play_pause).when(crate::media::active).instead(&["next-screen-or-pan"]).listed().id_("media-play-pause"),
        key(Media, msg::MEDIA_SEEK_BACK, same("left"), crate::media::seek_back).when(crate::media::active).instead(&["scroll-left", "grid-left"]).listed().id_("media-seek-back"),
        key(Media, msg::MEDIA_SEEK_FORWARD, same("right"), crate::media::seek_forward).when(crate::media::active).instead(&["scroll-right", "grid-right"]).listed().id_("media-seek-forward"),
        key(Media, msg::MEDIA_MUTE_OR_UNMUTE, same("m"), crate::media::toggle_mute).when(crate::media::active).listed().id_("media-mute"),
        key(Media, msg::MEDIA_PLAY_FULL_SCREEN, same("f"), crate::media::toggle_full).when(crate::media::has_picture).listed().id_("media-full-screen"),
        key(Media, msg::MEDIA_OPEN_FLOATING, Keys::NONE, crate::media::toggle_floating).when(crate::media::has_picture).listed().id_("media-floating"),
        // A page's 3D model, open (focus in it): turn it, move closer or back, reset its view,
        // fill the window or go back to the page (Esc closes it: `keymap::Layer::escape`).
        key(Scene3D, msg::SCENE3D_RESET, same("r"), |s, _| {
            crate::scene3d::reset(s);
        })
        .id_("scene3d-reset"),
        key(Scene3D, msg::SCENE3D_EXPAND, same("f"), |s, tx| {
            crate::scene3d::toggle_expanded(s);
            tx.focus_when_shown(crate::scene3d::view::VIEW, true);
        })
        .id_("scene3d-expand"),
        key(Scene3D, msg::SCENE3D_ORBIT_LEFT, same("left"), |s, _| crate::scene3d::key_orbit(s, -1.0, 0.0)).id_("scene3d-orbit-left"),
        key(Scene3D, msg::SCENE3D_ORBIT_RIGHT, same("right"), |s, _| crate::scene3d::key_orbit(s, 1.0, 0.0)).id_("scene3d-orbit-right"),
        key(Scene3D, msg::SCENE3D_ORBIT_UP, same("up"), |s, _| crate::scene3d::key_orbit(s, 0.0, -1.0)).id_("scene3d-orbit-up"),
        key(Scene3D, msg::SCENE3D_ORBIT_DOWN, same("down"), |s, _| crate::scene3d::key_orbit(s, 0.0, 1.0)).id_("scene3d-orbit-down"),
        key(Scene3D, msg::SCENE3D_ZOOM_IN, same("plus, equal"), |s, _| crate::scene3d::key_zoom(s, true)).id_("scene3d-zoom-in"),
        key(Scene3D, msg::SCENE3D_ZOOM_OUT, same("minus"), |s, _| crate::scene3d::key_zoom(s, false)).id_("scene3d-zoom-out"),
        key(Grid, msg::PAGE_ABOVE, same("up"), |s, _| crate::arrange::step(s, 0, -1)).instead(&["scroll-up", "previous-page", "next-page", "previous-screen", "next-screen"]).id_("grid-up"),
        key(Grid, msg::PAGE_BELOW, same("down"), |s, _| crate::arrange::step(s, 0, 1)).instead(&["scroll-down", "previous-page", "next-page", "previous-screen", "next-screen"]).id_("grid-down"),
        key(Grid, msg::PAGE_LEFT, same("left"), |s, _| crate::arrange::step(s, -1, 0)).instead(&["scroll-left", "previous-page", "next-page", "previous-screen", "next-screen"]).id_("grid-left"),
        key(Grid, msg::PAGE_RIGHT, same("right"), |s, _| crate::arrange::step(s, 1, 0)).instead(&["scroll-right", "previous-page", "next-page", "previous-screen", "next-screen"]).id_("grid-right"),
        key(Grid, msg::OPEN_THE_PAGE, same("enter"), |s, _| crate::arrange::open_current(s)).id_("grid-open"),
        // The thumbnails with the keyboard on one.
        key(Thumbnails, msg::SELECT_PAGE_BEFORE, same("up"), |s, tx| crate::edit::pages::step(s, tx, false, false)).id_("thumbnail-previous"),
        key(Thumbnails, msg::SELECT_PAGE_AFTER, same("down"), |s, tx| crate::edit::pages::step(s, tx, true, false)).id_("thumbnail-next"),
        key(Thumbnails, msg::ADD_PAGE_BEFORE, same("shift+up"), |s, tx| crate::edit::pages::step(s, tx, false, true)).id_("thumbnail-extend-previous"),
        key(Thumbnails, msg::ADD_PAGE_AFTER, same("shift+down"), |s, tx| crate::edit::pages::step(s, tx, true, true)).id_("thumbnail-extend-next"),
        key(Thumbnails, msg::OPEN_THE_PAGE, same("enter, space"), crate::edit::pages::go_focused).id_("thumbnail-open"),
        key(Thumbnails, msg::SELECT_ALL_PAGES, same("mod+a"), |s, _| crate::edit::pages::select_all(s)).instead(&["select-all"]),
        // The outline with the keyboard on it.
        key(Outline, msg::FOLD_OR_PARENT, same("left"), |s, _| bookmarks::fold(s, false, false)).id_("outline-fold"),
        key(Outline, msg::UNFOLD_OR_CHILD, same("right"), |s, _| bookmarks::fold(s, true, false)).id_("outline-unfold"),
        key(Outline, msg::FOLD_ALL_INSIDE, same("alt+left"), |s, _| bookmarks::fold(s, false, true)).instead(&["back"]).id_("outline-fold-all"),
        key(Outline, msg::UNFOLD_ALL_INSIDE, same("alt+right"), |s, _| bookmarks::fold(s, true, true)).instead(&["forward"]).id_("outline-unfold-all"),
        key(Outline, msg::ADD_ENTRY_ABOVE, same("shift+up"), |s, tx| crate::outline::extend(s, tx, false)).id_("outline-extend-up"),
        key(Outline, msg::ADD_ENTRY_BELOW, same("shift+down"), |s, tx| crate::outline::extend(s, tx, true)).id_("outline-extend-down"),
        // What's picked on the page, and the tools.
        key(TextEdit, msg::SELECTION_MENU, per("", "shift+f10, contextmenu", "shift+f10, contextmenu"), |s, _| crate::edit::markup::typing_menu_from_keys(s)).when(crate::edit::text_box::typing).listed().menu_key().instead(&["selection-menu", "picked-menu"]).id_("text-box-menu"),
        key(Picked, msg::SELECTION_MENU, per("", "shift+f10, contextmenu", "shift+f10, contextmenu"), |s, _| crate::edit::markup::menu_from_keys(s)).listed().menu_key().instead(&["selection-menu"]).id_("picked-menu"),
        key(Picked, msg::IMAGE_COPY, same("mod+c"), crate::edit::picture::copy).when(crate::edit::picture::picked_image).instead(&["copy"]).id_("copy-picked-image"),
        key(Picked, msg::DELETE_SELECTED, same("backspace, delete"), |s, _| crate::edit::markup::delete_selected(s)).instead(&["delete-pages", "remove-last-mark"]).id_("delete-selected"),
        key(Picked, msg::MARKUP_EDIT_TEXT, same("enter"), |s, _| crate::edit::markup::edit_picked(s)).when(crate::edit::markup::picked_text_box).instead(&["grid-open", "apply-crop", "place-text-box", "choose", "scan-next-page", "stamp-place-middle"]).id_("edit-text-box"),
        // A point at a time, ten with Shift.
        key(Picked, msg::MARKUP_MOVE_LEFT, same("left"), |s, _| crate::edit::markup::nudge(s, [-1.0, 0.0])).when(crate::edit::markup::nudgeable).instead(&["scroll-left", "grid-left", "previous-page", "next-page", "previous-screen", "next-screen"]).id_("move-picked-left"),
        key(Picked, msg::MARKUP_MOVE_RIGHT, same("right"), |s, _| crate::edit::markup::nudge(s, [1.0, 0.0])).when(crate::edit::markup::nudgeable).instead(&["scroll-right", "grid-right", "previous-page", "next-page", "previous-screen", "next-screen"]).id_("move-picked-right"),
        key(Picked, msg::MARKUP_MOVE_UP, same("up"), |s, _| crate::edit::markup::nudge(s, [0.0, -1.0])).when(crate::edit::markup::nudgeable).instead(&["scroll-up", "grid-up", "choose-previous", "previous-page", "next-page", "previous-screen", "next-screen"]).id_("move-picked-up"),
        key(Picked, msg::MARKUP_MOVE_DOWN, same("down"), |s, _| crate::edit::markup::nudge(s, [0.0, 1.0])).when(crate::edit::markup::nudgeable).instead(&["scroll-down", "grid-down", "choose-next", "previous-page", "next-page", "previous-screen", "next-screen"]).id_("move-picked-down"),
        key(Picked, msg::MARKUP_MOVE_LEFT, same("shift+left"), |s, _| crate::edit::markup::nudge(s, [-10.0, 0.0])).when(crate::edit::markup::nudgeable).id_("move-picked-left-far"),
        key(Picked, msg::MARKUP_MOVE_RIGHT, same("shift+right"), |s, _| crate::edit::markup::nudge(s, [10.0, 0.0])).when(crate::edit::markup::nudgeable).id_("move-picked-right-far"),
        key(Picked, msg::MARKUP_MOVE_UP, same("shift+up"), |s, _| crate::edit::markup::nudge(s, [0.0, -10.0])).when(crate::edit::markup::nudgeable).id_("move-picked-up-far"),
        key(Picked, msg::MARKUP_MOVE_DOWN, same("shift+down"), |s, _| crate::edit::markup::nudge(s, [0.0, 10.0])).when(crate::edit::markup::nudgeable).id_("move-picked-down-far"),
        key(Markup, msg::ADD_TEXT_BOX, same("enter"), |s, _| crate::edit::markup::place_in_view(s)).when(crate::edit::markup::boxing).instead(&["grid-open", "choose", "scan-next-page"]).id_("place-text-box"),
        key(Markup, msg::FIELDS_ADD_ALL, same("enter"), crate::edit::find_fields::add).when(crate::edit::find_fields::ready).instead(&["grid-open", "rename-bookmark"]).id_("add-form-fields"),
        key(Markup, msg::MEASURE_FINISH_SHAPE, same("enter"), |s, _| {
            crate::edit::measure::finish_draft(s);
        })
        .when(crate::edit::measure::has_draft)
        .instead(&["grid-open", "rename-bookmark"]),
        key(Markup, msg::MEASURE_REMOVE_POINT, same("backspace"), |s, _| {
            crate::edit::measure::remove_last_point(s);
        })
        .when(crate::edit::measure::has_draft)
        .instead(&["remove-last-mark", "delete-pages"]),
        // A picked text box copied, to paste into this document or another (Edit ▸ Paste,
        // edit/text_box.rs); a focused field keeps ⌘C.
        key(Picked, msg::COPY, same("mod+c"), crate::edit::text_box::copy).when(crate::edit::text_box::copies).instead(&["copy"]).id_("copy-text-box"),
        // A stamp (or signature) picked: Option or Alt with the arrows resizes it, R turns one placed
        // here; one waiting to be placed goes in the middle with Return.
        key(Picked, msg::PICKED_GROW, same("alt+right, alt+up"), |s, _| crate::edit::stamping::grow(s, 1.05)).when(crate::edit::stamping::picked_movable).instead(&["forward", "previous-page", "outline-unfold-all"]).id_("picked-grow"),
        key(Picked, msg::PICKED_SHRINK, same("alt+left, alt+down"), |s, _| crate::edit::stamping::grow(s, 1.0 / 1.05)).when(crate::edit::stamping::picked_movable).instead(&["back", "next-page", "outline-fold-all"]).id_("picked-shrink"),
        key(Picked, msg::STAMPS_TURN_RIGHT, same("r"), |s, _| crate::edit::stamping::turn_by(s, 15.0)).when(crate::edit::stamping::picked_stamp).id_("stamp-turn"),
        key(Picked, msg::STAMPS_TURN_LEFT, same("shift+r"), |s, _| crate::edit::stamping::turn_by(s, -15.0)).when(crate::edit::stamping::picked_stamp).id_("stamp-turn-back"),
        key(Sign, msg::STAMPS_PLACE_MIDDLE, same("enter"), |s, _| crate::edit::sign::place_middle(s)).instead(&["grid-open"]).id_("stamp-place-middle"),
        key(Markup, msg::REMOVE_LAST_MARK, same("backspace, delete"), |s, _| {
            crate::edit::redact::remove_last(s);
        })
        .when(crate::edit::markup::redacting)
        .instead(&["delete-pages"])
        .id_("remove-last-mark"),
        key(Crop, msg::CROP_BUTTON, same("enter"), |s, _| crate::edit::crop::apply(s)).instead(&["grid-open"]).id_("apply-crop"),
        key(Snapshot, msg::SNAPSHOT_COPY, same("enter"), crate::snapshot::copy).instead(&["grid-open"]).id_("snapshot-copy"),
        key(SplitChooser, msg::PREVIOUS_CHOICE, same("up"), |s, _| crate::split::chooser_step(s, false)).instead(&["scroll-up", "grid-up", "previous-page", "next-page", "previous-screen", "next-screen"]).id_("choose-previous"),
        key(SplitChooser, msg::NEXT_CHOICE, same("down"), |s, _| crate::split::chooser_step(s, true)).instead(&["scroll-down", "grid-down", "previous-page", "next-page", "previous-screen", "next-screen"]).id_("choose-next"),
        key(SplitChooser, msg::CHOOSE, same("enter"), |s, _| crate::split::chooser_pick(s)).instead(&["grid-open"]).id_("choose"),
        key(Scan, msg::SCAN_NEXT_PAGE, same("enter"), |s, _| crate::scan::next_page(s)).when(crate::scan::can_next_page).instead(&["grid-open"]).needs(Needs::Scanner),
        // macOS's "stop" over Stop agents while scanning; elsewhere Esc stops.
        key(Scan, msg::STOP_SCANNING, per("mod+period", "", ""), |s, _| crate::scan::stop(s)).when(crate::scan::scanning).instead(&["stop-the-agent"]).id_("stop-scanning").listed().needs(Needs::Scanner),
        // Fields that belong to something.
        key(Find, msg::NEXT_MATCH, same("enter"), |s, _| s.next_hit(true)).id_("find-bar-next"),
        key(Find, msg::PREVIOUS_MATCH, same("shift+enter"), |s, _| s.next_hit(false)).id_("find-bar-previous"),
        key(GoTo, msg::OPEN_THE_PAGE, same("enter"), |s, _| goto_typed(s)).id_("go-to-typed-page"),
        key(OutlineFilter, msg::FIRST_MATCH, same("enter"), |s, _| crate::outline::filter_jump(s)).id_("outline-filter-jump"),
        key(TextEdit, msg::FINISH_EDITING, same("mod+enter"), |s, tx| {
            crate::edit::elements::finish(s);
            tx.blur();
        })
        // Return inserts a new line; Cmd/Ctrl+Return (or clicking elsewhere) finishes editing.
        .when(crate::edit::elements::typing),
        // From cell to cell of a table being typed in, and with a cell picked.
        key(TextEdit, msg::TABLE_NEXT_CELL, same("tab"), |s, _| crate::edit::table_edit::step(s, true)).when(crate::edit::table_edit::typing).id_("table-type-next"),
        key(TextEdit, msg::TABLE_PREVIOUS_CELL, same("shift+tab"), |s, _| crate::edit::table_edit::step(s, false)).when(crate::edit::table_edit::typing).id_("table-type-previous"),
        key(Cell, msg::TABLE_NEXT_CELL, same("tab"), |s, _| crate::edit::table_edit::step(s, true)).id_("table-next-cell"),
        key(Cell, msg::TABLE_PREVIOUS_CELL, same("shift+tab"), |s, _| crate::edit::table_edit::step(s, false)).id_("table-previous-cell"),
        key(Cell, msg::MARKUP_MOVE_LEFT, same("left"), |s, _| crate::edit::table_edit::go(s, 0, -1)).instead(&["move-picked-left", "scroll-left", "grid-left", "previous-page", "next-page", "previous-screen", "next-screen"]).id_("table-cell-left"),
        key(Cell, msg::MARKUP_MOVE_RIGHT, same("right"), |s, _| crate::edit::table_edit::go(s, 0, 1)).instead(&["move-picked-right", "scroll-right", "grid-right", "previous-page", "next-page", "previous-screen", "next-screen"]).id_("table-cell-right"),
        key(Cell, msg::MARKUP_MOVE_UP, same("up"), |s, _| crate::edit::table_edit::go(s, -1, 0)).instead(&["move-picked-up", "scroll-up", "grid-up", "choose-previous", "previous-page", "next-page", "previous-screen", "next-screen"]).id_("table-cell-up"),
        key(Cell, msg::MARKUP_MOVE_DOWN, same("down"), |s, _| crate::edit::table_edit::go(s, 1, 0)).instead(&["move-picked-down", "scroll-down", "grid-down", "choose-next", "previous-page", "next-page", "previous-screen", "next-screen"]).id_("table-cell-down"),
        // Tab and ⇧Tab while a field is being filled (elsewhere Tab moves through the window's
        // controls); from the palette, a document's fields to fill. Their ids from before "form"
        // was in their names, which the settings file's shortcuts go by.
        key(FormField, msg::NEXT_FIELD, same("tab"), |s, tx| crate::edit::forms::step(s, true, tx)).when(crate::edit::forms::has_fillable).listed().id_("next-field"),
        key(FormField, msg::PREVIOUS_FIELD, same("shift+tab"), |s, tx| crate::edit::forms::step(s, false, tx)).when(crate::edit::forms::has_fillable).listed().id_("previous-field"),
        key(FormField, msg::PRESS_FIELD, same("enter, space"), |s, _| crate::edit::forms::act(s))
            .when(crate::edit::forms::on_widget)
            .instead(&["next-screen-or-pan", "next-page", "previous-page", "next-screen", "previous-screen", "grid-open", "apply-crop", "choose", "scan-next-page", "edit-text-box", "place-text-box", "stamp-place-middle"])
            .id_("press-field"),
        // The palette, Settings, the toolbar being customised and the dialogs.
        key(Palette, msg::PREVIOUS_COMMAND, same("up"), |s, tx| crate::palette::step(s, tx, false)).id_("palette-previous"),
        key(Palette, msg::NEXT_COMMAND, same("down"), |s, tx| crate::palette::step(s, tx, true)).id_("palette-next"),
        key(Palette, msg::RUN_COMMAND, same("enter"), crate::palette::run_current).id_("palette-run"),
        key(ShortcutList, msg::SWAP_SHORTCUTS, same("enter"), |s, _| crate::settings::swap(s)).when(crate::settings::swap_offered),
        key(ShortcutList, msg::PREVIOUS_SHORTCUT, same("up"), |s, tx| crate::settings::step_shortcut(s, tx, false)),
        key(ShortcutList, msg::NEXT_SHORTCUT, same("down"), |s, tx| crate::settings::step_shortcut(s, tx, true)),
        key(Settings, msg::PREVIOUS_SETTINGS_PAGE, same("up"), |s, tx| crate::settings::step(s, tx, false)).id_("settings-previous-page"),
        key(Settings, msg::NEXT_SETTINGS_PAGE, same("down"), |s, tx| crate::settings::step(s, tx, true)).id_("settings-next-page"),
        key(Customize, msg::REMOVE_TOOL, same("backspace, delete"), crate::tools::remove_focused),
        key(Customize, msg::MOVE_TOOL_LEFT, same("alt+left"), |s, tx| crate::tools::move_focused(s, tx, false)).instead(&["back", "picked-shrink"]),
        key(Customize, msg::MOVE_TOOL_RIGHT, same("alt+right"), |s, tx| crate::tools::move_focused(s, tx, true)).instead(&["forward", "picked-grow"]),
        key(Dialog, msg::PASTE, same("mod+v"), crate::edit::sign::paste_image).when(crate::edit::sign::image_mode).id_("paste-signature-image"),
        key(Dialog, msg::CLOSE_ABOUT, same("mod+w"), |s, _| crate::about::close(s)).when(|s| s.about.open).id_("close-about"),
        key(Dialog, msg::CLOSE, same("mod+w"), |s, _| crate::whats_new::close(s)).when(|s| s.whats_new.open).id_("close-whats-new"),
        key(Dialog, msg::CLOSE, same("mod+w"), |s, _| crate::signatures::close(s)).when(crate::signatures::active).id_("close-signatures"),
    ];
    // Tabs 1–8 by place, after the last (Show last tab is ⌘9).
    for n in 1..=8u8 {
        let keys = [("mod+1", "alt+1"), ("mod+2", "alt+2"), ("mod+3", "alt+3"), ("mod+4", "alt+4"), ("mod+5", "alt+5"), ("mod+6", "alt+6"), ("mod+7", "alt+7"), ("mod+8", "alt+8")][usize::from(n - 1)];
        list.push(Command { title: Title::Tab(n), ..key(Global, Msg::EMPTY, per(keys.0, keys.1, keys.0), SHOW_N[usize::from(n - 1)]) });
    }
    // The theme colours, Auto first, from the palette (and keys of one's own, in Settings).
    for (n, set) in (0u8..).zip(SET_COLOUR) {
        list.push(Command { title: Title::Colour(n), ..key(Global, Msg::EMPTY, Keys::NONE, set).listed() });
    }
    // App appearance: System, Light, Dark, from the palette (Settings ▸ Appearance has the control).
    for (n, set) in (0u8..3).zip(SET_APP_APPEARANCE) {
        list.push(Command { title: Title::AppAppearance(n), ..key(Global, Msg::EMPTY, Keys::NONE, set).listed() });
    }
    list
}

/// App appearance n's actions (0: System, 1: Light, 2: Dark).
const SET_APP_APPEARANCE: [fn(&mut App, &mut Tx); 3] = [
    |s, tx| crate::appearance::set(s, 0, tx),
    |s, tx| crate::appearance::set(s, 1, tx),
    |s, tx| crate::appearance::set(s, 2, tx),
];

/// Theme colour n's actions, Auto first (a command's action is a plain function).
const SET_COLOUR: [fn(&mut App, &mut Tx); 1 + crate::theme_color::ALL.len()] = [
    |_, tx| crate::theme_color::set(0, tx),
    |_, tx| crate::theme_color::set(1, tx),
    |_, tx| crate::theme_color::set(2, tx),
    |_, tx| crate::theme_color::set(3, tx),
    |_, tx| crate::theme_color::set(4, tx),
    |_, tx| crate::theme_color::set(5, tx),
    |_, tx| crate::theme_color::set(6, tx),
    |_, tx| crate::theme_color::set(7, tx),
    |_, tx| crate::theme_color::set(8, tx),
    |_, tx| crate::theme_color::set(9, tx),
];

/// Show tab n's actions (a command's action is a plain function).
const SHOW_N: [fn(&mut App, &mut Tx); 8] = [|s, _| show_tab(s, 0), |s, _| show_tab(s, 1), |s, _| show_tab(s, 2), |s, _| show_tab(s, 3), |s, _| show_tab(s, 4), |s, _| show_tab(s, 5), |s, _| show_tab(s, 6), |s, _| show_tab(s, 7)];

#[cfg(test)]
mod tests {
    use super::*;

    /// A build that leaves commands out (the browser's) shows no empty group in a menu: a
    /// separator that ends its menu or follows another goes; commands in no menu don't count.
    #[test]
    fn left_out_commands_leave_no_stray_separators() {
        let nothing = |_: &mut App, _: &mut Tx| {};
        let list = vec![
            separator("Edit"),
            plain("File", msg::OPEN, nothing),
            separator("File"),
            plain("", msg::CLOSE_TAB, nothing),
            separator("File"),
            plain("Edit", msg::SAVE_AS, nothing),
            plain("File", msg::SAVE, nothing),
            separator("File"),
            separator("File"),
            separator("Edit"),
        ];
        let kept: Vec<(&str, bool)> = tidy(list).iter().map(|c| (c.menu, c.action.is_some())).collect();
        assert_eq!(kept, [("File", true), ("File", false), ("", true), ("Edit", true), ("File", true)]);
        assert_eq!(built("rescan-pages"), cfg!(feature = "scanner"));
    }

    /// Replace… is the find bar's own and needs nothing a build may leave out: it went from the
    /// browser's with the agents, whose document tools it ran on, though nothing of it is theirs.
    #[test]
    fn replace_is_in_a_build_without_agents() {
        assert!(by_id("replace").is_some_and(|c| c.needs.is_none()));
    }

    /// The Mac App Store build leaves out the updater and the local agent bridge, yet keeps the
    /// core reading, saving and export commands, and no menu is left with stray separators.
    #[test]
    #[cfg(all(test, feature = "mas"))]
    fn mas_leaves_out_updates_and_agents_without_stray_separators() {
        const { assert!(!crate::updater::BUILT) };
        for id in ["check-for-updates", "ask-opencode", "ask-opencode-selection", "stop-the-agent", "resume-the-agent"] {
            assert!(by_id(id).is_none(), "{id} must not be built under mas");
            assert!(all().iter().all(|c| c.id != id), "{id} must not be in all() under mas");
        }
        for id in ["open", "open-recent", "close-tab", "save", "save-as", "export-markdown", "export-text", "export-images", "print", "print-all-tabs"] {
            assert!(by_id(id).is_some(), "{id} must remain in the mas build");
        }
        let mut menus: Vec<(&'static str, Vec<bool>)> = Vec::new();
        for c in all().iter().filter(|c| !c.menu.is_empty()) {
            let k = match menus.iter().position(|m| m.0 == c.menu) {
                Some(k) => k,
                None => {
                    menus.push((c.menu, Vec::new()));
                    menus.len() - 1
                }
            };
            menus[k].1.push(c.action.is_some());
        }
        for (menu, items) in menus {
            assert!(!items.is_empty(), "{menu} has no commands");
            assert!(items[0], "{menu} starts with a separator");
            assert!(items[items.len() - 1], "{menu} ends with a separator");
            for pair in items.windows(2) {
                assert!(pair[0] || pair[1], "{menu} has consecutive separators");
            }
        }
        // Submenus keep their own separators in order too.
        let mut subs: Vec<(Msg, Vec<bool>)> = Vec::new();
        for c in all().iter().filter(|c| !c.menu.is_empty()).filter_map(|c| c.sub.map(|s| (s, c.action.is_some()))) {
            let k = match subs.iter().position(|m| m.0 == c.0) {
                Some(k) => k,
                None => {
                    subs.push((c.0, Vec::new()));
                    subs.len() - 1
                }
            };
            subs[k].1.push(c.1);
        }
        for (sub, items) in subs {
            assert!(items[0], "{} starts with a separator", sub.english());
            assert!(items[items.len() - 1], "{} ends with a separator", sub.english());
            for pair in items.windows(2) {
                assert!(pair[0] || pair[1], "{} has consecutive separators", sub.english());
            }
        }
    }

    /// The palette found nothing for "field" or "form": Next and Previous form field were keys
    /// only. They're listed now, Tab and ⇧Tab still the form field's alone.
    #[test]
    fn form_field_steps_are_in_the_palette() {
        for (id, keys) in [("next-field", "tab"), ("previous-field", "shift+tab")] {
            let c = by_id(id).unwrap();
            assert!(c.in_palette() && matches!(c.title, Title::Msg(m) if m.english().contains("form field")), "{id}");
            assert_eq!((c.layer(), c.default_keys()), (Layer::FormField, same(keys)));
        }
    }

    /// Redo hears both chords word processors give it off macOS; macOS keeps ⇧⌘Z.
    #[test]
    fn redo_hears_both_of_its_chords_off_macos() {
        let redo = by_id("redo").expect("the redo command");
        let keys = |p| -> Vec<String> { crate::keymap::defaults(redo, p).iter().map(|c| c.to_string()).collect() };
        for p in [rune::KeyPlatform::Windows, rune::KeyPlatform::Linux] {
            let keys = keys(p);
            assert!(keys.iter().any(|k| k == "ctrl+y"), "{p:?}: {keys:?}");
            assert!(keys.iter().any(|k| k == "ctrl+shift+z"), "{p:?}: {keys:?}");
        }
        let mac = keys(rune::KeyPlatform::Mac);
        assert_eq!(mac, ["mod+shift+z"]);
    }

    /// Both native desktop (`ocr-native`) and browser (`wasm32`) expose Recognise all pages and
    /// Save searchable PDF in the menus and command palette, gated on an open document.
    #[test]
    fn ocr_batch_commands_are_shared_by_desktop_and_web() {
        let expected = cfg!(any(feature = "ocr-native", target_arch = "wasm32"));
        assert_eq!(Needs::Ocr.built(), expected);
        let app = crate::app::init_headless();
        for (msg, home) in [(msg::OCR_RECOGNIZE_ALL, "Tools"), (msg::OCR_SAVE_SEARCHABLE, "File")] {
            let found = all().iter().find(|c| matches!(c.title, Title::Msg(m) if m == msg));
            assert_eq!(found.is_some(), expected, "{}", msg.english());
            if let Some(c) = found {
                assert_eq!(c.menu, home);
                assert_eq!(c.needs, Some(Needs::Ocr));
                assert!(c.in_palette());
                assert!(!c.is_enabled(&app), "disabled without an open document");
            }
        }
    }

    /// A blank PDF of n letter pages, for opening a document in command tests.
    fn blank_pdf(n: usize) -> Vec<u8> {
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offsets = vec![0usize];
        let mut push_obj = |body: &[u8]| {
            offsets.push(pdf.len());
            pdf.extend_from_slice(body);
        };
        push_obj(b"1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n");
        let kids: Vec<String> = (0..n).map(|i| format!("{} 0 R", 3 + i)).collect();
        push_obj(format!("2 0 obj << /Type /Pages /Kids [{}] /Count {n} >> endobj\n", kids.join(" ")).as_bytes());
        for i in 0..n {
            push_obj(format!("{} 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >> endobj\n", 3 + i).as_bytes());
        }
        let xref = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes());
        for off in &offsets[1..] {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(format!("trailer << /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", offsets.len()).as_bytes());
        pdf
    }

    /// A headless app with one tab whose Fit Page layout is fitted to page 0.
    fn screen_app(sizes: Vec<reader_core::Size>, viewport: [f32; 2], scale: f32, arrange: crate::layout::Arrange, fit: Fit) -> App {
        let mut app = crate::app::init_headless();
        (app.viewport, app.canvas, app.scale) = (viewport, viewport, scale);
        let sizes = std::sync::Arc::new(sizes);
        let zoom = crate::tab::fit_zoom_of(&sizes, 0, arrange, fit, viewport).unwrap_or(1.0);
        let mut tab = crate::tab::Tab::new(1, std::path::PathBuf::from("test.pdf"));
        tab.hints = Some((false, false));
        tab.view.fit = fit;
        tab.view.layout = crate::layout::Layout::arranged(sizes, zoom, viewport, scale, arrange);
        (tab.view.placed, tab.view.viewport) = (true, viewport);
        (app.tabs, app.active) = (vec![tab], 0);
        app
    }

    /// Next and previous page move a row at a time in a spread, keep their direction in RTL
    /// and with a cover, stop at the ends, and ignore an empty layout.
    #[test]
    fn page_steps_leave_a_spread() {
        use crate::layout::Arrange;
        let vp = [1600.0, 900.0];
        let page = |app: &App| app.tab().unwrap().view.current_page(vp);
        for (cover, r2l) in [(false, false), (true, false), (false, true), (true, true)] {
            let arrange = Arrange { per_row: 2, cover, r2l };
            let mut app = screen_app(vec![reader_core::Size::new(612.0, 792.0); 9], vp, 1.0, arrange, Fit::Page);
            let starts: Vec<usize> = if cover { vec![0, 1, 3, 5, 7] } else { vec![0, 2, 4, 6, 8] };
            for &start in &starts[1..] {
                by_page(&mut app, true);
                assert_eq!(page(&app), start, "cover {cover} r2l {r2l} next to {start}");
            }
            by_page(&mut app, true);
            assert_eq!(page(&app), starts[starts.len() - 1], "cover {cover} r2l {r2l} next at the end");
            for &start in starts[..starts.len() - 1].iter().rev() {
                by_page(&mut app, false);
                assert_eq!(page(&app), start, "cover {cover} r2l {r2l} previous to {start}");
            }
            by_page(&mut app, false);
            assert_eq!(page(&app), starts[0], "cover {cover} r2l {r2l} previous at the start");
        }

        // Mixed heights: previous steps to the previous row's first page, not its trailing page.
        let arrange = Arrange { per_row: 2, cover: false, r2l: false };
        let sizes = vec![
            reader_core::Size::new(612.0, 180.0),
            reader_core::Size::new(612.0, 792.0),
            reader_core::Size::new(612.0, 792.0),
            reader_core::Size::new(612.0, 792.0),
        ];
        let mut app = screen_app(sizes, vp, 1.0, arrange, Fit::Page);
        let layout = app.tab().unwrap().view.layout.clone();
        by_page(&mut app, true);
        assert_eq!(page(&app), 2);
        by_page(&mut app, false);
        assert_eq!(page(&app), 0, "previous row's first page");
        assert_eq!(app.tab().unwrap().view.scroll[1], layout.row_tops[0] - crate::layout::GAP);

        // Previous from partway down page 0 scrolls back to the top of page 0.
        let arrange = Arrange { per_row: 2, cover: false, r2l: false };
        let mut app = screen_app(vec![reader_core::Size::new(612.0, 792.0); 4], vp, 1.0, arrange, Fit::Width);
        let layout = app.tab().unwrap().view.layout.clone();
        app.scroll_by(0.0, 200.0);
        assert!(app.tab().unwrap().view.scroll[1] > 100.0, "fixture scrolls down page 0");
        assert_eq!(page(&app), 0);
        by_page(&mut app, false);
        assert_eq!(page(&app), 0, "previous partway down page 0 stays on page 0");
        assert_eq!(app.tab().unwrap().view.scroll[1], layout.row_tops[0] - crate::layout::GAP);

        // A revision overlay steps one page at a time from its own page, even in a spread.
        let mut app = screen_app(vec![reader_core::Size::new(612.0, 792.0); 3], vp, 1.0, arrange, Fit::Page);
        let doc = reader_core::Document::from_bytes(blank_pdf(3), None).expect("overlay pdf opens");
        app.overlay.active = true;
        app.overlay.new_doc = Some(doc);
        for (next, want) in [(true, 1), (true, 2), (true, 2), (false, 1), (false, 0)] {
            by_page(&mut app, next);
            assert_eq!(app.overlay.page, want, "overlay next {next}");
        }

        // With arrow key navigation on, Right and Left follow the document's reading direction in
        // both spreads and single-page view.
        crate::config::with_test("version = 1\narrow-key-navigation = true\n", || {
            let mut tx = rune::Tx::default();
            for (r2l, right, want) in [(false, true, 2), (false, false, 0), (true, true, 0), (true, false, 2)] {
                let arrange = Arrange { per_row: 2, cover: false, r2l };
                let mut app = screen_app(vec![reader_core::Size::new(612.0, 792.0); 8], vp, 1.0, arrange, Fit::Page);
                across(&mut app, &mut tx, right);
                assert_eq!(page(&app), want, "spread r2l {r2l} right {right}");
            }
            for (r2l, right, want) in [(false, true, 1), (false, false, 0), (true, true, 0), (true, false, 1)] {
                let mut app = screen_app(vec![reader_core::Size::new(612.0, 792.0); 4], vp, 1.0, Arrange::default(), Fit::Page);
                app.tab_mut().unwrap().hints = Some((false, r2l));
                across(&mut app, &mut tx, right);
                assert_eq!(page(&app), want, "single r2l {r2l} right {right}");
            }
        });

        // An empty layout (a Start tab or one still loading) does nothing.
        let mut empty = screen_app(Vec::new(), vp, 1.0, Arrange::default(), Fit::Page);
        by_page(&mut empty, true);
        by_page(&mut empty, false);
        assert_eq!(page(&empty), 0);
        assert_eq!(empty.tab().unwrap().view.scroll, [0.0, 0.0]);
    }

    /// Steps a view's keyboard scroll glide to rest at 60 Hz.
    fn land_key_scroll(app: &mut App) {
        let (vp, scale) = (app.viewport, app.scale);
        let mut t = 0.0;
        while app.tab().is_some_and(|tab| tab.view.key_scrolling()) {
            t += 1.0 / 60.0;
            let Some(tab) = app.tab_mut() else { break };
            tab.view.step_key_scroll(t, vp, scale, true);
            if t > 30.0 {
                break;
            }
        }
    }

    /// A screen step, then settle its keyboard glide.
    fn screen_land(app: &mut App, tx: &mut rune::Tx, down: bool) {
        screen(app, tx, down);
        land_key_scroll(app);
    }

    /// Screen steps in Fit Page land on row tops without drift, while mixed-height,
    /// thin and fractional-DPI rows never skip back or deadlock, with Smooth scrolling
    /// off and on.
    #[test]
    fn fit_page_screen_steps_align_and_never_stall() {
        use crate::layout::{Arrange, GAP};
        use reader_core::Size;

        for smooth in [false, true] {
            crate::config::with_test(&format!("version = 1\nsmooth-scroll = {smooth}\n"), || {
                let mut tx = rune::Tx::default();

                // Uniform portrait pages: the usual overlap no longer accumulates drift.
                let portrait = vec![Size::new(612.0, 792.0); 10];
                let vp = [1694.0, 981.0];
                let mut app = screen_app(portrait.clone(), vp, 1.0, Arrange::default(), Fit::Page);
                for _ in 0..7 {
                    screen_land(&mut app, &mut tx, true);
                }
                let tab = app.tab().unwrap();
                assert_eq!(tab.view.current_page(vp), 7);
                assert_eq!(tab.view.scroll[1], tab.view.layout.row_tops[7] - GAP);
                for _ in 0..7 {
                    screen_land(&mut app, &mut tx, false);
                }
                let tab = app.tab().unwrap();
                assert_eq!(tab.view.current_page(vp), 0);
                assert_eq!(tab.view.scroll[1], 0.0);
                app.fit(Fit::Width);
                let before = app.tab().unwrap().view.scroll[1];
                screen_land(&mut app, &mut tx, true);
                let after = app.tab().unwrap().view.scroll[1];
                assert_eq!(after - before, vp[1] - 40.0);

                // Three rapid steps while the first glides still land on the third row top.
                let mut app = screen_app(portrait.clone(), vp, 1.0, Arrange::default(), Fit::Page);
                for _ in 0..3 {
                    screen(&mut app, &mut tx, true);
                }
                land_key_scroll(&mut app);
                let tab = app.tab().unwrap();
                assert_eq!(tab.view.current_page(vp), 3, "chained steps smooth {smooth}");
                assert_eq!(tab.view.scroll[1], tab.view.layout.row_tops[3] - GAP, "chained steps land exact");

                // Two-up spreads, with and without a cover page.
                for cover in [false, true] {
                    let arrange = Arrange { per_row: 2, cover, r2l: false };
                    let vp = [1600.0, 900.0];
                    let mut app = screen_app(vec![Size::new(612.0, 792.0); 8], vp, 1.0, arrange, Fit::Page);
                    let layout = app.tab().unwrap().view.layout.clone();
                    let mut rows = Vec::new();
                    let mut i = 0;
                    while i < layout.len() {
                        let row = layout.row_of(i);
                        rows.push(row.start);
                        i = row.end;
                    }
                    let maxy = (layout.height - vp[1]).max(0.0);
                    let mut tx = rune::Tx::default();
                    for &start in &rows[1..] {
                        screen_land(&mut app, &mut tx, true);
                        let want = layout.row_tops[start] - GAP;
                        let got = app.tab().unwrap().view.scroll[1];
                        if want <= maxy {
                            assert_eq!(got, want, "cover {cover} down to {start}");
                        } else {
                            assert_eq!(got, maxy.round(), "cover {cover} bottom at {start}");
                        }
                    }
                    for &start in rows[..rows.len() - 1].iter().rev() {
                        screen_land(&mut app, &mut tx, false);
                        assert_eq!(app.tab().unwrap().view.scroll[1], layout.row_tops[start] - GAP, "cover {cover} up to {start}");
                    }
                    assert_eq!(app.tab().unwrap().view.scroll[1], 0.0);
                }

                // A tall page drops to the 40-point overlap step from its top, so it skips nothing.
                let vp = [1000.0, 900.0];
                let mut app = screen_app(vec![Size::new(612.0, 792.0), Size::new(612.0, 2000.0), Size::new(612.0, 792.0)], vp, 1.0, Arrange::default(), Fit::Page);
                screen_land(&mut app, &mut tx, true);
                let tall_top = app.tab().unwrap().view.scroll[1];
                assert_eq!(tall_top, app.tab().unwrap().view.layout.row_tops[1] - GAP);
                screen_land(&mut app, &mut tx, true);
                assert_eq!(app.tab().unwrap().view.scroll[1] - tall_top, vp[1] - 40.0);

                // Mixed-height rows: up moves strictly upward back to the top at 1.0 and 1.2.
                for scale in [1.0, 1.2] {
                    let vp = [1000.0, 900.0];
                    let sizes = vec![Size::new(612.0, 792.0), Size::new(612.0, 180.0), Size::new(612.0, 792.0), Size::new(612.0, 792.0)];
                    let mut app = screen_app(sizes, vp, scale, Arrange::default(), Fit::Page);
                    screen_land(&mut app, &mut tx, true);
                    let mut last = app.tab().unwrap().view.scroll[1];
                    assert!(last > 0.0, "down did not advance at {scale}");
                    for _ in 0..8 {
                        if last == 0.0 {
                            break;
                        }
                        screen_land(&mut app, &mut tx, false);
                        let now = app.tab().unwrap().view.scroll[1];
                        assert!(now < last, "up stalled or reversed at {scale}: {last} -> {now}");
                        last = now;
                    }
                    assert_eq!(last, 0.0, "up never returned to the top at {scale}");

                    let vp = [1000.0, 816.0];
                    let sizes = vec![Size::new(612.0, 792.0), Size::new(612.0, 100.0), Size::new(612.0, 792.0)];
                    let mut app = screen_app(sizes, vp, 1.0, Arrange::default(), Fit::Page);
                    app.tab_mut().unwrap().view.scroll[1] = 700.0;
                    let mut last = 700.0;
                    for _ in 0..8 {
                        if last == 0.0 {
                            break;
                        }
                        screen_land(&mut app, &mut tx, false);
                        let now = app.tab().unwrap().view.scroll[1];
                        assert!(now < last, "up from 700 reversed or stalled: {last} -> {now}");
                        last = now;
                    }
                    assert_eq!(last, 0.0);
                }

                // A thin row after fitting a wide page cannot deadlock or reverse on snappy steps.
                for scale in [1.0, 1.3] {
                    let vp = [800.0, 800.0];
                    let sizes = vec![Size::new(6120.0, 80.0), Size::new(612.0, 7920.0), Size::new(612.0, 7920.0)];
                    let mut app = screen_app(sizes, vp, scale, Arrange::default(), Fit::Page);
                    let mut last = 0.0;
                    for _ in 0..3 {
                        screen_land(&mut app, &mut tx, true);
                        let now = app.tab().unwrap().view.scroll[1];
                        assert!(now > last, "down stalled or reversed at {scale}: {last} -> {now}");
                        last = now;
                    }
                }
                let vp = [800.0, 800.0];
                let sizes = vec![Size::new(6120.0, 80.0), Size::new(612.0, 7920.0), Size::new(612.0, 7920.0)];
                let mut app = screen_app(sizes, vp, 1.0, Arrange::default(), Fit::Page);
                app.tab_mut().unwrap().view.scroll[1] = 23.0;
                screen_land(&mut app, &mut tx, true);
                assert!(app.tab().unwrap().view.scroll[1] > 23.0, "down reversed from 23 to {}", app.tab().unwrap().view.scroll[1]);
            });
        }
    }
}
