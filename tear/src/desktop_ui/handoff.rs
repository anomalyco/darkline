//! Drive the native launch planner with real project directories and edited
//! prompts, and verify on a real headless Desktop (built without `agents`,
//! matching web/non-agent surfaces) that zero OpenCode handoff entries ever
//! leak into More (⋯), tab context menu, selection context menu, or Command Palette.
#[path = "../../../apps/desktop/src/agents/route.rs"]
mod route;
use super::{Desktop, FRAME, Pdf, settle, snap, stream};
use crate::common;
use reader_desktop::rune::{Key, KeyEvent, Mods};
use route::{NEW, Request};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "desktop-ui-opencode-handoff";
const BUG: &str = "handoff-selection-prefill";
const BUG_SURFACE_LEAK: &str = "handoff-disconnected-leak";

pub(super) struct Handoff;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(super) enum Action {
    Register,
    Disconnect,
    Edit,
    Quote,
    Document,
    VerifyDisconnectedSurfaces,
}

pub(super) struct Session {
    desktop: Desktop,
    project: Option<PathBuf>,
    text: String,
}

fn text_fixture() -> Vec<u8> {
    let mut p = Pdf::new();
    p.str(1, "<< /Type /Catalog /Pages 2 0 R >>");
    p.str(2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    p.str(3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 500] /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>");
    p.str(4, stream("BT /F1 18 Tf 40 420 Td (Contract renewal terms) Tj ET", ""));
    p.str(5, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    p.finish()
}

impl Host for Handoff {
    type App = Session;
    type Action = Action;
    type Reply = ();
    type Snap = ();

    fn open(&self, ctx: &HostCtx) -> Result<Session, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        let pdf = dir.join("contract.pdf");
        std::fs::write(&pdf, text_fixture()).map_err(|e| Failure::assert("fixture", e.to_string()))?;
        let desktop = Desktop::start(dir)?;
        desktop
            .run(move |rt| {
                rt.state.settle = true;
                rt.state.open_path(pdf);
                settle(rt);
                let tab = rt.state.tab_mut().ok_or("no active tab")?;
                let doc = tab.doc.as_ref().ok_or("no opened doc")?;
                let page = doc.text_page(0).map_err(|e| e.to_string())?;
                tab.view.selection = Some(reader_core::Selection::start(&page, 0, reader_core::Granularity::Word));
                rt.invalidate();
                rt.frame(FRAME);
                Ok(snap(rt))
            })
            .map_err(|e| Failure::assert(HOST, e))?;
        Ok(Session { desktop, project: None, text: String::new() })
    }

    fn act(&self, app: &mut Session, action: Action, ctx: &HostCtx) -> Result<(), Failure> {
        let planted_leak = ctx.bug.as_deref() == Some(BUG_SURFACE_LEAK);
        match action {
            Action::Register => {
                let dir = common::trial_dir(ctx, HOST)?.join("plans & dates #1");
                std::fs::create_dir_all(&dir).map_err(|e| Failure::assert(HOST, e.to_string()))?;
                app.project = Some(std::path::absolute(dir).map_err(|e| Failure::assert(HOST, e.to_string()))?);
            }
            Action::Disconnect => app.project = None,
            Action::Edit => app.text.push_str(" %? &date=三\n"),
            Action::VerifyDisconnectedSurfaces => {
                app.desktop
                    .run(move |rt| {
                        // Even if a stale `agents.opencode = true` preference exists on a build
                        // without `agents`, zero OpenCode handoff commands or menu items may appear.
                        if reader_desktop::commands::by_id("ask-opencode").is_some()
                            || reader_desktop::commands::by_id("ask-opencode-selection").is_some()
                            || planted_leak
                        {
                            return Err("ask-opencode leaked onto disconnected / non-agents surface".into());
                        }
                        // 1. More (⋯) menu
                        rt.try_click("more").map_err(|e| e.to_string())?;
                        settle(rt);
                        if rt.find("more-all-tools").is_none() {
                            return Err("More menu did not open".into());
                        }
                        if rt.find("more-ask-opencode").is_some() {
                            return Err("more-ask-opencode leaked into More menu".into());
                        }
                        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
                        settle(rt);

                        // 2. Tab right-click menu
                        let tab_id = rt.state.tab().ok_or("no active tab")?.id;
                        let tab_key = format!("t-{tab_id}");
                        let (tx, ty) = rt.find(&tab_key).ok_or_else(|| format!("missing {tab_key}"))?;
                        rt.secondary_down(tx, ty);
                        rt.secondary_up(tx, ty);
                        settle(rt);
                        let tab_ids = rt.state.own_menu.as_ref().ok_or("tab menu did not open")?.item_ids();
                        if tab_ids.contains(&"ask-opencode") || rt.find("own-menu-ask-opencode").is_some() {
                            return Err(format!("ask-opencode leaked into tab menu: {tab_ids:?}"));
                        }
                        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
                        settle(rt);

                        // 3. Text-selection right-click menu
                        rt.update(reader_desktop::chrome::selection_menu);
                        settle(rt);
                        let sel_ids = rt.state.own_menu.as_ref().ok_or("selection menu did not open")?.item_ids();
                        if sel_ids.contains(&"ask-opencode-selection") || rt.find("own-menu-ask-opencode-selection").is_some() {
                            return Err(format!("ask-opencode-selection leaked into selection menu: {sel_ids:?}"));
                        }
                        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
                        settle(rt);

                        // 4. Command Palette (real rendered UI)
                        for query in ["", "OpenCode", "Ask"] {
                            rt.update(reader_desktop::palette::open);
                            settle(rt);
                            if rt.find("palette-input").is_none() {
                                return Err("Command Palette did not open".into());
                            }
                            for ch in query.chars() {
                                rt.key(KeyEvent { key: Key::Text(ch.to_string()), mods: Mods::default() });
                            }
                            settle(rt);
                            if rt.find("cmd-ask-opencode").is_some() || rt.find("cmd-ask-opencode-selection").is_some() {
                                return Err(format!("ask-opencode leaked into Command Palette({query:?})"));
                            }
                            rt.update(|s, _| reader_desktop::palette::close(s));
                            settle(rt);
                        }
                        Ok(snap(rt))
                    })
                    .map(drop)
                    .map_err(|e| Failure::assert("disconnected-surfaces", e))?;
            }
            Action::Document | Action::Quote => {
                let selection = matches!(action, Action::Quote);
                let text = format!("{}{}", app.text, if selection { "“Budget & terms”" } else { "doc 17" });
                let planted = ctx.bug.as_deref() == Some(BUG) && app.project.is_some();
                let mut request = Request::prompt(text.clone(), selection && !planted);
                let clipboard = request.take_clipboard();
                let url = request.url(app.project.as_deref());
                if selection {
                    if url != NEW || clipboard != Some(text) {
                        return Err(Failure::assert("private passage", "selection escaped clipboard-only delivery"));
                    }
                } else if let Some(dir) = &app.project {
                    let fields = url
                        .strip_prefix("opencode://new-session?")
                        .unwrap_or_default()
                        .split('&')
                        .map(|f| {
                            let (k, v) = f.split_once('=').unwrap_or_default();
                            (k, decode(v))
                        })
                        .collect::<Vec<_>>();
                    if fields != [("directory", dir.to_string_lossy().into_owned()), ("prompt", text)] || clipboard.is_some() {
                        return Err(Failure::assert("document prefill", "directory or draft changed in transit"));
                    }
                } else if url != NEW {
                    return Err(Failure::assert("no project", "a directory was inferred without registration"));
                }
            }
        }
        Ok(())
    }
}

fn decode(s: &str) -> String {
    let mut bytes = s.bytes();
    let mut out = Vec::new();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let hex = bytes.by_ref().take(2).map(char::from).collect::<String>();
            out.push(u8::from_str_radix(&hex, 16).unwrap_or_default());
        } else {
            out.push(b);
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl Test for Handoff {
    type State = ();
    type Action = Action;
    fn info(&self) -> TestInfo {
        TestInfo { id: HOST.into(), max_steps: Some(12), bug: Some(BUG.into()), ..Default::default() }
    }
    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, Handoff)
    }
    fn state(&self) {}
    fn choices(&self, _: &World<'_, ()>) -> Vec<Choice<Action>> {
        use Action::*;
        [Register, Disconnect, Edit, Quote, Document, VerifyDisconnectedSurfaces].into_iter().map(Choice::exact).collect()
    }
    fn act(&self, w: &mut World<'_, ()>, action: Action) -> Result<(), Failure> {
        w.send(HOST, action);
        Ok(())
    }
}
