//! Layers through the C interface: the document's optional content groups as the panel lists
//! them, and the small state a toggle changes.
//!
//! One opaque `ReaderLayerList` holds the panel's rows (fixed 32-byte `ReaderLayerRow` records,
//! copied into the caller's array by `reader_layers_items`) and one UTF-8 string buffer
//! (`reader_layers_strings`): names by offset and length, no pointers, so Swift reads them in
//! place and Kotlin reads a copy of the same bytes (`jni/layers.rs`).
//! `ReaderLayerState` says what the document has before the rows are read: whether the panel has
//! anything (a group in `/Order`), whether the state is still the file's default configuration,
//! and the generation tile keys carry.
//!
//! Two kinds of change cross: the panel's (`reader_layer_set_visible`, where a `/Locked` group
//! doesn't move) and an action's (`reader_layers_apply_ocg_state`, which ignores the lock,
//! ISO 32000-2 12.6.4.13). Each writes the state's new generation, so a renderer knows its cached
//! tiles are stale. Every entry point catches its panic: a bad argument changes nothing.

use crate::*;
use reader_core::layers::{FlatLayerKind, LayerId, LayerToggleResult, OcgStateOp, SetOcgStateAction};

/// The row is a heading from `/Order`, not a group: it has no id and no state.
pub const READER_LAYER_FLAG_LABEL: u32 = 1;
/// The group is on in the state the document is in.
pub const READER_LAYER_FLAG_VISIBLE: u32 = 2;
/// The group is on in the document's default configuration (`/OCProperties /D`).
pub const READER_LAYER_FLAG_DEFAULT_VISIBLE: u32 = 4;
/// `/Locked`: the panel can't toggle it (an action still can).
pub const READER_LAYER_FLAG_LOCKED: u32 = 8;
/// The row has rows under it (they follow it in the flattened list).
pub const READER_LAYER_FLAG_HAS_CHILDREN: u32 = 16;
/// The group is in a radio-button group (`/RBGroups`): turning it on turns its siblings off.
pub const READER_LAYER_FLAG_RADIO_GROUP: u32 = 32;

/// What the panel knows before reading a row: whether the document has anything to show, whether
/// its state is the default configuration, and the generation to compare tiles against.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReaderLayerState {
    /// Rows in the list.
    pub count: u32,
    /// 1 when the panel has a group to show, 0 when the document declares none (count is then 0).
    pub has_layers: u8,
    /// 1 when every group is as the default configuration has it.
    pub is_default: u8,
    /// 0.
    pub _pad: [u8; 2],
    /// Bumped on every change to the layer state.
    pub generation: u64,
}

/// One row of the layers panel, depth first with parents before their children. Fixed at 32 bytes;
/// no pointers and no `bool`, so Kotlin reads it at fixed offsets.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReaderLayerRow {
    /// The group's id (`LayerId::to_u64`: object number and generation), 0 for a label row.
    pub id: u64,
    /// The row's parent in this list (an index), -1 at the top.
    pub parent: i32,
    /// 0 at the top, one more for each row above it.
    pub depth: u32,
    /// READER_LAYER_FLAG_* bits.
    pub flags: u32,
    /// The first radio-button group the group belongs to, -1 for none.
    pub radio_group: i32,
    /// The name (or a label's title): UTF-8 into the list's strings.
    pub name_offset: u32,
    pub name_len: u32,
}

// The layout is part of the interface: Kotlin reads these bytes at these offsets.
const _: () = assert!(std::mem::size_of::<ReaderLayerState>() == 16);
const _: () = assert!(std::mem::align_of::<ReaderLayerState>() == 8);
const _: () = assert!(std::mem::size_of::<ReaderLayerRow>() == 32);
const _: () = assert!(std::mem::align_of::<ReaderLayerRow>() == 8);

/// What a panel toggle did (`reader_layer_set_visible`).
#[repr(u32)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReaderLayerToggle {
    /// Nothing moved: already in the state asked for.
    #[default]
    Unchanged = 0,
    /// It moved.
    Changed = 1,
    /// `/Locked`: the panel can't toggle it (an action can).
    Locked = 2,
    /// No group has that id.
    NotFound = 3,
}

/// A document's layers, as the panel lists them. Immutable once made; free it with
/// `reader_layers_free`.
pub struct ReaderLayerList {
    rows: Vec<ReaderLayerRow>,
    strings: Vec<u8>,
}

/// The rows, the strings they point into, and the state, from one snapshot.
fn snapshot(d: &reader_core::Document) -> (ReaderLayerState, Vec<ReaderLayerRow>, Vec<u8>) {
    let Some(state) = d.layer_snapshot() else {
        let empty = ReaderLayerState { count: 0, has_layers: u8::from(d.has_layers()), is_default: 0, _pad: [0; 2], generation: d.layer_generation() };
        return (empty, Vec::new(), Vec::new());
    };
    let flat = state.flatten();
    let mut strings = Vec::new();
    let mut rows = Vec::with_capacity(flat.len());
    for row in &flat {
        let mut flags = if row.has_children { READER_LAYER_FLAG_HAS_CHILDREN } else { 0 };
        let (id, name, radio_group) = match &row.kind {
            FlatLayerKind::Group(id) => {
                let group = state.catalog.group(*id);
                if state.is_visible(*id) {
                    flags |= READER_LAYER_FLAG_VISIBLE;
                }
                if group.is_some_and(|g| g.default_visible) {
                    flags |= READER_LAYER_FLAG_DEFAULT_VISIBLE;
                }
                if group.is_some_and(|g| g.locked) {
                    flags |= READER_LAYER_FLAG_LOCKED;
                }
                let radio = group.and_then(|g| g.radio_groups.first()).map_or(-1, |&g| g as i32);
                if radio >= 0 {
                    flags |= READER_LAYER_FLAG_RADIO_GROUP;
                }
                (id.to_u64(), group.map_or("", |g| g.name.as_str()), radio)
            }
            FlatLayerKind::Label(title) => {
                flags |= READER_LAYER_FLAG_LABEL;
                (0, title.as_str(), -1)
            }
        };
        let name_offset = strings.len() as u32;
        strings.extend_from_slice(name.as_bytes());
        rows.push(ReaderLayerRow {
            id,
            parent: row.parent.map_or(-1, |p| p.min(i32::MAX as usize) as i32),
            depth: row.depth as u32,
            flags,
            radio_group,
            name_offset,
            name_len: name.len() as u32,
        });
    }
    let state = ReaderLayerState { count: rows.len() as u32, has_layers: u8::from(d.has_layers()), is_default: u8::from(state.is_default), _pad: [0; 2], generation: state.generation };
    (state, rows, strings)
}

/// Whether the document declares layers the panel can show (0 for null): cheap, nothing built.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_document_has_layers(document: *const ReaderDocument) -> bool {
    get(false, || unsafe { doc(document) }.is_ok_and(|d| d.has_layers()))
}

/// The layer state's generation (0 for null): tile keys carry it, so a change makes them stale.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_document_layer_generation(document: *const ReaderDocument) -> u64 {
    get(0, || unsafe { doc(document) }.map_or(0, |d| d.layer_generation()))
}

/// The document's layers for the panel (free it with reader_layers_free), with the state in
/// `out_state` (may be null). A document without layers gives an empty list, not null: rows are
/// read with reader_layers_items and their names with reader_layers_strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_layers_open(document: *const ReaderDocument, out_state: *mut ReaderLayerState) -> *mut ReaderLayerList {
    get(std::ptr::null_mut(), || {
        let Ok(d) = (unsafe { doc(document) }) else { return std::ptr::null_mut() };
        let (state, rows, strings) = snapshot(d);
        if let Some(s) = unsafe { out_state.as_mut() } {
            *s = state;
        }
        Box::into_raw(Box::new(ReaderLayerList { rows, strings }))
    })
}

/// Copy up to `capacity` rows into `out`; the list's row count is returned, so a caller can ask
/// again with room enough (a null `out` only counts).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_layers_items(list: *const ReaderLayerList, out: *mut ReaderLayerRow, capacity: usize) -> usize {
    get(0, || {
        let Some(l) = (unsafe { list.as_ref() }) else { return 0 };
        let n = l.rows.len().min(capacity);
        if !out.is_null() && n > 0 {
            // SAFETY: room for `n` rows at `out`, the caller's; the source is this list's.
            unsafe { std::ptr::copy_nonoverlapping(l.rows.as_ptr(), out, n) };
        }
        l.rows.len()
    })
}

/// Copy up to `capacity` bytes of the names into `out`; the buffer's length in bytes is returned,
/// so a caller can ask again with room enough (a null `out` only counts).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_layers_strings(list: *const ReaderLayerList, out: *mut u8, capacity: usize) -> usize {
    get(0, || {
        let Some(l) = (unsafe { list.as_ref() }) else { return 0 };
        let n = l.strings.len().min(capacity);
        if !out.is_null() && n > 0 {
            // SAFETY: room for `n` bytes at `out`, the caller's; the source is this list's.
            unsafe { std::ptr::copy_nonoverlapping(l.strings.as_ptr(), out, n) };
        }
        l.strings.len()
    })
}

/// Free a list (null does nothing).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_layers_free(list: *mut ReaderLayerList) {
    if !list.is_null() {
        // SAFETY: from reader_layers_open, freed once.
        let _ = catch_unwind(AssertUnwindSafe(|| drop(unsafe { Box::from_raw(list) })));
    }
}

/// Turn layer `layer_id` on or off from the panel: a READER_LAYER_TOGGLE value, and the new
/// generation in `out_generation` (may be null). A `/Locked` group doesn't move (an action can
/// still change it).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_layer_set_visible(document: *const ReaderDocument, layer_id: u64, visible: bool, out_generation: *mut u64) -> u32 {
    get(ReaderLayerToggle::NotFound as u32, || {
        let Ok(d) = (unsafe { doc(document) }) else { return ReaderLayerToggle::NotFound as u32 };
        let (toggle, generation) = match d.set_layer_visible(LayerId::from_u64(layer_id), visible) {
            LayerToggleResult::Changed { generation } => (ReaderLayerToggle::Changed, generation),
            LayerToggleResult::Unchanged => (ReaderLayerToggle::Unchanged, d.layer_generation()),
            LayerToggleResult::Locked => (ReaderLayerToggle::Locked, d.layer_generation()),
            LayerToggleResult::NotFound => (ReaderLayerToggle::NotFound, d.layer_generation()),
        };
        if let Some(g) = unsafe { out_generation.as_mut() } {
            *g = generation;
        }
        toggle as u32
    })
}

/// Back to the document's default configuration: whether it moved, and the new generation in
/// `out_generation` (may be null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_layers_reset(document: *const ReaderDocument, out_generation: *mut u64) -> bool {
    get(false, || {
        let Ok(d) = (unsafe { doc(document) }) else { return false };
        let changed = d.reset_layers();
        if let Some(g) = unsafe { out_generation.as_mut() } {
            *g = d.layer_generation();
        }
        changed
    })
}

/// A `SetOCGState` action as compact JSON (a link's or an outline item's action string), with
/// each group as its id: `{"ops":[{"op":"on"|"off"|"toggle","ids":[...]}],"preserve_rb":true}`.
pub(crate) fn action_json(action: &SetOcgStateAction) -> String {
    let op = |name: &str, ids: &[LayerId]| {
        let ids: Vec<u64> = ids.iter().map(|id| id.to_u64()).collect();
        serde_json::json!({ "op": name, "ids": ids })
    };
    let ops: Vec<serde_json::Value> = action
        .ops
        .iter()
        .map(|op_ids| match op_ids {
            OcgStateOp::On(ids) => op("on", ids),
            OcgStateOp::Off(ids) => op("off", ids),
            OcgStateOp::Toggle(ids) => op("toggle", ids),
        })
        .collect();
    serde_json::json!({ "ops": ops, "preserve_rb": action.preserve_rb }).to_string()
}

/// The action a JSON document names: the interface's own shape (ids), else a script's
/// (`{"changes":[{"on":["Layer A"]}],"preserve_rb":true}`, names resolved against the catalog).
fn apply_json(d: &reader_core::Document, json: &str) -> Option<bool> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let preserve_rb = value.get("preserve_rb").and_then(serde_json::Value::as_bool).unwrap_or(true);
    if let Some(ops) = value.get("ops").and_then(serde_json::Value::as_array) {
        let mut out = Vec::with_capacity(ops.len());
        for step in ops {
            let ids: Vec<LayerId> = step
                .get("ids")
                .and_then(serde_json::Value::as_array)
                .map(|ids| ids.iter().filter_map(serde_json::Value::as_u64).map(LayerId::from_u64).collect())
                .unwrap_or_default();
            out.push(match step.get("op").and_then(serde_json::Value::as_str)? {
                "on" => OcgStateOp::On(ids),
                "off" => OcgStateOp::Off(ids),
                "toggle" => OcgStateOp::Toggle(ids),
                _ => return None,
            });
        }
        return Some(d.apply_set_ocg_state(&SetOcgStateAction { ops: out, preserve_rb }));
    }
    let changes: Vec<reader_core::OcgStateChange> = value.get("changes").and_then(serde_json::Value::as_array)?.iter().filter_map(|change| {
        let names = |key: &str| change.get(key).and_then(serde_json::Value::as_array).map(|list| list.iter().filter_map(|n| n.as_str().map(str::to_string)).collect::<Vec<_>>());
        match change.as_object()?.keys().next().map(String::as_str)? {
            "on" => Some(reader_core::OcgStateChange::On(names("on")?)),
            "off" => Some(reader_core::OcgStateChange::Off(names("off")?)),
            "toggle" => Some(reader_core::OcgStateChange::Toggle(names("toggle")?)),
            _ => None,
        }
    }).collect();
    Some(d.apply_ocg_state_changes(&changes, preserve_rb))
}

/// Run a `SetOCGState` action written as JSON: `{"ops":[{"op":"on"|"off"|"toggle","ids":[u64,…]}],
/// "preserve_rb":true}`, or the script shape `{"changes":[{"on":["Layer A"]},…],"preserve_rb":true}`
/// (names resolved by id, object number or exact name). The action is the document's own
/// instruction, so a `/Locked` group moves (ISO 32000-2 12.6.4.13). Writes the new generation into
/// `out_generation` (may be null) and returns whether a layer's visibility changed; malformed JSON
/// changes nothing.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_layers_apply_ocg_state(document: *const ReaderDocument, json: *const c_char, out_generation: *mut u64) -> bool {
    get(false, || {
        let Ok(d) = (unsafe { doc(document) }) else { return false };
        let Some(action) = (unsafe { text_arg(json, "the layer action") }).ok().flatten() else { return false };
        let changed = apply_json(d, action).unwrap_or(false);
        if let Some(g) = unsafe { out_generation.as_mut() } {
            *g = d.layer_generation();
        }
        changed
    })
}
