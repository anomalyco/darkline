//! Scope-aware keyboard shortcuts across Document and Presentation modes (#748):
//! binding Right/Left to Document `next-page`/`previous-page` while Presentation
//! `present-next`/`present-prev` keep Right/Left must produce zero conflict notices, persist and
//! reload cleanly, advance pages in Document mode, preserve Find text-field cursor editing, block
//! Document shortcuts while presenting, advance slides in Presentation mode (even if Find had focus
//! on entry), and still detect same-scope and always-active Global conflicts.
//!
//! `--plant-bug` (`desktop-ui-shortcut-scopes-present-clash`) simulates the old cross-scope clash
//! where giving Document `next-page` the Right arrow swapped/stole Right from Presentation
//! `present-next`, so entering Presentation and pressing Right fails to advance the slide.

use super::{Desktop, Rt, key, mod_key, settle, snap};
use crate::common;
use reader_desktop::commands;
use reader_desktop::keymap::{self, Taken};
use reader_desktop::rune::{Chord, ChordKey, Key, KeyPlatform, Mods};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "desktop-ui-shortcut-scopes";
const BUG: &str = "desktop-ui-shortcut-scopes-present-clash";
const PAGE_COUNT: usize = 3;

fn plain_deck_pdf() -> Vec<u8> {
    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >>".to_string(),
    ];
    for _ in 0..PAGE_COUNT {
        objs.push("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] >>".to_string());
    }
    common::pdf(&objs)
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(super) enum ScopeAction {
    /// Clear scroll-right/scroll-left, record Right/Left on next-page/previous-page via Settings
    /// UI while present-next/present-prev keep Right/Left, verify reload and same-scope conflicts.
    BindSharedArrows,
    /// Press Right in Document mode (or Presentation mode when presenting).
    PressRight,
    /// Press Left in Document mode (or Presentation mode when presenting).
    PressLeft,
    /// Open Find bar in Document mode, type text, press Right/Left, and close Find: page must not change.
    TextInputRight,
    /// Enter Presentation mode from the current Document page (optionally with Find focused on entry).
    EnterPresent { from_find: bool },
    /// Press Mod+F while presenting: Document Find must stay closed.
    DocShortcutWhilePresenting,
    /// Exit Presentation mode via Esc and land on the presented slide.
    ExitPresent,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct Model {
    bound: bool,
    presenting: bool,
    find_open: bool,
    page: usize,
    steps: usize,
}

/// Drops the headless app and restores process-global shortcuts to defaults so subsequent tear
/// suites in the same process never observe mutated `keymap` / `config` state.
struct ScopeApp(Option<Desktop>);

impl Drop for ScopeApp {
    fn drop(&mut self) {
        drop(self.0.take());
        keymap::reset_all();
    }
}

pub(super) struct ShortcutScopes;
struct ShortcutScopesHost;

fn doc_page(rt: &Rt) -> Result<usize, String> {
    let tab = rt.state.tab().ok_or("no active tab")?;
    Ok(tab.view.current_page(rt.state.viewport))
}

fn present_page(rt: &Rt) -> Result<usize, String> {
    reader_desktop::present::snapshot(&rt.state).map(|s| s.page).ok_or_else(|| "presentation not active".into())
}

fn record_in_settings(rt: &mut Rt, cmd_id: &str, k: Key) -> Result<(), String> {
    let btn = format!("sc-{cmd_id}");
    rt.update(move |_, tx| tx.focus(btn, true));
    settle(rt);
    key(rt, Key::Enter, Mods::default());
    if !rt.state.settings.recording() {
        return Err(format!("pressing Return on sc-{cmd_id} did not start recording"));
    }
    key(rt, k, Mods::default());
    if reader_desktop::settings::notice_open(&rt.state) {
        return Err(format!("recording shortcut for {cmd_id} triggered an unexpected conflict notice"));
    }
    if rt.state.settings.recording() {
        return Err(format!("recording for {cmd_id} stayed open after valid chord"));
    }
    Ok(())
}

fn verify_bind_and_reload(rt: &mut Rt, planted: bool) -> Result<(), String> {
    let right = Chord::new(ChordKey::Right);
    let left = Chord::new(ChordKey::Left);
    let next_page = commands::by_id("next-page").ok_or("missing next-page")?;
    let prev_page = commands::by_id("previous-page").ok_or("missing previous-page")?;
    let present_next = commands::by_id("present-next").ok_or("missing present-next")?;
    let present_prev = commands::by_id("present-prev").ok_or("missing present-prev")?;
    let scroll_right = commands::by_id("scroll-right").ok_or("missing scroll-right")?;
    let all_cmds = commands::by_id("all-commands").ok_or("missing all-commands")?;
    let p = KeyPlatform::current();

    keymap::reset_all();

    // Same-scope conflicts must fire on defaults.
    if !matches!(keymap::taken(&right, next_page), Some(Taken::Command(o)) if o.id() == scroll_right.id()) {
        return Err("default Document scroll-right did not conflict with next-page on Right".into());
    }
    if !matches!(keymap::taken(&right, present_prev), Some(Taken::Command(o)) if o.id() == present_next.id()) {
        return Err("default Presentation present-next did not conflict with present-prev on Right".into());
    }
    let mod_k = keymap::parse("mod+k").ok_or("mod+k parse")?.remove(0);
    if !matches!(keymap::taken(&mod_k, present_next), Some(Taken::Command(o)) if o.id() == all_cmds.id()) {
        return Err("always-active Global all-commands did not conflict with Presentation".into());
    }

    // Clear Document scroll-right and scroll-left.
    keymap::set("scroll-right", &[]);
    keymap::set("scroll-left", &[]);

    if planted {
        // Simulate the old cross-scope clash: binding Right to Document next-page forced a Swap
        // with Presentation present-next, stripping Right from present-next.
        let old_next = keymap::chords("next-page");
        keymap::set("present-next", &old_next);
        keymap::set("next-page", &[right]);
        keymap::set("previous-page", &[left]);
    } else {
        // Both LTR and RTL arrow polarities must be conflict-free once scroll arrows are cleared.
        for (chord, cmd) in [(right, next_page), (left, prev_page), (left, next_page), (right, prev_page)] {
            if let Some(Taken::Command(other)) = keymap::taken(&chord, cmd) {
                return Err(format!("binding {chord} to {} falsely conflicted with {}", cmd.id(), other.id()));
            }
        }

        // Drive the real Settings -> Keyboard shortcuts recording flow.
        rt.update(reader_desktop::settings::open_shortcuts);
        settle(rt);
        record_in_settings(rt, "next-page", Key::Right)?;
        record_in_settings(rt, "previous-page", Key::Left)?;

        // Verify present-next and present-prev kept Right/Left BEFORE re-recording them.
        if !keymap::chords("present-next").iter().any(|c| c.same_keys(&right, p)) {
            return Err("recording Right on next-page silently cleared present-next".into());
        }
        if !keymap::chords("present-prev").iter().any(|c| c.same_keys(&left, p)) {
            return Err("recording Left on previous-page silently cleared present-prev".into());
        }

        record_in_settings(rt, "present-next", Key::Right)?;
        record_in_settings(rt, "present-prev", Key::Left)?;
        rt.update(reader_desktop::settings::leave);
        settle(rt);
    }

    // Reload from persisted settings.toml and verify bindings survive reload.
    let exported = reader_desktop::config::export();
    reader_desktop::config::import(&exported).map_err(|e| format!("settings.toml re-import failed: {e}"))?;
    keymap::reread();

    let probs = keymap::problems();
    if !probs.is_empty() {
        return Err(format!("shortcut problems after reload: {probs:?}"));
    }
    if keymap::chords("next-page") != vec![right] {
        return Err(format!("next-page lost Right after reload: {:?}", keymap::chords("next-page")));
    }
    if keymap::chords("previous-page") != vec![left] {
        return Err(format!("previous-page lost Left after reload: {:?}", keymap::chords("previous-page")));
    }
    if !planted {
        if !keymap::chords("present-next").iter().any(|c| c.same_keys(&right, p)) {
            return Err(format!("present-next lost Right after reload: {:?}", keymap::chords("present-next")));
        }
        if !keymap::chords("present-prev").iter().any(|c| c.same_keys(&left, p)) {
            return Err(format!("present-prev lost Left after reload: {:?}", keymap::chords("present-prev")));
        }
    }
    // Same-scope Document conflict must still fire after rebinding.
    if !matches!(keymap::taken(&right, prev_page), Some(Taken::Command(o)) if o.id() == next_page.id()) {
        return Err("same-scope Document conflict between previous-page and next-page failed after rebinding".into());
    }
    Ok(())
}

impl Host for ShortcutScopesHost {
    type App = ScopeApp;
    type Action = ScopeAction;
    type Reply = (bool, usize);
    type Snap = ();

    fn open(&self, ctx: &HostCtx) -> Result<ScopeApp, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        let pdf_path = dir.join("slides.pdf");
        std::fs::write(&pdf_path, plain_deck_pdf()).map_err(|e| Failure::assert(HOST, format!("{}: {e}", pdf_path.display())))?;
        let app = Desktop::start(dir)?;
        app.run(move |rt| {
            rt.state.open_path(pdf_path);
            settle(rt);
            Ok(snap(rt))
        })
        .map_err(|e| Failure::assert(HOST, e))?;
        Ok(ScopeApp(Some(app)))
    }

    fn act(&self, app: &mut ScopeApp, action: ScopeAction, ctx: &HostCtx) -> Result<(bool, usize), Failure> {
        let planted = ctx.bug.as_deref() == Some(BUG);
        let desktop = app.0.as_mut().ok_or_else(|| Failure::assert(HOST, "closed"))?;
        let out = std::sync::Arc::new(std::sync::Mutex::new((false, 0usize)));
        let out_c = std::sync::Arc::clone(&out);
        desktop
            .run(move |rt| {
                match action {
                    ScopeAction::BindSharedArrows => {
                        verify_bind_and_reload(rt, planted)?;
                    }
                    ScopeAction::PressRight => {
                        key(rt, Key::Right, Mods::default());
                    }
                    ScopeAction::PressLeft => {
                        key(rt, Key::Left, Mods::default());
                    }
                    ScopeAction::TextInputRight => {
                        let before = doc_page(rt)?;
                        rt.update(commands::open_search);
                        settle(rt);
                        key(rt, Key::Text("ab".into()), Mods::default());
                        key(rt, Key::Left, Mods::default());
                        key(rt, Key::Right, Mods::default());
                        let during = doc_page(rt)?;
                        key(rt, Key::Escape, Mods::default());
                        if during != before {
                            return Err(format!("Right/Left while Find text field had focus changed page {before} -> {during}"));
                        }
                        if rt.state.search_open {
                            return Err("Esc did not close Find bar".into());
                        }
                    }
                    ScopeAction::EnterPresent { from_find } => {
                        if from_find {
                            rt.update(commands::open_search);
                            settle(rt);
                            key(rt, Key::Text("x".into()), Mods::default());
                            rt.update(reader_desktop::present::enter);
                        } else {
                            #[cfg(target_os = "macos")]
                            rt.update(reader_desktop::present::enter);
                            #[cfg(not(target_os = "macos"))]
                            key(rt, Key::Function(5), Mods::default());
                        }
                        settle(rt);
                        if !reader_desktop::present::is_active(&rt.state) {
                            return Err("failed to enter Presentation mode".into());
                        }
                    }
                    ScopeAction::DocShortcutWhilePresenting => {
                        let was_open = rt.state.search_open;
                        mod_key(rt, 'f');
                        if !was_open && rt.state.search_open {
                            return Err("Document shortcut Mod+F opened Find during Presentation".into());
                        }
                    }
                    ScopeAction::ExitPresent => {
                        key(rt, Key::Escape, Mods::default());
                        settle(rt);
                        if reader_desktop::present::is_active(&rt.state) {
                            return Err("Esc did not exit Presentation mode".into());
                        }
                        if rt.state.search_open {
                            key(rt, Key::Escape, Mods::default());
                            settle(rt);
                        }
                    }
                }
                let presenting = reader_desktop::present::is_active(&rt.state);
                let page = if presenting { present_page(rt)? } else { doc_page(rt)? };
                *out_c.lock().expect("lock") = (presenting, page);
                Ok(snap(rt))
            })
            .map_err(|e| Failure::assert(HOST, e))?;
        let res = *out.lock().expect("lock");
        Ok(res)
    }
}

impl Test for ShortcutScopes {
    type State = Model;
    type Action = ScopeAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some("Document next-page/previous-page and Presentation present-next/present-prev share Right/Left without conflict, persist across reload, keep text-input focus safe, and dispatch cleanly across mode switches".into()),
            max_steps: Some(18),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, ShortcutScopesHost)
    }

    fn state(&self) -> Model {
        Model::default()
    }

    fn choices(&self, w: &World<'_, Model>) -> Vec<Choice<ScopeAction>> {
        use ScopeAction::*;
        let m = &*w.state;
        if !m.bound {
            return vec![Choice::exact(BindSharedArrows)];
        }
        if m.presenting {
            vec![
                Choice::exact(PressRight).weight(4),
                Choice::exact(PressLeft).weight(3),
                Choice::exact(DocShortcutWhilePresenting).weight(2),
                Choice::exact(ExitPresent).weight(3),
            ]
        } else {
            vec![
                Choice::exact(PressRight).weight(4),
                Choice::exact(PressLeft).weight(3),
                Choice::exact(TextInputRight).weight(2),
                Choice::exact(EnterPresent { from_find: false }).weight(2),
                Choice::exact(EnterPresent { from_find: true }).weight(2),
            ]
        }
    }

    fn act(&self, w: &mut World<'_, Model>, action: ScopeAction) -> Result<(), Failure> {
        let m = &mut *w.state;
        m.steps += 1;
        match action {
            ScopeAction::BindSharedArrows => {
                m.bound = true;
            }
            ScopeAction::PressRight => {
                m.page = (m.page + 1).min(PAGE_COUNT - 1);
            }
            ScopeAction::PressLeft => {
                m.page = m.page.saturating_sub(1);
            }
            ScopeAction::TextInputRight => {}
            ScopeAction::EnterPresent { from_find } => {
                m.presenting = true;
                m.find_open = from_find;
            }
            ScopeAction::DocShortcutWhilePresenting => {}
            ScopeAction::ExitPresent => {
                m.presenting = false;
                m.find_open = false;
            }
        }
        w.send(HOST, action);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, Model>, _sent: &tear_host::Sent, reply: serde_json::Value) -> Result<(), Failure> {
        let (presenting, page): (bool, usize) = serde_json::from_value(reply).map_err(|e| Failure::assert(HOST, format!("bad reply: {e}")))?;
        let m = &*w.state;
        if presenting != m.presenting {
            return Err(Failure::assert(HOST, format!("step {}: presenting={presenting}, expected {}", m.steps, m.presenting)));
        }
        if page != m.page {
            return Err(Failure::assert(HOST, format!("step {}: page={page}, expected {} (presenting={presenting})", m.steps, m.page)));
        }
        Ok(())
    }
}
