//! The command palette (⇧⌘P or ⌘K; ⋯ ▸ All commands…): every command of the registry
//! (`commands::all`) in a menu or the palette that can run now, with where it lives and its
//! shortcut, filtered as the query is typed. ↑ and ↓ move, Return runs, Esc or the shortcut again
//! closes it (`keymap.rs`'s Palette layer). Nothing is built until it opens. It's how every
//! command is reached where there's no menu bar.

use crate::app::App;
use crate::commands::{self, Command};
use crate::plugins::{self, Action, Hook};
use reader_i18n::t;
use rune::{El, TextEdit, Tx, col, el, icon, row, text, text_input};
use rune_kit::{Kit, ScrollBar};
use rune_theme_opencode::icons as ic;

#[derive(Default)]
pub struct Palette {
    pub open: bool,
    query: TextEdit,
    /// The highlighted row, in the filtered list.
    at: usize,
}

/// All commands…, its shortcut and ⌘K: opens the palette, or closes it.
pub fn open(s: &mut App, tx: &mut Tx) {
    if s.palette.open {
        return close(s);
    }
    s.custom.menu = None;
    s.palette = Palette {
        open: true,
        ..Default::default()
    };
    tx.focus_when_shown("palette-input", false);
}

pub fn close(s: &mut App) {
    s.palette.open = false;
}

/// How well `query` matches `name` (both lowercase), if at all: a substring best (at a word's
/// start better still), else the query's letters in order where each starts a word or follows the
/// last one ("ap" for Apply redactions, "rlf" for Rotate left), so a scatter of letters across
/// unrelated words doesn't match.
fn score(query: &str, name: &str) -> Option<i32> {
    if let Some(at) = name.find(query) {
        let word = at == 0 || !name[..at].ends_with(char::is_alphanumeric);
        return Some(1000 - at as i32 + if word { 200 } else { 0 });
    }
    let mut q = query.chars().filter(|c| !c.is_whitespace()).peekable();
    let (mut score, mut last, mut prev) = (0, None::<usize>, ' ');
    for (i, c) in name.chars().enumerate() {
        let start = !prev.is_alphanumeric();
        let next = last == Some(i.wrapping_sub(1));
        if q.peek() == Some(&c) && (start || next) {
            q.next();
            score += if next { 12 } else { 8 };
            last = Some(i);
        }
        prev = c;
    }
    q.peek().is_none().then_some(score - name.len() as i32)
}

/// How well `q` matches `e`'s `name` and menu `title`: its name or menu title, else its
/// comma-separated keywords at a -150 penalty so title matches always outrank keyword hits.
fn best_in(e: &Command, q: &str, name: &str, title: &str) -> Option<i32> {
    let titles = [name, title].into_iter().chain(e.submenu_title())
        .filter_map(|n| score(q, &n.trim_end_matches('…').to_lowercase()));
    let keywords = e.keywords().into_iter().flat_map(|k| k.split(',')).filter_map(|k| {
        let k = k.trim().to_lowercase();
        (!k.is_empty()).then(|| score(q, &k).map(|s| s - 150)).flatten()
    });
    titles.chain(keywords).max()
}

#[cfg(test)]
fn best(e: &Command, q: &str) -> Option<i32> {
    best_in(e, q, &e.name(), e.title())
}

fn best_for(s: &App, e: &Command, q: &str) -> Option<i32> {
    let name = e.name_for(s);
    best_in(e, q, &name, e.title_for(s))
}

/// A palette row: a built-in command or a plugin's command hook action.
enum Item {
    Builtin(&'static Command),
    Plugin(Action),
}

impl Item {
    fn key(&self) -> String {
        match self {
            Self::Builtin(e) => format!("cmd-{}", e.id()),
            Self::Plugin(action) => format!("cmd-plugin-{}", action.key),
        }
    }
}

/// The commands the query lists, best first (in the table's order with no query).
fn listed(s: &App) -> Vec<Item> {
    let all = || {
        commands::all()
            .iter()
            .filter(|e| e.is_command() && e.in_palette() && e.id() != "all-commands" && e.is_enabled(s))
    };
    let query = s.palette.query.text.trim();
    if query.is_empty() {
        let mut list: Vec<Item> = all().map(Item::Builtin).collect();
        list.extend(plugins::actions(s, Hook::Command).into_iter().map(Item::Plugin));
        return list;
    }
    let q = query.to_lowercase();
    let mut hits: Vec<(i32, Item)> = all().filter_map(|e| best_for(s, e, &q).map(|n| (n, Item::Builtin(e)))).collect();
    for action in plugins::actions(s, Hook::Command) {
        if let Some(n) = score(&q, &action.label.to_lowercase()) {
            hits.push((n, Item::Plugin(action)));
        }
    }
    hits.sort_by_key(|h| -h.0);
    hits.into_iter().map(|h| h.1).collect()
}

fn run_builtin(s: &mut App, e: &'static Command, tx: &mut Tx) {
    close(s);
    e.run(s, tx);
}

fn run_plugin(s: &mut App, action: &Action, tx: &mut Tx) {
    close(s);
    plugins::invoke(s, action, tx);
}

/// ↑ and ↓: the row before or after highlighted, round the ends.
pub fn step(s: &mut App, tx: &mut Tx, forward: bool) {
    let list = listed(s);
    let n = list.len();
    if n == 0 {
        return;
    }
    let at = s.palette.at.min(n - 1);
    let to = if forward { (at + 1) % n } else { (at + n - 1) % n };
    s.palette.at = to;
    tx.scroll_into_view(list[to].key());
}

/// Return: the highlighted command.
pub fn run_current(s: &mut App, tx: &mut Tx) {
    let list = listed(s);
    let at = s.palette.at.min(list.len().saturating_sub(1));
    if let Some(item) = list.get(at) {
        match item {
            Item::Builtin(e) => run_builtin(s, e, tx),
            Item::Plugin(action) => run_plugin(s, action, tx),
        }
    }
}

/// The palette over the window, while it's open: the query, then the commands, as OpenCode's
/// (its large dialog): the window dimmed by the kit's scrim, the card centred across it, 680 wide
/// and up to 600 tall with 16 to spare at the sides and 48 above and below (16 on narrow screens), its top where a card
/// that tall would be centred so it grows down as rows come. Nothing animates, as in OpenCode.
/// `window`: the window's size, once laid out.
pub fn layer(s: &App, k: &Kit, window: Option<[f32; 2]>, layer: &mut Vec<El>) {
    if !s.palette.open {
        return;
    }
    let c = &k.c;
    let list = listed(s);
    let [win_w, win_h] = window.unwrap_or([1280.0, 820.0]);
    let w = (win_w - 32.0).clamp(0.0, 680.0);
    // The shortcuts in one column, as wide as the longest listed (so the places line up too).
    let keys_w = list
        .iter()
        .filter_map(|item| match item {
            Item::Builtin(e) => Some(crate::keymap::label(e.id()).chars().count()),
            Item::Plugin(_) => None,
        })
        .max()
        .map_or(40.0, |n| (n as f32 * 6.5).clamp(40.0, 120.0));
    // Reserve 240 for name and group, 78 for padding, icon and gaps, and up to
    // 120 for shortcuts. Filtering must not flip between one and two lines.
    let compact = w < 240.0 + 78.0 + 120.0;
    let max_h = (win_h - if compact { 32.0 } else { 96.0 }).clamp(0.0, 600.0);
    let top = (win_h - max_h) / 2.0;
    // The list as tall as fits under the field (6, 28, then the hairline's 6 and 2).
    let list_h = (max_h - 42.0).max(0.0);
    let at = s.palette.at.min(list.len().saturating_sub(1));
    let name = t::all_commands().trim_end_matches('…').trim_end().to_string();
    // An input's 13 on a 16 line, as tall as its line: the row centres it, the glyph, the
    // placeholder, the text and the caret on one line (a taller box drew its line at the top).
    let input = text_input(&s.palette.query, k.ty.ui_compact)
        .key("palette-input")
        .single_line()
        .label(name.clone())
        // The highlighted row, as a screen reader hears it while focus stays in the field.
        .active_descendant(list.get(at).map_or_else(String::new, Item::key))
        .placeholder(t::search_commands().to_string(), c.text_muted)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .color(c.text_base)
        .caret(c.text_base, k.selection())
        .on_edit(|s: &mut App| &mut s.palette.query)
        .on_input_change(|s: &mut App, _tx: &mut Tx| s.palette.at = 0);
    let empty = list.is_empty();
    let rows = list.into_iter().enumerate().map(move |(i, item)| {
        let key = item.key();
        let (name, group, keys, glyph, action) = match item {
            Item::Builtin(e) => {
                let glyph = if e.id() == "dark-pages" {
                    icon(if s.dark_pages() { &ic::CHECK } else { &ic::APPEARANCE }, 16.0).color(c.icon_base)
                } else {
                    e.tool.map_or_else(|| el().size(16.0, 16.0), |(_, g)| icon(g, 16.0).color(c.icon_base))
                };
                let action = row().on_press(move |s: &mut App, tx: &mut Tx| run_builtin(s, e, tx));
                (e.name_for(s), e.group(), crate::keymap::label(e.id()), glyph, action)
            }
            Item::Plugin(plugin) => {
                let label = plugin.label.clone();
                let action = row().on_press(move |s: &mut App, tx: &mut Tx| run_plugin(s, &plugin, tx));
                (label, t::plugins_title().to_string(), String::new(), icon(&ic::EXTENSIONS, 16.0).color(c.icon_base), action)
            }
        };
        let r = action.key(key).role("option").label(name.clone()).w_full().px(10.0).gap(10.0).center_y().radius(k.radius.md).child(glyph);
        let title = text(name).font(k.ty.ui).color(c.text_base);
        let place = text(group).font(k.ty.small).color(c.text_muted);
        let chord = text(keys).font(k.ty.small.features(crate::chrome::TNUM)).color(c.text_muted).dir(rune::Direction::Ltr).align(rune::Align::End);
        // At high text scales the shortcut column alone can take half the row. Keep
        // the full command on its own line and its location and shortcut together below.
        let r = if compact {
            let details = row().w_full().gap(8.0).center_y()
                .child(place.wrap_anywhere().grow(1.0).shrink().min_w(0.0))
                .child(chord.wrap_anywhere().shrink().min_w(0.0));
            r.py(6.0).child(col().grow(1.0).shrink().min_w(0.0).gap(2.0)
                .child(title.w_full().wrap_anywhere()).child(details))
        } else {
            r.h(32.0).child(title.truncate().grow(1.0).shrink().min_w(0.0)).child(place).child(chord.w(keys_w))
        };
        let r = if i == at { r.fill(c.pressed).focus_selected(true) } else { r };
        k.interactive(r)
    });
    let body = if empty {
        col().child(
            text(t::no_commands())
                .font(k.ty.ui)
                .color(c.text_muted)
                .py(20.0)
                .w_full()
                .align(rune::Align::Center),
        )
    } else {
        col()
            .key("palette-list")
            .role("listbox")
            .w_full()
            .max_h(list_h)
            .px(6.0)
            .pt(4.0)
            .pb(6.0)
            .scroll(rune::ScrollSpec::default())
            .scroll_edge_fade(12.0)
            .scroll_margin(12.0)
            .children(rows)
            .scroll_bar(k)
    };
    let card = col()
        .key("palette")
        .role("dialog")
        .label(name)
        .w(w)
        .max_h(max_h)
        .radius(12.0)
        .fill(c.bg_base)
        .clip_rounded(12.0)
        // Modal: the window behind it inert and hidden from a screen reader, a press outside or Esc
        // closes it, and focus goes back where it was (it fell to the window's last control).
        .modal(true, close)
        // OpenCode's palette (`switcher-search`): a 28 pt field 6 in from the card, the glyph 6 in
        // and 6 from the text, a hairline 6 under it and 2 over the list (whose rows start 4 lower).
        .child(
            col().key("palette-search").w_full().pt(6.0).px(6.0).child(
                row()
                    .key("palette-field")
                    .h(28.0)
                    .px(6.0)
                    .gap(6.0)
                    .center_y()
                    .child(icon(&ic::MAGNIFYING_GLASS, 16.0).color(c.icon_muted))
                    .child(input),
            ),
        )
        .child(rune::hairline(c.border_muted).w_full().mt(6.0).mb(2.0))
        .child(body);
    // The scrim under it, as the kit's dialogs have (OpenCode's `overlay-simple-overlay-scrim`).
    layer.push(
        el().key("palette-scrim")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(c.scrim)
            .a11y_hidden(),
    );
    layer.push(k.elevate(card, &k.elevation.overlay).absolute((win_w - w) / 2.0, top));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn narrow_palette_keeps_command_names_and_keyboard_selection_visible() {
        let size = (480.0, 360.0);
        let mut rt = crate::build_headless_app(size).headless_runtime(size, rune::Env::new(false, 2.0));
        let frame = 1.0 / 60.0;
        rt.frame(frame);
        rt.set_system_text_scale(1.5);
        rt.frame(frame);
        rt.update(open);
        for _ in 0..3 {
            rt.frame(frame);
        }
        let elements = rt.elements();
        let mut checked = 0;
        for option in elements.iter().filter(|e| e.role == "option" && e.path.contains("/palette-list/")) {
            let prefix = format!("{}/", option.path);
            let title = elements.iter().find(|e| e.path.starts_with(&prefix) && e.text == option.label).expect("command name");
            assert!(!title.text_cut, "truncated command: {:?}", title.text);
            assert!(title.rect[0] >= option.rect[0] && title.rect[0] + title.rect[2] <= option.rect[0] + option.rect[2] + 0.5);
            checked += 1;
        }
        assert!(checked > 4);
        // Up from the first command wraps to the last, well outside the initial viewport.
        let last = listed(&rt.state).last().unwrap().key();
        rt.key(rune::KeyEvent { key: rune::Key::Up, mods: rune::Mods::default() });
        for _ in 0..4 {
            rt.frame(frame);
        }
        let viewport = rt.presented("palette-list").unwrap().0;
        let row = rt.presented(&last).unwrap().0;
        assert!(row[1] >= viewport[1] - 0.5 && row[1] + row[3] <= viewport[1] + viewport[3] + 0.5, "{row:?} outside {viewport:?}");
    }

    fn matches(query: &str) -> Vec<&'static str> {
        let q = query.trim().to_lowercase();
        let mut hits: Vec<(i32, &'static Command)> = commands::all()
            .iter()
            .filter(|e| e.is_command() && e.in_palette() && e.id() != "all-commands")
            .filter_map(|e| best(e, &q).map(|n| (n, e)))
            .collect();
        hits.sort_by_key(|h| -h.0);
        hits.into_iter().map(|h| h.1.id()).collect()
    }

    fn first(query: &str) -> &'static str {
        matches(query).first().copied().unwrap_or("")
    }

    #[test]
    fn keywords_find_the_standards_commands() {
        assert_eq!(first("pdf/ua"), "check-accessibility");
        assert_eq!(first("alt text"), "repair-accessibility");
        assert_eq!(first("prop"), "properties");
    }

    #[cfg(any(feature = "ocr-native", target_arch = "wasm32"))]
    #[test]
    fn ocr_alias_finds_save_searchable_pdf_and_ocr_commands() {
        let expected: Vec<&str> = if cfg!(feature = "ocr-native") {
            vec!["recognise-text-on-this-page", "recognise-all-pages", "save-searchable-pdf"]
        } else {
            vec!["recognise-all-pages", "save-searchable-pdf"]
        };
        for query in ["ocr", "OCR", "text recognition", "optical character recognition", "recognize"] {
            let got = matches(query);
            assert!(got.len() >= expected.len(), "{query:?}: {got:?}");
            assert_eq!(&got[..expected.len()], expected.as_slice(), "{query:?}: {got:?}");
        }
        assert_eq!(first("ocr pdf"), "save-searchable-pdf");
        assert_eq!(first("text layer"), "save-searchable-pdf");
        assert_eq!(first("make searchable"), "save-searchable-pdf");
        assert_eq!(first("recognize all"), "recognise-all-pages");
        if cfg!(feature = "ocr-native") {
            assert_eq!(first("recognize this page"), "recognise-text-on-this-page");
        }

        // Through `listed()` with a real open scanned page and uppercase "OCR" typed in.
        #[cfg(feature = "fs")]
        {
            let dir = std::env::temp_dir().join(format!("reader-palette-ocr-test-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("scan.pdf");
            let mut pdf = Vec::new();
            let mut offs = Vec::new();
            pdf.extend_from_slice(b"%PDF-1.4\n");
            let objs: [&[u8]; 5] = [
                b"<< /Type /Catalog /Pages 2 0 R >>",
                b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << /XObject << /Im1 5 0 R >> >> /Contents 4 0 R >>",
                b"<< /Length 30 >>\nstream\nq 100 0 0 100 0 0 cm /Im1 Do Q\nendstream",
                b"<< /Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length 1 >>\nstream\n\x7f\nendstream",
            ];
            for (i, body) in objs.iter().enumerate() {
                offs.push(pdf.len());
                pdf.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
                pdf.extend_from_slice(body);
                pdf.extend_from_slice(b"\nendobj\n");
            }
            let xref = pdf.len();
            pdf.extend_from_slice(b"xref\n0 6\n0000000000 65535 f \n");
            for off in offs {
                pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
            }
            pdf.extend_from_slice(format!("trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes());
            std::fs::write(&path, pdf).unwrap();

            let mut app = crate::app::init_headless();
            app.open_path(path);
            let doc = app.tab().and_then(|t| t.doc.clone()).expect("opened scan");
            let _ = doc.text_page(0);
            app.palette.open = true;
            app.palette.query.text = "OCR".into();
            let ids: Vec<String> = listed(&app).into_iter().map(|i| i.key()).collect();
            assert!(!ids.iter().any(|k| k == "cmd-save-searchable-pdf"), "should stay hidden before any OCR layer exists: {ids:?}");
            assert!(ids.iter().any(|k| k == "cmd-recognise-all-pages"), "listed: {ids:?}");
            // Once an OCR layer exists on the document, Save searchable PDF becomes available.
            doc.set_ocr(0, reader_core::OcrPage { engine: "test".into(), ms: 1.0, regions: Vec::new(), lines: Vec::new() }).unwrap();
            let ids_after: Vec<String> = listed(&app).into_iter().map(|i| i.key()).collect();
            assert!(ids_after.iter().any(|k| k == "cmd-save-searchable-pdf"), "listed after OCR: {ids_after:?}");
            if cfg!(feature = "ocr-native") {
                assert!(ids.iter().any(|k| k == "cmd-recognise-text-on-this-page"), "listed: {ids:?}");
            }
            drop(app);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
