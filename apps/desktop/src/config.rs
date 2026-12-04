//! The person's preferences, in one file they can read, edit, back up and copy to another
//! computer: `settings.toml` in the config folder (`AppDirs::config`: `~/Library/Application
//! Support/<id>`, `%APPDATA%\<id>`, `$XDG_CONFIG_HOME/<id>`). Only what differs from the
//! defaults is written, so a copied file works on another machine and picks up new defaults.
//! Machine state (offers shown, debug logs, scanners, the session) stays out of it: `state`.
//!
//! Read once, the first time a setting is asked for (a few hundred bytes: microseconds, written
//! to stderr with `READER_TRACE`), and again when the window comes back if the file changed meanwhile (`reload`, one
//! `stat`). Every change rewrites it through a temporary file and a rename, so a crash leaves the
//! old file or the new. `toml_edit` keeps the person's comments, order and any entry this
//! version doesn't know. A file that doesn't read is never written over (the defaults apply until
//! it's fixed), and an entry of the wrong kind is ignored and kept; Settings says which
//! (`problems`). `version` is written once and isn't migrated before the first release.
//!
//! ```toml
//! version = 1
//! language = "de"
//! theme-color = "rose"
//!
//! [reading]
//! size = 2
//!
//! [shortcuts]          # every platform: "mod" is ⌘ on macOS, Ctrl elsewhere
//! go-to-page = "mod+alt+g"
//!
//! [shortcuts.macos]    # one platform, over [shortcuts]
//! print = "none"
//! ```

use reader_i18n::t;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};
use std::time::SystemTime;
use toml_edit::{DocumentMut, Item, Table, Value};

pub const FILE: &str = "settings.toml";
const VERSION: i64 = 1;

/// What each known setting holds (`problems`). `shortcuts` is checked by the keymap.
const KNOWN: &[(&str, Kind)] = &[
    ("version", Kind::Integer),
    ("language", Kind::Text),
    ("theme-color", Kind::Text),
    ("reading.size", Kind::Integer),
    ("reading.sans", Kind::Switch),
    ("reading.theme", Kind::Text),
    ("toolbar.tools", Kind::List),
    ("toolbar.labels", Kind::Switch),
    ("agents.opencode", Kind::Switch),
    // Off by default by the owner's decision: agents are opt-in (`agents::pref`).
    ("agents.local", Kind::Switch),
    // `stable` or `dev`; unset, the build's own (src/updater).
    ("updates.channel", Kind::Text),
    // Off: a new version waits for Update now (src/updater).
    ("updates.download", Kind::Switch),
    // `quit`, `ask` or `now`: when a downloaded update installs (src/updater).
    ("updates.install", Kind::Text),
];

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Integer,
    Text,
    Switch,
    List,
}

struct Config {
    doc: DocumentMut,
    /// Why the file doesn't read, when it doesn't: nothing is written over it.
    broken: Option<String>,
    /// The file's modified time when it was read or written, to tell when it changed on disk.
    modified: Option<SystemTime>,
}

/// Where the file is (or will be), when the platform has a config folder.
pub fn path() -> Option<PathBuf> {
    crate::app::app_dirs().map(|d| d.config().join(FILE))
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// The document, or where and why it doesn't read ("line 3: unclosed table, expected `]`").
fn parse(text: &str) -> Result<DocumentMut, String> {
    text.parse::<DocumentMut>().map_err(|e| match e.span() {
        Some(at) => format!("line {}: {}", text[..at.start.min(text.len())].matches('\n').count() + 1, e.message()),
        None => e.message().to_string(),
    })
}

fn read() -> Config {
    let t0 = rune::time::now();
    let Some(path) = path() else { return Config { doc: DocumentMut::new(), broken: None, modified: None } };
    let (doc, broken) = match std::fs::read_to_string(&path) {
        Ok(text) => match parse(&text) {
            Ok(doc) => (doc, None),
            Err(why) => {
                tracing::warn!("{} doesn't read, using the defaults until it's fixed: {why}", path.display());
                (DocumentMut::new(), Some(why))
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (DocumentMut::new(), None),
        Err(e) => {
            tracing::warn!("can't read {}: {e}", path.display());
            (DocumentMut::new(), Some(e.to_string()))
        }
    };
    // Read before the log starts (the language is picked first): the time goes to stderr.
    if std::env::var_os(crate::brand::env_var("TRACE")).is_some() {
        eprintln!("trace: {FILE} read in {} µs", t0.elapsed().as_micros());
    }
    Config { doc, broken, modified: modified(&path) }
}

fn config() -> &'static RwLock<Config> {
    static CONFIG: OnceLock<RwLock<Config>> = OnceLock::new();
    CONFIG.get_or_init(|| RwLock::new(read()))
}

fn with<R>(f: impl FnOnce(&Config) -> R) -> R {
    f(&config().read().unwrap_or_else(|e| e.into_inner()))
}

/// The item at a dotted key ("reading.size").
fn item<'a>(doc: &'a DocumentMut, key: &str) -> Option<&'a Item> {
    key.split('.').try_fold(doc.as_item(), |it, part| it.get(part))
}

fn value<T>(key: &str, f: impl FnOnce(&Value) -> Option<T>) -> Option<T> {
    with(|c| item(&c.doc, key).and_then(Item::as_value).and_then(f))
}

pub fn string(key: &str) -> Option<String> {
    value(key, |v| v.as_str().map(str::to_owned))
}

pub fn integer(key: &str) -> Option<i64> {
    value(key, Value::as_integer)
}

pub fn switch(key: &str) -> Option<bool> {
    value(key, Value::as_bool)
}

/// A list of text, when every entry is text.
pub fn list(key: &str) -> Option<Vec<String>> {
    value(key, |v| v.as_array()?.iter().map(|x| x.as_str().map(str::to_owned)).collect())
}

/// A table's text entries, in the file's order (the others are the keymap's `problems`).
pub fn entries(key: &str) -> Vec<(String, String)> {
    with(|c| item(&c.doc, key).and_then(Item::as_table_like).map_or_else(Vec::new, |t| t.iter().filter_map(|(k, v)| Some((k.to_string(), v.as_str()?.to_string()))).collect()))
}

/// Sets `key` (`None` removes it, and a table it leaves empty), and saves the file.
pub fn set(key: &str, v: Option<impl Into<Value>>) {
    let Ok(mut c) = config().write() else { return };
    if c.doc.is_empty() && v.is_some() {
        c.doc.insert("version", toml_edit::value(VERSION));
    }
    let parts: Vec<&str> = key.split('.').collect();
    let Some((leaf, tables)) = parts.split_last() else { return };
    match v {
        Some(v) => {
            let mut at: &mut Table = c.doc.as_table_mut();
            for part in tables {
                let entry = at.entry(part).or_insert_with(|| {
                    let mut t = Table::new();
                    t.set_implicit(true);
                    Item::Table(t)
                });
                let Some(t) = entry.as_table_mut() else {
                    tracing::warn!("can't set {key}: {part} in {FILE} isn't a table");
                    return;
                };
                at = t;
            }
            at.insert(leaf, toml_edit::value(v));
        }
        None => remove(c.doc.as_table_mut(), &parts),
    }
    save(&mut c);
}

/// Removes the entry at `parts`, then each table that leaves empty.
fn remove(t: &mut Table, parts: &[&str]) {
    match parts {
        [] => {}
        [leaf] => {
            t.remove(leaf);
        }
        [head, rest @ ..] => {
            if let Some(inner) = t.get_mut(head).and_then(Item::as_table_mut) {
                remove(inner, rest);
                if inner.is_empty() {
                    t.remove(head);
                }
            }
        }
    }
}

/// A list of text, for `set`.
pub fn array<'a>(items: impl IntoIterator<Item = &'a str>) -> toml_edit::Array {
    items.into_iter().collect()
}

fn save(c: &mut Config) {
    if let Some(why) = &c.broken {
        tracing::warn!("not saving {FILE}: it doesn't read ({why})");
        return;
    }
    let Some(path) = path() else { return };
    match write(&path, c.doc.to_string().as_bytes()) {
        Ok(()) => c.modified = modified(&path),
        Err(e) => tracing::warn!("can't save {}: {e}", path.display()),
    }
}

/// `bytes` to `path` through a temporary file beside it and a rename.
fn write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("toml.{}.tmp", std::process::id()));
    std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, path)).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// The window came back: the file again if it changed on disk since it was read or written.
/// True when it did, for the app to apply what's in it.
pub fn reload() -> bool {
    let Some(path) = path() else { return false };
    let now = modified(&path);
    if with(|c| c.modified == now) {
        return false;
    }
    let fresh = read();
    *config().write().unwrap_or_else(|e| e.into_inner()) = fresh;
    tracing::info!("{} changed on disk, read again", path.display());
    true
}

/// The file `from` in place of this one, if it reads (why not, else). The app applies it next.
pub fn import(text: &str) -> Result<(), String> {
    let doc = parse(text)?;
    // Without `fs` (the browser, which gives the app no folder) the settings last the page.
    let modified = match path() {
        Some(path) => {
            write(&path, text.as_bytes()).map_err(|e| e.to_string())?;
            modified(&path)
        }
        None if !cfg!(feature = "fs") => None,
        None => return Err(t::settings_file_no_folder().to_string()),
    };
    *config().write().unwrap_or_else(|e| e.into_inner()) = Config { doc, broken: None, modified };
    Ok(())
}

/// The file as it is now, `version` alone while everything is the default.
fn contents(c: &Config) -> String {
    if c.doc.is_empty() { format!("version = {VERSION}\n") } else { c.doc.to_string() }
}

/// The file as it is now, for a copy of it.
pub fn export() -> String {
    with(contents)
}

/// The file, written (`version` alone) if nothing has been set yet, to show it to the person.
pub fn ensure() -> Option<PathBuf> {
    let path = path()?;
    if !path.exists() && with(|c| c.broken.is_none()) {
        let text = with(contents);
        if let Err(e) = write(&path, text.as_bytes()) {
            tracing::warn!("can't write {}: {e}", path.display());
        }
    }
    Some(path)
}

/// What in the file is ignored, in words: the whole file when it doesn't read, else each entry
/// that isn't a setting or holds the wrong kind of value. Shortcuts are the keymap's to check.
pub fn problems() -> Vec<String> {
    with(|c| {
        if let Some(why) = &c.broken {
            return vec![t::settings_file_broken(FILE, why.as_str())];
        }
        let mut out = Vec::new();
        if let Some(v) = item(&c.doc, "version").and_then(Item::as_integer).filter(|v| *v != VERSION) {
            out.push(t::settings_file_version(FILE, v.to_string()));
        }
        visit(c.doc.as_table(), "", &mut |key: String, it: &Item| {
            if key == "shortcuts" || key.starts_with("shortcuts.") {
                return;
            }
            let Some(&(_, kind)) = KNOWN.iter().find(|(k, _)| *k == key) else {
                // A table of known settings ("reading") is looked into, not reported.
                if !(it.is_table_like() && KNOWN.iter().any(|(k, _)| k.starts_with(&format!("{key}.")))) {
                    out.push(t::settings_file_unknown(key.as_str()));
                }
                return;
            };
            let v = it.as_value();
            let fits = match kind {
                Kind::Integer => v.is_some_and(Value::is_integer),
                Kind::Text => v.is_some_and(Value::is_str),
                Kind::Switch => v.is_some_and(Value::is_bool),
                Kind::List => v.and_then(Value::as_array).is_some_and(|a| a.iter().all(Value::is_str)),
            };
            if !fits {
                out.push(match kind {
                    Kind::Integer => t::settings_file_not_number(key.as_str()),
                    Kind::Text => t::settings_file_not_text(key.as_str()),
                    Kind::Switch => t::settings_file_not_switch(key.as_str()),
                    Kind::List => t::settings_file_not_list(key.as_str()),
                });
            }
        });
        out
    })
}

/// Every entry under `t` by dotted key, a table before what's in it.
fn visit(t: &Table, prefix: &str, f: &mut impl FnMut(String, &Item)) {
    for (k, it) in t.iter() {
        let key = if prefix.is_empty() { k.to_string() } else { format!("{prefix}.{k}") };
        f(key.clone(), it);
        if let Some(inner) = it.as_table() {
            visit(inner, &key, f);
        }
    }
}

/// The machine's own state, kept apart from the settings: `state.json` in the state folder
/// (offers shown, the debug logs switch, scanners), in memory where there's no such folder.
pub fn state() -> rune::prefs::Prefs {
    match crate::app::app_dirs() {
        Some(d) => rune::prefs::Prefs::at(d.state().join("state.json")),
        None => rune::prefs::Prefs::memory(),
    }
}
