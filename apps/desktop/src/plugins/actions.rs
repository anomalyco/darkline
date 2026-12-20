//! Contributions are data, never commands registered in the global keymap. Capture a
//! generation and the viewer context when building a menu, then check both on activation.
use super::{DocumentKey, Entry, SelectionKey, Target, current, revision, run, selection_key};
use crate::{app::App, edit, files};
use reader_i18n::t;
use reader_plugins::Capability;
use rune::{El, FileDialogOptions, ScrollSpec, Tx, col, row, text};
use rune_kit::{Button, ButtonVariant, Kit, ScrollBar};
use std::sync::mpsc::{self, Receiver, TryRecvError};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Hook {
    Command,
    Panel,
    Tool,
    Export,
    Selection,
}

#[derive(Clone)]
pub(crate) struct Action {
    pub key: String,
    pub label: String,
    target: Target,
    id: String,
    revision: u64,
    document: Option<DocumentKey>,
    selection: Option<(SelectionKey, reader_core::Selection)>,
}

fn selected(s: &App) -> Option<(SelectionKey, reader_core::Selection)> {
    let (key, range, text) = s.plugins.selection.as_ref()?;
    let tab = s.tab()?;
    (*key == selection_key(s)? && tab.view.selection == Some(*range) && !text.is_empty()).then_some((*key, *range))
}

pub(crate) fn actions(s: &App, hook: Hook) -> Vec<Action> {
    let document = current(s);
    let rev = revision(s);
    let selection = if hook == Hook::Selection {
        let Some(range) = selected(s) else { return Vec::new() };
        Some(range)
    } else {
        None
    };
    let mut result = Vec::new();
    for e in s.plugins.entries.iter().filter(|e| e.enabled && e.fault.is_none()) {
        let m = &e.package.manifest;
        let c = &m.contributes;
        let (kind, ids) = match hook {
            Hook::Command => ("command", &c.commands),
            Hook::Tool => ("tool", &c.tools),
            Hook::Panel => ("panel", &c.panels),
            Hook::Export if document.is_some() && (m.has(Capability::TextOutput) || m.has(Capability::ExportText)) => {
                ("export", &c.export_actions)
            }
            Hook::Selection if m.has(Capability::DocumentRead) => ("selection", &c.selection_actions),
            _ => continue,
        };
        for id in ids {
            let mut title = id.replace(['-', '_'], " ");
            title[..1].make_ascii_uppercase(); // Validated ASCII identifiers.
            let label = if title.eq_ignore_ascii_case(&m.name) {
                title
            } else {
                format!("{}: {title}", m.name)
            };
            result.push(Action {
                key: format!("plugin:{kind}:{}:{id}", m.id),
                label,
                target: e.target,
                id: id.clone(),
                revision: rev,
                document,
                selection,
            });
        }
    }
    result
}

impl Action {
    fn resolve(&self, s: &App) -> Option<usize> {
        if self.revision != revision(s)
            || self.document != current(s)
            || (self.selection.is_some() && self.selection != selected(s))
        {
            return None;
        }
        let i = self.target.index(s)?;
        s.plugins.entries[i].enabled.then_some(i)
    }
}

pub(crate) fn invoke(s: &mut App, action: &Action, tx: &mut Tx) {
    let Some(i) = action.resolve(s) else { return };
    run(s, i, &action.id);
    s.plugins.active = Some(action.clone());
    if current(s).is_some() && !crate::reading::active(s) && !s.settings.open {
        edit::show_panel(s, edit::Panel::Plugins);
    } else {
        s.settings.restore(super::settings::PAGE.id);
        if !s.settings.open {
            crate::settings::open(s, tx);
        }
    }
}

pub(crate) fn has_panels(s: &App) -> bool {
    s.plugins.active.as_ref().and_then(|a| a.resolve(s)).is_some()
        || s.plugins
            .entries
            .iter()
            .any(|e| e.enabled && !e.package.manifest.contributes.panels.is_empty())
}

pub(crate) fn open_panel(s: &mut App, tx: &mut Tx) {
    if let Some(first) = actions(s, Hook::Panel).first() {
        invoke(s, first, tx);
    } else if has_panels(s) {
        edit::show_panel(s, edit::Panel::Plugins);
    }
}

pub(crate) fn panel(s: &App, k: &Kit) -> El {
    let panels = actions(s, Hook::Panel);
    let active = s
        .plugins
        .active
        .as_ref()
        .filter(|a| a.resolve(s).is_some())
        .or_else(|| panels.first());
    let mut body = col()
        .key("plugin-sidebar")
        .w_full()
        .grow(1.)
        .min_h(0.)
        .padding(12.)
        .gap(12.)
        .scroll(ScrollSpec::default());
    for a in &panels {
        if active.is_some_and(|active| active.target == a.target && (active.key == a.key || !active.key.starts_with("plugin:panel:"))) {
            continue;
        }
        let item = a.clone();
        body = body.child(
            Button::new(a.label.clone())
                .variant(ButtonVariant::Ghost)
                .on_press(move |s: &mut App, tx: &mut Tx| invoke(s, &item, tx))
                .build(k)
                .key(format!("side-{}", a.key))
                .w_full(),
        );
    }
    if let Some(action) = active
        && let Some(i) = action.resolve(s)
    {
        let e = &s.plugins.entries[i];
        body = body.child(
            text(action.label.clone())
                .font(k.ty.ui_medium)
                .color(k.c.text_strong)
                .wrap_anywhere()
                .w_full(),
        );
        if e.busy() {
            body = body.child(text(t::plugins_running()).font(k.ty.small).color(k.c.text_muted));
        }
        body = body.child(super::controls::scoped(s, i, k, "sidebar"));
        if let Some(out) = output(s, e, k, "sidebar") {
            body = body.child(out);
        }
    }
    body.scroll_bar(k)
}

/// A displayed proposal belongs to exactly one input. Recheck at the click and again when
/// the asynchronous picker returns; do not silently substitute a newer result.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Ticket {
    target: Target,
    serial: u64,
    revision: u64,
    preview: Option<u64>,
    selection: Option<(SelectionKey, reader_core::Selection)>,
}

impl Ticket {
    pub(super) fn for_event(s: &App, i: usize) -> Self {
        let e = &s.plugins.entries[i];
        Self {
            target: e.target,
            serial: e.serial,
            revision: revision(s),
            preview: s.tab().and_then(|t| t.doc.as_ref()).map(reader_core::Document::id),
            selection: if e.package.manifest.has(Capability::DocumentRead) {
                selected(s)
            } else {
                None
            },
        }
    }

    fn value(self, s: &App) -> Option<&str> {
        let i = self.target.index(s)?;
        let e = &s.plugins.entries[i];
        if !e.enabled
            || e.busy()
            || e.document != current(s)
            || e.ticket != Some(self)
            || (!e.package.manifest.has(Capability::TextOutput) && !e.package.manifest.has(Capability::ExportText))
            || Self::for_event(s, i) != self
        {
            return None;
        }
        e.frame.as_ref()?.output.as_deref()
    }
}

pub(super) fn output(s: &App, entry: &Entry, k: &Kit, scope: &str) -> Option<El> {
    let ticket = entry.ticket?;
    let value = ticket.value(s)?;
    let key = format!("{scope}-output:{}", entry.package.manifest.id);
    let mut result = col()
        .w_full()
        .gap(8.)
        .key(key.clone())
        .child(text(t::plugins_result()).font(k.ty.small).color(k.c.text_muted))
        .child(
            text(value.to_owned())
                .font(k.ty.ui)
                .wrap_anywhere()
                .w_full()
                .color(k.c.text_base),
        );
    if let Some((_, selection)) = ticket.selection {
        let (a, b) = selection.range();
        if b.index.saturating_sub(a.index) > 256 {
            result = result.child(
                text(t::plugins_truncated())
                    .font(k.ty.small)
                    .wrap()
                    .w_full()
                    .color(k.c.text_muted),
            );
        }
    }
    let copy = Button::new(t::copy())
        .variant(ButtonVariant::Outline)
        .on_press(move |s: &mut App, tx: &mut Tx| {
            if let Some(value) = ticket.value(s) {
                tx.copy(value.to_owned());
            }
        })
        .build(k)
        .key(format!("{key}:copy"));
    let save = crate::chrome::busy_button(
        t::plugins_save_text(),
        s.plugins.save.pending.is_some(),
        ButtonVariant::Neutral,
        k,
    )
    .on_press(move |s: &mut App, tx: &mut Tx| save_text(s, ticket, tx))
    .build(k)
    .key(format!("{key}:save"));
    result = result.child(row().w_full().gap(6.).flex_wrap().child(copy).child(save));
    if s.plugins.save.failure == Some(ticket) {
        result = result.child(crate::chrome::inline_error(
            &format!("{key}:error"),
            t::plugins_save_failed().into(),
            k,
        ));
    }
    Some(result)
}

#[derive(Default)]
pub(super) struct Save {
    pending: Option<(Ticket, Receiver<bool>)>,
    failure: Option<Ticket>,
}

impl Save {
    pub(super) fn poll(&mut self) -> bool {
        let Some((ticket, rx)) = &self.pending else {
            return false;
        };
        match rx.try_recv() {
            Err(TryRecvError::Empty) => return false,
            Ok(true) => self.failure = None,
            _ => self.failure = Some(*ticket),
        }
        self.pending = None;
        true
    }
}

fn save_text(s: &mut App, ticket: Ticket, tx: &mut Tx) {
    if s.plugins.save.pending.is_some() || ticket.value(s).is_none() {
        return;
    }
    let options = FileDialogOptions {
        title: t::plugins_save_text().into(),
        file_name: Some("excerpt.txt".into()),
        ..Default::default()
    }
    .filter(t::plugins_result(), &["txt"]);
    files::ask_save(tx, options, move |s: &mut App, dest, _| {
        if s.plugins.save.pending.is_some() {
            return;
        }
        let Some(value) = ticket.value(s).map(str::to_owned) else {
            return;
        };
        if !files::file_name(&dest).to_ascii_lowercase().ends_with(".txt") {
            s.plugins.save.failure = Some(ticket);
            return;
        }
        let (send, receive) = mpsc::sync_channel(1);
        s.plugins.save.pending = Some((ticket, receive));
        let waker = s.waker.clone();
        let done = move |ok: bool| {
            let _ = send.try_send(ok);
            if let Some(wake) = waker {
                wake();
            }
        };
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = std::thread::Builder::new()
                .name("plugin-export".into())
                .spawn(move || done(files::write(&dest, value.as_bytes()).is_ok()));
        }
        #[cfg(target_arch = "wasm32")]
        files::write_then(&dest, value.as_bytes(), move |_, result| done(result.is_ok()));
    });
}
