//! Transient input for the content area's normal mode. Commands and bindings live in
//! commands.rs and keymap.rs, including the two commands that capture a mark name.

use crate::app::App;
use crate::{commands, keymap, nav};
use reader_core::{LinkTarget, PageLink};
use rune::{ChordEvent, ChordMachine, CountConfig, El, Key, KeyEvent, KeymapOutcome, PendingScope, StrokeRef, Tx, row, text};
use rune_kit::Kit;

pub(crate) struct State {
    pub enabled: bool,
    pub machine: ChordMachine,
    hints: Option<Hints>,
}

impl State {
    pub fn load() -> Self {
        Self {
            enabled: crate::config::switch("vim-navigation").unwrap_or(false),
            machine: ChordMachine::new().with_count_config(CountConfig::enabled()),
            hints: None,
        }
    }

    pub fn pending(&self) -> bool {
        self.machine.is_pending() || self.hints.is_some()
    }

    pub fn cancel(&mut self) -> bool {
        if !self.pending() {
            return false;
        }
        self.machine.step(ChordEvent::Cancel);
        self.hints = None;
        true
    }
}

pub fn toggle(s: &mut App, _: &mut Tx) {
    s.vim.cancel();
    s.vim.enabled = !s.vim.enabled;
    crate::config::set("vim-navigation", s.vim.enabled.then_some(true));
}

pub fn dispatch(s: &mut App, tx: &mut Tx, ev: &KeyEvent) -> bool {
    if tx.key_repeat() && s.vim.pending() { return true }
    let plain = keymap::plain(ev);
    if let Some(hints) = s.vim.hints.take() && plain && hints.current(s) {
        hints.choose(s, tx, ev);
        return true;
    }
    let scope = PendingScope { focus_gen: s.tab().map_or(0, |t| t.id), focus_path: tx.focused_path().map(str::to_owned), ..Default::default() };
    let mut feed = || keymap::with_normal(|keys| {
        s.vim.machine.feed_key(keys, StrokeRef::from_tx(ev, tx), None, tx.key_repeat(), &scope, &[], tx.clock(), Default::default()).outcome
    });
    let mut outcome = feed();
    // Drop an unfinished prefix, but give the new shortcut its normal meaning.
    // Otherwise g then Ctrl+O could open a file instead of going back.
    if !plain && matches!(outcome, KeymapOutcome::Flushed { .. } | KeymapOutcome::Cancelled) {
        outcome = feed();
    }
    match outcome {
        KeymapOutcome::Matched(m) => {
            let Some(c) = commands::by_id(&m.action) else { return false };
            c.run_with(s, tx, m.count, m.captured);
            true
        }
        KeymapOutcome::Pending => true,
        KeymapOutcome::Flushed { .. } | KeymapOutcome::Cancelled => true,
        _ => false,
    }
}

pub fn set_mark(s: &mut App, key: char) {
    if let Some(spot) = nav::position(s) && let Some(tab) = s.tab_mut() {
        tab.marks.insert(key, spot);
    }
}

pub fn go_to_mark(s: &mut App, key: char) {
    if let Some(&spot) = s.tab().and_then(|t| t.marks.get(&key)) {
        nav::jump(s, |s| nav::restore(s, spot));
    }
}

// Labels have equal length, so none is a prefix of another. Home row letters come first.
const LETTERS: &[u8] = b"asdfghjklqwertyuiopzxcvbnm";

struct Hint {
    page: usize,
    link: PageLink,
    at: [f32; 2],
    label: String,
}

struct Hints {
    doc: u64,
    spot: nav::Spot,
    viewport: [f32; 2],
    prefix: String,
    items: Vec<Hint>,
}

impl Hints {
    fn current(&self, s: &App) -> bool {
        self.viewport == s.viewport && s.tab().is_some_and(|t| t.doc.as_ref().is_some_and(|d| d.id() == self.doc) && t.spot() == Some(self.spot))
    }

    fn choose(mut self, s: &mut App, tx: &mut Tx, ev: &KeyEvent) {
        match &ev.key {
            Key::Text(t) if t.len() == 1 => self.prefix.push_str(t),
            Key::Backspace if !self.prefix.is_empty() => { self.prefix.pop(); }
            _ => return,
        }
        let Some(h) = self.items.iter().find(|h| h.label.starts_with(&self.prefix)) else { return };
        if h.label == self.prefix {
            nav::follow_link(s, tx, h.page, &h.link);
        } else {
            s.vim.hints = Some(self);
        }
    }
}

/// Read the same page-local cache as pointer hit testing, only on request.
pub fn links(s: &mut App, _: &mut Tx) {
    crate::link_preview::dismiss(s);
    let viewport = s.viewport;
    let Some(tab) = s.tab_mut() else { return };
    let (Some(doc), Some(spot)) = (&tab.doc, tab.spot()) else { return };
    let view = &mut tab.view;
    if view.pinch != 1.0 { return }
    view.stop_scroll_motion();
    let [x, y] = view.scroll;
    let [w, h] = viewport;
    let layout = &view.layout;
    let mut items = Vec::new();
    for page in layout.range(y, y + h) {
        let left = layout.lefts[page] - x;
        let top = layout.tops[page] - y;
        for link in view.nav.links_for(doc, page).iter() {
            if !matches!(link.target, LinkTarget::Page { .. } | LinkTarget::Uri(_)) {
                continue;
            }
            let [x0, y0, x1, y1] = link.rect.map(|v| v * layout.zoom);
            let at = [(left + x0).max(0.0), (top + y0).max(0.0)];
            if at[0] < (left + x1).min(w) && at[1] < (top + y1).min(h) {
                items.push(Hint { page, link: link.clone(), at, label: String::new() });
            }
        }
    }
    if items.is_empty() { return }
    items.sort_by(|a, b| a.at[1].total_cmp(&b.at[1]).then(a.at[0].total_cmp(&b.at[0])));
    let width = (items.len() - 1).checked_ilog(LETTERS.len()).unwrap_or(0) + 1;
    for (i, hint) in items.iter_mut().enumerate() {
        for j in (0..width).rev() {
            hint.label.push(LETTERS[i / LETTERS.len().pow(j) % LETTERS.len()] as char);
        }
    }
    s.vim.hints = Some(Hints { doc: doc.id(), spot, viewport, prefix: String::new(), items });
}

pub fn labels(s: &App, k: &Kit) -> Vec<El> {
    let Some(hints) = s.vim.hints.as_ref().filter(|h| h.current(s)) else { return Vec::new() };
    hints.items.iter().filter(|h| h.label.starts_with(&hints.prefix)).map(|hint| {
        let [x, y] = hint.at;
        let width = 10.0 + 9.0 * hint.label.len() as f32;
        row().key(format!("vim-link-{}", hint.label))
            .absolute(x.min((s.viewport[0] - width).max(0.0)), y.min((s.viewport[1] - 20.0).max(0.0)))
            .size(width, 20.0).radius(k.radius.sm).fill(k.c.bg_base).border(1.0, k.c.border_focus).center()
            .child(text(hint.label.clone()).font(k.ty.small_medium).color(k.c.text_strong))
    }).collect()
}
