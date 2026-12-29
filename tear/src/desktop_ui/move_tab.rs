//! Seeded sequences of moving the active tab left/right (and up/down in the vertical rail) through
//! real keyboard shortcuts, the Window command table, and `menu::pick` (#1046). Checks LTR/RTL
//! horizontal and vertical orientation, group-boundary stepping (reversible except after leaving a
//! collapsed group), collapsed-group skipping, sole-member group preservation, split-view ID
//! stability, blocking layers (palette, settings, presentation), dynamic titles, popup-menu
//! presence, and scroll-into-view reveal on an overflowing strip.

use super::{Desktop, FRAME, Pdf, Rt, settle, snap, stream};
use crate::common;
use reader_core::tabs::TabGroup;
use reader_desktop::rune::{Direction, Key, KeyEvent, Mods};
use reader_desktop::{commands, config, i18n, keymap, menu, present, settings, split};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "desktop-ui-move-tab";
/// Default planted bug: swaps directly into the neighbour via `App::move_tab` (adopting its group
/// and unfolding collapsed groups), which traps tabs inside groups and dissolves sole-member groups.
const BUG: &str = "desktop-ui-move-tab-naive-join";
/// Alternate planted bug: mirrors vertical-rail movement under RTL (inverting up and down).
const BUG_RTL_VERTICAL: &str = "desktop-ui-move-tab-rtl-vertical-inverted";
/// Alternate planted bug: drops the active tab's group when it is the group's sole member.
const BUG_DROP_SOLO_GROUP: &str = "desktop-ui-move-tab-drops-solo-group";

pub(super) struct MoveTab;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(super) enum Action {
    KeyLeft,
    KeyRight,
    CmdLeft,
    CmdRight,
    RoundTripLeft,
    RoundTripRight,
    ToggleVertical,
    ToggleRtl,
    ActivateNext,
    ToggleGroupCollapse(u64),
    ToggleSplit,
    BlockedByPalette,
    BlockedBySettings,
    BlockedByPresentation,
    CheckMenuAndShortcuts,
    CheckCrowdedReveal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Strip {
    tabs: Vec<(u64, Option<u64>)>,
    groups: Vec<(u64, bool)>,
    active_id: Option<u64>,
    split_sides: Option<[Option<u64>; 2]>,
    vertical: bool,
    rtl: bool,
    left_enabled: bool,
    right_enabled: bool,
}

fn capture(rt: &Rt) -> Strip {
    let s = &rt.state;
    Strip {
        tabs: s.tabs.iter().map(|t| (t.id, t.group)).collect(),
        groups: s.tab_groups.iter().map(|g| (g.id, g.collapsed)).collect(),
        active_id: s.tabs.get(s.active).map(|t| t.id),
        split_sides: s.split.as_ref().map(|sp| sp.sides),
        vertical: s.tab_layout.vertical,
        rtl: i18n::direction() == Direction::Rtl,
        left_enabled: commands::by_id("move-tab-left").is_some_and(|c| c.is_enabled(s)),
        right_enabled: commands::by_id("move-tab-right").is_some_and(|c| c.is_enabled(s)),
    }
}

/// Independent reference model of the six group-aware move rules.
fn expected_after(before: &Strip, right: bool) -> Option<(Vec<(u64, Option<u64>)>, Vec<(u64, bool)>)> {
    let active_id = before.active_id?;
    let at = before.tabs.iter().position(|&(id, _)| id == active_id)?;
    let forward = right != (!before.vertical && before.rtl);
    let own = before.tabs[at].1;
    let next = if forward { at.checked_add(1) } else { at.checked_sub(1) }.filter(|&i| i < before.tabs.len());
    let next_group = next.and_then(|i| before.tabs[i].1);
    let is_collapsed = |gid: u64| before.groups.iter().any(|&(id, c)| id == gid && c);

    let mut tabs = before.tabs.clone();
    let mut groups = before.groups.clone();

    if let Some(g) = own
        && before.tabs.iter().filter(|&&(_, tg)| tg == Some(g)).count() >= 2
    {
        if next_group == Some(g) {
            let to = next?;
            let item = tabs.remove(at);
            tabs.insert(to, item);
            if let Some(entry) = groups.iter_mut().find(|(id, _)| *id == g) {
                entry.1 = false;
            }
        } else {
            tabs[at].1 = None;
        }
        return Some((tabs, groups));
    }

    let i = next?;
    match next_group {
        None => {
            let item = tabs.remove(at);
            tabs.insert(i, item);
        }
        Some(h) if is_collapsed(h) || own.is_some() => {
            let mut end = i;
            if forward {
                while end + 1 < tabs.len() && tabs[end + 1].1 == Some(h) {
                    end += 1;
                }
            } else {
                while end > 0 && tabs[end - 1].1 == Some(h) {
                    end -= 1;
                }
            }
            let item = tabs.remove(at);
            tabs.insert(end, item);
        }
        Some(h) => {
            tabs[at].1 = Some(h);
        }
    }
    Some((tabs, groups))
}

fn check_invariants(st: &Strip, expected_group_ids: &[u64]) -> Result<(), String> {
    // Every group remains present (keyboard moves never dissolve a group).
    let got_ids: Vec<u64> = st.groups.iter().map(|&(id, _)| id).collect();
    if got_ids != expected_group_ids {
        return Err(format!("group list changed: expected {expected_group_ids:?}, got {got_ids:?}"));
    }
    // Every group's tabs stay in one contiguous run.
    let mut seen = HashSet::new();
    let mut prev: Option<u64> = None;
    for &(_, g) in &st.tabs {
        if g != prev {
            if let Some(gid) = g
                && !seen.insert(gid)
            {
                return Err(format!("group {gid} split into non-contiguous runs: {:?}", st.tabs));
            }
            prev = g;
        }
    }
    // Enabled state matches whether a step exists in each direction.
    let want_left = expected_after(st, false).is_some();
    let want_right = expected_after(st, true).is_some();
    if st.left_enabled != want_left {
        return Err(format!("move-tab-left enabled={}, expected {want_left} for {st:?}", st.left_enabled));
    }
    if st.right_enabled != want_right {
        return Err(format!("move-tab-right enabled={}, expected {want_right} for {st:?}", st.right_enabled));
    }
    Ok(())
}

fn move_key_event(right: bool) -> KeyEvent {
    #[cfg(target_os = "macos")]
    {
        KeyEvent {
            key: if right { Key::Right } else { Key::Left },
            mods: Mods { cmd: true, alt: true, shift: true, ..Mods::default() },
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        KeyEvent {
            key: if right { Key::PageDown } else { Key::PageUp },
            mods: Mods { ctrl: true, shift: true, ..Mods::default() },
        }
    }
}

fn trigger_move(rt: &mut Rt, right: bool, via_key: bool, bug: Option<&str>) -> Result<(), String> {
    if bug == Some(BUG) {
        let s = &mut rt.state;
        let mirrored = !s.tab_layout.vertical && i18n::direction() == Direction::Rtl;
        let to = if right != mirrored { s.active.checked_add(1) } else { s.active.checked_sub(1) };
        if let Some(to) = to.filter(|&i| i < s.tabs.len()) {
            s.move_tab(s.active, to);
            let group = s.tabs[to].group;
            if let Some(g) = s.tab_groups.iter_mut().find(|g| Some(g.id) == group) {
                g.collapsed = false;
            }
        }
        rt.invalidate();
        rt.frame(FRAME);
        return Ok(());
    }
    if bug == Some(BUG_DROP_SOLO_GROUP) {
        let s = &mut rt.state;
        if let Some(g) = s.tabs.get(s.active).and_then(|t| t.group)
            && s.tabs.iter().filter(|t| t.group == Some(g)).count() == 1
        {
            s.tabs[s.active].group = None;
            s.prune_tab_groups();
        }
    }
    let dir = if bug == Some(BUG_RTL_VERTICAL) && rt.state.tab_layout.vertical && i18n::direction() == Direction::Rtl {
        !right
    } else {
        right
    };
    if via_key {
        rt.key(move_key_event(dir));
    } else {
        let id = if dir { "move-tab-right" } else { "move-tab-left" };
        let cmd = commands::by_id(id).ok_or_else(|| format!("missing command {id}"))?;
        let mut tx = reader_desktop::rune::Tx::default();
        cmd.run(&mut rt.state, &mut tx);
    }
    rt.invalidate();
    rt.frame(FRAME);
    Ok(())
}

fn verify_move(rt: &mut Rt, right: bool, via_key: bool, bug: Option<&str>, group_ids: &[u64]) -> Result<(), String> {
    let before = capture(rt);
    let expected = expected_after(&before, right);
    rt.state.tab_drag.width_lock = Some(120.0);
    trigger_move(rt, right, via_key, bug)?;
    let after = capture(rt);
    if after.active_id != before.active_id {
        return Err(format!("active tab changed from {:?} to {:?}", before.active_id, after.active_id));
    }
    if after.split_sides != before.split_sides {
        return Err(format!("split sides changed from {:?} to {:?}", before.split_sides, after.split_sides));
    }
    match expected {
        Some((want_tabs, want_groups)) => {
            if after.tabs != want_tabs {
                return Err(format!("move right={right} via_key={via_key} (v={}, rtl={}): got {:?}, want {:?}", before.vertical, before.rtl, after.tabs, want_tabs));
            }
            if after.groups != want_groups {
                return Err(format!("move right={right} groups: got {:?}, want {:?}", after.groups, want_groups));
            }
            if rt.state.tab_drag.width_lock.is_some() {
                return Err("tab_drag was not reset after moving a tab".into());
            }
        }
        None => {
            if after.tabs != before.tabs || after.groups != before.groups {
                return Err(format!("disabled move right={right} mutated strip: {:?} -> {:?}", before.tabs, after.tabs));
            }
        }
    }
    check_invariants(&after, group_ids)
}

fn assert_keys_blocked(rt: &mut Rt, before: &Strip, layer: &str) -> Result<(), String> {
    // Check each direction independently while the layer stays open so two opposite moves cannot
    // cancel out and mask a missing block.
    for right in [true, false] {
        rt.key(move_key_event(right));
        rt.frame(FRAME);
        let after = capture(rt);
        if after.tabs != before.tabs || after.groups != before.groups || after.active_id != before.active_id {
            return Err(format!("move-tab shortcut (right={right}) fired while {layer} was open"));
        }
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn find_menu_label<'a>(rows: &'a [reader_desktop::own_menu::Row], id: &str) -> Option<&'a str> {
    for row in rows {
        if let reader_desktop::own_menu::Row::Item(it) = row {
            if it.id() == id {
                return Some(it.label());
            }
            if let Some(found) = find_menu_label(it.children(), id) {
                return Some(found);
            }
        }
    }
    None
}

fn check_overflow_reveal(rt: &mut Rt) -> Result<(), String> {
    // Temporarily append 45 ungrouped tabs so the horizontal strip overflows past its 28 pt
    // minimum width, move the last tab left, and verify it stays inside `tabs-strip-scroll`.
    let saved_tabs_len = rt.state.tabs.len();
    let saved_active = rt.state.active;
    let base_id = rt.state.tabs.iter().map(|t| t.id).max().unwrap_or(0) + 1000;
    for k in 0..45u64 {
        let id = base_id + k;
        rt.state.tabs.push(reader_desktop::tab::Tab::new(id, std::path::PathBuf::from(format!("extra-{id}.pdf"))));
    }
    let last_id = base_id + 44;
    rt.state.active = rt.state.tabs.len() - 1;
    rt.state.reveal_tab = false;
    settle(rt);
    let move_id = if i18n::direction() == Direction::Rtl { "move-tab-right" } else { "move-tab-left" };
    let cmd = commands::by_id(move_id).ok_or("missing move-tab command")?;
    let mut tx = reader_desktop::rune::Tx::default();
    cmd.run(&mut rt.state, &mut tx);
    settle(rt);
    for _ in 0..30 {
        rt.frame(FRAME);
    }
    let res = (|| {
        let (vp, _) = rt.presented("tabs-strip-scroll").ok_or("tabs-strip-scroll is not presented")?;
        let key = format!("t-{last_id}");
        let (tab_r, _) = rt.presented(&key).ok_or_else(|| format!("{key} is not presented"))?;
        let eps = 2.0;
        if tab_r[0] + tab_r[2] > vp[0] + vp[2] + eps || tab_r[0] < vp[0] - eps {
            return Err(format!("moved active tab {key} rect {tab_r:?} is outside tabs-strip-scroll {vp:?}"));
        }
        Ok(())
    })();
    rt.state.tabs.retain(|t| t.id < base_id);
    debug_assert_eq!(rt.state.tabs.len(), saved_tabs_len);
    rt.state.active = saved_active.min(rt.state.tabs.len().saturating_sub(1));
    rt.state.reveal_tab = true;
    settle(rt);
    res
}

fn one_page_pdf(label: &str) -> Vec<u8> {
    let mut p = Pdf::new();
    p.str(1, "<< /Type /Catalog /Pages 2 0 R >>");
    p.str(2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    p.str(3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 500] /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>");
    p.str(4, stream(&format!("BT /F1 18 Tf 40 420 Td ({label}) Tj ET"), ""));
    p.str(5, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    p.finish()
}

pub(super) struct Session {
    desktop: Desktop,
    prev_lang: Option<String>,
    group_ids: Arc<Mutex<Vec<u64>>>,
}

impl Drop for Session {
    fn drop(&mut self) {
        let prev = self.prev_lang.clone();
        let _ = self.desktop.run(move |rt| {
            config::set("language", prev.as_deref());
            i18n::reread();
            keymap::reset_all();
            Ok(snap(rt))
        });
    }
}

impl Host for MoveTab {
    type App = Session;
    type Action = Action;
    type Reply = ();
    type Snap = ();

    fn open(&self, ctx: &HostCtx) -> Result<Session, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        let mut paths = Vec::new();
        for i in 1..=6 {
            let path = dir.join(format!("doc{i}.pdf"));
            std::fs::write(&path, one_page_pdf(&format!("Doc {i}"))).map_err(|e| Failure::assert("fixture", e.to_string()))?;
            paths.push(path);
        }
        let prev_lang = config::string("language");
        let desktop = Desktop::start_with_bug(dir, ctx.bug.clone())?;
        let group_ids = Arc::new(Mutex::new(vec![10, 20, 30]));
        let gids = group_ids.clone();
        desktop
            .run(move |rt| {
                config::set("language", Some("en"));
                i18n::reread();
                rt.state.settle = true;
                for p in paths {
                    rt.state.open_path(p);
                }
                settle(rt);
                if rt.state.tabs.len() < 6 {
                    return Err(format!("expected 6 tabs, got {}", rt.state.tabs.len()));
                }
                // Layout: [0: ungrouped, 1..=2: group 10 (expanded), 3..=4: group 20 (collapsed), 5: group 30 (solo)]
                rt.state.tabs[0].group = None;
                rt.state.tabs[1].group = Some(10);
                rt.state.tabs[2].group = Some(10);
                rt.state.tabs[3].group = Some(20);
                rt.state.tabs[4].group = Some(20);
                rt.state.tabs[5].group = Some(30);
                rt.state.tab_groups = vec![
                    TabGroup { id: 10, name: "Alpha".into(), color: 0, collapsed: false },
                    TabGroup { id: 20, name: "Beta".into(), color: 1, collapsed: true },
                    TabGroup { id: 30, name: "Solo".into(), color: 2, collapsed: false },
                ];
                rt.state.activate(0);
                settle(rt);
                let st = capture(rt);
                check_invariants(&st, &gids.lock().unwrap())?;
                Ok(snap(rt))
            })
            .map_err(|e| Failure::assert(HOST, e))?;
        Ok(Session { desktop, prev_lang, group_ids })
    }

    fn act(&self, app: &mut Session, action: Action, ctx: &HostCtx) -> Result<(), Failure> {
        let bug = ctx.bug.clone();
        let gids = app.group_ids.clone();
        app.desktop
            .run(move |rt| {
                let b = bug.as_deref();
                let ids = gids.lock().unwrap().clone();
                match action {
                    Action::KeyLeft => verify_move(rt, false, true, b, &ids)?,
                    Action::KeyRight => verify_move(rt, true, true, b, &ids)?,
                    Action::CmdLeft => verify_move(rt, false, false, b, &ids)?,
                    Action::CmdRight => verify_move(rt, true, false, b, &ids)?,
                    Action::RoundTripLeft | Action::RoundTripRight => {
                        let right = matches!(action, Action::RoundTripRight);
                        let before = capture(rt);
                        // Leaving a collapsed group keeps that group collapsed, so moving back
                        // intentionally skips over it rather than silently re-entering a folded group.
                        let left_collapsed = before.active_id.and_then(|id| {
                            let (_, g) = before.tabs.iter().find(|&&(tid, _)| tid == id)?;
                            let gid = (*g)?;
                            let is_collapsed = before.groups.iter().any(|&(id, c)| id == gid && c);
                            let (after_tabs, _) = expected_after(&before, right)?;
                            let (_, after_g) = after_tabs.iter().find(|&&(tid, _)| tid == id)?;
                            Some(is_collapsed && after_g.is_none())
                        }).unwrap_or(false);
                        if expected_after(&before, right).is_some() {
                            verify_move(rt, right, true, b, &ids)?;
                            verify_move(rt, !right, true, b, &ids)?;
                            let after = capture(rt);
                            if !left_collapsed && after.tabs != before.tabs {
                                return Err(format!("round-trip right={right} did not restore tabs: {:?} -> {:?}", before.tabs, after.tabs));
                            }
                        }
                    }
                    Action::ToggleVertical => {
                        let mut tx = reader_desktop::rune::Tx::default();
                        reader_desktop::groups::toggle_vertical(&mut rt.state, &mut tx);
                        settle(rt);
                        check_invariants(&capture(rt), &ids)?;
                    }
                    Action::ToggleRtl => {
                        let next = if i18n::direction() == Direction::Rtl { "en" } else { "ar" };
                        config::set("language", Some(next));
                        i18n::reread();
                        settle(rt);
                        check_invariants(&capture(rt), &ids)?;
                    }
                    Action::ActivateNext => {
                        let n = rt.state.tabs.len();
                        if n > 0 {
                            rt.state.activate((rt.state.active + 1) % n);
                            rt.invalidate();
                            rt.frame(FRAME);
                        }
                        check_invariants(&capture(rt), &ids)?;
                    }
                    Action::ToggleGroupCollapse(gid) => {
                        reader_desktop::groups::toggle_group(&mut rt.state, gid);
                        rt.invalidate();
                        rt.frame(FRAME);
                        check_invariants(&capture(rt), &ids)?;
                    }
                    Action::ToggleSplit => {
                        if rt.state.split.is_some() {
                            rt.state.split = None;
                        } else if rt.state.tabs.len() >= 2 {
                            let active_id = rt.state.tabs[rt.state.active].id;
                            if let Some(other) = rt.state.tabs.iter().find(|t| t.id != active_id && t.doc.is_some()).map(|t| t.id) {
                                split::open_with(&mut rt.state, other);
                            }
                        }
                        settle(rt);
                        check_invariants(&capture(rt), &ids)?;
                    }
                    Action::BlockedByPalette => {
                        let before = capture(rt);
                        rt.state.palette.open = true;
                        rt.invalidate();
                        rt.frame(FRAME);
                        let res = assert_keys_blocked(rt, &before, "command palette");
                        rt.state.palette.open = false;
                        rt.invalidate();
                        rt.frame(FRAME);
                        res?;
                    }
                    Action::BlockedBySettings => {
                        let before = capture(rt);
                        let mut tx = reader_desktop::rune::Tx::default();
                        settings::open(&mut rt.state, &mut tx);
                        rt.invalidate();
                        rt.frame(FRAME);
                        let res = assert_keys_blocked(rt, &before, "settings");
                        settings::close(&mut rt.state);
                        rt.invalidate();
                        rt.frame(FRAME);
                        res?;
                    }
                    Action::BlockedByPresentation => {
                        if rt.state.tab().is_some_and(|t| t.doc.is_some()) {
                            let before = capture(rt);
                            let mut tx = reader_desktop::rune::Tx::default();
                            present::enter(&mut rt.state, &mut tx);
                            rt.invalidate();
                            rt.frame(FRAME);
                            if !present::is_active(&rt.state) {
                                return Err("present::enter did not activate presentation mode".into());
                            }
                            let res = assert_keys_blocked(rt, &before, "presentation mode");
                            present::exit(&mut rt.state, &mut tx);
                            rt.invalidate();
                            rt.frame(FRAME);
                            res?;
                        }
                    }
                    Action::CheckMenuAndShortcuts => {
                        let all = commands::all();
                        let (li, left) = all.iter().enumerate().find(|(_, c)| c.id() == "move-tab-left").ok_or("missing move-tab-left")?;
                        let (ri, right) = all.iter().enumerate().find(|(_, c)| c.id() == "move-tab-right").ok_or("missing move-tab-right")?;
                        {
                            let s = &rt.state;
                            if s.tab_layout.vertical {
                                if left.title_for(s) == left.title() || right.title_for(s) == right.title() {
                                    return Err(format!("vertical titles did not switch from horizontal: ({}, {})", left.title_for(s), right.title_for(s)));
                                }
                            } else if left.title_for(s) != left.title() || right.title_for(s) != right.title() {
                                return Err(format!("horizontal titles diverged from base: ({}, {})", left.title_for(s), right.title_for(s)));
                            }
                            if left.title_for(s) == right.title_for(s) {
                                return Err(format!("left and right titles collapsed to the same text: {}", left.title_for(s)));
                            }
                            #[cfg(not(target_os = "macos"))]
                            {
                                let rows = menu::popup(s);
                                for (idx, cmd) in [(li, left), (ri, right)] {
                                    let want_id = idx.to_string();
                                    let found = find_menu_label(&rows, &want_id);
                                    let enabled = cmd.is_enabled(s);
                                    match (enabled, found) {
                                        (true, Some(label)) if label == cmd.title_for(s) => {}
                                        (true, Some(label)) => return Err(format!("menu row {} label {label:?} != {:?}", cmd.id(), cmd.title_for(s))),
                                        (true, None) => return Err(format!("enabled {} missing from popup menu", cmd.id())),
                                        (false, None) => {}
                                        (false, Some(_)) => return Err(format!("disabled {} present in popup menu", cmd.id())),
                                    }
                                }
                            }
                        }
                        // Exercise one enabled move through menu::pick (when no bug is planted).
                        if b.is_none() {
                            let before = capture(rt);
                            let pick_dir = if before.right_enabled { Some((true, ri)) } else if before.left_enabled { Some((false, li)) } else { None };
                            if let Some((is_right, idx)) = pick_dir {
                                let (want_tabs, want_groups) = expected_after(&before, is_right).ok_or("expected step")?;
                                let mut tx = reader_desktop::rune::Tx::default();
                                menu::pick(&mut rt.state, &idx.to_string(), &mut tx);
                                rt.invalidate();
                                rt.frame(FRAME);
                                let after = capture(rt);
                                if after.tabs != want_tabs || after.groups != want_groups {
                                    return Err(format!("menu::pick move right={is_right} mismatch: got {:?}, want {:?}", after.tabs, want_tabs));
                                }
                                check_invariants(&after, &ids)?;
                            }
                        }
                        let probs = super::shortcut_problems(b);
                        if !probs.is_empty() {
                            return Err(format!("shortcut_problems: {probs:?}"));
                        }
                    }
                    Action::CheckCrowdedReveal => {
                        // Moving a tab must request reveal_tab, have poll consume it, and keep the
                        // active tab presented within the strip's scroll viewport (including when
                        // the strip is crowded with 45 tabs and overflows).
                        let st = capture(rt);
                        let dir = if st.right_enabled { Some(true) } else if st.left_enabled { Some(false) } else { None };
                        if let Some(right) = dir {
                            rt.state.reveal_tab = false;
                            let id = if right { "move-tab-right" } else { "move-tab-left" };
                            let cmd = commands::by_id(id).ok_or("missing command")?;
                            let mut tx = reader_desktop::rune::Tx::default();
                            cmd.run(&mut rt.state, &mut tx);
                            if !rt.state.reveal_tab {
                                return Err("move-tab did not request reveal_tab".into());
                            }
                            settle(rt);
                            if rt.state.reveal_tab {
                                return Err("poll did not consume reveal_tab".into());
                            }
                            check_invariants(&capture(rt), &ids)?;
                        }
                        if !rt.state.tab_layout.vertical {
                            check_overflow_reveal(rt)?;
                        }
                    }
                }
                Ok(snap(rt))
            })
            .map_err(|e| Failure::assert(HOST, e))?;
        Ok(())
    }
}

impl Test for MoveTab {
    type State = ();
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some("Move active tab left/right (and up/down in vertical rail) across LTR/RTL, expanded/collapsed/solo tab groups, splits, blocking layers, and shortcut tables".into()),
            max_steps: Some(16),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, MoveTab)
    }

    fn state(&self) {}

    fn choices(&self, _: &World<'_, ()>) -> Vec<Choice<Action>> {
        use Action::*;
        vec![
            Choice::exact(KeyLeft).weight(4),
            Choice::exact(KeyRight).weight(4),
            Choice::exact(CmdLeft).weight(2),
            Choice::exact(CmdRight).weight(2),
            Choice::exact(RoundTripLeft).weight(2),
            Choice::exact(RoundTripRight).weight(2),
            Choice::exact(ToggleVertical).weight(2),
            Choice::exact(ToggleRtl).weight(2),
            Choice::exact(ActivateNext).weight(3),
            Choice::exact(ToggleGroupCollapse(10)).weight(1),
            Choice::exact(ToggleGroupCollapse(20)).weight(1),
            Choice::exact(ToggleSplit).weight(1),
            Choice::exact(BlockedByPalette).weight(1),
            Choice::exact(BlockedBySettings).weight(1),
            Choice::exact(BlockedByPresentation).weight(1),
            Choice::exact(CheckMenuAndShortcuts).weight(1),
            Choice::exact(CheckCrowdedReveal).weight(1),
        ]
    }

    fn act(&self, w: &mut World<'_, ()>, action: Action) -> Result<(), Failure> {
        w.send(HOST, action);
        Ok(())
    }
}