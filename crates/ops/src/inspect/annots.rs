//! Annotations, links, destinations, actions and the outline.

use super::media::{MediaClip, MoviePlay, SoundInfo, command_args, movie_activation, movie_action_target, rendition_clip, sound_action_info};
use super::{Inspector, ModelMeta, apply, date, dict_json, id_str, name, page_transform, quads_of, rect_of, text, user_rect};
use crate::util::{r2, rect4};
use hayro_interpret::hayro_syntax::object::{Array, Dict, MaybeRef, Object, ObjectIdentifier, ObjRef};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// Where a link or outline entry goes inside the document.
#[derive(Clone, Debug, Default, Serialize, schemars::JsonSchema)]
pub struct Dest {
    /// 1-based target page (absent when the target page isn't in the document).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<usize>,
    /// How the viewer fits the page: `XYZ`, `Fit`, `FitH`, `FitV`, `FitR`, `FitB`, `FitBH`, `FitBV`.
    pub fit: String,
    /// Target point in page space, when the destination names one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zoom: Option<f32>,
    /// The named destination it was resolved from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// What activating a link, outline entry or media annotation does.
#[derive(Clone, Debug, Default, Serialize, schemars::JsonSchema)]
pub struct Action {
    /// `goto`, `uri`, `goto_remote`, `launch`, `named`, `javascript`, `submit_form`, `reset_form`, `rendition`, `movie`, `sound`, `rich_media_execute`, `hide`, `goto_3d_view`, or the action's own name.
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dest: Option<Dest>,
    /// The other file, for `goto_remote` and `launch`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// The named action (`NextPage`, `Print`...), or a Movie Action's `/Operation`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// A rendition action's `/OP`: 0 play, 1 stop, 2 pause, 3 resume, 4 play or resume.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub op: Option<i64>,
    /// The annotation a media action addresses (`/AN`, `/TA`, `/Annotation`), as an object id,
    /// or a movie's `/T` title.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// A RichMediaExecute action's `/TI`: the instance it addresses.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
    /// A RichMediaExecute action's `/CMD /C`: the command's name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// A RichMediaExecute action's `/CMD /A`: its arguments (data, never script).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arguments: Option<Vec<String>>,
    /// The rendition's clip: what playing it would open.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clip: Option<MediaClip>,
    /// A Movie Annotation's activation dictionary (how it plays, not an action).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub movie: Option<MoviePlay>,
    /// A Sound action's or annotation's samples and settings.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sound: Option<SoundInfo>,
    /// The action carries `/JS`: JavaScript a viewer would run. Reported, never run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub javascript: Option<bool>,
    /// A rendition action's play and window parameters (`/P`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub play: Option<super::media::PlayParams>,
    /// `goto_3d_view`: the annotation it drives (`/TA`), by object id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub annot: Option<String>,
    /// `goto_3d_view`: the view `/V` selects.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub view: Option<ViewName>,
    /// A `SetOCGState` action's steps, left to right.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ocg_state: Option<Vec<OcgStateStep>>,
    /// A `SetOCGState` action's `/PreserveRB` (true when absent).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preserve_rb: Option<bool>,
}

/// One step of a `SetOCGState` action: the layers it turns on, off or toggles.
#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
pub struct OcgStateStep {
    /// `on`, `off` or `toggle`.
    pub op: String,
    /// Each group's name (its id when it has none).
    pub layers: Vec<String>,
    /// Each group's object id (`"12 0"`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ids: Vec<String>,
}

/// A `GoTo3DView` action's `/V` (Table 220).
#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ViewName {
    /// A text string matching a view's `/IN`, else `/XN`.
    Name(String),
    /// A 0-based index into the stream's `/VA`.
    Index(usize),
    /// `/F`: the first view.
    First,
    /// `/L`: the last view.
    Last,
    /// `/N`: the next view (or the default, after a view not from `/VA`).
    Next,
    /// `/P`: the previous view (same default rule as `Next`).
    Previous,
    /// `/D`: the annotation's default view.
    Default,
    /// A view dictionary written in the action itself (not added to `/VA`).
    Inline,
}

#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
pub struct Link {
    pub page: usize,
    /// The object id (`"12 0"`), as annotations report theirs: what `link edit` and
    /// `link delete` take.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The clickable area, `[x0, y0, x1, y1]` in page space.
    pub rect: [f32; 4],
    #[serde(flatten)]
    pub action: Action,
    /// How a press shows: `none`, `invert`, `outline` or `push` (`/H`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub highlight: Option<String>,
    /// The border's width in points (`/BS /W`, else `/Border`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub border_width: Option<f32>,
    /// The text under the link area, when the caller fills it in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
pub struct Annotation {
    pub page: usize,
    /// Position in the page's annotation list, from 0.
    pub index: usize,
    /// Object id (`"12 0"`), when the annotation is an indirect object.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// `/NM`: its unique name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nm: Option<String>,
    /// `/CA`: how opaque it is drawn, 0..1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opacity: Option<f32>,
    pub subtype: String,
    pub rect: [f32; 4],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contents: Option<String>,
    /// `/T`: the author, for markup annotations (a media annotation's `/T` is its title).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// `/T` of a media annotation, or a sound's `/Name`: what it is called.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modified: Option<String>,
    /// `/CreationDate`, as written (a PDF date string).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created: Option<String>,
    /// `/Open`: a note's popup is open.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open: Option<bool>,
    /// `/IRT`: the annotation this one replies to, by its id (`"12 0"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub in_reply_to: Option<String>,
    /// Flag names: `invisible`, `hidden`, `print`, `no_zoom`, `no_rotate`, `no_view`, `read_only`, `locked`, `toggle_no_view`, `locked_contents`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub flags: Vec<String>,
    /// Colour components (0..1): 1 gray, 3 RGB, 4 CMYK.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<Vec<f32>>,
    /// Highlighted or marked areas (text markup), corners top-left, top-right, bottom-right, bottom-left.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub quads: Vec<[[f32; 2]; 4]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<Action>,
    /// Full name of the form field, for widgets.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    /// The text under a markup annotation's quads, when the caller fills it in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Has an appearance stream (how it is drawn).
    pub appearance: bool,
    /// A 3D model's metadata (`/Subtype /3D`): format, stream, views, default view and
    /// activation. Decoded counts only with `annotations --decode`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelMeta>,
    /// The annotation dictionary itself: names as `"/Name"`, references as `{"ref": "12 0"}`.
    pub raw: serde_json::Value,
}

#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
pub struct OutlineEntry {
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<Action>,
    /// Shown expanded.
    pub open: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub bold: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub italic: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<[f32; 3]>,
    #[schemars(with = "Vec<serde_json::Value>")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<OutlineEntry>,
}

pub(crate) const FLAGS: [&str; 10] = ["invisible", "hidden", "print", "no_zoom", "no_rotate", "no_view", "read_only", "locked", "toggle_no_view", "locked_contents"];

type Limits = (Vec<u8>, Vec<u8>);

const MAX_NAMED_DEPTH: usize = 16;
const DEST_MEMO_MAX: usize = 4096;
const DEST_MEMO_MAX_KEY: usize = 512;

/// An owned object value kept in the named-destination tree cache. Only the fields `dest_of`
/// reads are decoded; references resolve against the PDF on lookup.
#[derive(Clone)]
pub(super) enum OwnedVal {
    Ref(ObjRef),
    Name(Vec<u8>),
    Str(Vec<u8>),
    Array(Vec<OwnedElem>),
    Dict(Option<Box<OwnedVal>>),
    Other,
}

#[derive(Clone)]
pub(super) enum OwnedElem {
    Ref(ObjRef),
    Number(f64),
    Name(Vec<u8>),
    Other,
}

/// Values under one key in a malformed tree, in tree order. A later duplicate overrides an
/// earlier one only when it resolves to a destination, so fallback lookups walk them backwards.
#[derive(Clone)]
pub(super) enum FallbackVals {
    One(OwnedVal),
    Many(Vec<OwnedVal>),
}

impl FallbackVals {
    fn push(&mut self, val: OwnedVal) {
        match self {
            FallbackVals::One(first) => {
                let first = first.clone();
                *self = FallbackVals::Many(vec![first, val]);
            }
            FallbackVals::Many(vals) => vals.push(val),
        }
    }
}

pub(super) type FallbackMap = HashMap<Vec<u8>, FallbackVals>;
pub(super) type DestMemo = HashMap<Vec<u8>, (Dest, u8)>;

fn owned_val(m: MaybeRef<Object<'_>>, depth: usize) -> OwnedVal {
    match m {
        MaybeRef::Ref(r) => OwnedVal::Ref(r),
        MaybeRef::NotRef(o) => owned_val_obj(o, depth),
    }
}

fn owned_val_obj(o: Object<'_>, depth: usize) -> OwnedVal {
    match o {
        Object::String(s) => OwnedVal::Str(s.to_vec()),
        Object::Name(n) => OwnedVal::Name(n.to_vec()),
        Object::Array(a) if depth < 6 => OwnedVal::Array(
            a.raw_iter()
                .take(6)
                .map(|m| match m {
                    MaybeRef::Ref(r) => OwnedElem::Ref(r),
                    MaybeRef::NotRef(Object::Number(n)) => OwnedElem::Number(n.as_f64()),
                    MaybeRef::NotRef(Object::Name(n)) => OwnedElem::Name(n.to_vec()),
                    _ => OwnedElem::Other,
                })
                .collect(),
        ),
        Object::Dict(d) if depth < 6 => OwnedVal::Dict(d.get_raw::<Object<'_>>(b"D").map(|m| Box::new(owned_val(m, depth + 1)))),
        _ => OwnedVal::Other,
    }
}

struct Leaf {
    entries: Vec<(Vec<u8>, OwnedVal)>,
    ordered: bool,
}

struct KidList {
    kids: Vec<Kid>,
    ordered: bool,
}

struct Kid {
    id: ObjRef,
    limits: Option<Limits>,
}

pub(super) struct CachedNode {
    names: Option<Leaf>,
    kids: Option<KidList>,
}

pub(super) struct DestRoot {
    node: CachedNode,
    id: Option<ObjectIdentifier>,
}

enum TreeLookup {
    Found(OwnedVal),
    Miss,
    Fallback,
}

#[derive(Clone)]
struct Resolved {
    dest: Option<Dest>,
    hops: u8,
    truncated: bool,
}

impl Resolved {
    fn none() -> Self {
        Self { dest: None, hops: 0, truncated: false }
    }

    fn truncated() -> Self {
        Self { dest: None, hops: 0, truncated: true }
    }

    fn found(dest: Dest, hops: u8) -> Self {
        Self { dest: Some(dest), hops, truncated: false }
    }

    fn named(self, name: String) -> Self {
        match self.dest {
            Some(dest) => Self { dest: Some(Dest { name: Some(name), ..dest }), hops: self.hops.saturating_add(1), truncated: self.truncated },
            None => Self { dest: None, hops: 0, truncated: self.truncated },
        }
    }
}

impl Inspector {
    pub(crate) fn named_dests(&self) -> &HashMap<Vec<u8>, Dest> {
        self.dests.get_or_init(|| {
            let mut out = HashMap::new();
            let Some(cat) = self.catalog() else { return out };
            // Collect `/Names /Dests` first so duplicate or out-of-order keys flip the tree to
            // the full fallback map before any alias entry resolves through the lazy cache.
            let mut tree_entries = Vec::new();
            if let Some(tree) = cat.get::<Dict<'_>>(b"Names").and_then(|n| n.get::<Dict<'_>>(b"Dests")) {
                let mut seen = HashSet::new();
                let mut unordered = false;
                self.name_tree(&tree, 0, &mut seen, &mut |k, v| {
                    if tree_entries.last().is_some_and(|(prev, _): &(Vec<u8>, Object<'_>)| prev.as_slice() >= k.as_slice()) {
                        unordered = true;
                    }
                    tree_entries.push((k, v));
                });
                if unordered {
                    self.mark_dest_anomaly();
                }
            }
            if let Some(d) = cat.get::<Dict<'_>>(b"Dests") {
                for (k, v) in d.entries() {
                    if let Some(o) = self.get(v)
                        && let Some(dest) = self.entry_dest(k.as_ref(), &o)
                    {
                        out.insert(k.to_vec(), dest);
                    }
                }
            }
            for (k, v) in tree_entries {
                if let Some(dest) = self.entry_dest(&k, &v) {
                    out.insert(k, dest);
                }
            }
            out
        })
    }

    fn entry_dest(&self, key: &[u8], o: &Object<'_>) -> Option<Dest> {
        let mut visiting = HashSet::new();
        visiting.insert(key.to_vec());
        self.dest_of_at(o, 0, 1, &mut visiting).dest
    }

    /// Walk a name tree, calling `f` with each key and its value.
    pub(crate) fn name_tree<'a>(&'a self, node: &Dict<'a>, depth: usize, seen: &mut HashSet<ObjectIdentifier>, f: &mut dyn FnMut(Vec<u8>, Object<'a>)) {
        if depth > 32 {
            return;
        }
        if let Some(id) = node.obj_id()
            && !seen.insert(id)
        {
            return;
        }
        if let Some(names) = node.get::<Array<'_>>(b"Names") {
            let mut it = names.raw_iter();
            while let (Some(k), Some(v)) = (it.next(), it.next()) {
                let key = match self.get(k) {
                    Some(Object::String(s)) => s.to_vec(),
                    Some(Object::Name(n)) => n.to_vec(),
                    _ => continue,
                };
                if let Some(v) = self.get(v) {
                    f(key, v);
                }
            }
        }
        if let Some(kids) = node.get::<Array<'_>>(b"Kids") {
            for kid in kids.iter::<Dict<'_>>() {
                self.name_tree(&kid, depth + 1, seen, f);
            }
        }
    }

    /// A destination: an explicit array, a name or string to look up, or a dict with `/D`.
    fn dest_of(&self, o: &Object<'_>, depth: usize) -> Option<Dest> {
        let mut visiting = HashSet::new();
        self.dest_of_at(o, depth, 0, &mut visiting).dest
    }

    fn dest_of_at(&self, o: &Object<'_>, depth: usize, named_depth: usize, visiting: &mut HashSet<Vec<u8>>) -> Resolved {
        if depth > 4 {
            return Resolved::truncated();
        }
        match o {
            Object::Array(a) => Resolved::found(self.explicit_dest(a), 0),
            Object::Dict(d) => match d.get::<Object<'_>>(b"D") {
                Some(inner) => self.dest_of_at(&inner, depth + 1, named_depth, visiting),
                None => Resolved::none(),
            },
            Object::Name(n) => {
                let name = String::from_utf8_lossy(n).into_owned();
                self.named_dest(n.as_ref(), named_depth, visiting).named(name)
            }
            Object::String(s) => {
                let name = crate::util::decode_text(s);
                self.named_dest(s.as_bytes(), named_depth, visiting).named(name)
            }
            _ => Resolved::none(),
        }
    }

    fn dest_of_owned(&self, v: &OwnedVal, depth: usize, named_depth: usize, visiting: &mut HashSet<Vec<u8>>) -> Resolved {
        if depth > 4 {
            return Resolved::truncated();
        }
        match v {
            OwnedVal::Ref(r) => match self.get(MaybeRef::Ref(*r)) {
                Some(o) => self.dest_of_at(&o, depth, named_depth, visiting),
                None => Resolved::none(),
            },
            OwnedVal::Name(n) => {
                let name = String::from_utf8_lossy(n).into_owned();
                self.named_dest(n, named_depth, visiting).named(name)
            }
            OwnedVal::Str(s) => {
                let name = crate::util::decode_text(s);
                self.named_dest(s, named_depth, visiting).named(name)
            }
            OwnedVal::Array(a) => Resolved::found(self.explicit_dest_owned(a), 0),
            OwnedVal::Dict(d) => match d.as_deref() {
                Some(inner) => self.dest_of_owned(inner, depth + 1, named_depth, visiting),
                None => Resolved::none(),
            },
            OwnedVal::Other => Resolved::none(),
        }
    }

    /// One named destination from `/Dests` and `/Names /Dests` without building the full map.
    /// The full map is only needed for `destinations`; an outline or a link resolves just its
    /// own names.
    fn named_dest(&self, key: &[u8], named_depth: usize, visiting: &mut HashSet<Vec<u8>>) -> Resolved {
        // Only top-level lookups may skip hop/cycle accounting; a concurrent `named_dests()`
        // finishing mid-chain must not let a deeper alias bypass `MAX_NAMED_DEPTH`.
        if named_depth == 0
            && let Some(map) = self.dests.get()
        {
            return match map.get(key) {
                Some(dest) => Resolved::found(dest.clone(), 0),
                None => Resolved::none(),
            };
        }
        if named_depth > MAX_NAMED_DEPTH {
            return Resolved::truncated();
        }
        if !visiting.insert(key.to_vec()) {
            return Resolved::truncated();
        }
        let out = self.named_dest_uncached(key, named_depth, visiting);
        visiting.remove(key);
        out
    }

    fn named_dest_uncached(&self, key: &[u8], named_depth: usize, visiting: &mut HashSet<Vec<u8>>) -> Resolved {
        let mut memo_full = false;
        if !self.dest_anomaly.load(Ordering::Acquire) {
            let hit = {
                let memo = self.dest_memo.read().unwrap();
                let hit = if self.dest_anomaly.load(Ordering::Acquire) { None } else { memo.get(key).cloned() };
                memo_full = memo.len() >= DEST_MEMO_MAX;
                hit
            };
            if !self.dest_anomaly.load(Ordering::Acquire)
                && let Some((dest, hops)) = hit
            {
                return if named_depth + usize::from(hops) <= MAX_NAMED_DEPTH {
                    Resolved { dest: Some(dest), hops, truncated: false }
                } else {
                    Resolved { dest: None, hops, truncated: true }
                };
            }
        }
        let value_depth = named_depth + 1;
        let mut out = self.named_tree_lookup(key, value_depth, visiting);
        if out.dest.is_none() {
            let legacy = self.legacy_dest_lookup(key, value_depth, visiting);
            out.truncated |= legacy.truncated;
            if let Some(dest) = legacy.dest {
                out.dest = Some(dest);
                out.hops = legacy.hops;
            }
        }
        if let Some(dest) = out.dest.clone()
            && !out.truncated
            && !self.dest_anomaly.load(Ordering::Acquire)
            && key.len() <= DEST_MEMO_MAX_KEY
            && !memo_full
        {
            let mut memo = self.dest_memo.write().unwrap();
            if !self.dest_anomaly.load(Ordering::Acquire) && memo.len() < DEST_MEMO_MAX {
                memo.insert(key.to_vec(), (dest, out.hops));
            }
        }
        out
    }

    fn legacy_dest_lookup(&self, key: &[u8], value_depth: usize, visiting: &mut HashSet<Vec<u8>>) -> Resolved {
        let Some(cat) = self.catalog() else { return Resolved::none() };
        let Some(d) = cat.get::<Dict<'_>>(b"Dests") else { return Resolved::none() };
        let Some(raw) = d.get_raw::<Object<'_>>(key) else { return Resolved::none() };
        let Some(o) = self.get(raw) else { return Resolved::none() };
        self.dest_of_at(&o, 0, value_depth, visiting)
    }

    fn named_tree_lookup(&self, key: &[u8], named_depth: usize, visiting: &mut HashSet<Vec<u8>>) -> Resolved {
        if !self.dest_anomaly.load(Ordering::Acquire) {
            let root = self.dest_root();
            if !self.dest_anomaly.load(Ordering::Acquire) {
                let Some(root) = root else { return Resolved::none() };
                let mut seen = HashSet::new();
                match self.lookup_cached(&root.node, root.id, key, 0, &mut seen) {
                    TreeLookup::Found(v) => {
                        let res = self.dest_of_owned(&v, 0, named_depth, visiting);
                        if !self.dest_anomaly.load(Ordering::Acquire) {
                            return res;
                        }
                    }
                    TreeLookup::Miss => {
                        if !self.dest_anomaly.load(Ordering::Acquire) {
                            return Resolved::none();
                        }
                    }
                    TreeLookup::Fallback => {
                        self.mark_dest_anomaly();
                    }
                }
            }
        }
        self.fallback_lookup(key, named_depth, visiting)
    }

    fn dest_fallback(&self) -> &FallbackMap {
        self.dest_fallback.get_or_init(|| {
            let mut out = FallbackMap::new();
            let Some(tree) = self.catalog().and_then(|c| c.get::<Dict<'_>>(b"Names")).and_then(|n| n.get::<Dict<'_>>(b"Dests")) else {
                return out;
            };
            let mut seen = HashSet::new();
            self.name_tree(&tree, 0, &mut seen, &mut |k, v| {
                let val = owned_val_obj(v, 0);
                match out.entry(k) {
                    std::collections::hash_map::Entry::Vacant(e) => {
                        e.insert(FallbackVals::One(val));
                    }
                    std::collections::hash_map::Entry::Occupied(mut e) => e.get_mut().push(val),
                }
            });
            out
        })
    }

    fn fallback_lookup(&self, key: &[u8], named_depth: usize, visiting: &mut HashSet<Vec<u8>>) -> Resolved {
        let map = self.dest_fallback();
        let Some(vals) = map.get(key) else { return Resolved::none() };
        match vals {
            FallbackVals::One(v) => self.dest_of_owned(v, 0, named_depth, visiting),
            FallbackVals::Many(vals) => {
                let mut truncated = false;
                for v in vals.iter().rev() {
                    let res = self.dest_of_owned(v, 0, named_depth, visiting);
                    truncated |= res.truncated;
                    if let Some(dest) = res.dest {
                        return Resolved { dest: Some(dest), hops: res.hops, truncated };
                    }
                }
                Resolved { dest: None, hops: 0, truncated }
            }
        }
    }

    fn dest_root(&self) -> Option<&DestRoot> {
        self.dest_tree
            .get_or_init(|| {
                let cat = self.catalog()?;
                let names = cat.get::<Dict<'_>>(b"Names")?;
                let (tree, id) = match names.get_raw::<Dict<'_>>(b"Dests")? {
                    MaybeRef::Ref(r) => (self.pdf.xref().get::<Dict<'_>>(r.into())?, Some(ObjectIdentifier::from(r))),
                    MaybeRef::NotRef(d) => {
                        let id = d.obj_id();
                        (d, id)
                    }
                };
                Some(DestRoot { node: self.parse_node(&tree), id })
            })
            .as_ref()
    }

    fn parse_limits(&self, dict: &Dict<'_>) -> Option<Limits> {
        let arr = dict.get::<Array<'_>>(b"Limits")?;
        let mut raw = arr.raw_iter();
        let first = raw.next()?;
        let second = raw.next()?;
        if raw.next().is_some() {
            return None;
        }
        let lo = match self.get(first)? {
            Object::String(s) => s.to_vec(),
            _ => return None,
        };
        let hi = match self.get(second)? {
            Object::String(s) => s.to_vec(),
            _ => return None,
        };
        if lo > hi {
            return None;
        }
        Some((lo, hi))
    }

    fn parse_node(&self, dict: &Dict<'_>) -> CachedNode {
        let mut limits_ok = true;
        let limits = if dict.contains_key(b"Limits") {
            match self.parse_limits(dict) {
                Some(limits) => Some(limits),
                None => {
                    limits_ok = false;
                    None
                }
            }
        } else {
            None
        };
        let names = dict.get::<Array<'_>>(b"Names").map(|arr| self.parse_leaf(&arr, limits.as_ref(), limits_ok));
        let kids = dict.get::<Array<'_>>(b"Kids").map(|arr| self.parse_kids(&arr, dict.obj_id(), limits.as_ref(), limits_ok));
        if !limits_ok || (names.is_some() && kids.is_some()) {
            self.mark_dest_anomaly();
        }
        CachedNode { names, kids }
    }

    fn parse_leaf(&self, arr: &Array<'_>, limits: Option<&Limits>, limits_ok: bool) -> Leaf {
        let mut entries = Vec::new();
        let mut it = arr.raw_iter();
        while let (Some(k), Some(v)) = (it.next(), it.next()) {
            let key = match self.get(k) {
                Some(Object::String(s)) => s.to_vec(),
                Some(Object::Name(n)) => n.to_vec(),
                _ => continue,
            };
            entries.push((key, owned_val(v, 0)));
        }
        let mut ordered = limits_ok && entries.windows(2).all(|w| w[0].0 < w[1].0);
        if ordered
            && let Some((lo, hi)) = limits
            && let (Some(first), Some(last)) = (entries.first(), entries.last())
            && (first.0.as_slice() < lo.as_slice() || last.0.as_slice() > hi.as_slice())
        {
            ordered = false;
        }
        if !ordered {
            self.mark_dest_anomaly();
        }
        Leaf { entries, ordered }
    }

    fn parse_kids(&self, arr: &Array<'_>, node_id: Option<ObjectIdentifier>, parent_limits: Option<&Limits>, parent_ok: bool) -> KidList {
        let mut kids = Vec::new();
        let mut ordered = parent_ok;
        for item in arr.raw_iter() {
            let (dict, id) = match item {
                MaybeRef::Ref(r) => {
                    if node_id.is_some_and(|id| id == ObjectIdentifier::from(r)) {
                        self.mark_dest_anomaly();
                        return KidList { kids, ordered: false };
                    }
                    match self.pdf.xref().get::<Dict<'_>>(r.into()) {
                        Some(d) => (d, r),
                        None => {
                            self.mark_dest_anomaly();
                            ordered = false;
                            break;
                        }
                    }
                }
                MaybeRef::NotRef(Object::Dict(_)) => {
                    self.mark_dest_anomaly();
                    return KidList { kids, ordered: false };
                }
                _ => {
                    self.mark_dest_anomaly();
                    ordered = false;
                    break;
                }
            };
            let limits = if dict.contains_key(b"Limits") {
                match self.parse_limits(&dict) {
                    Some(limits) => Some(limits),
                    None => {
                        self.mark_dest_anomaly();
                        ordered = false;
                        None
                    }
                }
            } else {
                None
            };
            if limits.is_none() {
                ordered = false;
            }
            kids.push(Kid { id, limits });
        }
        if ordered {
            for i in 0..kids.len() {
                let Some((lo, hi)) = &kids[i].limits else {
                    ordered = false;
                    break;
                };
                if lo > hi {
                    ordered = false;
                    break;
                }
                if let Some((_, prev_hi)) = i.checked_sub(1).and_then(|j| kids[j].limits.as_ref())
                    && prev_hi >= lo
                {
                    ordered = false;
                    break;
                }
            }
        }
        if ordered
            && let Some((parent_lo, parent_hi)) = parent_limits
            && !kids.is_empty()
        {
            match (kids.first().and_then(|k| k.limits.as_ref()), kids.last().and_then(|k| k.limits.as_ref())) {
                (Some((lo, _)), Some((_, hi))) if lo >= parent_lo && hi <= parent_hi => {}
                _ => ordered = false,
            }
        }
        if !ordered {
            self.mark_dest_anomaly();
        }
        KidList { kids, ordered }
    }

    fn mark_dest_anomaly(&self) {
        if !self.dest_anomaly.swap(true, Ordering::AcqRel) {
            *self.dest_nodes.write().unwrap() = HashMap::new();
            *self.dest_memo.write().unwrap() = HashMap::new();
        }
    }

    fn cached_node(&self, id: ObjRef) -> Option<Arc<CachedNode>> {
        {
            let nodes = self.dest_nodes.read().unwrap();
            if !self.dest_anomaly.load(Ordering::Acquire)
                && let Some(node) = nodes.get(&id)
            {
                return Some(node.clone());
            }
        }
        if self.dest_anomaly.load(Ordering::Acquire) {
            return None;
        }
        let dict = self.pdf.xref().get::<Dict<'_>>(id.into())?;
        let node = Arc::new(self.parse_node(&dict));
        let mut nodes = self.dest_nodes.write().unwrap();
        if self.dest_anomaly.load(Ordering::Acquire) {
            return Some(node);
        }
        Some(nodes.entry(id).or_insert(node).clone())
    }

    fn lookup_cached(&self, node: &CachedNode, id: Option<ObjectIdentifier>, key: &[u8], depth: usize, seen: &mut HashSet<ObjectIdentifier>) -> TreeLookup {
        if depth > 32 {
            return TreeLookup::Miss;
        }
        if let Some(id) = id
            && !seen.insert(id)
        {
            return TreeLookup::Fallback;
        }
        match (&node.names, &node.kids) {
            (Some(names), None) => {
                if !names.ordered {
                    return TreeLookup::Fallback;
                }
                match names.entries.binary_search_by(|(k, _)| k.as_slice().cmp(key)) {
                    Ok(i) => TreeLookup::Found(names.entries[i].1.clone()),
                    Err(_) => TreeLookup::Miss,
                }
            }
            (None, Some(kids)) => {
                if !kids.ordered {
                    return TreeLookup::Fallback;
                }
                let i = kids.kids.partition_point(|k| k.limits.as_ref().is_some_and(|l| l.1.as_slice() < key));
                let Some(kid) = kids.kids.get(i) else {
                    return TreeLookup::Miss;
                };
                let Some((lo, _)) = &kid.limits else {
                    return TreeLookup::Fallback;
                };
                if key < lo.as_slice() {
                    return TreeLookup::Miss;
                }
                let Some(child) = self.cached_node(kid.id) else {
                    return TreeLookup::Fallback;
                };
                self.lookup_cached(&child, Some(ObjectIdentifier::from(kid.id)), key, depth + 1, seen)
            }
            (None, None) => TreeLookup::Miss,
            (Some(_), Some(_)) => TreeLookup::Fallback,
        }
    }

    fn explicit_dest(&self, a: &Array<'_>) -> Dest {
        let mut it = a.raw_iter();
        let page = match it.next() {
            Some(MaybeRef::Ref(r)) => self.page_index(r.into()),
            Some(MaybeRef::NotRef(Object::Number(n))) => Some(n.as_f64().max(0.0) as usize).filter(|&i| i < self.page_count()),
            _ => None,
        };
        let fit = match it.next().and_then(|m| self.get(m)) {
            Some(Object::Name(n)) => String::from_utf8_lossy(&n).into_owned(),
            _ => "XYZ".into(),
        };
        let nums: Vec<Option<f64>> = it
            .take(4)
            .map(|m| match self.get(m) {
                Some(Object::Number(n)) => Some(n.as_f64()),
                _ => None,
            })
            .collect();
        self.build_dest(page, fit, nums)
    }

    fn explicit_dest_owned(&self, a: &[OwnedElem]) -> Dest {
        let mut it = a.iter();
        let page = match it.next() {
            Some(OwnedElem::Ref(r)) => self.page_index(ObjectIdentifier::from(*r)),
            Some(OwnedElem::Number(n)) => Some(n.max(0.0) as usize).filter(|&i| i < self.page_count()),
            _ => None,
        };
        let fit = match it.next() {
            Some(OwnedElem::Name(n)) => String::from_utf8_lossy(n).into_owned(),
            Some(OwnedElem::Ref(r)) => match self.get(MaybeRef::Ref(*r)) {
                Some(Object::Name(n)) => String::from_utf8_lossy(&n).into_owned(),
                _ => "XYZ".into(),
            },
            _ => "XYZ".into(),
        };
        let nums: Vec<Option<f64>> = it
            .map(|m| match m {
                OwnedElem::Number(n) => Some(*n),
                OwnedElem::Ref(r) => match self.get(MaybeRef::Ref(*r)) {
                    Some(Object::Number(n)) => Some(n.as_f64()),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        self.build_dest(page, fit, nums)
    }

    fn build_dest(&self, page: Option<usize>, fit: String, nums: Vec<Option<f64>>) -> Dest {
        let mut dest = Dest { page: page.map(|p| p + 1), fit: fit.clone(), ..Default::default() };
        if let Some(p) = page.and_then(|p| self.pdf.pages().get(p)) {
            let t = page_transform(p);
            let mb = p.crop_box();
            let n = |i: usize| nums.get(i).copied().flatten();
            if fit == "FitR" {
                let (left, top) = super::fitr_bounds(t, n(0), n(1), n(2), n(3));
                dest.x = left.map(r2).filter(|v| v.is_finite());
                dest.y = top.map(|y| r2(y.max(0.0))).filter(|v| v.is_finite());
            } else {
                let point = match fit.as_str() {
                    "XYZ" => Some((n(0), n(1))),
                    "FitH" | "FitBH" => Some((None, n(0))),
                    "FitV" | "FitBV" => Some((n(0), None)),
                    _ => None,
                };
                if let Some((x, y)) = point
                    && (x.is_some() || y.is_some())
                {
                    let q = apply(t, x.unwrap_or(mb.x0), y.unwrap_or(mb.y1));
                    dest.x = x.map(|_| r2(q.x as f64));
                    dest.y = y.map(|_| r2(q.y as f64));
                }
                if fit == "XYZ" {
                    dest.zoom = n(2).filter(|z| *z > 0.0).map(r2);
                }
            }
        }
        dest
    }

    /// What opening the document does (`/Catalog /OpenAction`), if anything.
    pub fn open_action(&self) -> Option<Action> {
        let o = self.catalog()?.get::<Object<'_>>(b"OpenAction")?;
        match o {
            // The action's own dictionary (an /S with its operands), not an annotation's.
            Object::Dict(d) if d.contains_key(b"S") => self.action_dict(&d),
            Object::Dict(d) => self.action_of(&d),
            other => Some(Action { kind: "goto".into(), dest: self.dest_of(&other, 0), ..Default::default() }),
        }
    }

    /// The action `/A` of `d` runs, decoded but never run. `/A` is polymorphic: an annotation's
    /// owner decides whether it is an action at all, which is what [`Self::action_of_annot`]
    /// settles first.
    pub(crate) fn action_of(&self, d: &Dict<'_>) -> Option<Action> {
        if let Some(o) = d.get::<Object<'_>>(b"Dest") {
            return Some(Action { kind: "goto".into(), dest: self.dest_of(&o, 0), ..Default::default() });
        }
        let a = d.get::<Dict<'_>>(b"A")?;
        self.action_dict(&a)
    }

    /// An annotation's action, by its subtype: a Movie's `/A` is a Movie Activation dictionary
    /// (Table 296) and a Sound's `/Sound` is the clip, so neither is ever read as an action.
    pub(crate) fn action_of_annot(&self, d: &Dict<'_>, subtype: &str) -> Option<Action> {
        match subtype {
            "Movie" => {
                let mv = d.get::<Dict<'_>>(b"Movie")?;
                let activation = mv.get::<Dict<'_>>(b"A").map(|a| movie_activation(&a)).unwrap_or_default();
                Some(Action {
                    kind: "movie".into(),
                    target: text(d, b"T"),
                    movie: Some(activation),
                    ..Default::default()
                })
            }
            "Sound" => {
                let sound = match d.get::<Object<'_>>(b"Sound")? {
                    Object::Stream(s) => s.dict().clone(),
                    Object::Dict(x) => x,
                    _ => return None,
                };
                Some(Action { kind: "sound".into(), sound: Some(sound_action_info(d, &sound)), ..Default::default() })
            }
            _ => self.action_of(d),
        }
    }

    /// An action dictionary's kind and fields (Tables 199-223).
    fn action_dict(&self, a: &Dict<'_>) -> Option<Action> {
        let s = name(a, b"S").unwrap_or_default();
        let file = || match a.get::<Object<'_>>(b"F") {
            Some(Object::String(s)) => Some(crate::util::decode_text(&s)),
            Some(Object::Dict(fs)) => text(&fs, b"UF").or_else(|| text(&fs, b"F")),
            _ => None,
        };
        Some(match s.as_str() {
            "GoTo" => Action { kind: "goto".into(), dest: a.get::<Object<'_>>(b"D").and_then(|o| self.dest_of(&o, 0)), ..Default::default() },
            "URI" => Action { kind: "uri".into(), uri: a.get::<hayro_interpret::hayro_syntax::object::String<'_>>(b"URI").map(|u| String::from_utf8_lossy(&u).trim().to_string()), ..Default::default() },
            "GoToR" => {
                // In another document, /D is a destination there: a page number or a name, never
                // this document's page.
                let dest = match a.get::<Object<'_>>(b"D") {
                    Some(Object::Array(arr)) => {
                        let mut it = arr.iter::<Object<'_>>();
                        let page = match it.next() {
                            Some(Object::Number(n)) => Some(n.as_f64().max(0.0) as usize + 1),
                            _ => None,
                        };
                        Some(Dest { page, fit: "XYZ".into(), ..Default::default() })
                    }
                    Some(Object::Name(n)) => Some(Dest { name: Some(String::from_utf8_lossy(&n).into_owned()), fit: "XYZ".into(), ..Default::default() }),
                    Some(Object::String(n)) => Some(Dest { name: Some(crate::util::decode_text(&n)), fit: "XYZ".into(), ..Default::default() }),
                    _ => None,
                };
                Action { kind: "goto_remote".into(), file: file(), dest, ..Default::default() }
            }
            "GoToE" => {
                // An embedded file: /D is a destination inside it, reported as a named one.
                let dest = match a.get::<Object<'_>>(b"D") {
                    Some(Object::Name(n)) => Some(Dest { name: Some(String::from_utf8_lossy(&n).into_owned()), fit: "XYZ".into(), ..Default::default() }),
                    Some(Object::String(n)) => Some(Dest { name: Some(crate::util::decode_text(&n)), fit: "XYZ".into(), ..Default::default() }),
                    _ => None,
                };
                Action { kind: "goto_remote".into(), file: file(), dest, ..Default::default() }
            }
            "Launch" => Action { kind: "launch".into(), file: file(), ..Default::default() },
            "Named" => Action { kind: "named".into(), name: name(a, b"N"), ..Default::default() },
            "JavaScript" => Action { kind: "javascript".into(), javascript: Some(true), ..Default::default() },
            "SubmitForm" => Action { kind: "submit_form".into(), uri: match a.get::<Object<'_>>(b"F") {
                Some(Object::Dict(fs)) => text(&fs, b"F"),
                Some(Object::String(s)) => Some(crate::util::decode_text(&s)),
                _ => None,
            }, ..Default::default() },
            "ResetForm" => Action { kind: "reset_form".into(), ..Default::default() },
            "Rendition" => {
                let clip = rendition_clip(a).map(|(clip, _)| clip);
                let play = a.get::<Dict<'_>>(b"P").map(|p| super::media::play_params(&p));
                Action {
                    kind: "rendition".into(),
                    op: a.get::<i64>(b"OP"),
                    target: super::media::ref_id(a, b"AN").map(id_str),
                    clip,
                    play,
                    javascript: a.contains_key(b"JS").then_some(true),
                    ..Default::default()
                }
            }
            "Movie" => {
                let (target, title) = movie_action_target(a);
                Action { kind: "movie".into(), target: target.or(title), name: name(a, b"Operation"), ..Default::default() }
            }
            "Sound" => {
                let sound = match a.get::<Object<'_>>(b"Sound") {
                    Some(Object::Stream(s)) => s.dict().clone(),
                    Some(Object::Dict(d)) => d,
                    _ => Dict::empty(),
                };
                Action { kind: "sound".into(), sound: Some(sound_action_info(a, &sound)), ..Default::default() }
            }
            "RichMediaExecute" => {
                let cmd = a.get::<Dict<'_>>(b"CMD");
                Action {
                    kind: "rich_media_execute".into(),
                    target: super::media::ref_id(a, b"TA").map(id_str),
                    instance: super::media::ref_id(a, b"TI").map(id_str),
                    command: cmd.as_ref().and_then(|c| text(c, b"C")).or_else(|| cmd.as_ref().and_then(|c| name(c, b"C"))),
                    arguments: cmd.as_ref().and_then(command_args),
                    ..Default::default()
                }
            }
            "Hide" => {
                let target = a.get::<Array<'_>>(b"H").and_then(|h| h.raw_iter().find_map(|m| m.as_obj_ref())).map(|r| id_str(ObjectIdentifier::from(r)));
                Action { kind: "hide".into(), target, ..Default::default() }
            }
            "SetOCGState" => {
                let (steps, preserve_rb) = self.ocg_state(a);
                Action {
                    kind: "set_ocg_state".into(),
                    ocg_state: (!steps.is_empty()).then_some(steps),
                    preserve_rb: Some(preserve_rb),
                    ..Default::default()
                }
            }
            "GoTo3DView" => {
                let annot = super::media::ref_id(a, b"TA").map(id_str);
                let view = match a.get::<Object<'_>>(b"V") {
                    Some(Object::Number(n)) => {
                        let v = n.as_f64();
                        (v.is_finite() && v >= 0.0 && v.fract() == 0.0).then_some(ViewName::Index(v as usize))
                    }
                    Some(Object::String(s)) => Some(ViewName::Name(crate::util::decode_text(&s))),
                    Some(Object::Name(n)) => match n.as_str() {
                        "F" => Some(ViewName::First),
                        "L" => Some(ViewName::Last),
                        "N" => Some(ViewName::Next),
                        "P" => Some(ViewName::Previous),
                        "D" => Some(ViewName::Default),
                        _ => None,
                    },
                    Some(Object::Dict(_)) => Some(ViewName::Inline),
                    _ => None,
                };
                Action { kind: "goto_3d_view".into(), target: annot.clone(), annot, view, ..Default::default() }
            }
            other => Action { kind: other.to_lowercase(), ..Default::default() },
        })
    }

    /// A `SetOCGState` action's steps and `/PreserveRB` (ISO 32000-1 12.6.4.12 Table 216):
    /// `/State` is operation names each followed by indirect group references.
    fn ocg_state(&self, a: &Dict<'_>) -> (Vec<OcgStateStep>, bool) {
        let mut steps: Vec<OcgStateStep> = Vec::new();
        if let Some(state) = a.get::<Array<'_>>(b"State") {
            for m in state.raw_iter() {
                match m {
                    MaybeRef::NotRef(Object::Name(n)) => {
                        if let Some(op) = match n.as_str() {
                            "ON" => Some("on"),
                            "OFF" => Some("off"),
                            "Toggle" => Some("toggle"),
                            _ => None,
                        } {
                            steps.push(OcgStateStep { op: op.into(), layers: Vec::new(), ids: Vec::new() });
                        }
                    }
                    MaybeRef::Ref(r) => self.push_ocg(r, &mut steps),
                    MaybeRef::NotRef(Object::Array(inner)) => {
                        for sub in inner.raw_iter() {
                            if let MaybeRef::Ref(r) = sub {
                                self.push_ocg(r, &mut steps);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        steps.retain(|s| !s.ids.is_empty());
        (steps, a.get::<bool>(b"PreserveRB").unwrap_or(true))
    }

    /// Add group `r` to the last step: its `/Name` (or id), and its id.
    fn push_ocg(&self, r: ObjRef, steps: &mut [OcgStateStep]) {
        let Some(step) = steps.last_mut() else { return };
        let id = id_str(ObjectIdentifier::from(r));
        let name = self
            .get(MaybeRef::Ref(r))
            .and_then(|o| match o {
                Object::Dict(g) => text(&g, b"Name"),
                _ => None,
            })
            .unwrap_or_else(|| id.clone());
        step.layers.push(name);
        step.ids.push(id);
    }

    /// The page's annotations, in the page's order. Popups are listed too (they are
    /// annotations), with their parent in `raw.Parent`.
    pub fn annotations(&self, page: usize) -> reader_core::Result<Vec<Annotation>> {
        let p = self.page(page)?;
        let t = page_transform(p);
        let mut out = Vec::new();
        let Some(annots) = p.raw().get::<Array<'_>>(b"Annots") else { return Ok(out) };
        // One metadata pass for the page's models, only when it lists a 3D annotation.
        let has_3d = annots.raw_iter().any(|m| matches!(self.get(m), Some(Object::Dict(a)) if name(&a, b"Subtype").as_deref() == Some("3D")));
        let models = if has_3d { self.models_3d(page, false).unwrap_or_default() } else { Vec::new() };
        for (index, m) in annots.raw_iter().enumerate() {
            let id = m.as_obj_ref().map(ObjectIdentifier::from);
            let Some(Object::Dict(d)) = self.get(m) else { continue };
            let subtype = name(&d, b"Subtype").unwrap_or_else(|| "Unknown".into());
            let flags = d.get::<i32>(b"F").unwrap_or(0);
            let color = d.get::<Array<'_>>(b"C").map(|a| a.iter::<f64>().map(r2).collect::<Vec<_>>()).filter(|c| !c.is_empty());
            let field = (subtype == "Widget").then(|| self.field_name(&d)).flatten();
            out.push(Annotation {
                page: page + 1,
                index,
                id: id.map(id_str),
                nm: text(&d, b"NM"),
                opacity: d.get::<f64>(b"CA").map(r2),
                rect: rect_of(&d, b"Rect").map(|r| rect4(user_rect(t, r))).unwrap_or_default(),
                contents: text(&d, b"Contents"),
                // A media annotation's /T is its title ("Intro"), not the author of a comment.
                author: text(&d, b"T").filter(|_| subtype != "Widget" && !reader_core::media::is_media_subtype(&subtype)),
                title: reader_core::media::is_media_subtype(&subtype).then(|| text(&d, b"T")).flatten(),
                subject: text(&d, b"Subj"),
                modified: date(&d, b"M"),
                created: date(&d, b"CreationDate"),
                open: d.get::<bool>(b"Open"),
                in_reply_to: match d.get_raw::<Object<'_>>(b"IRT") {
                    Some(MaybeRef::Ref(r)) => Some(id_str(ObjectIdentifier::from(r))),
                    _ => None,
                },
                flags: FLAGS.iter().enumerate().filter(|(i, _)| flags & (1 << i) != 0).map(|(_, n)| n.to_string()).collect(),
                color,
                quads: quads_of(t, &d).iter().map(|q| q.points.map(|p| [r2(p.x as f64), r2(p.y as f64)])).collect(),
                action: if matches!(subtype.as_str(), "Link" | "Widget" | "Screen" | "Movie" | "Sound" | "RichMedia" | "3D") { self.action_of_annot(&d, &subtype) } else { None },
                field,
                text: None,
                appearance: d.get::<Dict<'_>>(b"AP").is_some_and(|ap| ap.contains_key(b"N")),
                model: models.iter().find(|x| x.index == index).map(|x| x.model.clone()),
                raw: dict_json(&d, 0),
                subtype,
            });
        }
        Ok(out)
    }

    /// The page's link annotations with what they do, and the id `link edit` and `link delete`
    /// take.
    pub fn links(&self, page: usize) -> reader_core::Result<Vec<Link>> {
        let p = self.page(page)?;
        let t = page_transform(p);
        let mut out = Vec::new();
        let Some(annots) = p.raw().get::<Array<'_>>(b"Annots") else { return Ok(out) };
        for m in annots.raw_iter() {
            let id = m.as_obj_ref().map(ObjectIdentifier::from);
            let Some(Object::Dict(d)) = self.get(m) else { continue };
            if name(&d, b"Subtype").as_deref() != Some("Link") {
                continue;
            }
            let action = self.action_of(&d).unwrap_or(Action { kind: "none".into(), ..Default::default() });
            let highlight = name(&d, b"H").map(|h| match h.as_str() {
                "I" => "invert",
                "O" => "outline",
                "P" => "push",
                _ => "none",
            }.to_string());
            let border_width = d
                .get::<Dict<'_>>(b"BS")
                .and_then(|bs| bs.get::<f64>(b"W"))
                .or_else(|| d.get::<Array<'_>>(b"Border").and_then(|b| b.iter::<f64>().nth(2)))
                .map(r2);
            out.push(Link { page: page + 1, id: id.map(id_str), rect: rect_of(&d, b"Rect").map(|r| rect4(user_rect(t, r))).unwrap_or_default(), action, highlight, border_width, text: None });
        }
        Ok(out)
    }

    /// The outline (bookmarks), as a tree.
    pub fn outline(&self) -> Vec<OutlineEntry> {
        let Some(outlines) = self.catalog().and_then(|c| c.get::<Dict<'_>>(b"Outlines")) else { return vec![] };
        let Some(first) = outlines.get::<Dict<'_>>(b"First") else { return vec![] };
        let mut seen = HashSet::new();
        let mut budget = 100_000usize;
        self.outline_level(first, reference(&outlines, b"First"), 0, &mut seen, &mut budget)
    }

    /// Entries from `first` on (reached by reference `first_ref`). Only a reference can lead back
    /// to an entry, so only references are remembered: entries written inline have their
    /// container's object number, and remembering that cut an inline chain after its first entry.
    fn outline_level(&self, first: Dict<'_>, first_ref: Option<ObjectIdentifier>, depth: usize, seen: &mut HashSet<ObjectIdentifier>, budget: &mut usize) -> Vec<OutlineEntry> {
        let mut out = Vec::new();
        let mut cur = Some((first, first_ref));
        while let Some((d, via)) = cur {
            if *budget == 0 || depth > 64 {
                break;
            }
            *budget -= 1;
            if let Some(id) = via
                && !seen.insert(id)
            {
                break;
            }
            let action = self.action_of(&d);
            let page = action.as_ref().and_then(|a| a.dest.as_ref()).filter(|_| action.as_ref().is_some_and(|a| a.kind == "goto")).and_then(|d| d.page);
            let flags = d.get::<i32>(b"F").unwrap_or(0);
            let color = d.get::<Array<'_>>(b"C").map(|a| a.iter::<f64>().map(r2).collect::<Vec<_>>()).filter(|c| c.len() == 3 && c.iter().any(|v| *v != 0.0)).map(|c| [c[0], c[1], c[2]]);
            let children = self.outline_step(&d, b"First").map(|(f, r)| self.outline_level(f, r, depth + 1, seen, budget)).unwrap_or_default();
            out.push(OutlineEntry {
                title: text(&d, b"Title").unwrap_or_default(),
                page,
                action: action.filter(|a| a.kind != "goto" || a.dest.as_ref().is_some_and(|d| d.y.is_some() || d.name.is_some())),
                open: d.get::<i32>(b"Count").unwrap_or(0) > 0,
                italic: flags & 1 != 0,
                bold: flags & 2 != 0,
                color,
                children,
            });
            cur = self.outline_step(&d, b"Next");
        }
        out
    }

    /// Resolve an outline link (`/First` or `/Next`) with a fresh context so long sibling lists
    /// don't chain prior siblings into hayro-syntax's `parent_chain` (`seen` already stops cycles).
    fn outline_step<'a>(&'a self, dict: &Dict<'a>, key: &[u8]) -> Option<(Dict<'a>, Option<ObjectIdentifier>)> {
        match dict.get_raw::<Dict<'a>>(key)? {
            MaybeRef::Ref(r) => {
                let id = ObjectIdentifier::from(r);
                Some((self.pdf.xref().get::<Dict<'a>>(id)?, Some(id)))
            }
            MaybeRef::NotRef(d) => Some((d, None)),
        }
    }
}

/// The object `d`'s `key` refers to, when it's a reference (not written inline).
pub(crate) fn reference(d: &Dict<'_>, key: &[u8]) -> Option<ObjectIdentifier> {
    match d.get_raw::<Dict<'_>>(key) {
        Some(MaybeRef::Ref(r)) => Some(ObjectIdentifier::from(r)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Bytes;
    use std::sync::Arc;

    fn pdf(objs: &[String]) -> Vec<u8> {
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offs = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let x = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", objs.len() + 1).as_bytes());
        for o in offs {
            out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
        out
    }

    fn dest_doc(catalog_extra: &str, links: &[&str], extra: &[String]) -> Inspector {
        let annot_start = 4 + extra.len();
        let annot_refs: Vec<String> = (0..links.len()).map(|i| format!("{} 0 R", annot_start + i)).collect();
        let page = if annot_refs.is_empty() {
            "<< /Type /Page /Parent 2 0 R >>".to_string()
        } else {
            format!("<< /Type /Page /Parent 2 0 R /Annots [{}] >>", annot_refs.join(" "))
        };
        let mut objs = vec![
            format!("<< /Type /Catalog /Pages 2 0 R {catalog_extra} >>"),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >>".into(),
            page,
        ];
        objs.extend(extra.iter().cloned());
        for key in links {
            objs.push(format!("<< /Type /Annot /Subtype /Link /Rect [10 10 50 50] /Dest ({key}) >>"));
        }
        Inspector::open(Arc::new(Bytes::Owned(pdf(&objs))), None).unwrap()
    }

    fn resolve(ins: &Inspector, key: &[u8]) -> Resolved {
        let mut visiting = HashSet::new();
        ins.named_dest(key, 0, &mut visiting)
    }

    fn link_dest(ins: &Inspector, i: usize) -> Option<Dest> {
        ins.links(0).unwrap()[i].action.dest.clone()
    }

    #[test]
    fn ordered_tree_misses_stay_cached_and_dests_map_is_used() {
        let extra = vec![
            "<< /Kids [5 0 R 6 0 R] >>".into(),
            "<< /Limits [(a) (b)] /Names [(a) [3 0 R /FitH 100] (b) [3 0 R /XYZ 10 20 2]] >>".into(),
            "<< /Limits [(c) (d)] /Names [(c) [3 0 R /FitR 0 0 100 200] (d) [3 0 R /Fit]] >>".into(),
        ];
        let ins = dest_doc("/Names << /Dests 4 0 R >>", &["a", "c", "missing"], &extra);
        assert_eq!(link_dest(&ins, 0).unwrap().fit, "FitH");
        assert_eq!(link_dest(&ins, 1).unwrap().fit, "FitR");
        assert!(link_dest(&ins, 2).is_none());
        assert!(!ins.dest_anomaly.load(Ordering::Acquire));
        assert!(ins.dest_fallback.get().is_none());
        assert!(!ins.dest_nodes.read().unwrap().is_empty());
        {
            let memo = ins.dest_memo.read().unwrap();
            assert!(memo.contains_key(&b"a".to_vec()));
            assert!(memo.contains_key(&b"c".to_vec()));
            assert!(!memo.contains_key(&b"missing".to_vec()));
        }
        for _ in 0..64 {
            let r = resolve(&ins, b"missing");
            assert!(r.dest.is_none() && !r.truncated);
        }
        assert!(!ins.dest_anomaly.load(Ordering::Acquire));
        assert!(ins.dest_fallback.get().is_none());

        // Building the whole map once does not disturb the ordered cache, and later lookups
        // answer from `dests` without touching `dest_memo`.
        assert_eq!(ins.destinations().len(), 4);
        assert!(ins.dests.get().is_some());
        let memo_len = ins.dest_memo.read().unwrap().len();
        assert_eq!(resolve(&ins, b"a").dest.unwrap().fit, "FitH");
        assert!(resolve(&ins, b"missing").dest.is_none());
        assert_eq!(ins.dest_memo.read().unwrap().len(), memo_len);
        assert!(!ins.dest_anomaly.load(Ordering::Acquire));
    }

    #[test]
    fn malformed_tree_drops_nodes_and_materializes_fallback_once() {
        let extra = vec!["<< /Names [(b) [3 0 R /Fit] (a) [3 0 R /FitH 50]] >>".into()];
        let ins = dest_doc("/Names << /Dests 4 0 R >>", &["a"], &extra);
        assert_eq!(link_dest(&ins, 0).unwrap().fit, "FitH");
        assert!(ins.dest_anomaly.load(Ordering::Acquire));
        assert!(ins.dest_nodes.read().unwrap().is_empty());
        assert!(ins.dest_memo.read().unwrap().is_empty());
        let map = ins.dest_fallback.get().expect("fallback map");
        assert!(map.contains_key(b"a".as_slice()));
        assert!(map.contains_key(b"b".as_slice()));
        let before = ins.dest_fallback.get().unwrap() as *const FallbackMap;
        assert_eq!(resolve(&ins, b"b").dest.unwrap().fit, "Fit");
        assert!(resolve(&ins, b"none").dest.is_none());
        assert_eq!(ins.dest_fallback.get().unwrap() as *const FallbackMap, before);
        assert!(ins.dest_memo.read().unwrap().is_empty());
        assert!(ins.dest_nodes.read().unwrap().is_empty());
    }

    #[test]
    fn owned_array_is_capped_and_nested_elements_are_other() {
        let mut parts = vec!["0".to_string(), "/FitR".into(), "10".into(), "20".into(), "[1 [2 3]]".into(), "200".into()];
        for i in 6..520 {
            parts.push(match i % 3 {
                0 => format!("<< /D [{}] >>", i),
                1 => format!("[[{}]]", i),
                _ => i.to_string(),
            });
        }
        let huge = format!("[{}]", parts.join(" "));
        let extra = vec![format!("<< /Names [(z) [3 0 R /Fit] (huge) {huge}] >>")];
        let ins = dest_doc("/Names << /Dests 4 0 R >>", &["huge"], &extra);
        let dest = link_dest(&ins, 0).unwrap();
        assert_eq!((dest.page, dest.fit.as_str()), (Some(1), "FitR"));
        assert!(ins.dest_anomaly.load(Ordering::Acquire));
        let map = ins.dest_fallback.get().unwrap();
        match map.get(b"huge".as_slice()).unwrap() {
            FallbackVals::One(OwnedVal::Array(elems)) => {
                assert_eq!(elems.len(), 6);
                assert!(matches!(elems[0], OwnedElem::Number(n) if n == 0.0));
                assert!(matches!(&elems[1], OwnedElem::Name(n) if n.as_slice() == b"FitR"));
                assert!(matches!(elems[2], OwnedElem::Number(n) if n == 10.0));
                assert!(matches!(elems[4], OwnedElem::Other));
                assert!(matches!(elems[5], OwnedElem::Number(n) if n == 200.0));
            }
            _ => panic!("expected capped array fallback"),
        }
        // An ordered tree uses the same capped representation.
        let extra = vec![format!("<< /Names [(huge) {huge}] >>")];
        let ordered = dest_doc("/Names << /Dests 4 0 R >>", &["huge"], &extra);
        assert!(!ordered.dest_anomaly.load(Ordering::Acquire));
        let dest = link_dest(&ordered, 0).unwrap();
        assert_eq!((dest.page, dest.fit.as_str()), (Some(1), "FitR"));
    }

    #[test]
    fn alias_chain_and_cycle_do_not_cache_truncated_none() {
        let mut entries: Vec<(String, String)> = (0..18).map(|i| (format!("n{i}"), format!("/n{}", i + 1))).collect();
        entries.push(("n18".into(), "[3 0 R /Fit]".into()));
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        let list = entries.iter().map(|(k, v)| format!("({k}) {v}")).collect::<Vec<_>>().join(" ");
        let extra = vec![format!("<< /Names [{list}] >>")];
        let ins = dest_doc("/Names << /Dests 4 0 R >>", &["n0", "n2", "n18"], &extra);
        let head = resolve(&ins, b"n0");
        assert!(head.dest.is_none() && head.truncated);
        assert!(link_dest(&ins, 0).is_none());
        let mid = resolve(&ins, b"n2");
        assert_eq!(mid.dest.as_ref().unwrap().fit, "Fit");
        assert_eq!(mid.hops, 16);
        assert_eq!(resolve(&ins, b"n18").dest.unwrap().fit, "Fit");
        {
            let memo = ins.dest_memo.read().unwrap();
            assert!(!memo.contains_key(&b"n0".to_vec()));
            assert!(!memo.contains_key(&b"n1".to_vec()));
            assert!(memo.values().all(|(_, hops)| *hops <= 16));
            assert!(memo.contains_key(&b"n2".to_vec()));
        }
        assert!(resolve(&ins, b"n0").dest.is_none());

        let extra = vec!["<< /Names [(a) /b (b) /a (c) /c (d) [3 0 R /Fit]] >>".into()];
        let cycles = dest_doc("/Names << /Dests 4 0 R >>", &["b", "a", "c", "d"], &extra);
        let out = cycles.links(0).unwrap();
        assert!(out[0].action.dest.is_none());
        assert!(out[1].action.dest.is_none());
        assert!(out[2].action.dest.is_none());
        assert_eq!(out[3].action.dest.as_ref().unwrap().fit, "Fit");
        for key in [b"a".as_slice(), b"b", b"c"] {
            let r = resolve(&cycles, key);
            assert!(r.dest.is_none() && r.truncated, "{key:?}");
            assert!(!cycles.dest_memo.read().unwrap().contains_key(key));
        }
        assert!(cycles.dest_memo.read().unwrap().contains_key(&b"d".to_vec()));
        assert_eq!(cycles.destinations().len(), 1);
    }

    #[test]
    fn concurrent_lookups_share_ordered_and_fallback_caches() {
        let ordered_extra = vec![
            "<< /Kids [5 0 R 6 0 R] >>".into(),
            "<< /Limits [(a) (b)] /Names [(a) [3 0 R /FitH 100] (b) [3 0 R /XYZ 10 20 2]] >>".into(),
            "<< /Limits [(c) (d)] /Names [(c) [3 0 R /FitR 0 0 100 200] (d) [3 0 R /Fit]] >>".into(),
        ];
        let ordered = dest_doc("/Names << /Dests 4 0 R >>", &["a", "c", "missing"], &ordered_extra);
        let anomalous = dest_doc("/Names << /Dests 4 0 R >>", &["a", "b"], &["<< /Names [(b) [3 0 R /Fit] (a) [3 0 R /FitH 50]] >>".into()]);
        let expected_ordered = serde_json::to_value(ordered.links(0).unwrap().iter().map(|l| &l.action.dest).collect::<Vec<_>>()).unwrap();
        let expected_anomalous = serde_json::to_value(anomalous.links(0).unwrap().iter().map(|l| &l.action.dest).collect::<Vec<_>>()).unwrap();
        std::thread::scope(|scope| {
            for t in 0..8 {
                let ordered = &ordered;
                let anomalous = &anomalous;
                let expected_ordered = &expected_ordered;
                let expected_anomalous = &expected_anomalous;
                scope.spawn(move || {
                    for i in 0..32 {
                        let a = serde_json::to_value(ordered.links(0).unwrap().iter().map(|l| &l.action.dest).collect::<Vec<_>>()).unwrap();
                        assert_eq!(&a, expected_ordered);
                        let b = serde_json::to_value(anomalous.links(0).unwrap().iter().map(|l| &l.action.dest).collect::<Vec<_>>()).unwrap();
                        assert_eq!(&b, expected_anomalous);
                        if (t + i) % 8 == 0 {
                            assert!(!ordered.destinations().is_empty());
                            assert!(!anomalous.destinations().is_empty());
                        }
                    }
                });
            }
        });
        assert!(!ordered.dest_anomaly.load(Ordering::Acquire));
        assert!(ordered.dest_fallback.get().is_none());
        assert!(anomalous.dest_anomaly.load(Ordering::Acquire));
        assert!(anomalous.dest_nodes.read().unwrap().is_empty());
    }

    #[test]
    fn populated_dests_does_not_bypass_depth_limit_and_duplicate_alias_is_order_independent() {
        let mut names = String::new();
        for i in 0..18 {
            names.push_str(&format!("(n{i:02}) (n{:02}) ", i + 1));
        }
        names.push_str("(n18) [3 0 R /Fit]");
        let chain = dest_doc("/Names << /Dests 4 0 R >>", &[], &[format!("<< /Names [{names}] >>")]);
        let _ = chain.destinations();
        assert!(chain.dests.get().is_some());
        let mut visiting = HashSet::new();
        let deep = chain.named_dest(b"n10", 10, &mut visiting);
        assert!(deep.dest.is_none() && deep.truncated, "mid-chain lookup must still enforce MAX_NAMED_DEPTH");
        let top = chain.named_dest(b"n10", 0, &mut visiting);
        assert!(top.dest.is_some());

        let extra = vec![
            "<< /Kids [5 0 R 6 0 R] >>".to_string(),
            "<< /Limits [(a) (b)] /Names [(a) /b (b) [3 0 R /Fit]] >>".to_string(),
            "<< /Limits [(c) (d)] /Names [(b) [3 0 R /FitH 50] (c) /b] >>".to_string(),
        ];
        let eager_first = dest_doc("/Names << /Dests 4 0 R >>", &["c"], &extra);
        let lazy_first = dest_doc("/Names << /Dests 4 0 R >>", &["c"], &extra);
        let _ = lazy_first.links(0).unwrap();
        assert_eq!(
            serde_json::to_value(eager_first.destinations()).unwrap(),
            serde_json::to_value(lazy_first.destinations()).unwrap(),
        );
    }
}
