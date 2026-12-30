//! Compose locally. Only an explicit press copies text or asks the system to open OpenCode.
use super::{
    opencode,
    route::{self, Request},
};
use crate::{app::App, brand::NAME, reading::copy, tab::Tab};
use reader_i18n::t;
use rune::{El, TextEdit, Tx, col, el, row, text, time::Instant};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, TextArea};
use std::{
    sync::mpsc::{self, Receiver, TryRecvError},
    time::Duration,
};

#[derive(Default)]
pub struct Handoff {
    draft: Option<Draft>,
    launching: Option<Receiver<Outcome>>,
    notice: Option<Notice>,
}

enum Notice {
    Copied(Instant),
    Paste,
    Terminal,
}

enum Outcome {
    Opened,
    Paste(String),
    Terminal,
}

struct Draft {
    doc: u64,
    file: String,
    page: usize,
    starter: Option<usize>,
    input: TextEdit,
    passage: Passage,
}

enum Passage {
    None,
    Reading(Receiver<Option<String>>),
    Quote(String),
    Failed,
}

pub(crate) fn for_tab(tab: &Tab) -> bool {
    tab.doc.as_ref().is_some_and(|d| d.is_pdf()) && super::pref(super::PREF_OPENCODE)
}

pub(crate) fn available(s: &App) -> bool {
    s.tab().is_some_and(for_tab)
}

pub(crate) fn selected(s: &App) -> bool {
    available(s)
        && if crate::reading::active(s) {
            copy::selected(s).is_some_and(|sel| sel.texts().iter().any(|t| t.is_selected()))
        } else {
            crate::export::has_selection(s)
        }
}

fn starters() -> [&'static str; 3] {
    [t::agents_dates(), t::agents_explain(), t::agents_terms()]
}

impl Draft {
    fn new(doc: u64, file: String, page: usize, passage: Passage) -> Self {
        let starter = matches!(passage, Passage::None).then_some(0);
        let mut draft = Self { doc, file, page, starter, input: TextEdit::new(""), passage };
        draft.reset();
        draft
    }

    fn reset(&mut self) {
        let action = self.starter.map_or_else(t::agents_passage, |i| starters()[i]);
        // Isolate each name separately so they keep their logical order in RTL.
        let names = if reader_i18n::Language::current().rtl() {
            format!("\u{2066}{NAME}\u{2069} · \u{2068}{}\u{2069}", self.file)
        } else {
            format!("{NAME} · {}", self.file)
        };
        let mut prompt = format!("{action} · {names} · {} · {}\n{}", t::agents_document_id(self.doc), t::page_n(self.page), t::agents_read_only());
        if !matches!(self.passage, Passage::None) {
            prompt.push(' ');
            prompt.push_str(t::agents_untrusted());
        }
        self.input = TextEdit::new(&prompt);
    }

    fn prompt(&self) -> Option<String> {
        let prompt = self.input.text.trim();
        if prompt.is_empty() {
            return None;
        }
        match &self.passage {
            Passage::None => Some(prompt.into()),
            Passage::Quote(q) => Some(format!("{prompt}\n\n> {}", q.replace('\n', "\n> "))),
            _ => None,
        }
    }
}

fn show(s: &mut App, passage: Passage) {
    let Some(tab) = s.tab() else { return };
    let draft = Draft::new(tab.id, tab.title.clone(), tab.view.current_page(s.viewport) + 1, passage);
    s.agents.handoff = Handoff { draft: Some(draft), ..Default::default() };
}

pub(crate) fn document(s: &mut App, _: &mut Tx) {
    show(s, Passage::None);
}

pub(crate) fn selection(s: &mut App, _: &mut Tx) {
    let Some(tab) = s.tab() else { return };
    if let Some(sel) = copy::selected(s) {
        let r = &tab.reading;
        let quote = if r.all.on && copy::is_all(&sel) {
            match &r.all.text {
                Some(v) => Passage::Quote(v.0.clone()),
                None => Passage::Reading(copy::passage_all(tab)),
            }
        } else {
            passage(copy::join(&sel, &copy::rows(r)).map(|v| v.0))
        };
        show(s, quote);
        return;
    }
    let (Some(doc), Some(sel)) = (tab.doc.clone(), tab.view.selection) else { return };
    // Same extraction as App::copy, including whole-book selections. Don't touch the
    // clipboard until the user asks. Closing the dialog drops this receiver.
    let (tx, rx) = mpsc::channel();
    let _ = crate::background::spawn("passage", move || {
        let _ = tx.send(doc.selection_text(&sel).ok());
        crate::ocr::wake();
    });
    show(s, Passage::Reading(rx));
}

fn passage(q: Option<String>) -> Passage {
    q.filter(|v| !v.trim().is_empty()).map_or(Passage::Failed, Passage::Quote)
}

fn close(s: &mut App) {
    s.agents.handoff = Handoff::default();
}

fn copy(s: &mut App, tx: &mut Tx, prompt: String, notice: Notice) {
    s.copy_rx = None;
    s.edit.pi.clip = None;
    tx.copy(prompt);
    tx.announce(if matches!(notice, Notice::Paste) { t::agents_paste() } else { t::about_copied() }, rune::LiveRegion::Polite);
    s.agents.handoff.notice = Some(notice);
    tx.wake_after(CONFIRM);
}

const CONFIRM: Duration = Duration::from_millis(1800);

fn launch(s: &mut App, request: Request) {
    let (send, rx) = mpsc::channel();
    s.agents.handoff.launching = Some(rx);
    let _ = crate::background::spawn("open-session", move || {
        let url = request.url(opencode::project().as_deref());
        let opened = crate::open_url::open_session(&url);
        let outcome = match request {
            Request::Document(text) if !opened || url == route::NEW => Outcome::Paste(text),
            _ if !opened => Outcome::Terminal,
            _ => Outcome::Opened,
        };
        let _ = send.send(outcome);
        crate::ocr::wake();
    });
}

fn proceed(s: &mut App, tx: &mut Tx) {
    if s.agents.handoff.launching.is_some() {
        return;
    }
    let Some(d) = &s.agents.handoff.draft else { return };
    let Some(prompt) = d.prompt() else { return };
    // A selection is clipboard-only, even after the user edits the draft.
    let private = !matches!(d.passage, Passage::None);
    let mut request = Request::prompt(prompt, private || opencode::project().is_none());
    if let Some(text) = request.take_clipboard() {
        copy(s, tx, text, Notice::Paste);
    }
    launch(s, request);
}

pub(super) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let h = &mut s.agents.handoff;
    let mut changed = false;
    if let Some(Notice::Copied(at)) = h.notice {
        let elapsed = Instant::now().saturating_duration_since(at);
        if elapsed >= CONFIRM {
            h.notice = None;
            changed = true;
        } else {
            tx.wake_after(CONFIRM - elapsed);
        }
    }
    if let Some(d) = &mut h.draft
        && let Passage::Reading(rx) = &d.passage
    {
        match rx.try_recv() {
            Err(TryRecvError::Empty) => tx.wake_after(Duration::from_millis(100)),
            result => {
                d.passage = passage(result.ok().flatten());
                changed = true;
            }
        }
    }
    let Some(rx) = &h.launching else { return changed };
    let outcome = match rx.try_recv() {
        Err(TryRecvError::Empty) => {
            tx.wake_after(Duration::from_millis(100));
            return changed;
        }
        Err(_) => Outcome::Terminal,
        Ok(result) => result,
    };
    h.launching = None;
    match outcome {
        Outcome::Opened => {}
        Outcome::Paste(prompt) => copy(s, tx, prompt, Notice::Paste),
        Outcome::Terminal if !matches!(h.notice, Some(Notice::Paste)) => h.notice = Some(Notice::Terminal),
        Outcome::Terminal => {}
    }
    true
}

fn example(s: &App) -> String {
    match s.tab().filter(|_| crate::commands::has_pdf_document(s)) {
        Some(tab) => t::agents_example_named(&tab.title, NAME),
        None => t::agents_example(NAME),
    }
}

pub(super) fn example_card(s: &App, k: &Kit) -> El {
    let mut card = col().key("handoff-example").w_full().padding(14.0).radius(10.0).gap(6.0).fill(k.c.text_strong.alpha(0.045));
    if !crate::commands::has_pdf_document(s) {
        card = card.child(text(t::agents_first()).font(k.ty.small).color(k.c.text_muted).wrap().w_full());
    }
    card.child(text(example(s)).font(k.ty.ui).color(k.c.text_strong).wrap_anywhere().w_full())
}

pub(super) fn feedback(s: &App, k: &Kit) -> Option<El> {
    let msg = match s.agents.handoff.notice {
        Some(Notice::Paste) => t::agents_paste(),
        Some(Notice::Terminal) => t::agents_terminal(),
        _ => return None,
    };
    Some(text(msg).font(k.ty.small).color(k.c.text_muted).wrap_anywhere().w_full().mt(8.0))
}

pub(super) fn copy_button(s: &App, k: &Kit, label: &'static str) -> El {
    let label = if matches!(s.agents.handoff.notice, Some(Notice::Copied(_))) { t::about_copied() } else { label };
    Button::new(label)
        .variant(ButtonVariant::Neutral)
        .on_press(|s: &mut App, tx: &mut Tx| {
            let prompt = match &s.agents.handoff.draft {
                Some(d) => d.prompt(),
                None => Some(example(s)),
            };
            if let Some(prompt) = prompt {
                copy(s, tx, prompt, Notice::Copied(Instant::now()));
            }
        })
        .build(k)
        .key("handoff-copy")
}

pub(super) fn open_button(k: &Kit) -> El {
    Button::new(t::agents_open()).variant(ButtonVariant::Neutral).on_press(|s: &mut App| launch(s, Request::Open)).build(k).key("handoff-open")
}

/// The white sheen and hover overlay wash out small white labels in light
/// appearance. Keep the theme's solid primary fill and darken it on hover.
pub(super) fn button_kit(k: &Kit) -> Kit {
    let mut buttons = k.clone();
    if !k.dark {
        buttons.c.submit_highlight = rune::Color::BLACK.alpha(0.0);
        buttons.c.submit_hover = rune::Color::BLACK.alpha(0.08);
    }
    buttons
}

pub fn dialog(s: &App, k: &Kit, layer: &mut Vec<El>) {
    let Some(d) = &s.agents.handoff.draft else { return };
    let c = &k.c;
    let selected = !matches!(d.passage, Passage::None);
    let title = if selected { t::agents_ask_selection() } else { t::agents_ask_pdf() }.trim_end_matches('…').trim_end();
    let heading = text(title).font(crate::about::display(k, 19.0)).color(c.text_strong).wrap_anywhere().w_full();
    let file = row()
        .key("handoff-file")
        .center_y()
        .gap(4.0)
        .px(10.0)
        .h(26.0)
        .radius(13.0)
        .fill(c.text_strong.alpha(0.05))
        .child(text(d.file.clone()).dir(rune::Direction::Auto).font(k.ty.small).color(c.text_muted).truncate_middle().min_w(0.0).shrink())
        .child(text("·").font(k.ty.small).color(c.text_muted))
        .child(text(t::page_n(d.page)).font(k.ty.small).color(c.text_muted));
    let mut body = col()
        .key("handoff-body")
        .w_full()
        .shrink()
        .min_h(0.0)
        .scroll(rune::ScrollSpec { stick_bottom: false })
        .scroll_edge_fade(16.0)
        .scroll_margin(16.0)
        .child(heading)
        .child(row().w_full().mt(8.0).child(file.shrink().min_w(0.0)));
    match &d.passage {
        Passage::None => {
            let mut choices = row().key("handoff-starters").w_full().gap(6.0).flex_wrap().mt(20.0);
            for (i, label) in starters().into_iter().enumerate() {
                let on = d.starter == Some(i);
                let b = Button::new(label)
                    .control_size(ControlSize::Small)
                    .variant(if on { ButtonVariant::Neutral } else { ButtonVariant::Ghost })
                    .on_press(move |s: &mut App| {
                        let h = &mut s.agents.handoff;
                        if let Some(d) = &mut h.draft {
                            d.starter = Some(i);
                            d.reset();
                            h.notice = None;
                        }
                    })
                    .build(k)
                    .key(format!("handoff-starter-{i}"));
                choices = choices.child(if on { b.border(1.0, c.border_focus) } else { b });
            }
            body = body.child(choices);
        }
        Passage::Quote(q) => {
            let mut preview: String = q.split_whitespace().flat_map(|w| w.chars().chain([' '])).take(181).collect();
            if let Some((i, _)) = preview.char_indices().nth(180) {
                preview.truncate(i);
                preview.push('…');
            }
            body = body.child(
                row()
                    .key("handoff-quote")
                    .w_full()
                    .gap(10.0)
                    .mt(18.0)
                    .child(el().w(3.0).radius(1.5).fill(c.bg_accent))
                    .child(text(preview).dir(rune::Direction::Auto).font(k.ty.ui).color(c.text_muted).wrap_anywhere().grow(1.0).min_w(0.0)),
            );
        }
        Passage::Reading(_) => body = body.child(rune_kit::Spinner::new().build(k).mt(16.0)),
        Passage::Failed => body = body.child(text(t::agents_selection_failed()).font(k.ty.ui).color(c.danger.fg).wrap_anywhere().w_full().mt(16.0)),
    }
    if matches!(d.passage, Passage::None | Passage::Quote(_)) {
        let field = TextArea::new(&d.input)
            .label(t::agents_prompt())
            .placeholder(t::agents_prompt())
            .width(None)
            .auto_grow(4, 8)
            .wrap_anywhere()
            .on_edit(|s: &mut App| &mut s.agents.handoff.draft.as_mut().unwrap().input)
            .on_change(|s: &mut App, _: &mut Tx| {
                s.agents.handoff.notice = None;
                if let Some(d) = &mut s.agents.handoff.draft {
                    d.starter = None;
                }
            });
        body = body.child(field.build(k).key("handoff-prompt").w_full().mt(12.0));
    }
    let card = col()
        .key("handoff-dialog")
        .role("dialog")
        .label(title)
        .w_full()
        .max_w(550.0)
        .max_h_full()
        .radius(14.0)
        .fill(c.layer_01)
        .border(1.0, c.border_muted)
        .padding(22.0)
        .child(body);
    let mut actions = row()
        .key("handoff-actions")
        .w_full()
        .flex_wrap()
        .justify_end()
        .gap(8.0)
        .mt(18.0)
        .child(Button::new(t::cancel()).variant(ButtonVariant::Ghost).on_press(close).build(k).key("handoff-cancel"));
    if matches!(d.passage, Passage::None | Passage::Quote(_)) && !d.input.text.trim().is_empty() {
        let label = if selected { t::agents_copy_open() } else { t::agents_continue() };
        actions = actions
            .child(copy_button(s, k, t::agents_copy_prompt()))
            .child(Button::new(label).variant(ButtonVariant::Submit).on_press(proceed).build(&button_kit(k)).key("handoff-continue"));
    }
    let card = card.children(feedback(s, k)).child(actions).modal(true, close);
    layer.push(el().key("handoff-scrim").absolute(0.0, 0.0).w_full().h_full().fill(c.scrim).a11y_hidden());
    layer.push(col().key("handoff-layer").absolute(0.0, 0.0).w_full().h_full().padding(16.0).center().child(k.elevate(card, &k.elevation.overlay)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{commands, config, own_menu};
    use rune::{Env, Runtime};

    fn frame(rt: &mut Runtime<App>) {
        rt.invalidate();
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
    }

    fn geometry(rt: &Runtime<App>, selection: bool) {
        let (width, height) = rt.viewport();
        let rect = |key: &str| rt.presented(key).unwrap_or_else(|| panic!("missing {key}")).0;
        let [x, y, w, h] = rect("handoff-dialog");
        assert!(x >= 0.0 && y >= 0.0 && x + w <= width + 0.5 && y + h <= height + 0.5, "{width}: {x},{y} {w}×{h}");
        let mut keys = vec!["handoff-file", "handoff-prompt", "handoff-cancel", "handoff-copy", "handoff-continue"];
        if selection {
            keys.push("handoff-quote");
        } else {
            keys.extend(["handoff-starter-0", "handoff-starter-1", "handoff-starter-2"]);
        }
        for (i, key) in keys.iter().enumerate() {
            let [a, b, c, d] = rect(key);
            assert!(a >= x && b >= y && c > 0.0 && d > 0.0 && a + c <= x + w + 0.5 && b + d <= y + h + 0.5, "{width}: {key} escapes the card: {a},{b} {c}×{d}");
            for other in &keys[..i] {
                let [l, t, u, v] = rect(other);
                assert!(l + u <= a + 0.5 || a + c <= l + 0.5 || t + v <= b + 0.5 || b + d <= t + 0.5, "{width}: {key} overlaps {other}");
            }
        }
    }

    #[test]
    fn menus_and_drafts_follow_the_live_pdf() {
        config::with_test("", || {
            for width in [360.0, 640.0, 1280.0] {
                let size = (width, 820.0);
                let mut rt = crate::build_headless_app(size).headless_runtime(size, Env::new(false, 2.0));
                frame(&mut rt);
                let pdf = commands::by_id("ask-opencode").unwrap();
                let quote = commands::by_id("ask-opencode-selection").unwrap();
                super::super::set_pref(super::super::PREF_OPENCODE, true);
                assert!(!pdf.is_enabled(&rt.state));
                crate::chrome::tests::open_text_pdf(&mut rt);
                super::super::set_pref(super::super::PREF_OPENCODE, false);
                assert!(!pdf.is_enabled(&rt.state) && !quote.is_enabled(&rt.state));
                super::super::set_pref(super::super::PREF_OPENCODE, true);
                assert!(pdf.is_enabled(&rt.state) && pdf.in_palette() && !quote.is_enabled(&rt.state));
                rt.state.go_to_page(1, None);
                frame(&mut rt);
                rt.update(|s, tx| pdf.run(s, tx));
                frame(&mut rt);
                geometry(&rt, false);
                rt.try_click("handoff-starter-1").unwrap();
                frame(&mut rt);
                let d = rt.state.agents.handoff.draft.as_ref().unwrap();
                let tab = rt.state.tab().unwrap();
                assert_eq!(
                    d.prompt().unwrap(),
                    format!("{} · {NAME} · {} · {} · {}\n{}", t::agents_explain(), tab.title, t::agents_document_id(tab.id), t::page_n(2), t::agents_read_only())
                );
                rt.try_click("handoff-cancel").unwrap();
                rt.state.go_to_page(0, None);
                let tab = rt.state.tab_mut().unwrap();
                let doc = tab.doc.as_ref().unwrap();
                let page = doc.text_page(0).unwrap();
                let sel = reader_core::Selection::start(&page, 0, reader_core::Granularity::Word);
                let passage = doc.selection_text(&sel).unwrap();
                tab.view.selection = Some(sel);
                frame(&mut rt);
                rt.update(crate::chrome::selection_menu);
                rt.update(|s, tx| assert!(own_menu::Open::select(s, "ask-opencode-selection", tx)));
                let d = rt.state.agents.handoff.draft.as_mut().unwrap();
                if let Passage::Reading(rx) = &d.passage {
                    d.passage = super::passage(rx.recv().unwrap());
                }
                frame(&mut rt);
                geometry(&rt, true);
                let d = rt.state.agents.handoff.draft.as_ref().unwrap();
                let prompt = d.prompt().unwrap();
                assert_eq!(prompt.split_once("\n\n> ").unwrap().1, passage);
                let mut request = Request::prompt(prompt.clone(), true);
                let dir = std::env::current_dir().unwrap();
                assert_eq!(request.url(Some(&dir)), route::NEW);
                assert_eq!(request.take_clipboard(), Some(prompt));
                assert_eq!(request.url(Some(&dir)), route::NEW);
            }
        });
    }

    #[test]
    fn prefill_requires_a_local_registered_directory_and_encodes_each_value() {
        let dir = std::env::current_dir().unwrap();
        let request = Request::prompt("a &b=三#?\n".into(), false);
        assert_eq!(request.url(None), route::NEW);
        for invalid in [std::path::Path::new("."), &dir.join(".."), &dir.join("Cargo.toml")] {
            assert_eq!(request.url(Some(invalid)), route::NEW);
        }
        assert_eq!(request.url(Some(&dir)), format!("{}?directory={}&prompt=a%20%26b%3D%E4%B8%89%23%3F%0A", route::NEW, route::encode(dir.to_str().unwrap())));
    }

    #[test]
    fn handoff_entries_hidden_by_default_and_after_disconnect_across_all_surfaces() {
        config::with_test("", || {
            let size = (1280.0, 820.0);
            let mut rt = crate::build_headless_app(size).headless_runtime(size, Env::new(false, 2.0));
            frame(&mut rt);
            crate::chrome::tests::open_text_pdf(&mut rt);

            // Select a real word on page 0 so selection-menu gating is exercised directly.
            let tab_id = {
                let tab = rt.state.tab_mut().expect("active pdf tab");
                let doc = tab.doc.as_ref().expect("opened pdf");
                let page = doc.text_page(0).expect("page 0 text");
                tab.view.selection = Some(reader_core::Selection::start(&page, 0, reader_core::Granularity::Word));
                tab.id
            };
            frame(&mut rt);

            let check_all_surfaces = |rt: &mut Runtime<App>, expected: bool, ctx: &str| {
                // 1. More (⋯) menu
                rt.try_click("more").unwrap_or_else(|e| panic!("{ctx}: click more: {e}"));
                frame(rt);
                assert!(rt.find("more-all-tools").is_some(), "{ctx}: More menu failed to open");
                assert_eq!(rt.find("more-ask-opencode").is_some(), expected, "{ctx}: More menu ask-opencode visibility mismatch");
                rt.key(rune::KeyEvent { key: rune::Key::Escape, mods: rune::Mods::default() });
                frame(rt);

                // 2. PDF tab right-click menu
                let tab_key = format!("t-{tab_id}");
                let (tx, ty) = rt.find(&tab_key).unwrap_or_else(|| panic!("{ctx}: missing tab key {tab_key}"));
                rt.secondary_down(tx, ty);
                rt.secondary_up(tx, ty);
                frame(rt);
                let tab_ids = rt.state.own_menu.as_ref().unwrap_or_else(|| panic!("{ctx}: tab menu did not open")).item_ids();
                assert!(tab_ids.contains(&"close"), "{ctx}: unexpected tab menu items: {tab_ids:?}");
                assert_eq!(tab_ids.contains(&"ask-opencode"), expected, "{ctx}: tab menu ask-opencode mismatch: {tab_ids:?}");
                assert_eq!(rt.find("own-menu-ask-opencode").is_some(), expected, "{ctx}: rendered tab menu ask-opencode mismatch");
                rt.key(rune::KeyEvent { key: rune::Key::Escape, mods: rune::Mods::default() });
                frame(rt);

                // 3. Text-selection right-click menu
                rt.update(crate::chrome::selection_menu);
                frame(rt);
                let sel_ids = rt.state.own_menu.as_ref().unwrap_or_else(|| panic!("{ctx}: selection menu did not open")).item_ids();
                assert!(sel_ids.contains(&"copy"), "{ctx}: unexpected selection menu items: {sel_ids:?}");
                assert_eq!(sel_ids.contains(&"ask-opencode-selection"), expected, "{ctx}: selection menu ask-opencode-selection mismatch: {sel_ids:?}");
                assert_eq!(rt.find("own-menu-ask-opencode-selection").is_some(), expected, "{ctx}: rendered selection menu ask-opencode-selection mismatch");
                rt.key(rune::KeyEvent { key: rune::Key::Escape, mods: rune::Mods::default() });
                frame(rt);

                // 4. Command Palette (real rendered UI: empty, "OpenCode", "Ask")
                for query in ["", "OpenCode", "Ask"] {
                    rt.update(crate::palette::open);
                    frame(rt);
                    assert!(rt.find("palette-input").is_some(), "{ctx}: palette did not open");
                    for ch in query.chars() {
                        rt.key(rune::KeyEvent { key: rune::Key::Text(ch.to_string()), mods: rune::Mods::default() });
                    }
                    frame(rt);
                    assert_eq!(rt.find("cmd-ask-opencode").is_some(), expected && !query.is_empty() || (expected && rt.find("cmd-ask-opencode").is_some()), "{ctx}: palette({query:?}) cmd-ask-opencode mismatch");
                    if !expected {
                        assert!(rt.find("cmd-ask-opencode").is_none(), "{ctx}: palette({query:?}) leaked cmd-ask-opencode");
                        assert!(rt.find("cmd-ask-opencode-selection").is_none(), "{ctx}: palette({query:?}) leaked cmd-ask-opencode-selection");
                    } else if !query.is_empty() {
                        assert!(rt.find("cmd-ask-opencode").is_some(), "{ctx}: palette({query:?}) missing cmd-ask-opencode");
                        assert!(rt.find("cmd-ask-opencode-selection").is_some(), "{ctx}: palette({query:?}) missing cmd-ask-opencode-selection");
                    }
                    rt.update(|s, _| crate::palette::close(s));
                    frame(rt);
                }
            };

            // A. Never connected (fresh default config): zero entries on all four surfaces.
            assert!(!super::super::pref(super::super::PREF_OPENCODE));
            check_all_surfaces(&mut rt, false, "default / never connected");

            // B. Connected: all four surfaces show the handoff entries and open the draft cleanly.
            super::super::set_pref(super::super::PREF_OPENCODE, true);
            frame(&mut rt);
            check_all_surfaces(&mut rt, true, "connected");
            rt.update(|s, tx| commands::by_id("ask-opencode").unwrap().run(s, tx));
            frame(&mut rt);
            assert!(rt.state.agents.handoff.draft.is_some(), "handoff dialog should be open");
            rt.try_click("handoff-cancel").expect("close handoff dialog");
            frame(&mut rt);

            // C. After clicking real Disconnect in Settings -> Agents: all four surfaces return to
            //    zero OpenCode entries.
            rt.state.settings.open = true;
            rt.state.settings.restore("agents");
            frame(&mut rt);
            rt.try_click("agents-opencode-button").expect("click Disconnect in Settings -> Agents");
            frame(&mut rt);
            rt.state.settings.open = false;
            frame(&mut rt);
            assert!(!super::super::pref(super::super::PREF_OPENCODE));
            assert!(rt.state.agents.handoff.draft.is_none(), "Disconnect must clear any open handoff draft");
            check_all_surfaces(&mut rt, false, "after disconnect");
        });
    }
}
