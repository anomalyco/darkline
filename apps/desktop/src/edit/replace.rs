//! Replace in the find bar: the agents' `content replace` (`reader_mcp::pdf`), so the person's
//! replace edits as theirs does (a paragraph set anew, else the match's run) and refuses, saying
//! why, what it can't edit cleanly. It runs on a copy of the document off the UI thread, which
//! then takes the document's place as one undo step (`agents::live::apply_ops`).

use crate::app::App;
use reader_i18n::t;
use reader_mcp::pdf::{self, Done, Kind};
use reader_ops::edit::EditDoc;
use rune::{El, TextEdit, col, el, row, text, text_input};
use rune_kit::{Button, ButtonVariant, Kit};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};

#[derive(Default)]
pub struct State {
    /// The text each match becomes.
    pub with: TextEdit,
    running: Option<Running>,
    /// What the last replace did, under the fields until the query changes or the bar closes,
    /// while its tab is at the rev it left (an undo or another edit makes it stale).
    pub note: Vec<String>,
    note_at: (u64, u64),
}

/// A replace running: its tab, the rev it read, and its answer to come, with the copy of the
/// document it edited.
struct Running {
    doc: u64,
    rev: u64,
    rx: Receiver<Result<(Done, EditDoc), String>>,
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

/// Replace the match stepped to (`all`: every match) with the replace field's text.
pub fn run(s: &mut App, all: bool) {
    let i = s.active;
    if s.edit.rp.running.is_some() || s.tabs.get(i).is_none_or(|t| t.search.query.trim().is_empty()) {
        return;
    }
    let Some(ed) = crate::edit::editor_at(s, i) else {
        s.edit.rp.note = s.edit.error.clone().into_iter().collect();
        s.edit.rp.note_at = (s.tabs[i].id, s.tabs[i].edit.rev());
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

/// A replace's answer: its operations applied as one step, and what it did said under the fields.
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
    s.edit.rp.note = match r {
        Ok(a) => said(&a),
        Err(e) => vec![plain(&e)],
    };
    s.edit.rp.note_at = (doc, s.tabs[i].edit.rev());
    true
}

/// How many were replaced, how many not, and each reason once with the first page it's on.
fn said(a: &Value) -> Vec<String> {
    let refused = a["refused"].as_array().map_or(&[][..], Vec::as_slice);
    let mut head = t::replace_done(a["replaced"].as_u64().unwrap_or(0));
    if !refused.is_empty() {
        head = format!("{head} · {}", t::replace_refused(refused.len() as u64));
    }
    let mut lines = vec![head];
    let mut whys: Vec<String> = Vec::new();
    for r in refused {
        let why = plain(r["reason"].as_str().unwrap_or_default());
        if !whys.contains(&why) {
            lines.push(format!("{}: {why}", t::page_n(r["page"].as_u64().unwrap_or(0))));
            whys.push(why);
        }
    }
    lines
}

/// A reason as the shared operation gives it, without what it adds for agents after a semicolon
/// (the tool to use instead), starting with a capital.
fn plain(why: &str) -> String {
    let why = why.split("; ").next().unwrap_or(why);
    let mut c = why.chars();
    c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
}

/// The find bar's replace row, under its find field: the text matches become, and once there's a
/// match, Replace and Replace all (DESIGN.md: no greyed-out buttons); then what the last replace
/// did.
pub fn rows(s: &App, k: &Kit, hits: bool) -> Vec<El> {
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
    let button = |label: &str, all: bool| Button::new(label).variant(ButtonVariant::GhostMuted).on_press(move |s: &mut App| run(s, all)).build(k).preserve_focus_on_press(true);
    let replace = row()
        .key("replace-row")
        .h(32.0)
        .pl(10.0)
        .pr(4.0)
        .gap(6.0)
        .center_y()
        // Under the find field's magnifying glass.
        .child(el().w(14.0))
        .child(input)
        .children(hits.then(|| button(t::replace_match(), false).key("replace-one")))
        .children(hits.then(|| button(t::replace_all(), true).key("replace-all")));
    // Under the replace field, the count in the muted grey, each reason in the faint one.
    let lines = s.edit.rp.note.iter().enumerate().map(|(i, l)| text(l.clone()).font(k.ty.small).color(if i == 0 { c.text_muted } else { c.text_faint }).wrap().w_full());
    // Wrapped narrower than the find row at its narrowest (390 pt, no matches), so a long reason
    // never widens the bar.
    let current = s.tab().is_some_and(|t| (t.id, t.edit.rev()) == s.edit.rp.note_at);
    let note = (current && !s.edit.rp.note.is_empty()).then(|| col().key("replace-note").max_w(360.0).pl(30.0).pr(10.0).pb(8.0).gap(2.0).children(lines));
    std::iter::once(replace).chain(note).collect()
}
