//! Convert to greyscale: vector paths, text colours and colour images become grey
//! (`Op::Greyscale`), optionally including markup and form-field appearance streams. The dialog
//! chooses the pages and says how many images and colour spaces will change; one undoable edit
//! and a short done pill report the result.

use crate::app::App;
use crate::chrome::{self, Countdown};
use crate::edit::crop::Scope;
use reader_core::CancelToken;
use reader_i18n::t;
use reader_ops::edit::Op;
use reader_ops::inspect::Inspector;
use rune::time::Instant;
use rune::{El, TextEdit, Tx, col, row, text};
use rune_kit::{Button, ButtonVariant, Checkbox, Field, Kit, SegmentedControl, TextInput};
use std::cell::RefCell;
use std::time::Duration;

/// How long the conversion's done pill stays up.
const SHOWN: Duration = Duration::from_secs(4);

thread_local! {
    /// This module's UI state. Kept out of `App` so the dialog can be added without changing
    /// `Edit`; the text field points back into it through `range_lens`.
    static STATE: RefCell<Box<State>> = RefCell::new(Box::new(State::default()));
    /// The running countdown of the done hint. Kept outside `State` so its `Tween` survives
    /// frames and hover can pause it.
    static HINT: RefCell<Option<(Instant, Countdown)>> = const { RefCell::new(None) };
}

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with(|cell| {
        let mut guard = cell.borrow_mut();
        f(&mut guard)
    })
}

/// The text-input lens returns a pointer into the heap-allocated state. The edit control only
/// calls it synchronously while handling input, never while `with_state` holds a borrow, so the
/// returned reference is valid for the duration of the call.
#[allow(unsafe_code)]
fn range_lens(_: &mut App) -> &mut TextEdit {
    let p: *mut TextEdit = STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        &mut st.range as *mut TextEdit
    });
    unsafe { &mut *p }
}

pub struct State {
    pub open: bool,
    pub scope: Scope,
    pub selected: Vec<usize>,
    pub range: TextEdit,
    pub include_markup: bool,
    images: usize,
    spaces: usize,
    running: Option<()>,
    error: Option<String>,
    done: Option<(String, Instant)>,
    failed: Option<String>,
}

impl State {
    /// Whether this state holds an input method composition.
    pub(super) fn composing(&self) -> bool {
        let State {
            open: _, scope: _, selected: _, range,
            include_markup: _, images: _, spaces: _, running: _,
            error: _, done: _, failed: _,
        } = self;
        range.is_composing()
    }
}

/// Any dialog field here holds an input method composition.
pub(super) fn composing() -> bool {
    with_state(|st| st.composing())
}

impl Default for State {
    fn default() -> Self {
        State {
            open: false,
            scope: Scope::All,
            selected: Vec::new(),
            range: TextEdit::new(""),
            include_markup: true,
            images: 0,
            spaces: 0,
            running: None,
            error: None,
            done: None,
            failed: None,
        }
    }
}

/// The page choices, with the selected pages last when there are some.
fn scopes(st: &State) -> Vec<(Scope, String)> {
    let mut out = vec![
        (Scope::All, t::scope_all().to_string()),
        (Scope::This, t::scope_this_page().to_string()),
        (Scope::Odd, t::scope_odd().to_string()),
        (Scope::Even, t::scope_even().to_string()),
        (Scope::Range, t::scope_range().to_string()),
    ];
    if !st.selected.is_empty() {
        out.push((Scope::Selected, t::scope_selected(st.selected.len() as u64)));
    }
    out
}

/// The pages `scope` names in a document of `n` pages, `current` being this page.
fn scope_pages(scope: Scope, range: &str, current: usize, selected: &[usize], n: usize) -> Result<Vec<usize>, String> {
    Ok(match scope {
        Scope::Selected => selected.iter().copied().filter(|p| *p < n).collect(),
        Scope::This => vec![current.min(n.saturating_sub(1))],
        Scope::All => (0..n).collect(),
        Scope::Odd => (0..n).step_by(2).collect(),
        Scope::Even => (1..n).step_by(2).collect(),
        Scope::Range => reader_core::parse_page_range(range, n).map_err(|_| t::export_range_invalid(n as u64))?,
    })
}

fn pages(s: &App) -> Result<Vec<usize>, String> {
    let n = s.tab().map_or(0, |t| t.view.layout.len());
    let current = s.tab().map(|t| t.view.current_page(s.viewport)).unwrap_or(0);
    with_state(|st| scope_pages(st.scope, &st.range.text, current, &st.selected, n))
}

/// A quick whole-document count from the inspector: colour raster images and non-grey colour
/// spaces.
fn color_summary(s: &App) -> (usize, usize) {
    let Some(doc) = s.tab().and_then(|t| t.doc.as_ref()) else { return (0, 0) };
    let Some(insp) = Inspector::from_document(doc) else { return (0, 0) };
    let Ok(Some(inv)) = insp.color_inventory(&CancelToken::new()) else { return (0, 0) };
    let images = inv.non_gray_images;
    let spaces = inv.entries.iter().filter(|e| e.family != "Greyscale").count();
    (images, spaces)
}

/// Edit ▸ Convert to greyscale….
pub fn open(s: &mut App, _tx: &mut Tx) {
    if s.tab().is_none_or(|t| t.doc.is_none()) || super::editor(s).is_none() {
        return;
    }
    let selected = super::page_commands::for_dialog(s).unwrap_or_default();
    let (images, spaces) = color_summary(s);
    with_state(|st| {
        st.open = true;
        st.selected = selected;
        st.scope = if !st.selected.is_empty() { Scope::Selected } else { Scope::All };
        st.include_markup = true;
        st.images = images;
        st.spaces = spaces;
        st.running = None;
        st.error = None;
        st.done = None;
        st.failed = None;
    });
    HINT.with(|h| *h.borrow_mut() = None);
    s.mark_dirty();
}

pub fn close(s: &mut App) {
    with_state(|st| {
        st.open = false;
        st.error = None;
        st.running = None;
    });
    s.mark_dirty();
}

fn submit(s: &mut App) {
    let list = match pages(s) {
        Ok(p) => p,
        Err(e) => {
            with_state(|st| st.error = Some(e));
            s.mark_dirty();
            return;
        }
    };
    if list.is_empty() {
        let n = s.tab().map_or(0, |t| t.view.layout.len());
        with_state(|st| st.error = Some(t::export_range_invalid(n as u64)));
        s.mark_dirty();
        return;
    }
    let include_markup = with_state(|st| st.include_markup);
    let pages_count = list.len();
    if super::apply(s, Op::Greyscale { pages: Some(list), include_markup }).is_some() {
        close(s);
        let msg = t::grey_done(pages_count as u64);
        with_state(|st| {
            st.done = Some((msg, Instant::now()));
            st.error = None;
            st.failed = None;
        });
        HINT.with(|h| *h.borrow_mut() = None);
        s.mark_dirty();
    } else {
        let msg = t::grey_failed().to_string();
        close(s);
        with_state(|st| {
            st.failed = Some(msg);
            st.done = None;
        });
        s.mark_dirty();
    }
}

/// The dialog, while open.
pub fn layers(s: &App, k: &Kit, layer: &mut Vec<El>) {
    let open = with_state(|st| st.open);
    if !open {
        return;
    }
    let resolved = pages(s);
    let page_count = resolved.as_ref().map_or(0, |p| p.len());
    let name = s.tab().map(|t| t.title.clone()).unwrap_or_default();
    with_state(|st| {
        let choices = scopes(st);
        let picked = choices.iter().position(|(x, _)| *x == st.scope).unwrap_or(0);
        let words: Vec<String> = choices.iter().map(|(_, w)| w.clone()).collect();
        let of: Vec<Scope> = choices.iter().map(|(x, _)| *x).collect();
        let seg = SegmentedControl::new(&words, Some(picked))
            .fit()
            .label(t::pages_field())
            .on_pick(move |s: &mut App, i, tx: &mut Tx| {
                with_state(|st| {
                    st.scope = of.get(i).copied().unwrap_or(Scope::All);
                    st.error = None;
                    if st.scope == Scope::Range {
                        tx.focus("grey-range", true);
                    }
                });
                s.mark_dirty();
            });
        let mut picker = row()
            .gaps(4.0, 6.0)
            .center_y()
            .flex_wrap()
            .shrink()
            .min_w(0.0)
            .child(seg.build(k).key("grey-scope"));
        if st.scope == Scope::Range {
            picker = picker.child(
                TextInput::new(&st.range)
                    .label(t::pages_field())
                    .placeholder(t::export_range_example())
                    .width(Some(120.0))
                    .invalid(resolved.is_err())
                    .on_edit(range_lens)
                    .on_change(|s: &mut App, _tx: &mut Tx| {
                        with_state(|st| st.error = None);
                        s.mark_dirty();
                    })
                    .on_submit(|s: &mut App, _tx: &mut Tx| submit(s))
                    .build(k)
                    .key("grey-range"),
            );
        }
        let scope_field = Field::new().label(t::pages_field()).control(picker).build(k);
        let nothing = st.images == 0 && st.spaces == 0;
        let mut body = col().w_full().px(16.0).h(180.0).gap(10.0).child(scope_field);
        if !nothing {
            body = body.child(
                Checkbox::new(st.include_markup)
                    .label(t::grey_include_markup())
                    .on_toggle(|s: &mut App| {
                        with_state(|st| st.include_markup = !st.include_markup);
                        s.mark_dirty();
                    })
                    .build(k)
                    .key("grey-markup"),
            );
        }
        let summary = if nothing {
            t::grey_already().to_string()
        } else {
            t::grey_summary(page_count as u64, st.images, st.spaces)
        };
        body = body.child(
            text(summary)
                .font(k.ty.small.features(chrome::TNUM))
                .color(k.c.text_muted)
                .wrap()
                .w_full()
                .key("grey-summary"),
        );
        let inline = if st.scope == Scope::Range {
            resolved.as_ref().err().cloned().or_else(|| st.error.clone())
        } else {
            st.error.clone()
        };
        if let Some(e) = inline {
            body = body.child(chrome::inline_error("grey-range-error", e, k).w_full());
        }
        let busy = st.running.is_some();
        let mut foot = row().w_full().padding(16.0).gap(8.0).justify_end();
        if nothing {
            foot = foot.child(Button::new(t::close()).variant(ButtonVariant::Submit).on_press(close).build(k).key("grey-close"));
        } else {
            foot = foot
                .child(Button::new(t::cancel()).variant(ButtonVariant::Ghost).on_press(close).build(k).key("grey-cancel"))
                .child(chrome::busy_button(t::grey_btn(), busy, ButtonVariant::Submit, k).on_press(submit).build(k).key("grey-ok"));
        }
        chrome::dialog("greyscale", t::grey_title(), Some(name), k)
            .width(480.0)
            .fit()
            .open(true)
            .on_close(close)
            .child(body)
            .child(foot)
            .build(k, layer);
    });
}

/// The neutral done pill with its countdown draining along its foot; hover pauses it.
pub fn pill(_s: &App, k: &Kit) -> Option<El> {
    with_state(|st| -> Option<El> {
        let (words, started) = st.done.as_ref()?;
        let words = words.clone();
        let started = *started;
        let width = rune::text::measure(words.as_str(), &[], k.ty.small_medium, None).0.ceil() + 24.0;
        let line = HINT.with(|h| {
            let mut h = h.borrow_mut();
            if h.as_ref().is_none_or(|(at, _)| *at != started) {
                *h = Some((started, Countdown::new(SHOWN, started)));
            }
            h.as_ref().expect("hint timer just set").1.line("grey-done-time", width, 14.0, k)
        });
        let p = row()
            .key("grey-done-pill")
            .role("status")
            .min_h(28.0)
            .w(width.max(120.0))
            .px(12.0)
            .radius(14.0)
            .center_y()
            .shrink()
            .min_w(0.0)
            .fill(k.c.bg_base)
            .child(
                text(words.as_str())
                    .font(k.ty.small_medium.features(chrome::TNUM))
                    .color(k.c.text_muted)
                    .wrap()
                    .shrink()
                    .min_w(0.0)
                    .py(5.0),
            )
            .child(line)
            .on_hover_change(move |_s: &mut App, over: bool, tx: &mut Tx| {
                let started = with_state(|st| st.done.as_ref().map(|(_, at)| *at));
                let Some(started) = started else { return };
                HINT.with(|h| {
                    let mut h = h.borrow_mut();
                    if h.as_ref().is_none_or(|(at, _)| *at != started) {
                        *h = Some((started, Countdown::new(SHOWN, started)));
                    }
                    if let Some((_, timer)) = h.as_mut() {
                        timer.hover(over, tx);
                    }
                });
            });
        Some(row().w_full().px(16.0).justify_center().child(k.elevate(p, &k.elevation.floating)))
    })
}

/// The last conversion failure: an error pill with Close.
pub fn error_pill(_s: &App, k: &Kit) -> Option<El> {
    let title = with_state(|st| st.failed.clone())?;
    Some(chrome::error_pill(
        chrome::Failed {
            key: "grey-error",
            title,
            about: None,
            fix: None,
            details: None,
            close: dismiss_failed,
        },
        k,
    ))
}

fn dismiss_failed(s: &mut App) {
    with_state(|st| st.failed = None);
    s.mark_dirty();
}

/// Whether the dialog is open.
pub fn is_open() -> bool {
    STATE.with(|cell| cell.borrow().open)
}

/// Drop the done pill once its time is up (or paused by hover); true when it changed.
pub fn poll(s: &mut App) -> bool {
    let Some(started) = with_state(|st| st.done.as_ref().map(|(_, at)| *at)) else {
        HINT.with(|h| *h.borrow_mut() = None);
        return false;
    };
    let now = Instant::now();
    let expired = HINT.with(|h| {
        let mut h = h.borrow_mut();
        if h.as_ref().is_none_or(|(at, _)| *at != started) {
            *h = Some((started, Countdown::new(SHOWN, started)));
        }
        h.as_ref().and_then(|(_, c)| c.until).is_some_and(|until| now >= until)
    });
    if expired {
        with_state(|st| st.done = None);
        HINT.with(|h| *h.borrow_mut() = None);
        s.mark_dirty();
        true
    } else {
        false
    }
}
