//! Replace in the find bar: the agents' `content replace` (`reader_mcp::pdf`), so the person's
//! replace edits as theirs does (a paragraph set anew, else the match's run) and refuses, saying
//! why, what it can't edit cleanly. It runs on a copy of the document off the UI thread, which
//! then takes the document's place as one undo step (`agents::live::apply_ops`).
//!
//! The replace row opens under the find field from its chevron or Replace… (⌘⌥F, Ctrl+H) and
//! stays as it was left for the session. What a replace did shows in a toast under the bar.

use crate::app::App;
use reader_i18n::t;
use reader_mcp::pdf::{self, Done, Kind};
use reader_ops::edit::EditDoc;
use rune::time::Instant;
use rune::{Direction, El, LineCap, Shape, TextEdit, Transition, Tween, Tx, canvas, el, row, text_input};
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

/// What the last replace did, in a toast under the bar while its tab is at the rev it left (an
/// undo or another edit makes it stale), until it's closed, the query changes or the bar closes.
struct Said {
    title: String,
    /// Why matches weren't replaced, a line a reason; shown on request.
    details: Vec<String>,
    shown: bool,
    at: (u64, u64),
    /// Only a toast with nothing left to fix goes by itself (DESIGN.md: an error stays until
    /// it's dismissed).
    timer: Option<Timer>,
}

/// A toast's time left: running until `until`, or held while the pointer is on it; the line
/// along its foot draining with it.
struct Timer {
    until: Option<Instant>,
    left: Duration,
    line: Tween<[f32; 2]>,
}

impl Timer {
    fn new(left: Duration, now: Instant) -> Self {
        // The line's drawn span, from the share of the time left down to nothing, linearly
        // (DESIGN.md: progress moves linearly).
        let share = left.as_secs_f32() / SHOWN.as_secs_f32();
        Timer { until: Some(now + left), left, line: Tween::linear([0.0, share], [0.0, 0.0], left) }
    }

    fn hold(&mut self, now: Instant) {
        if let Some(until) = self.until.take() {
            self.left = until.saturating_duration_since(now);
            let share = self.left.as_secs_f32() / SHOWN.as_secs_f32();
            self.line = Tween::linear([0.0, share], [0.0, share], Duration::ZERO);
        }
    }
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
        s.edit.rp.toast = s.edit.error.clone().map(|title| Said { title, details: Vec::new(), shown: false, at, timer: None });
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
        Err(e) => Said { title: plain(&e), details: Vec::new(), shown: false, at, timer: None },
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
    let details = kinds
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
    let timer = details.is_empty().then(|| Timer::new(SHOWN, Instant::now()));
    Said { title, details, shown: false, at, timer }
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

/// What the last replace did: the kit's toast under the bar, at its right edge, over the pages
/// (nothing moves). Whole on its first frame, it fades as it goes, as the app's other toasts do
/// (DESIGN.md: nothing fades in; leaving may fade). With nothing left to fix it goes by itself,
/// a thin line along its foot draining its time, held while the pointer is on it (DESIGN.md: a
/// pill or toast that leaves on its own shows the time left so); with matches not replaced it stays
/// until it's closed (DESIGN.md: an error stays until it's dismissed), the matches left still
/// found and stepped to in the bar.
pub fn toast(s: &App, k: &Kit) -> Option<El> {
    if !s.search_open {
        return None;
    }
    let said = s.edit.rp.toast.as_ref()?;
    if s.tab().is_none_or(|t| (t.id, t.edit.rev()) != said.at) {
        return None;
    }
    let mut toast = Toast::new("replace-toast", said.title.clone()).on_close(dismiss);
    // Something to look at: the warning's sign.
    if said.timer.is_none() {
        toast = toast.icon(k, &ic::WARNING);
    }
    if !said.details.is_empty() {
        if said.shown {
            let lines = said.details.join("\n");
            toast = toast.description(lines);
        }
        let label = if said.shown { t::replace_hide_details() } else { t::replace_show_details() };
        toast = toast.action(k, label, false, |s: &mut App, _: &mut Tx| {
            if let Some(t) = &mut s.edit.rp.toast {
                t.shown = !t.shown;
            }
        });
    }
    // Under the bar: its 32 pt row, and the replace row's when that's open.
    let top = crate::chrome::INSET + if s.edit.rp.open { 64.0 } else { 32.0 } + 8.0;
    Some(
        toast
            .build(k)
            .children(said.timer.as_ref().map(|timer| line(timer, k)))
            .on_hover_change(|s: &mut App, over: bool, tx: &mut Tx| {
                let Some(timer) = s.edit.rp.toast.as_mut().and_then(|t| t.timer.as_mut()) else { return };
                let now = Instant::now();
                if over {
                    timer.hold(now);
                } else if timer.until.is_none() {
                    *timer = Timer::new(timer.left, now);
                    tx.wake_after(timer.left);
                }
            })
            .pin(None, Some(top), Some(crate::chrome::INSET), None)
            .transition(Transition::asymmetric(Transition::none(), Transition::opacity())),
    )
}

/// The time left as a thin line along the toast's foot, 2 pt in the accent, draining from its end
/// (the start's side keeps it, mirrored right to left), as the phones' Undo pills: drawn only, its
/// trim moving with no layout each frame, and kept inside the toast's rounded corners.
fn line(timer: &Timer, k: &Kit) -> El {
    // The kit's toast is 320 pt wide, its corners 8.
    let (w, ends) = (320.0, if crate::i18n::direction() == Direction::Rtl { [320.0, 0.0] } else { [0.0, 320.0] });
    let shape = Shape::new().stroke_with(vec![[ends[0], 1.0], [ends[1], 1.0]], false, 2.0, LineCap::Butt, k.c.bg_accent);
    el().key("replace-toast-time")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .clip_rounded(8.0)
        .child(canvas(shape).size(w, 2.0).pin(Some(0.0), None, None, Some(0.0)).live_trim(&timer.line))
}
