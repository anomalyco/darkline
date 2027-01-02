//! Exercise the two live menus as the document, OCR layer and comparison change.
//! Planted faults misroute Markdown to plain text or lose the sidebar selection
//! in the live menu callback. The same clicks and outcome checks run either way.
use super::{Desktop, Rt, MULTI, LAYERS, name, settle, snap, write_fixtures};
use crate::common;
use reader_desktop::{app::App, commands, compare, export, menu, ocr, own_menu::{self, Row}, palette, reading, split};
use reader_desktop::rune::{Key, KeyEvent, MenuItem, MenuLocation, Mods};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "desktop-ui-menus";
const MISROUTE: &str = "menu-wrong-export";
const DROP: &str = "menu-dead-sidebar";

pub(super) struct Menus;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(super) enum Action {
    Reading, Switch, Recognise, Compare, Stop, ToggleSidebar, Export,
}

fn separators(name: &str, rows: impl Iterator<Item = bool>) -> Result<(), String> {
    let mut last = None;
    for rule in rows {
        if rule && last != Some(false) { return Err(format!("leading or doubled separator in {name}")); }
        last = Some(rule);
    }
    if last == Some(true) { return Err(format!("trailing separator in {name}")); }
    Ok(())
}

fn structure(bar: &[MenuItem<App>]) -> Result<(), String> {
    for group in bar.chunk_by(|a, b| a.location() == b.location()) {
        // The app menu also has system-supplied groups after the app's own items.
        if let MenuLocation::Named(name) = group[0].location() {
            separators(name, group.iter().map(MenuItem::is_separator))?;
        }
        for item in group {
            if let Some(rows) = item.children() {
                separators(item.item_id(), rows.iter().map(MenuItem::is_separator))?;
            }
        }
    }
    Ok(())
}

fn check(s: &App) -> Result<(), String> {
    let bar = menu::items(Some(s));
    structure(&bar)?;
    let mut seen = BTreeSet::new();
    let mut groups = BTreeSet::new();
    for top in &bar {
        if top.is_separator() { continue; }
        let home = match top.location() {
            MenuLocation::Named(name) => name.as_str(),
            MenuLocation::App => "",
            _ => return Err("unexpected menu location".into()),
        };
        let dynamic = matches!(top.item_id(), "open-recent" | "move-tab-to-window");
        let sub = (top.is_submenu() && !dynamic).then(|| top.item_id());
        if let Some(id) = sub {
            if !groups.insert((home, id)) || top.children().is_none_or(|cs| cs.is_empty() || cs.iter().any(MenuItem::is_submenu)) {
                return Err(format!("empty, repeated or nested submenu {home}/{id}"));
            }
            if top.is_enabled() != top.children().unwrap().iter().any(|i| !i.is_separator() && i.is_enabled()) {
                return Err(format!("unreachable submenu {home}/{id}"));
            }
        }
        let leaves = if sub.is_some() { top.children().unwrap() } else { std::slice::from_ref(top) };
        for item in leaves.iter().filter(|i| !i.is_separator()) {
            let id = item.item_id();
            if !seen.insert(id) { return Err(format!("duplicate command {id} in {home}")); }
            let c = commands::by_id(id).ok_or_else(|| format!("unknown command {id}"))?;
            if home != (if c.is_app_menu() { "" } else { c.menu() }) || sub != c.sub().map(|m| m.english())
                || item.is_enabled() != c.is_enabled(s) || (!dynamic && item.action().is_none()) {
                return Err(format!("wrong location or action for {id} in {home}/{sub:?}"));
            }
            if (id.starts_with("export-") || matches!(id, "save-as-pdfa" | "save-as-pdf")) && (home, sub) != ("File", Some("Export")) {
                return Err(format!("export outside File/Export: {id}"));
            }
        }
    }
    for (id, expected) in [("bigger-text", reading::active(s)), ("smaller-text", reading::active(s)), ("save-searchable-pdf", commands::has_ocr_layer(s)), ("next-change", compare::active(s)), ("previous-change", compare::active(s)), ("stop-comparing", compare::active(s)), ("ask-opencode", false), ("ask-opencode-selection", false)] {
        if seen.contains(id) != expected { return Err(format!("wrong visibility of {id}")); }
    }
    let mut pop = BTreeSet::new();
    popup(&menu::popup(s), "", None, &mut pop)?;
    for c in commands::all().iter().filter(|c| c.is_command() && c.is_placed()) {
        let id = c.id();
        if c.is_enabled(s) && !c.is_popup_only() && !seen.contains(id) {
            return Err(format!("missing native action {id}"));
        }
        let quick = matches!(id, "open" | "open-recent" | "save" | "save-as" | "save-searchable-pdf"
            | "all-commands" | "settings" | "keyboard-shortcuts" | "whats-new" | "check-for-updates" | "about");
        if pop.contains(id) != (c.is_enabled(s) && (quick || !cfg!(target_os = "macos"))) {
            return Err(format!("wrong availability in pop-up: {id}"));
        }
    }
    Ok(())
}

fn popup(rows: &[Row], home: &str, sub: Option<&str>, seen: &mut BTreeSet<&'static str>) -> Result<(), String> {
    separators(home, rows.iter().map(|r| matches!(r, Row::Separator)))?;
    for row in rows {
        let Row::Item(item) = row else { continue };
        let id = item.item_id();
        if id.starts_with("focus-win-") && home == "Window" {
            continue;
        }
        if !item.children().is_empty() && !matches!(id, "open-recent" | "move-tab-to-window") {
            if home.is_empty() {
                popup(item.children(), id, None, seen)?;
            } else {
                let i = id.strip_prefix("sub-").and_then(|n| n.parse::<usize>().ok()).ok_or("invalid submenu")?;
                let title = commands::all()[i].sub().ok_or("missing group")?.english();
                popup(item.children(), home, Some(title), seen)?;
            }
            continue;
        }
        let c = if matches!(id, "open-recent" | "move-tab-to-window") {
            commands::by_id(id)
        } else {
            id.parse::<usize>().ok().and_then(|i| commands::all().get(i))
        }.ok_or_else(|| format!("unknown pop-up action {id}"))?;
        let quick = c.is_app_menu() || matches!(c.id(), "open" | "open-recent" | "save" | "save-as" | "save-searchable-pdf" | "quit" | "exit")
            || (cfg!(target_os = "macos") && c.id() == "all-commands");
        if !seen.insert(c.id()) || !c.is_command() || c.sub().map(|m| m.english()) != sub || home != (if quick { "" } else { c.menu() }) {
            return Err(format!("duplicate or misplaced pop-up action {} in {home}/{sub:?}", c.id()));
        }
    }
    Ok(())
}

// Open each path on the real window. Looking up a leaf by its rendered key also
// catches a present but unreachable third column. Leave destructive actions alone.
fn walk(rt: &mut Rt, path: &[&str], rows: &[Row]) -> Result<(), String> {
    let items = || rows.iter().filter_map(|r| match r { Row::Item(it) => Some(it), _ => None });
    rt.try_click("app-menu").map_err(|e| e.to_string())?;
    settle(rt);
    for id in path {
        rt.try_click(&format!("own-menu-{id}")).map_err(|e| format!("{path:?}: {e}"))?;
        settle(rt);
    }
    for it in items() {
        let key = format!("own-menu-{}", it.item_id());
        if rt.find(&key).is_none() { return Err(format!("cannot reach {key} via {path:?}")); }
    }
    reader_desktop::own_menu::close(&mut rt.state);
    settle(rt);
    for it in items().filter(|it| !it.children().is_empty()) {
        let mut next = path.to_vec();
        next.push(it.item_id());
        walk(rt, &next, it.children())?;
    }
    Ok(())
}

fn pick(rt: &mut Rt, id: &str, bug: Option<&str>) -> Result<(), String> {
    let all = commands::all();
    let i = all.iter().position(|c| c.id() == id).ok_or("missing command")?;
    let c = &all[i];
    if cfg!(target_os = "macos") {
        let bar = menu::items(Some(&rt.state));
        let item = bar.iter().chain(bar.iter().flat_map(|m| m.children().unwrap_or_default())).find(|m| m.item_id() == id).ok_or("missing action")?;
        if bug == Some(DROP) && id == "toggle-sidebar" { return Ok(()); }
        if bug == Some(MISROUTE) && id == "export-markdown" {
            rt.update(|s, tx| commands::by_id("export-text").unwrap().run(s, tx));
            return Ok(());
        }
        rt.update(|s, tx| { item.invoke(s, tx); });
    } else {
        rt.try_click("app-menu").map_err(|e| e.to_string())?;
        settle(rt);
        if let Some(bug) = bug {
            let wrong = bug == MISROUTE;
            let drop_sidebar = bug == DROP;
            let rows = menu::popup(&rt.state);
            own_menu::open(&mut rt.state, "Main menu", rows, own_menu::At::Under("app-menu".into()), move |s, picked, tx| {
                let cmd = picked.parse::<usize>().ok().and_then(|n| commands::all().get(n));
                match cmd.map(|c| c.id()) {
                    Some("export-markdown") if wrong => commands::by_id("export-text").unwrap().run(s, tx),
                    Some("toggle-sidebar") if drop_sidebar => {}
                    _ => menu::pick(s, picked, tx),
                }
            });
            settle(rt);
        }
        let mut keys = vec![format!("own-menu-{}", c.menu())];
        if let Some(sub) = c.sub() {
            let first = all.iter().position(|x| x.menu() == c.menu() && x.sub() == Some(sub)).ok_or("missing submenu")?;
            keys.push(format!("own-menu-sub-{first}"));
        }
        keys.push(format!("own-menu-{i}"));
        for k in keys {
            rt.try_click(&k).map_err(|e| format!("{id} via {k}: {e}"))?;
            settle(rt);
        }
        if rt.state.own_menu.is_some() { return Err(format!("{id} left menu open")); }
    }
    Ok(())
}

impl Host for Menus {
    type App = Desktop;
    type Action = Action;
    type Reply = ();
    type Snap = ();

    fn open(&self, ctx: &HostCtx) -> Result<Desktop, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        write_fixtures(&dir)?;
        let app = Desktop::start(dir.clone())?;
        app.run(move |rt| {
            rt.state.settle = true;
            ocr::set_auto_enabled(&mut rt.state, false);
            let initial = menu::items(None);
            structure(&initial)?;
            let rows = initial.iter().chain(initial.iter().flat_map(|m| m.children().unwrap_or_default()));
            for item in rows {
                if matches!(item.item_id(), "save-searchable-pdf" | "save-repaired-copy" | "convert-to-pdf" | "next-change" |
                    "previous-change" | "stop-comparing" | "stop-the-agent" | "resume-the-agent" | "bigger-text" | "smaller-text") {
                    return Err(format!("{} visible at startup", item.item_id()));
                }
            }
            check(&rt.state)?;
            rt.state.open_path(dir.join(name(LAYERS)));
            rt.state.open_path(dir.join(name(MULTI)));
            settle(rt);
            check(&rt.state)?;
            let rows = menu::popup(&rt.state);
            walk(rt, &[], &rows)?;
            rt.update(palette::open);
            settle(rt);
            for ch in "print-ready".chars() {
                rt.key(KeyEvent { key: Key::Text(ch.to_string()), mods: Mods::default() });
            }
            settle(rt);
            if rt.find("cmd-save-as-pdf").is_none() { return Err("palette cannot find Print-ready PDF".into()); }
            palette::close(&mut rt.state);
            settle(rt);
            Ok(snap(rt))
        }).map_err(|e| Failure::assert(HOST, e))?;
        Ok(app)
    }

    fn act(&self, app: &mut Desktop, action: Action, ctx: &HostCtx) -> Result<(), Failure> {
        let bug = ctx.bug.clone();
        app.run(move |rt| {
            match action {
                Action::Reading if !split::shown(&rt.state) => {
                    let before = reading::active(&rt.state);
                    pick(rt, "reading-mode", None)?;
                    if before == reading::active(&rt.state) { return Err("reading mode did not toggle".into()); }
                }
                Action::Recognise => {
                    let d = rt.state.tab().and_then(|t| t.doc.as_ref()).ok_or("missing document")?;
                    d.set_ocr(0, reader_core::OcrPage { engine: "test".into(), ms: 1.0, regions: Vec::new(), lines: Vec::new() }).map_err(|e| e.to_string())?;
                }
                Action::Switch => rt.update(|s, tx| commands::by_id("show-next-tab").unwrap().run(s, tx)),
                Action::Compare if !split::shown(&rt.state) => {
                    let id = rt.state.tabs[1 - rt.state.active].id;
                    split::compare_tab(&mut rt.state, id);
                    if !compare::active(&rt.state) { return Err("comparison did not start".into()); }
                }
                Action::Stop if compare::active(&rt.state) => {
                    pick(rt, "stop-comparing", None)?;
                    if compare::active(&rt.state) { return Err("comparison did not stop".into()); }
                }
                Action::ToggleSidebar => {
                    let before = rt.state.sidebar;
                    pick(rt, "toggle-sidebar", bug.as_deref())?;
                    if before == rt.state.sidebar { return Err("sidebar did not toggle".into()); }
                }
                Action::Export => {
                    pick(rt, "export-markdown", bug.as_deref())?;
                    if rt.state.export.open != Some(export::Kind::Markdown) { return Err("wrong export sheet".into()); }
                    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
                    settle(rt);
                    if rt.state.export.open.is_some() { return Err("Escape left the export sheet open".into()); }
                }
                _ => {}
            }
            settle(rt);
            check(&rt.state)?;
            Ok(snap(rt))
        }).map_err(|e| Failure::assert(HOST, e))?;
        Ok(())
    }
}

impl Test for Menus {
    type State = ();
    type Action = Action;
    fn info(&self) -> TestInfo {
        TestInfo { id: HOST.into(), max_steps: Some(9), bug: Some(MISROUTE.into()), ..Default::default() }
    }
    fn hosts(&self) -> Hosts { Hosts::new().host(HOST, Menus) }
    fn state(&self) {}
    fn choices(&self, _: &World<'_, ()>) -> Vec<Choice<Action>> {
        use Action::*;
        [Reading, Switch, Recognise, Compare, Stop, ToggleSidebar, Export].into_iter().map(Choice::exact).collect()
    }
    fn act(&self, w: &mut World<'_, ()>, action: Action) -> Result<(), Failure> {
        w.send(HOST, action);
        Ok(())
    }
}
