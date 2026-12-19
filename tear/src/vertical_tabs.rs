//! Vertical tab groups and layout on the shared tab model, through the mobile JSON interface:
//! events in, the strip's view JSON out, and the saved form restored. The suite drives seeded,
//! shrinkable sequences of opening, selecting, closing, dragging, grouping, ungrouping and
//! moving groups, editing groups, layout changes and relaunches, checking after every step that
//! groups stay contiguous, empty groups are cleaned up, every tab's group exists, the active tab
//! is in the strip, layout widths stay clamped, and the saved form and the drawn strip agree.
//! A legacy saved list without groups or layout restores the defaults and empty groups.
//!
//! --plant-bug keeps the host's last drawn strip when a step reports a changed view, the way an
//! app that ignores a view invalidation would; the checks that pass clean runs must fail.

use crate::common;
use reader::{ReaderStatus, ReaderTabs};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CStr;
use std::ptr;
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "vertical-tabs";
const BUG: &str = "vertical-tabs-stale-view";
const DOCS: usize = 6;

/// A saved tab list from before groups and layout: no groups, no layout, and no group on its
/// tabs. It must restore the defaults (horizontal, width 240, pinned).
const LEGACY: &str = r#"{
  "version": 1,
  "tabs": [
    {"id": 1, "doc": "doc-0", "title": "Document 0", "camera": {"page": 0, "offset": 0.0, "zoom": 1.0}, "edited": false},
    {"id": 2, "doc": "doc-1", "title": "Document 1", "camera": {"page": 0, "offset": 0.0, "zoom": 1.0}, "edited": false},
    {"id": 3, "doc": "doc-2", "title": "Document 2", "camera": {"page": 0, "offset": 0.0, "zoom": 1.0}, "edited": false}
  ],
  "active": 2,
  "closed": [],
  "next_id": 4
}"#;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Action {
    Open {
        doc: usize,
    },
    Select {
        id: u64,
    },
    Close {
        id: u64,
    },
    Move {
        id: u64,
        to: usize,
    },
    NewGroup {
        id: u64,
        name: String,
        color: u8,
    },
    SetGroup {
        id: u64,
        group: Option<u64>,
    },
    EditGroup {
        group: u64,
        name: String,
        color: u8,
        collapsed: bool,
    },
    Ungroup {
        group: u64,
    },
    CloseGroup {
        group: u64,
    },
    MoveGroup {
        group: u64,
        to: usize,
    },
    Layout {
        vertical: bool,
        width: f32,
        pinned: bool,
    },
    RestoreLegacy,
    PersistRestart,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct ObsTab {
    id: u64,
    title: String,
    edited: bool,
    group: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct ObsGroup {
    id: u64,
    name: String,
    color: u8,
    collapsed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
struct ObsLayout {
    vertical: bool,
    width: f32,
    pinned: bool,
}

impl Default for ObsLayout {
    fn default() -> Self {
        Self {
            vertical: false,
            width: 240.0,
            pinned: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Obs {
    tabs: Vec<ObsTab>,
    active: Option<u64>,
    groups: Vec<ObsGroup>,
    layout: ObsLayout,
}

impl Obs {
    fn ids(&self) -> Vec<u64> {
        self.tabs.iter().map(|t| t.id).collect()
    }

    fn sorted_ids(&self) -> Vec<u64> {
        let mut ids = self.ids();
        ids.sort_unstable();
        ids
    }

    fn group_ids_set(&self) -> BTreeSet<u64> {
        self.groups.iter().map(|g| g.id).collect()
    }

    fn tab(&self, id: u64) -> Option<&ObsTab> {
        self.tabs.iter().find(|t| t.id == id)
    }

    fn group(&self, id: u64) -> Option<&ObsGroup> {
        self.groups.iter().find(|g| g.id == id)
    }

    fn members(&self, group: u64) -> Vec<u64> {
        self.tabs
            .iter()
            .filter(|t| t.group == Some(group))
            .map(|t| t.id)
            .collect()
    }
}

fn fail(name: &str, msg: impl Into<String>) -> Failure {
    Failure::assert(name, msg.into())
}

fn status(name: &str, s: ReaderStatus) -> Result<(), Failure> {
    if s == ReaderStatus::Ok {
        return Ok(());
    }
    // SAFETY: the interface's own message, NUL-terminated.
    let msg = unsafe { CStr::from_ptr(reader::reader_last_error()) }
        .to_string_lossy()
        .into_owned();
    Err(Failure::assert(name, format!("{s:?}: {msg}")))
}

/// A ReaderString's bytes, and the string freed.
fn take(s: *mut reader::ReaderString) -> Vec<u8> {
    let mut n = 0;
    let p = unsafe { reader::reader_string_utf8(s, &mut n) };
    let out = if p.is_null() {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(p, n) }.to_vec()
    };
    unsafe { reader::reader_string_free(s) };
    out
}

fn step_raw(tabs: *mut ReaderTabs, event: &Value) -> Result<Value, Failure> {
    let bytes = common::ok("event-json", serde_json::to_vec(event))?;
    let mut out = ptr::null_mut();
    status("tabs-step", unsafe {
        reader::reader_tabs_step(tabs, bytes.as_ptr(), bytes.len(), &mut out)
    })?;
    common::ok("reply-json", serde_json::from_slice(&take(out)))
}

fn saved_bytes(tabs: *mut ReaderTabs) -> Result<Vec<u8>, Failure> {
    let mut out = ptr::null_mut();
    status("tabs-saved", unsafe {
        reader::reader_tabs_saved(tabs, &mut out)
    })?;
    Ok(take(out))
}

fn open_raw(saved: &[u8]) -> Result<(*mut ReaderTabs, Value), Failure> {
    let mut t = ptr::null_mut();
    status("tabs-new", unsafe {
        reader::reader_tabs_new(saved.as_ptr(), saved.len(), &mut t)
    })?;
    let reply = step_raw(t, &json!({"type": "start"}))?;
    let view = reply.get("view").cloned().unwrap_or(Value::Null);
    if !view.is_object() {
        unsafe { reader::reader_tabs_free(t) };
        return Err(fail("start-view", "start didn't draw a strip"));
    }
    Ok((t, view))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Reply {
    view: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Snapshot {
    view: Value,
    saved: Value,
}

/// The host's app: the shared tab model behind the mobile interface, and the last view it drew.
pub struct App {
    tabs: *mut ReaderTabs,
    strip: Value,
    bug: bool,
}

// SAFETY: the handle is used from one thread at a time (tear calls hooks in turn).
unsafe impl Send for App {}

impl Drop for App {
    fn drop(&mut self) {
        unsafe { reader::reader_tabs_free(self.tabs) };
    }
}

impl App {
    fn step(&mut self, event: &Value) -> Result<(), Failure> {
        let reply = step_raw(self.tabs, event)?;
        if let Some(view) = reply.get("view").filter(|v| !v.is_null()) {
            // The planted bug: the app forgets to redraw the strip when told the view changed.
            if !self.bug {
                self.strip = view.clone();
            }
        }
        Ok(())
    }

    fn load(&mut self, saved: &[u8]) -> Result<(), Failure> {
        let (new_tabs, view) = open_raw(saved)?;
        let old = std::mem::replace(&mut self.tabs, new_tabs);
        unsafe { reader::reader_tabs_free(old) };
        self.strip = view;
        Ok(())
    }
}

fn event_json(action: &Action) -> Value {
    match action {
        Action::Open { doc } => json!({
            "type": "open",
            "doc": format!("doc-{doc}"),
            "title": format!("Document {doc}"),
        }),
        Action::Select { id } => json!({"type": "select", "id": id}),
        Action::Close { id } => json!({"type": "close", "id": id}),
        Action::Move { id, to } => json!({"type": "move", "id": id, "to": to}),
        Action::NewGroup { id, name, color } => json!({
            "type": "new_group",
            "id": id,
            "name": name,
            "color": color,
        }),
        Action::SetGroup { id, group } => json!({"type": "set_group", "id": id, "group": group}),
        Action::EditGroup {
            group,
            name,
            color,
            collapsed,
        } => json!({
            "type": "edit_group",
            "group": group,
            "name": name,
            "color": color,
            "collapsed": collapsed,
        }),
        Action::Ungroup { group } => json!({"type": "ungroup", "group": group}),
        Action::CloseGroup { group } => json!({"type": "close_group", "group": group}),
        Action::MoveGroup { group, to } => json!({"type": "move_group", "group": group, "to": to}),
        Action::Layout {
            vertical,
            width,
            pinned,
        } => json!({
            "type": "layout",
            "vertical": vertical,
            "width": width,
            "pinned": pinned,
        }),
        Action::RestoreLegacy | Action::PersistRestart => Value::Null,
    }
}

pub struct VerticalTabsHost;

impl Host for VerticalTabsHost {
    type App = App;
    type Action = Action;
    type Reply = Reply;
    type Snap = Result<Snapshot, String>;

    fn open(&self, ctx: &HostCtx) -> Result<App, Failure> {
        let (tabs, strip) = open_raw(LEGACY.as_bytes())?;
        Ok(App {
            tabs,
            strip,
            bug: ctx.bug.as_deref() == Some(BUG),
        })
    }

    fn act(&self, app: &mut App, action: Action, _ctx: &HostCtx) -> Result<Reply, Failure> {
        match action {
            Action::RestoreLegacy => app.load(LEGACY.as_bytes())?,
            Action::PersistRestart => {
                let saved = saved_bytes(app.tabs)?;
                app.load(&saved)?;
            }
            other => app.step(&event_json(&other))?,
        }
        Ok(Reply {
            view: app.strip.clone(),
        })
    }

    fn observe(&self, app: &App, _ctx: &HostCtx) -> Option<Result<Snapshot, String>> {
        Some((|| {
            let saved = saved_bytes(app.tabs).map_err(|e| format!("{e:?}"))?;
            let saved: Value = serde_json::from_slice(&saved).map_err(|e| e.to_string())?;
            Ok(Snapshot {
                view: app.strip.clone(),
                saved,
            })
        })())
    }
}

fn parse_view(v: &Value) -> Result<Obs, Failure> {
    if !v.is_object() {
        return Err(fail("view", format!("not an object: {v}")));
    }
    let tabs_value = v
        .get("tabs")
        .and_then(Value::as_array)
        .ok_or_else(|| fail("view-tabs", "missing tabs"))?;
    let mut tabs = Vec::with_capacity(tabs_value.len());
    for t in tabs_value {
        let id = t
            .get("id")
            .and_then(Value::as_u64)
            .ok_or_else(|| fail("view-tab-id", "missing id"))?;
        let title = t
            .get("title")
            .and_then(Value::as_str)
            .ok_or_else(|| fail("view-tab-title", format!("tab {id}: missing title")))?
            .to_string();
        let edited = t
            .get("edited")
            .and_then(Value::as_bool)
            .ok_or_else(|| fail("view-tab-edited", format!("tab {id}: missing edited")))?;
        let group =
            match t.get("group") {
                None => return Err(fail("view-tab-group", format!("tab {id}: missing group"))),
                Some(Value::Null) => None,
                Some(Value::Number(n)) => Some(n.as_u64().ok_or_else(|| {
                    fail("view-tab-group", format!("tab {id}: group isn't an id"))
                })?),
                Some(other) => {
                    return Err(fail(
                        "view-tab-group",
                        format!("tab {id}: group is {other}"),
                    ));
                }
            };
        tabs.push(ObsTab {
            id,
            title,
            edited,
            group,
        });
    }
    let active = match v.get("active") {
        None => return Err(fail("view-active", "missing active")),
        Some(Value::Null) => None,
        Some(Value::Number(n)) => Some(
            n.as_u64()
                .ok_or_else(|| fail("view-active", "active isn't an id"))?,
        ),
        Some(other) => return Err(fail("view-active", format!("active is {other}"))),
    };
    let groups_value = v
        .get("groups")
        .and_then(Value::as_array)
        .ok_or_else(|| fail("view-groups", "missing groups"))?;
    let mut groups = Vec::with_capacity(groups_value.len());
    for g in groups_value {
        let id = g
            .get("id")
            .and_then(Value::as_u64)
            .ok_or_else(|| fail("view-group-id", "missing group id"))?;
        let name = g
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| fail("view-group-name", format!("group {id}: missing name")))?
            .to_string();
        let color = g
            .get("color")
            .and_then(Value::as_u64)
            .ok_or_else(|| fail("view-group-color", format!("group {id}: missing color")))?;
        let color = u8::try_from(color)
            .map_err(|_| fail("view-group-color", format!("group {id}: color {color}")))?;
        let collapsed = g.get("collapsed").and_then(Value::as_bool).ok_or_else(|| {
            fail(
                "view-group-collapsed",
                format!("group {id}: missing collapsed"),
            )
        })?;
        groups.push(ObsGroup {
            id,
            name,
            color,
            collapsed,
        });
    }
    let l = v
        .get("layout")
        .and_then(Value::as_object)
        .ok_or_else(|| fail("view-layout", "missing layout"))?;
    let vertical = l
        .get("vertical")
        .and_then(Value::as_bool)
        .ok_or_else(|| fail("view-layout", "missing vertical"))?;
    let pinned = l
        .get("pinned")
        .and_then(Value::as_bool)
        .ok_or_else(|| fail("view-layout", "missing pinned"))?;
    let width = l
        .get("width")
        .and_then(Value::as_f64)
        .ok_or_else(|| fail("view-layout", "missing width"))? as f32;
    Ok(Obs {
        tabs,
        active,
        groups,
        layout: ObsLayout {
            vertical,
            width,
            pinned,
        },
    })
}

fn layout_eq(a: &ObsLayout, b: &ObsLayout) -> bool {
    a.vertical == b.vertical && a.pinned == b.pinned && (a.width - b.width).abs() < 1e-3
}

fn obs_same(a: &Obs, b: &Obs) -> bool {
    a.tabs == b.tabs
        && a.active == b.active
        && a.groups == b.groups
        && layout_eq(&a.layout, &b.layout)
}

fn groups_same(a: &[ObsGroup], b: &[ObsGroup]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let bm: BTreeMap<u64, &ObsGroup> = b.iter().map(|g| (g.id, g)).collect();
    a.iter().all(|g| bm.get(&g.id).is_some_and(|o| *o == g))
}

fn expect(name: &str, ok: bool, msg: impl Into<String>) -> Result<(), Failure> {
    if ok { Ok(()) } else { Err(fail(name, msg)) }
}

fn legacy_obs() -> Obs {
    Obs {
        tabs: (0..3)
            .map(|i| ObsTab {
                id: i as u64 + 1,
                title: format!("Document {i}"),
                edited: false,
                group: None,
            })
            .collect(),
        active: Some(2),
        groups: Vec::new(),
        layout: ObsLayout::default(),
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Pending {
    pre: Obs,
    action: Action,
    expected_layout: ObsLayout,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct State {
    obs: Obs,
    expected_layout: ObsLayout,
    pending: Option<Pending>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            obs: legacy_obs(),
            expected_layout: ObsLayout::default(),
            pending: None,
        }
    }
}

fn check_pending(p: &Pending, obs: &Obs) -> Result<(), Failure> {
    let pre = &p.pre;
    match &p.action {
        Action::Open { .. } => {}
        Action::Layout { .. } => {
            expect(
                "layout-view",
                layout_eq(&obs.layout, &p.expected_layout),
                format!("view layout {:?} isn't {:?}", obs.layout, p.expected_layout),
            )?;
            expect(
                "layout-tabs",
                obs.ids() == pre.ids(),
                "layout changed the tabs",
            )?;
            expect(
                "layout-groups",
                groups_same(&pre.groups, &obs.groups),
                "layout changed the groups",
            )?;
            expect(
                "layout-active",
                obs.active == pre.active,
                "layout changed the active tab",
            )?;
        }
        Action::Select { id } => {
            if pre.tab(*id).is_some() {
                expect(
                    "select-active",
                    obs.active == Some(*id),
                    format!("selecting {id} didn't make it active"),
                )?;
                expect(
                    "select-tabs",
                    obs.ids() == pre.ids(),
                    "selecting changed the tab order",
                )?;
                for t in &pre.tabs {
                    let n = obs
                        .tab(t.id)
                        .ok_or_else(|| fail("select-tab", format!("tab {} went", t.id)))?;
                    expect(
                        "select-tab",
                        n.title == t.title && n.edited == t.edited && n.group == t.group,
                        format!("selecting changed tab {}", t.id),
                    )?;
                }
            }
        }
        Action::Close { id } => {
            if let Some(pos) = pre.ids().iter().position(|x| x == id) {
                let pre_ids = pre.ids();
                let remaining: Vec<u64> = pre_ids.iter().copied().filter(|x| x != id).collect();
                expect(
                    "close-tabs",
                    obs.ids() == remaining,
                    format!("closing {id} left {:?}, wanted {remaining:?}", obs.ids()),
                )?;
                let active = if pre.active == Some(*id) {
                    pre_ids
                        .get(pos + 1)
                        .copied()
                        .or_else(|| pos.checked_sub(1).and_then(|l| pre_ids.get(l).copied()))
                } else {
                    pre.active
                };
                expect(
                    "close-active",
                    obs.active == active,
                    format!(
                        "closing {id} made active {:?}, wanted {active:?}",
                        obs.active
                    ),
                )?;
                for t in pre.tabs.iter().filter(|t| t.id != *id) {
                    let n = obs
                        .tab(t.id)
                        .ok_or_else(|| fail("close-tab", format!("tab {} went", t.id)))?;
                    expect(
                        "close-tab",
                        n.title == t.title && n.edited == t.edited && n.group == t.group,
                        format!("closing {id} changed tab {}", t.id),
                    )?;
                }
            }
        }
        Action::Move { id, .. } => {
            if pre.tab(*id).is_some() {
                expect(
                    "move-ids",
                    obs.sorted_ids() == pre.sorted_ids(),
                    "moving a tab lost or duplicated one",
                )?;
                expect(
                    "move-tab",
                    obs.tab(*id).is_some(),
                    format!("moved tab {id} went"),
                )?;
                for t in &pre.tabs {
                    if let Some(n) = obs.tab(t.id) {
                        expect(
                            "move-tab-fields",
                            n.title == t.title && n.edited == t.edited,
                            format!("moving tab {id} changed tab {}", t.id),
                        )?;
                    }
                }
            }
        }
        Action::NewGroup { id, name, color } => {
            let Some(pt) = pre.tab(*id) else {
                return Ok(());
            };
            if pt.group.is_some() {
                return Ok(());
            }
            expect(
                "new-group-ids",
                obs.sorted_ids() == pre.sorted_ids(),
                "new group lost or added a tab",
            )?;
            let old: BTreeSet<u64> = pre.group_ids_set();
            let fresh: Vec<&ObsGroup> =
                obs.groups.iter().filter(|g| !old.contains(&g.id)).collect();
            expect(
                "new-group-count",
                fresh.len() == 1,
                format!("new group added {} groups", fresh.len()),
            )?;
            let g = fresh[0];
            expect(
                "new-group-fields",
                g.name == *name && g.color == *color && !g.collapsed,
                format!("new group is {g:?}, wanted {name}/{color} open"),
            )?;
            expect(
                "new-group-tab",
                obs.tab(*id).and_then(|t| t.group) == Some(g.id),
                format!("tab {id} isn't in the new group {}", g.id),
            )?;
            expect(
                "new-group-old",
                obs.groups.len() == pre.groups.len() + 1,
                "new group changed the old groups",
            )?;
        }
        Action::SetGroup { id, group } => {
            if pre.tab(*id).is_none() {
                return Ok(());
            }
            if let Some(g) = group
                && pre.group(*g).is_none()
            {
                return Ok(());
            }
            expect(
                "set-group-ids",
                obs.sorted_ids() == pre.sorted_ids(),
                "setting a group lost or added a tab",
            )?;
            let n = obs
                .tab(*id)
                .ok_or_else(|| fail("set-group-tab", format!("tab {id} went")))?;
            expect(
                "set-group-tab",
                n.group == *group,
                format!("tab {id} is in {:?}, wanted {group:?}", n.group),
            )?;
            if let Some(g) = group {
                expect(
                    "set-group-exists",
                    obs.group(*g).is_some(),
                    format!("target group {g} is gone"),
                )?;
            }
            for t in pre.tabs.iter().filter(|t| t.id != *id) {
                let n = obs
                    .tab(t.id)
                    .ok_or_else(|| fail("set-group-other", format!("tab {} went", t.id)))?;
                expect(
                    "set-group-other",
                    n.group == t.group,
                    format!("setting tab {id}'s group changed tab {}", t.id),
                )?;
            }
            let mut wanted_groups: BTreeSet<u64> = BTreeSet::new();
            for g in pre.group_ids_set() {
                let used = pre.tabs.iter().any(|t| {
                    let tg = if t.id == *id { *group } else { t.group };
                    tg == Some(g)
                });
                if used {
                    wanted_groups.insert(g);
                }
            }
            expect(
                "set-group-cleanup",
                obs.group_ids_set() == wanted_groups,
                format!(
                    "groups are {:?}, wanted {wanted_groups:?}",
                    obs.group_ids_set()
                ),
            )?;
        }
        Action::EditGroup {
            group,
            name,
            color,
            collapsed,
        } => {
            if pre.group(*group).is_some() {
                let g = obs
                    .group(*group)
                    .ok_or_else(|| fail("edit-group-gone", format!("group {group} went")))?;
                expect(
                    "edit-group-fields",
                    g.name == *name && g.color == *color && g.collapsed == *collapsed,
                    format!("group is {g:?}, wanted {name}/{color}/{collapsed}"),
                )?;
                expect(
                    "edit-group-ids",
                    obs.ids() == pre.ids(),
                    "editing a group moved tabs",
                )?;
                expect(
                    "edit-group-active",
                    obs.active == pre.active,
                    "editing a group changed the active tab",
                )?;
                expect(
                    "edit-group-groups",
                    obs.group_ids_set() == pre.group_ids_set(),
                    "editing a group changed the group list",
                )?;
                for pg in pre.groups.iter().filter(|g| g.id != *group) {
                    let ng = obs
                        .group(pg.id)
                        .ok_or_else(|| fail("edit-group-other", format!("group {} went", pg.id)))?;
                    expect(
                        "edit-group-other",
                        ng == pg,
                        format!("editing group {group} changed group {}", pg.id),
                    )?;
                }
                for t in &pre.tabs {
                    let n = obs
                        .tab(t.id)
                        .ok_or_else(|| fail("edit-group-tab", format!("tab {} went", t.id)))?;
                    expect(
                        "edit-group-tab",
                        n.group == t.group,
                        format!("editing a group changed tab {}'s group", t.id),
                    )?;
                }
            }
        }
        Action::Ungroup { group } => {
            if pre.group(*group).is_some() {
                expect(
                    "ungroup-gone",
                    obs.group(*group).is_none(),
                    format!("ungrouped group {group} is still there"),
                )?;
                expect(
                    "ungroup-ids",
                    obs.ids() == pre.ids(),
                    "ungrouping moved tabs",
                )?;
                expect(
                    "ungroup-active",
                    obs.active == pre.active,
                    "ungrouping changed the active tab",
                )?;
                let wanted: BTreeSet<u64> = pre
                    .group_ids_set()
                    .into_iter()
                    .filter(|g| g != group)
                    .collect();
                expect(
                    "ungroup-groups",
                    obs.group_ids_set() == wanted,
                    "ungrouping changed the other groups",
                )?;
                for t in &pre.tabs {
                    let n = obs
                        .tab(t.id)
                        .ok_or_else(|| fail("ungroup-tab", format!("tab {} went", t.id)))?;
                    let want = if t.group == Some(*group) {
                        None
                    } else {
                        t.group
                    };
                    expect(
                        "ungroup-tab",
                        n.group == want,
                        format!("tab {} is in {:?}, wanted {want:?}", t.id, n.group),
                    )?;
                }
                for pg in pre.groups.iter().filter(|g| g.id != *group) {
                    let ng = obs
                        .group(pg.id)
                        .ok_or_else(|| fail("ungroup-other", format!("group {} went", pg.id)))?;
                    expect(
                        "ungroup-other",
                        ng == pg,
                        format!("ungrouping changed group {}", pg.id),
                    )?;
                }
            }
        }
        Action::CloseGroup { group } => {
            if pre.group(*group).is_some() {
                let members: BTreeSet<u64> = pre.members(*group).into_iter().collect();
                let remaining: Vec<u64> = pre
                    .tabs
                    .iter()
                    .filter(|t| !members.contains(&t.id))
                    .map(|t| t.id)
                    .collect();
                expect(
                    "close-group-tabs",
                    obs.ids() == remaining,
                    format!(
                        "closing group {group} left {:?}, wanted {remaining:?}",
                        obs.ids()
                    ),
                )?;
                expect(
                    "close-group-gone",
                    obs.group(*group).is_none(),
                    format!("closed group {group} is still there"),
                )?;
                if remaining.is_empty() {
                    expect(
                        "close-group-active",
                        obs.active.is_none(),
                        "closed last group left an active tab",
                    )?;
                } else {
                    expect(
                        "close-group-active",
                        obs.active.is_some_and(|a| remaining.contains(&a)),
                        "closed group left an active tab not in the strip",
                    )?;
                }
                for t in pre.tabs.iter().filter(|t| !members.contains(&t.id)) {
                    let n = obs
                        .tab(t.id)
                        .ok_or_else(|| fail("close-group-tab", format!("tab {} went", t.id)))?;
                    expect(
                        "close-group-tab",
                        n.group == t.group && n.title == t.title && n.edited == t.edited,
                        format!("closing group {group} changed tab {}", t.id),
                    )?;
                }
                let wanted: BTreeSet<u64> = pre
                    .group_ids_set()
                    .into_iter()
                    .filter(|g| g != group)
                    .collect();
                expect(
                    "close-group-groups",
                    obs.group_ids_set() == wanted,
                    "closing a group changed the other groups",
                )?;
            }
        }
        Action::MoveGroup { group, to } => {
            if pre.group(*group).is_some() && !pre.members(*group).is_empty() {
                expect(
                    "move-group-ids",
                    obs.sorted_ids() == pre.sorted_ids(),
                    "moving a group lost or added tabs",
                )?;
                expect(
                    "move-group-active",
                    obs.active == pre.active,
                    "moving a group changed the active tab",
                )?;
                expect(
                    "move-group-fields",
                    groups_same(&pre.groups, &obs.groups),
                    "moving a group changed the groups",
                )?;
                let members = pre.members(*group);
                expect(
                    "move-group-order",
                    obs.members(*group) == members,
                    format!(
                        "group {group}'s tabs became {:?}, wanted {members:?}",
                        obs.members(*group)
                    ),
                )?;
                for t in &pre.tabs {
                    let n = obs
                        .tab(t.id)
                        .ok_or_else(|| fail("move-group-tab", format!("tab {} went", t.id)))?;
                    expect(
                        "move-group-tab",
                        n.group == t.group,
                        format!("moving group {group} changed tab {}'s group", t.id),
                    )?;
                }
                if *to == 0 {
                    expect(
                        "move-group-top",
                        obs.tabs.first().and_then(|t| t.group) == Some(*group),
                        format!("group {group} isn't first at index 0"),
                    )?;
                }
                if *to >= pre.tabs.len().saturating_sub(1) {
                    expect(
                        "move-group-end",
                        obs.tabs.last().and_then(|t| t.group) == Some(*group),
                        format!("group {group} isn't last at the end"),
                    )?;
                }
            }
        }
        Action::RestoreLegacy => {
            let want = legacy_obs();
            expect(
                "restore-legacy",
                obs_same(obs, &want),
                format!("legacy restore gave {obs:?}, wanted {want:?}"),
            )?;
        }
        Action::PersistRestart => {
            expect(
                "restart-same",
                obs_same(obs, pre),
                format!("relaunch gave {obs:?}, wanted {pre:?}"),
            )?;
        }
    }
    Ok(())
}

fn saved_group(v: &Value) -> Result<ObsGroup, Failure> {
    let id = v
        .get("id")
        .and_then(Value::as_u64)
        .ok_or_else(|| fail("saved-group-id", "missing id"))?;
    let name = v
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| fail("saved-group-name", format!("group {id}: missing name")))?
        .to_string();
    let color = v
        .get("color")
        .and_then(Value::as_u64)
        .ok_or_else(|| fail("saved-group-color", format!("group {id}: missing color")))?;
    let color = u8::try_from(color)
        .map_err(|_| fail("saved-group-color", format!("group {id}: color {color}")))?;
    let collapsed = v.get("collapsed").and_then(Value::as_bool).ok_or_else(|| {
        fail(
            "saved-group-collapsed",
            format!("group {id}: missing collapsed"),
        )
    })?;
    Ok(ObsGroup {
        id,
        name,
        color,
        collapsed,
    })
}

fn check_saved(obs: &Obs, saved: &Value, expected_layout: &ObsLayout) -> Result<(), Failure> {
    let stabs = saved
        .get("tabs")
        .and_then(Value::as_array)
        .ok_or_else(|| fail("saved-tabs", "missing tabs"))?;
    expect(
        "saved-tab-count",
        stabs.len() == obs.tabs.len(),
        format!("saved {} tabs, view has {}", stabs.len(), obs.tabs.len()),
    )?;
    for (sv, ov) in stabs.iter().zip(&obs.tabs) {
        let id = sv
            .get("id")
            .and_then(Value::as_u64)
            .ok_or_else(|| fail("saved-tab-id", "missing id"))?;
        let title = sv
            .get("title")
            .and_then(Value::as_str)
            .ok_or_else(|| fail("saved-tab-title", format!("tab {id}: missing title")))?;
        let edited = sv
            .get("edited")
            .and_then(Value::as_bool)
            .ok_or_else(|| fail("saved-tab-edited", format!("tab {id}: missing edited")))?;
        let group =
            match sv.get("group") {
                None | Some(Value::Null) => None,
                Some(Value::Number(n)) => Some(n.as_u64().ok_or_else(|| {
                    fail("saved-tab-group", format!("tab {id}: group isn't an id"))
                })?),
                Some(other) => {
                    return Err(fail(
                        "saved-tab-group",
                        format!("tab {id}: group is {other}"),
                    ));
                }
            };
        expect(
            "saved-tab",
            id == ov.id && title == ov.title && edited == ov.edited && group == ov.group,
            format!("saved tab {sv}, view tab {ov:?}"),
        )?;
    }
    let saved_active = match saved
        .get("active")
        .ok_or_else(|| fail("saved-active", "missing active"))?
    {
        Value::Null => None,
        Value::Number(n) => Some(
            n.as_u64()
                .ok_or_else(|| fail("saved-active", "active isn't an id"))?,
        ),
        other => return Err(fail("saved-active", format!("active is {other}"))),
    };
    expect(
        "saved-active",
        saved_active == obs.active,
        format!("saved active {saved_active:?}, view {:?}", obs.active),
    )?;
    let sgroups = saved
        .get("groups")
        .and_then(Value::as_array)
        .ok_or_else(|| fail("saved-groups", "missing groups"))?;
    let mut groups = Vec::with_capacity(sgroups.len());
    for g in sgroups {
        groups.push(saved_group(g)?);
    }
    expect(
        "saved-groups",
        groups == obs.groups,
        format!("saved groups {groups:?}, view {:?}", obs.groups),
    )?;
    let sl = saved
        .get("layout")
        .and_then(Value::as_object)
        .ok_or_else(|| fail("saved-layout", "missing layout"))?;
    let vertical = sl
        .get("vertical")
        .and_then(Value::as_bool)
        .ok_or_else(|| fail("saved-layout", "missing vertical"))?;
    let pinned = sl
        .get("pinned")
        .and_then(Value::as_bool)
        .ok_or_else(|| fail("saved-layout", "missing pinned"))?;
    let width = sl
        .get("width")
        .and_then(Value::as_f64)
        .ok_or_else(|| fail("saved-layout", "missing width"))? as f32;
    let layout = ObsLayout {
        vertical,
        width,
        pinned,
    };
    expect(
        "saved-layout-view",
        layout_eq(&layout, &obs.layout),
        format!("saved layout {layout:?}, view {:?}", obs.layout),
    )?;
    expect(
        "saved-layout-expected",
        layout_eq(&layout, expected_layout),
        format!("saved layout {layout:?}, wanted {expected_layout:?}"),
    )?;
    Ok(())
}

fn check_invariants(s: &State, snap: &Snapshot) -> Result<(), Failure> {
    let obs = parse_view(&snap.view)?;
    if s.pending.is_none() {
        expect(
            "view-state",
            obs_same(&obs, &s.obs),
            format!("view {obs:?}, expected {:?}", s.obs),
        )?;
    }
    expect(
        "layout-clamp",
        obs.layout.width.is_finite() && (180.0..=420.0).contains(&obs.layout.width),
        format!("layout width {} isn't in 180..420", obs.layout.width),
    )?;
    expect(
        "layout-stable",
        layout_eq(&obs.layout, &s.expected_layout),
        format!("layout is {:?}, wanted {:?}", obs.layout, s.expected_layout),
    )?;

    let mut tab_ids = BTreeSet::new();
    for t in &obs.tabs {
        expect(
            "tab-id-unique",
            tab_ids.insert(t.id),
            format!("duplicate tab id {}", t.id),
        )?;
    }
    if obs.tabs.is_empty() {
        expect(
            "active-empty",
            obs.active.is_none(),
            format!("no tabs but active is {:?}", obs.active),
        )?;
    } else {
        expect(
            "active-in-strip",
            obs.active.is_some_and(|a| tab_ids.contains(&a)),
            format!("active {:?} isn't in {:?}", obs.active, obs.ids()),
        )?;
    }

    let mut group_ids = BTreeSet::new();
    for g in &obs.groups {
        expect(
            "group-id-unique",
            group_ids.insert(g.id),
            format!("duplicate group id {}", g.id),
        )?;
        expect(
            "group-color",
            g.color <= 7,
            format!("group {} color {} is out of 0..7", g.id, g.color),
        )?;
    }
    for t in &obs.tabs {
        if let Some(g) = t.group {
            expect(
                "tab-group-exists",
                group_ids.contains(&g),
                format!("tab {} is in missing group {g}", t.id),
            )?;
        }
    }
    for g in &obs.groups {
        let positions: Vec<usize> = obs
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, t)| t.group == Some(g.id))
            .map(|(i, _)| i)
            .collect();
        if positions.is_empty() {
            return Err(fail("group-cleanup", format!("group {} has no tabs", g.id)));
        }
        let first = positions[0];
        let last = *positions.last().unwrap_or(&first);
        expect(
            "group-contiguous",
            last - first + 1 == positions.len(),
            format!("group {}'s tabs sit at {positions:?}", g.id),
        )?;
    }

    check_saved(&obs, &snap.saved, &s.expected_layout)?;
    Ok(())
}

pub struct VerticalTabsTest;

impl Test for VerticalTabsTest {
    type State = State;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some("Vertical tab groups and layout on the shared tab model: contiguity, cleanup, active tab, layout clamps, legacy restore, selection, closing and dragging".into()),
            max_steps: Some(28),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, VerticalTabsHost)
    }

    fn state(&self) -> State {
        State::default()
    }

    fn choices(&self, w: &World<'_, State>) -> Vec<Choice<Action>> {
        let s = &*w.state;
        let mut c = Vec::new();
        for (vertical, pinned, width) in [
            (true, true, 240.0),
            (false, false, 180.0),
            (true, false, 420.0),
            (false, true, 100.0),
            (true, true, 999.0),
            (true, true, -40.0),
        ] {
            c.push(
                Choice::exact(Action::Layout {
                    vertical,
                    width,
                    pinned,
                })
                .weight(3),
            );
        }
        c.push(Choice::exact(Action::RestoreLegacy).weight(1));
        c.push(Choice::exact(Action::PersistRestart).weight(1));
        for doc in 0..DOCS {
            c.push(Choice::exact(Action::Open { doc }).weight(2));
        }
        let n = s.obs.tabs.len();
        for (i, t) in s.obs.tabs.iter().enumerate() {
            c.push(Choice::exact(Action::Select { id: t.id }));
            c.push(Choice::exact(Action::Close { id: t.id }).weight(2));
            if n > 1 {
                c.push(
                    Choice::exact(Action::Move {
                        id: t.id,
                        to: (i + 1) % n,
                    })
                    .weight(2),
                );
                c.push(Choice::exact(Action::Move {
                    id: t.id,
                    to: n - 1,
                }));
            }
            if t.group.is_none() {
                let color = ((s.obs.groups.len() + i) % 8) as u8;
                c.push(
                    Choice::exact(Action::NewGroup {
                        id: t.id,
                        name: format!("Group {}", color + 1),
                        color,
                    })
                    .weight(2),
                );
            }
            for g in s.obs.groups.iter().take(3) {
                if t.group != Some(g.id) {
                    c.push(
                        Choice::exact(Action::SetGroup {
                            id: t.id,
                            group: Some(g.id),
                        })
                        .weight(2),
                    );
                }
            }
            if t.group.is_some() {
                c.push(Choice::exact(Action::SetGroup {
                    id: t.id,
                    group: None,
                }));
            }
        }
        for (i, g) in s.obs.groups.iter().enumerate() {
            let color = (g.color + 1 + i as u8) % 8;
            c.push(
                Choice::exact(Action::EditGroup {
                    group: g.id,
                    name: format!("Renamed {}", i + 1),
                    color,
                    collapsed: !g.collapsed,
                })
                .weight(2),
            );
            c.push(Choice::exact(Action::Ungroup { group: g.id }).weight(1));
            c.push(Choice::exact(Action::CloseGroup { group: g.id }).weight(2));
            if n > 1 {
                c.push(Choice::exact(Action::MoveGroup { group: g.id, to: 0 }).weight(2));
                c.push(
                    Choice::exact(Action::MoveGroup {
                        group: g.id,
                        to: n - 1,
                    })
                    .weight(1),
                );
            }
        }
        c
    }

    fn act(&self, w: &mut World<'_, State>, action: Action) -> Result<(), Failure> {
        let s = &mut *w.state;
        let pre = s.obs.clone();
        if let Action::Layout {
            vertical,
            width,
            pinned,
        } = &action
        {
            s.expected_layout = ObsLayout {
                vertical: *vertical,
                width: width.clamp(180.0, 420.0),
                pinned: *pinned,
            };
        }
        if matches!(&action, Action::RestoreLegacy) {
            s.expected_layout = ObsLayout::default();
        }
        s.pending = Some(Pending {
            pre,
            action: action.clone(),
            expected_layout: s.expected_layout,
        });
        w.send(HOST, action);
        Ok(())
    }

    fn reply(
        &self,
        w: &mut World<'_, State>,
        _sent: &tear_host::Sent,
        reply: Value,
    ) -> Result<(), Failure> {
        let s = &mut *w.state;
        let reply: Reply = common::ok("reply", serde_json::from_value(reply))?;
        let obs = parse_view(&reply.view)?;
        if let Some(p) = s.pending.take() {
            check_pending(&p, &obs)?;
        }
        s.obs = obs;
        Ok(())
    }

    fn check(&self, w: &World<'_, State>) -> Result<(), Failure> {
        let s = &*w.state;
        let snap: Result<Snapshot, String> =
            serde_json::from_value(w.snapshot(HOST).cloned().unwrap_or_default())
                .map_err(|e| fail("snapshot-json", e.to_string()))?;
        let snap = snap.map_err(|e| fail("snapshot", e))?;
        check_invariants(s, &snap)
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(VerticalTabsTest)]
}
