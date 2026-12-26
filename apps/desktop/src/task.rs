//! A tool asked for before there's a PDF: the browser app's `?tool=` address (the site's pages for
//! one job, such as Merge and Reduce file size, open it so). The start screen's card names the job
//! until a PDF opens, and the tool runs as soon as that PDF is on screen. Merging and making a PDF
//! from images need no open document: their pickers open from the card (a browser opens a file
//! picker only for a press, never as the page loads).

use crate::app::App;
use crate::commands;
use reader_i18n::t;
use rune::Tx;

/// A tool with an address.
#[derive(Debug)]
pub struct Task {
    /// Its name in the address, which the site and other pages link to: never changed.
    pub slug: &'static str,
    /// The command it runs.
    pub command: &'static str,
    /// The start screen's card while it waits.
    pub headline: fn() -> &'static str,
    /// It works on an open document; else it opens files itself.
    pub on_document: bool,
}

const fn on(slug: &'static str, command: &'static str, headline: fn() -> &'static str) -> Task {
    Task { slug, command, headline, on_document: true }
}

const fn from_files(slug: &'static str, command: &'static str, headline: fn() -> &'static str) -> Task {
    Task { slug, command, headline, on_document: false }
}

const MERGE: &str = "merge-pdfs";
const IMAGES: &str = "create-pdf-from-images";

pub static ALL: [Task; 17] = [
    from_files("merge", MERGE, t::task_merge),
    from_files("images-to-pdf", IMAGES, t::task_images_to_pdf),
    on("split", "split", t::task_split),
    on("compress", "reduce", t::task_compress),
    on("sign", "sign", t::task_sign),
    on("redact", "redact", t::task_redact),
    // Checking starts with a search for the words that should be gone.
    on("check-redaction", "find", t::task_check_redaction),
    on("edit", "edit-text", t::task_edit),
    on("pdf-to-word", "export-word", t::task_word),
    on("pdf-to-excel", "export-excel", t::task_excel),
    on("export-images", "export-images", t::task_export_images),
    on("flatten", "flatten-forms-and-markup", t::task_flatten),
    on("metadata", "remove-metadata", t::task_metadata),
    on("encrypt", "encrypt", t::task_encrypt),
    on("booklet", "make-booklet", t::task_booklet),
    on("watermark", "stamp", t::task_watermark),
    on("pdfa", "save-as-pdfa", t::task_pdfa),
];

/// The task in an address's query (`?tool=compress`), or None: no `tool`, or one we don't have,
/// which starts the app as usual.
pub fn from_query(query: &str) -> Option<&'static Task> {
    let slug = query.trim_start_matches('?').split('&').find_map(|pair| pair.strip_prefix("tool="))?;
    ALL.iter().find(|t| t.slug == slug)
}

/// `query` without its `tool`, the rest as it was.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn without(query: &str) -> String {
    let rest: Vec<&str> = query.trim_start_matches('?').split('&').filter(|pair| !pair.is_empty() && !pair.starts_with("tool=")).collect();
    if rest.is_empty() { String::new() } else { format!("?{}", rest.join("&")) }
}

/// The task this launch was asked for: the address's, or for a run without a browser (checking the
/// start screen headless) `READER_TOOL`'s.
pub fn launch(s: &mut App) {
    #[cfg(target_arch = "wasm32")]
    let query = web::query();
    #[cfg(not(target_arch = "wasm32"))]
    let query = std::env::var(crate::brand::env_var("TOOL")).map(|slug| format!("?tool={slug}")).unwrap_or_default();
    if let Some(task) = from_query(&query) {
        arm(s, task);
    }
}

/// `task` waits on the start screen for its PDF; with documents open, in a Start tab.
pub fn arm(s: &mut App, task: &'static Task) {
    if !s.tabs.is_empty() && !s.start_active() {
        s.new_start_tab(None);
    }
    s.start.task = Some(task);
    s.mark_dirty();
}

/// The start screen is in view: the empty window, or a Start tab (a split's chooser is its own).
fn in_view(s: &App) -> bool {
    (s.tabs.is_empty() || s.start_active()) && !crate::split::choosing(s)
}

/// The task the start screen in view names.
pub fn waiting(s: &App) -> Option<&'static Task> {
    s.start.task.filter(|_| in_view(s))
}

/// Cancel, and Esc: the start screen as usual.
pub fn cancel(s: &mut App) {
    s.start.task = None;
    forget();
    s.mark_dirty();
}

/// The card's press and its button: the picker the task needs.
pub fn choose(s: &mut App, task: &'static Task, tx: &mut Tx) {
    match commands::by_id(task.command).filter(|_| !task.on_document) {
        Some(c) => c.run(s, tx),
        None => commands::open_dialog(tx),
    }
}

/// A file is opening (`App::open_path`): the task its tab is to run. From the start screen it's the
/// one waiting there. Over a tab whose own hasn't run yet, that one: of several files chosen at
/// once the last is in front, and a file that couldn't be opened leaves its task to the next.
pub fn take(s: &mut App) -> Option<&'static Task> {
    if in_view(s) {
        let task = s.start.task.take()?;
        forget();
        return Some(task).filter(|t| t.on_document);
    }
    s.tab_mut()?.task.take()
}

/// The task of the tab in front, once its document is laid out.
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let Some(tab) = s.tab_mut().filter(|t| t.task.is_some() && t.doc.is_some()) else { return false };
    if !tab.view.placed {
        tx.wake_after(std::time::Duration::from_millis(16));
        return false;
    }
    let name = tab.title.clone();
    let Some(c) = tab.task.take().and_then(|t| commands::by_id(t.command)) else { return false };
    if c.is_enabled(s) {
        c.run(s, tx);
    } else {
        s.edit.error = match c.id() {
            "split" => Some(t::task_split_one_page(name)),
            "flatten-forms-and-markup" => Some(t::task_flatten_nothing(name)),
            _ => None,
        };
    }
    true
}

/// Files dropped on the start screen while it waits for them: PDFs to merge or images to make a PDF
/// of go to that dialog rather than opening. False for any other drop.
#[cfg(feature = "fs")]
pub fn dropped(s: &mut App, files: &[std::path::PathBuf]) -> bool {
    let pdfs: Vec<std::path::PathBuf> = files.iter().filter(|f| crate::files::is_pdf_file(f)).cloned().collect();
    // Images dropped here make a PDF already, whatever waits (lib.rs).
    if waiting(s).is_none_or(|t| t.command != MERGE) || pdfs.is_empty() {
        return false;
    }
    crate::edit::split_merge::merge_files(s, pdfs);
    true
}

/// What a drop in the browser is for, whose files are read before they're handed over.
#[cfg(not(feature = "fs"))]
pub fn drop_for(s: &App) -> Option<fn(&mut App, Vec<std::path::PathBuf>)> {
    match waiting(s)?.command {
        MERGE => Some(crate::edit::split_merge::merge_files),
        IMAGES => Some(crate::edit::split_merge::from_images),
        _ => None,
    }
}

/// Done with (its PDF opened, or cancelled): the address without it, so loading the page again
/// doesn't ask again.
fn forget() {
    #[cfg(target_arch = "wasm32")]
    web::forget();
}

#[cfg(target_arch = "wasm32")]
mod web {
    use js_sys::{Function, Reflect};
    use wasm_bindgen::{JsCast, JsValue};

    fn of(v: &JsValue, name: &str) -> Option<JsValue> {
        Reflect::get(v, &JsValue::from_str(name)).ok()
    }

    fn part(name: &str) -> String {
        of(&js_sys::global(), "location").and_then(|l| of(&l, name)).and_then(|v| v.as_string()).unwrap_or_default()
    }

    pub fn query() -> String {
        part("search")
    }

    pub fn forget() {
        let (query, path, hash) = (query(), part("pathname"), part("hash"));
        if super::from_query(&query).is_none() {
            return;
        }
        let Some(history) = of(&js_sys::global(), "history") else { return };
        let Some(replace) = of(&history, "replaceState").and_then(|f| f.dyn_into::<Function>().ok()) else { return };
        let _ = replace.call3(&history, &JsValue::NULL, &JsValue::from_str(""), &JsValue::from_str(&format!("{path}{}{hash}", super::without(&query))));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The addresses the site links to each name a command this build has, and any other starts the
    /// app as usual.
    #[test]
    fn addresses_name_real_commands() {
        for task in &ALL {
            assert!(std::ptr::eq(from_query(&format!("?view=desktop&tool={}", task.slug)).unwrap(), task));
            assert!(commands::by_id(task.command).is_some(), "{} runs {}, which isn't a command", task.slug, task.command);
        }
        for query in ["", "?", "?tool=", "?tool=nope", "?tool=Merge", "?tools=merge", "?state=tool=merge"] {
            assert!(from_query(query).is_none(), "{query}");
        }
        assert_eq!(without("?view=desktop&tool=merge&x=1"), "?view=desktop&x=1");
        assert_eq!(without("?tool=merge"), "");
    }

    /// Asked for before there's a PDF, a tool waits on the start screen, runs once on the PDF opened
    /// there and never on another; cancelled, or with one that can't be opened, it doesn't run.
    #[cfg(feature = "fs")]
    #[test]
    fn a_waiting_tool_runs_once_on_the_pdf_it_waited_for() {
        let dir = std::env::temp_dir().join(format!("reader-task-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = |name: &str, bytes: &[u8]| {
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        let pdf = reader_ops::edit::new_blank(2, [300.0, 300.0]).unwrap().to_bytes(&Default::default()).unwrap();
        let (a, b, bad) = (file("a.pdf", &pdf), file("b.pdf", &pdf), file("bad.pdf", b"not a pdf"));

        let mut rt = crate::build_headless_app(crate::WINDOW).headless_runtime(crate::WINDOW, rune::Env::new(false, 1.0));
        let settle = |rt: &mut rune::Runtime<App>| (0..4).for_each(|_| {
            rt.frame(1.0 / 60.0);
        });
        let compress = from_query("?tool=compress").unwrap();
        // A test run's filter reads as a file to open.
        rt.state.tabs.clear();
        settle(&mut rt);

        // Cancelled: the next PDF only opens.
        arm(&mut rt.state, compress);
        settle(&mut rt);
        rt.click("task-cancel");
        assert!(waiting(&rt.state).is_none());
        rt.state.open_path(a.clone());
        settle(&mut rt);
        assert!(!crate::edit::dialog_open(&rt.state));
        rt.state.close_tab(0);

        // A file that isn't a PDF leaves it waiting; the PDF after it runs it.
        arm(&mut rt.state, compress);
        rt.state.open_path(bad);
        settle(&mut rt);
        rt.state.close_tab(0);
        assert!(waiting(&rt.state).is_some());
        rt.state.open_path(a);
        settle(&mut rt);
        assert!(crate::edit::dialog_open(&rt.state) && waiting(&rt.state).is_none());
        rt.key(rune::KeyEvent { key: rune::Key::Escape, mods: Default::default() });
        settle(&mut rt);
        assert!(!crate::edit::dialog_open(&rt.state));

        // Once: neither the next PDF nor this one again.
        rt.state.open_path(b);
        settle(&mut rt);
        rt.state.activate(0);
        settle(&mut rt);
        assert!(!crate::edit::dialog_open(&rt.state));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
