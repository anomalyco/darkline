//! Replace in the find bar: reader-export's replace, which the agents' `content replace` and the
//! phones' find bars run on too, so the person's replace edits as theirs does (a paragraph set
//! anew, else the match's run) and refuses, saying why, what it can't edit cleanly. It runs on a
//! copy of the document off the UI thread, which then takes the document's place as one undo step
//! (`edit::apply_ops`). Nothing of it is the agents': the browser build, which has none, has it.
//!
//! The replace row opens under the find field from its chevron or Replace… (⌘⌥F, Ctrl+H) and
//! stays as it was left for the session. A replace that did all it was asked says so in a toast
//! under the bar; one that left matches or failed, in an error pill (`chrome::error_pill`).

use crate::app::App;
use crate::chrome::Countdown;
use reader_core::{CancelToken, Document, SearchOptions};
use reader_export::replace::{self as shared, Refused};
use reader_i18n::t;
use reader_ops::edit::EditDoc;
use rune::time::Instant;
use rune::{El, TextEdit, Transition, Tx, el, row, text_input};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, Toast};
use rune_theme_opencode::icons as ic;
use std::ops::Range;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

/// How long a toast with nothing to fix stays, unless the pointer rests on it.
const SHOWN: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct State {
    /// The text each match becomes.
    pub with: TextEdit,
    /// The replace row is open, for the session.
    pub open: bool,
    running: Option<Running>,
    toast: Option<Said>,
}

impl State {
    /// Whether a replace is still running on its worker.
    pub(super) fn is_running(&self) -> bool {
        self.running.is_some()
    }
}

/// A replace running: its tab, the rev it read and how many files its pages came from then, and
/// its answer to come.
struct Running {
    doc: u64,
    rev: u64,
    first_source: usize,
    rx: Receiver<Result<Did, String>>,
}

/// What to replace: the match stepped to (its page and its caret range there), or every match of
/// the find field's text.
enum Which {
    One(usize, Range<usize>),
    All(String),
}

/// What a replace did: how many matches it replaced, those it refused (each one's kind and its
/// page, from 1), and the copy of the document it edited, when it changed anything.
struct Did {
    replaced: usize,
    refused: Vec<(Refused, usize)>,
    after: Option<EditDoc>,
}

/// What the last replace did while its tab is at the rev it left (an undo or another edit makes
/// it stale), until it's closed, the query changes or the bar closes: all it was asked, in a toast
/// that goes by itself; matches left or a failure, in an error pill that stays (DESIGN.md: errors).
struct Said {
    title: String,
    /// Why matches weren't replaced, a line a reason, or why the replace failed: shown in the
    /// error pill.
    why: Vec<String>,
    at: (u64, u64),
    /// Only a toast with nothing left to fix goes by itself.
    timer: Option<Countdown>,
}

/// Replace… (⌘⌥F, Ctrl+H): the find bar with its replace row, the row's field focused once
/// there's something to find; again, the row closes (DESIGN.md: what a shortcut opens it closes).
pub fn toggle(s: &mut App, tx: &mut Tx) {
    if s.search_open && s.edit.rp.open {
        s.edit.rp.open = false;
        tx.focus("search", false);
        return;
    }
    if !s.search_open {
        crate::commands::open_search(s, tx);
        if !s.search_open {
            return;
        }
    }
    s.edit.rp.open = true;
    tx.focus(if s.search_edit.text.is_empty() { "search" } else { "replace" }, false);
}

/// The toast goes: closed, the query changed or the bar closed.
pub fn dismiss(s: &mut App) {
    s.edit.rp.toast = None;
}

/// Whether the active tab's displayed search matches the current find query (no newer async
/// search is still in flight replacing the previous query's results).
fn query_ready(s: &App, tab: &crate::tab::Tab) -> bool {
    tab.search.next.is_none()
        && tab.search.error.is_none()
        && !tab.search.query.trim().is_empty()
        && (!s.search_open || tab.search.query == s.search_edit.text)
}

/// Replace the match stepped to (`all`: every match) with the replace field's text.
pub fn run(s: &mut App, all: bool) {
    let i = s.active;
    if s.edit.rp.running.is_some() || s.tabs.get(i).is_none_or(|t| !query_ready(s, t)) {
        return;
    }
    let Some(ed) = crate::edit::editor_at(s, i) else {
        let at = (s.tabs[i].id, s.tabs[i].edit.rev());
        s.edit.rp.toast = s.edit.error.clone().map(|why| failed(vec![why], at));
        return;
    };
    let (mut doc, base) = (ed.doc.clone(), ed.base.clone());
    let tab = &s.tabs[i];
    let (id, rev) = (tab.id, tab.edit.rev());
    let first_source = doc.source_count();
    let which = if all {
        Which::All(tab.search.query.clone())
    } else {
        let Some(h) = tab.search.current.and_then(|(p, k)| tab.search.hits_on(p).get(k)) else { return };
        Which::One(h.page, h.start..h.end)
    };
    let with = s.edit.rp.with.text.clone();
    let (tx, rx) = channel();
    let waker = s.waker.clone();
    let _ = crate::background::spawn("replace", move || {
        let before = doc.history().len();
        let did = replace_in(&mut doc, &base, &which, &with);
        let _ = tx.send(did.map(|(replaced, refused)| Did { replaced, refused, after: (doc.history().len() > before).then_some(doc) }));
        if let Some(w) = waker {
            w();
        }
    });
    s.edit.rp.running = Some(Running { doc: id, rev, first_source, rx });
}

/// `which` replaced with `with` in `doc`, the edits of the document `base` is without them: how
/// many matches were replaced, and those refused, each one's kind and its page from 1. As the
/// agents' replace and the phones': at most `shared::MOST` matches a replace, and none found is an
/// error.
fn replace_in(doc: &mut EditDoc, base: &Document, which: &Which, with: &str) -> Result<(usize, Vec<(Refused, usize)>), String> {
    // The document as it reads now (its edits shown).
    let view = if !doc.has_overlay() { base.clone() } else { doc.overlay().and_then(|o| base.with_overlay(o)).map_err(|e| e.to_string())? };
    let rect64 = |r: &reader_core::Rect| [r.x0 as f64, r.y0 as f64, r.x1 as f64, r.y1 as f64];
    let mut hits = Vec::new();
    match which {
        Which::One(page, r) => {
            let tp = view.text_page(*page).map_err(|e| e.to_string())?;
            hits.push(shared::Match { page: *page, start: r.start, end: r.end, rects: tp.range_rects(r.clone()).iter().map(rect64).collect() });
        }
        Which::All(query) => view
            .search(query, SearchOptions::default(), 0..view.page_count(), &CancelToken::new(), |page, found| {
                hits.extend(found.into_iter().map(|h| shared::Match { page, start: h.start, end: h.end, rects: h.rects.iter().map(rect64).collect() }));
                hits.len() <= shared::MOST
            })
            .map_err(|e| e.to_string())?,
    }
    if hits.is_empty() || hits.len() > shared::MOST {
        return Err(format!("replace needs a match that's found: 1 to {}", shared::MOST));
    }
    let with: String = with.chars().take(4000).collect();
    let done = shared::replace(doc, &view, &hits, &with, &CancelToken::new()).map_err(|e| e.to_string())?;
    Ok((done.replaced, done.refused.iter().map(|r| (r.kind, hits[r.index].page + 1)).collect()))
}

/// A replace's answer: its operations applied as one step, and what it did in the toast.
pub fn poll(s: &mut App) -> bool {
    let Some(Running { doc, rev, first_source, rx }) = &s.edit.rp.running else { return false };
    let Ok(r) = rx.try_recv() else { return false };
    let (doc, rev, first_source) = (*doc, *rev, *first_source);
    s.edit.rp.running = None;
    let Some(i) = s.tabs.iter().position(|t| t.id == doc) else { return true };
    let r = r.and_then(|did| {
        let t0 = rune::time::now();
        let n = match did.after {
            Some(after) => {
                let (start, end) = crate::edit::apply_ops(s, i, rev, first_source, after)?;
                end - start
            }
            None => 0,
        };
        if s.trace {
            eprintln!("trace: {:>7.1} ms replace: {n} operations applied in {:.1} ms", crate::app::process_ms(), t0.elapsed().as_secs_f64() * 1e3);
        }
        Ok((did.replaced, did.refused))
    });
    let at = (doc, s.tabs[i].edit.rev());
    s.edit.rp.toast = Some(match r {
        Ok((replaced, refused)) => said(replaced, &refused, at),
        Err(e) => failed(vec![plain(&e)], at),
    });
    true
}

/// The toast's time: gone once it's up, else a wake when it's due.
pub fn tick(s: &mut App, tx: &mut Tx) -> bool {
    let Some(until) = s.edit.rp.toast.as_ref().and_then(|t| t.timer.as_ref()).and_then(|t| t.until) else { return false };
    let now = Instant::now();
    if now >= until {
        s.edit.rp.toast = None;
        return true;
    }
    tx.wake_after(until - now);
    false
}

/// How many were replaced and how many weren't; why, a line a reason with its count and pages.
fn said(replaced: usize, refused: &[(Refused, usize)], at: (u64, u64)) -> Said {
    let mut title = t::replace_done(replaced as u64);
    if !refused.is_empty() {
        title = format!("{title} · {}", t::replace_refused(refused.len() as u64));
    }
    // By kind, in the order they first came, each with its pages.
    let mut kinds: Vec<(Refused, u64, Vec<u64>)> = Vec::new();
    for &(kind, page) in refused {
        let page = page as u64;
        match kinds.iter_mut().find(|k| k.0 == kind) {
            Some(k) => {
                k.1 += 1;
                if !k.2.contains(&page) {
                    k.2.push(page);
                }
            }
            None => kinds.push((kind, 1, vec![page])),
        }
    }
    let why = kinds
        .into_iter()
        .map(|(kind, n, mut pages)| {
            let why = match kind {
                Refused::Layout => t::replace_skipped_layout(n),
                Refused::Lines => t::replace_skipped_lines(n),
                Refused::Styles => t::replace_skipped_styles(n),
                Refused::Text => t::replace_skipped_text(n),
                Refused::Other => t::replace_skipped_other(n),
            };
            pages.sort_unstable();
            let list = pages.iter().map(u64::to_string).collect::<Vec<_>>().join(", ");
            format!("{why} · {}", t::replace_pages(pages.len() as u64, list))
        })
        .collect::<Vec<_>>();
    let timer = why.is_empty().then(|| Countdown::new(SHOWN, Instant::now()));
    Said { title, why, at, timer }
}

/// A replace that couldn't run, and why.
fn failed(why: Vec<String>, at: (u64, u64)) -> Said {
    Said { title: t::replace_failed().into(), why, at, timer: None }
}

/// A replace's failure as the shared operations give it, without what they add for agents after a
/// semicolon, starting with a capital.
fn plain(why: &str) -> String {
    let why = why.split("; ").next().unwrap_or(why);
    let mut c = why.chars();
    c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
}

/// The chevron at the start of the find row: opens or closes the replace row.
pub fn chevron(s: &App, k: &Kit) -> Option<El> {
    let open = s.edit.rp.open;
    Some(
        IconButton::new(if open { &ic::CHEVRON_DOWN } else { &ic::CHEVRON_RIGHT })
            .variant(IconButtonVariant::GhostMuted)
            .expanded(open)
            .label(t::replace_toggle().to_string())
            .help(t::replace_toggle().to_string())
            .shortcut(crate::keymap::label("replace"))
            .on_press(|s: &mut App, tx: &mut Tx| {
                s.edit.rp.open = !s.edit.rp.open;
                if !s.edit.rp.open && tx.focus_within("replace") {
                    tx.focus("search", false);
                }
            })
            .build(k)
            .key("replace-toggle")
            .preserve_focus_on_press(true),
    )
}

/// The replace row, while it's open: its field under the find field, left edges aligned, and once
/// there's a match, Replace and Replace all at the right, under the find row's controls
/// (DESIGN.md: no greyed-out buttons).
pub fn rows(s: &App, k: &Kit, hits: bool) -> Vec<El> {
    if !s.edit.rp.open {
        return Vec::new();
    }
    let c = &k.c;
    let input = text_input(&s.edit.rp.with, k.ty.ui)
        .key("replace")
        .single_line()
        .label(t::replace_with().to_string())
        .placeholder(t::replace_with().to_string(), c.text_faint)
        .w(176.0)
        .shrink()
        .min_w(64.0)
        .h(24.0)
        .py(2.0)
        .color(c.text_base)
        .caret(c.text_base, k.selection())
        .on_edit(|s: &mut App| &mut s.edit.rp.with);
    // Only offer Replace / Replace all once the current query's results are shown (never against
    // a previous query's hits while an async search for the new query is in flight).
    let ready = hits && s.edit.rp.running.is_none() && s.tab().is_some_and(|t| query_ready(s, t));
    // The app's secondary buttons, as in its other bars and dialogs: a shape at rest, both one height.
    let button = |label: &str, all: bool| Button::new(label).variant(ButtonVariant::Neutral).control_size(ControlSize::Small).on_press(move |s: &mut App| run(s, all)).build(k).preserve_focus_on_press(true);
    vec![
        row()
            .key("replace-row")
            .w_full()
            .min_h(32.0)
            .py(2.0)
            .pl(4.0)
            .pr(4.0)
            .gaps(4.0, 6.0)
            .center_y()
            .flex_wrap()
            // Under the chevron and the magnifying glass (24 + 6 + 14).
            .child(el().w(44.0).shrink().min_w(0.0))
            .child(input)
            .child(el().grow(1.0))
            .children(ready.then(|| button(t::replace_match(), false).key("replace-one")))
            .children(ready.then(|| button(t::replace_all(), true).key("replace-all"))),
    ]
}

/// Whether the replace row is open under the find field.
pub fn row_open(s: &App) -> bool {
    s.edit.rp.open
}

/// The last replace, while it's current: its tab at the rev it left and the find bar open.
fn current(s: &App) -> Option<&Said> {
    let said = s.edit.rp.toast.as_ref().filter(|_| s.search_open)?;
    s.tab().is_some_and(|t| (t.id, t.edit.rev()) == said.at).then_some(said)
}

/// A replace that did all it was asked: the kit's toast under the bar, at its right edge, over
/// the pages (nothing moves). Whole on its first frame, it fades as it goes, as the app's other
/// toasts do (DESIGN.md: nothing fades in; leaving may fade), a thin line along its foot draining
/// its time, held while the pointer is on it (DESIGN.md: a pill or toast that leaves on its own
/// shows the time left so).
pub fn toast(s: &App, k: &Kit) -> Option<El> {
    let said = current(s)?;
    let timer = said.timer.as_ref()?;
    // The kit's toast is 320 pt wide, its corners 8; in a narrower window (480x360 at 150%
    // text) it narrows to the page's 16 pt side insets instead of hanging off the frame.
    let w = if s.canvas[0] > 0.0 { 320.0_f32.min((s.canvas[0] - 16.0).max(120.0)) } else { 320.0 };
    Some(
        Toast::new("replace-toast", said.title.clone())
            .width(w)
            .on_close(dismiss)
            .build(k)
            .child(timer.line("replace-toast-time", w, 8.0, k))
            .on_hover_change(|s: &mut App, over: bool, tx: &mut Tx| {
                if let Some(timer) = s.edit.rp.toast.as_mut().and_then(|t| t.timer.as_mut()) {
                    timer.hover(over, tx);
                }
            })
            .pin(None, Some(crate::chrome::below_find(s)), Some(crate::chrome::INSET), None)
            .transition(Transition::asymmetric(Transition::none(), Transition::opacity())),
    )
}

/// A replace that left matches or failed: an error pill that stays until it's closed (DESIGN.md:
/// errors), saying why in plain words, a line a reason with its pages, the matches left still
/// found and stepped to in the bar.
pub fn error_pill(s: &App, k: &Kit) -> Option<El> {
    let said = current(s).filter(|said| said.timer.is_none())?;
    let about = (!said.why.is_empty()).then(|| said.why.join("\n"));
    Some(crate::chrome::error_pill(crate::chrome::Failed { key: "replace-error", title: said.title.clone(), about, fix: None, details: None, close: dismiss }, k))
}

#[cfg(test)]
mod tests {
    use super::*;
    use reader_ops::Bytes;
    use std::sync::Arc;

    /// One page with two lines of text, each a run of its own that ends its line.
    fn pdf() -> Vec<u8> {
        let content = b"BT /F1 12 Tf 72 720 Td (Attendance is mandatory) Tj ET\nBT /F1 12 Tf 72 700 Td (The fun is mandatory) Tj ET\n";
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 612 792] >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_string(),
            format!("<< /Length {} >>\nstream\n{}\nendstream", content.len(), String::from_utf8_lossy(content)),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        ];
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offs = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let x = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", objs.len() + 1).as_bytes());
        for o in offs {
            out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
        out
    }

    /// The find bar's replace, which no longer goes through the agents' tools (so the browser's
    /// build has it: `cargo test -p reader-desktop --no-default-features` runs this too): Replace
    /// all, then Replace on one match of what it left, each seen in the page's text.
    #[test]
    fn replaces_every_match_and_one() {
        let bytes = pdf();
        let base = Document::from_bytes(bytes.clone(), None).unwrap();
        let mut doc = reader_ops::edit::open(Arc::new(Bytes::Owned(bytes)), None, None).unwrap();
        let text = |doc: &EditDoc| base.with_overlay(doc.overlay().unwrap()).unwrap().text_page(0).unwrap().text();

        let all = replace_in(&mut doc, &base, &Which::All("mandatory".into()), "voluntary").unwrap();
        assert_eq!(all, (2, Vec::new()));
        let now = text(&doc);
        assert!(now.contains("Attendance is voluntary") && now.contains("The fun is voluntary") && !now.contains("mandatory"), "{now}");

        // The match stepped to, as the find bar has it: a hit of the search.
        let mut hit = None;
        let view = base.with_overlay(doc.overlay().unwrap()).unwrap();
        view.search("fun", SearchOptions::default(), 0..1, &CancelToken::new(), |_, found| {
            hit = found.first().map(|h| h.start..h.end);
            true
        })
        .unwrap();
        let one = replace_in(&mut doc, &base, &Which::One(0, hit.unwrap()), "pizza").unwrap();
        assert_eq!(one, (1, Vec::new()));
        assert!(text(&doc).contains("The pizza is voluntary"), "{}", text(&doc));

        assert!(replace_in(&mut doc, &base, &Which::All("synergy".into()), "x").is_err());
    }

    /// While an async search for a new query is in flight (`tab.search.next` is Some), the
    /// previous query's results remain shown in `tab.search`: Replace / Replace all must stay
    /// disabled and refuse to run against the previous query.
    #[test]
    fn replace_waits_while_new_async_search_is_pending() {
        let mut s = crate::app::init_headless();
        let bytes = pdf();
        let doc = Document::from_bytes(bytes, None).unwrap();
        let mut tab = crate::tab::Tab::new(1, std::path::PathBuf::from("replace.pdf"));
        tab.doc = Some(doc);
        tab.search.query = "mandatory".into();
        tab.search.pages.insert(0, 2);
        tab.search.current = Some((0, 0));
        tab.search.done = true;
        s.tabs = vec![tab];
        s.active = 0;
        s.search_open = true;
        s.search_edit = TextEdit::new("voluntary");
        s.tabs[0].search.next = Some((Box::new(crate::tab::Search::new("voluntary".into())), Instant::now()));

        assert!(!query_ready(&s, &s.tabs[0]));
        run(&mut s, true);
        assert!(s.edit.rp.running.is_none(), "Replace all must not run on previous query while new search is pending");

        // Once the new search replaces the displayed one, replace is ready again.
        s.tabs[0].search.next = None;
        s.tabs[0].search.query = "voluntary".into();
        assert!(query_ready(&s, &s.tabs[0]));
    }
}
