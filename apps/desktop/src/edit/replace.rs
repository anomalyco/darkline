//! Replace in the find bar: the agents' `content replace` (`reader_mcp::pdf`), so the person's
//! replace edits as theirs does (a paragraph set anew, else the match's run) and refuses, saying
//! why, what it can't edit cleanly. It runs on a copy of the document off the UI thread, which
//! then takes the document's place as one undo step (`agents::live::apply_ops`).
//!
//! The replace row opens under the find field from its chevron or Replace… (⌘⌥F, Ctrl+H) and
//! stays as it was left for the session. A replace that did all it was asked says so in a toast
//! under the bar; one that left matches or failed, in an error pill (`chrome::error_pill`).

use crate::app::App;
use reader_i18n::t;
use reader_mcp::pdf::{self, Done, Kind};
use reader_ops::edit::EditDoc;
use rune::time::Instant;
use rune::{El, TextEdit, Transition, Tx, el, row, text_input};
use crate::chrome::Countdown;
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, Toast};
use rune_theme_opencode::icons as ic;
use serde_json::{Value, json};
use std::path::PathBuf;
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

/// A replace running: its tab, the rev it read, and its answer to come, with the copy of the
/// document it edited.
struct Running {
    doc: u64,
    rev: u64,
    rx: Receiver<Result<(Done, EditDoc), String>>,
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

/// What a replace may reach: no files; match ids bound to the tab's document and rev, as an
/// agent's are.
struct Here {
    doc: u64,
    rev: u64,
}

impl pdf::Host for Here {
    fn path(&self, p: &str, _write: bool) -> Result<PathBuf, String> {
        Err(format!("{p}: replace reads no files"))
    }

    fn revision(&self) -> Option<u64> {
        Some(crate::agents::live::revision(self.doc, self.rev))
    }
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

/// Replace the match stepped to (`all`: every match) with the replace field's text.
pub fn run(s: &mut App, all: bool) {
    let i = s.active;
    if s.edit.rp.running.is_some() || s.tabs.get(i).is_none_or(|t| t.search.query.trim().is_empty()) {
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
    let mut a = json!({"op": "replace", "with": s.edit.rp.with.text});
    if all {
        a["query"] = json!(tab.search.query);
    } else {
        let Some(h) = tab.search.current.and_then(|(p, k)| tab.search.hits_on(p).get(k)) else { return };
        a["ids"] = json!([pdf::id_of(crate::agents::live::revision(id, rev), h.page, h.start..h.end)]);
    }
    let Value::Object(a) = a else { return };
    let (tx, rx) = channel();
    let waker = s.waker.clone();
    let host = Here { doc: id, rev };
    let _ = crate::background::spawn("replace", move || {
        let _ = tx.send(pdf::call(Kind::Live, "content", &a, &mut doc, &base, &host).map(|done| (done, doc)));
        if let Some(w) = waker {
            w();
        }
    });
    s.edit.rp.running = Some(Running { doc: id, rev, rx });
}

/// A replace's answer: its operations applied as one step, and what it did in the toast.
pub fn poll(s: &mut App) -> bool {
    let Some(Running { doc, rev, rx }) = &s.edit.rp.running else { return false };
    let Ok(r) = rx.try_recv() else { return false };
    let (doc, rev) = (*doc, *rev);
    s.edit.rp.running = None;
    let Some(i) = s.tabs.iter().position(|t| t.id == doc) else { return true };
    let r = r.and_then(|(done, after)| {
        let (n, t0) = (done.ops.len(), rune::time::now());
        if n > 0 {
            crate::agents::live::apply_ops(s, i, rev, done.first_source, after)?;
        }
        if s.trace {
            eprintln!("trace: {:>7.1} ms replace: {n} operations applied in {:.1} ms", crate::app::process_ms(), t0.elapsed().as_secs_f64() * 1e3);
        }
        Ok(done.answer)
    });
    let at = (doc, s.tabs[i].edit.rev());
    s.edit.rp.toast = Some(match r {
        Ok(a) => said(&a, at),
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
fn said(a: &Value, at: (u64, u64)) -> Said {
    let refused = a["refused"].as_array().map_or(&[][..], Vec::as_slice);
    let mut title = t::replace_done(a["replaced"].as_u64().unwrap_or(0));
    if !refused.is_empty() {
        title = format!("{title} · {}", t::replace_refused(refused.len() as u64));
    }
    // By kind, in the order they first came, each with its pages.
    let mut kinds: Vec<(&str, u64, Vec<u64>)> = Vec::new();
    for r in refused {
        let (kind, page) = (r["kind"].as_str().unwrap_or("other"), r["page"].as_u64().unwrap_or(0));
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
                "layout" => t::replace_skipped_layout(n),
                "lines" => t::replace_skipped_lines(n),
                "styles" => t::replace_skipped_styles(n),
                "text" => t::replace_skipped_text(n),
                _ => t::replace_skipped_other(n),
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

/// A whole replace's failure as the shared operation gives it, without what it adds for agents
/// after a semicolon, starting with a capital.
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
            .on_press_tx(|s: &mut App, tx: &mut Tx| {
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
        .h(24.0)
        .py(2.0)
        .color(c.text_base)
        .caret(c.text_base, k.selection())
        .on_edit(|s: &mut App| &mut s.edit.rp.with);
    // The app's secondary buttons, as in its other bars and dialogs: a shape at rest, both one height.
    let button = |label: &str, all: bool| Button::new(label).variant(ButtonVariant::Neutral).control_size(ControlSize::Small).on_press(move |s: &mut App| run(s, all)).build(k).preserve_focus_on_press(true);
    vec![
        row()
            .key("replace-row")
            .w_full()
            .h(32.0)
            .pl(4.0)
            .pr(4.0)
            .gap(6.0)
            .center_y()
            // Under the chevron and the magnifying glass (24 + 6 + 14).
            .child(el().w(44.0))
            .child(input)
            .child(el().grow(1.0))
            .children(hits.then(|| button(t::replace_match(), false).key("replace-one")))
            .children(hits.then(|| button(t::replace_all(), true).key("replace-all"))),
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
    Some(
        Toast::new("replace-toast", said.title.clone())
            .on_close(dismiss)
            .build(k)
            // The kit's toast is 320 pt wide, its corners 8.
            .child(timer.line("replace-toast-time", 320.0, 8.0, k))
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