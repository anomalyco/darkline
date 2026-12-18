//! Only explicit user actions drive tools. The shell owns all input, consent, pixels and edit
//! gestures. A worker receives no handles (including file paths) and cannot schedule another run.

mod actions;
mod controls;
mod import;
pub(crate) mod settings;
mod store;

pub(crate) use actions::{Action, Hook, actions, has_panels, invoke, open_panel, panel};
pub use controls::controls;
pub use import::import;

use crate::app::App;
use reader_i18n::t;
use reader_ops::edit::sign::{Ink, Signature};
use reader_plugins::{
    Capability, Edit, Event, Fault, Frame, Instance, MAX_POINTS, MAX_STROKES, Package, Snapshot, Storage,
};
use rune::{Pixels, Tx};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const MAX_INSTALLED: usize = 8;

// A callback may outlive the tree it was built for. Neither the vector slot nor a package
// id distinguishes a removed and re-imported tool from the one whose permissions were shown.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Target(u64);

impl Target {
    fn fresh() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }

    fn new(entry: &Entry) -> Self {
        entry.target
    }

    fn index(self, s: &App) -> Option<usize> {
        s.plugins.entries.iter().position(|entry| entry.target == self)
    }
}

pub struct Entry {
    target: Target,
    ticket: Option<actions::Ticket>,
    serial: u64,
    reopen: bool,
    pub package: Package,
    pub enabled: bool,
    pub fault: Option<Fault>,
    pub frame: Option<Frame>,
    pub values: BTreeMap<String, f64>,
    pub pixels: Option<Pixels>,
    pub strokes: Vec<Vec<[f32; 2]>>,
    instance: Option<Instance>,
    storage: Storage,
    document: Option<DocumentKey>,
}

impl Entry {
    fn new(package: Package) -> Self {
        Self {
            package,
            target: Target::fresh(),
            serial: 0,
            ticket: None,
            reopen: false,
            enabled: false,
            fault: None,
            frame: None,
            values: BTreeMap::new(),
            pixels: None,
            strokes: Vec::new(),
            instance: None,
            storage: Storage::new(),
            document: None,
        }
    }

    pub fn busy(&self) -> bool {
        self.reopen || self.instance.as_ref().is_some_and(Instance::busy)
    }

    fn reset(&mut self) {
        self.target = Target::fresh();
        self.ticket = None;
        self.reopen = false;
        self.instance = None;
        self.frame = None;
        self.pixels = None;
        self.document = None;
        self.strokes.clear();
        self.values.clear();
    }

    fn quarantine(&mut self, fault: Fault) {
        self.reset();
        self.fault = Some(fault);
        self.enabled = false;
    }

    fn submit(&mut self, action: &str, doc: Option<DocumentKey>, snapshot: Option<Snapshot>) -> Result<(), Fault> {
        self.reopen = false;
        if self.instance.is_none() {
            let mut instance = Instance::start(self.package.clone(), &self.package.manifest.capabilities)?;
            if !self.storage.is_empty() {
                instance.restore(self.storage.clone())?;
            }
            self.instance = Some(instance);
        }
        self.document = doc;
        self.instance.as_mut().ok_or(Fault::Unavailable)?.submit(Event {
            action: action.into(),
            values: self.values.clone(),
            strokes: self.strokes.clone(),
            document: snapshot,
        })
    }
}

pub struct State {
    pub entries: Vec<Entry>,
    pub error: Option<String>,
    active: Option<Action>,
    save: actions::Save,
    import: import::Import,
    store: store::Store,
    started: bool,
    dirty: bool,
    cursor: usize,
    selection: Option<(u64, reader_core::Selection, String)>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            entries: reader_plugins::bundled().into_iter().map(Entry::new).collect(),
            error: None,
            active: None,
            save: Default::default(),
            import: Default::default(),
            store: Default::default(),
            started: false,
            dirty: false,
            cursor: 0,
            selection: None,
        }
    }
}

pub fn install(s: &mut App, package: Result<Package, Fault>) {
    let state = &mut s.plugins;
    if let Ok(package) = package
        && package.validate().is_ok()
        && state.entries.len() < MAX_INSTALLED
        && !state
            .entries
            .iter()
            .any(|e| e.package.manifest.id == package.manifest.id)
    {
        state.entries.push(Entry::new(package));
        state.dirty = true;
        state.error = None;
    } else {
        state.error = Some(t::plugins_invalid().into());
    }
}

pub fn enable(s: &mut App, i: usize) {
    let Some(entry) = s.plugins.entries.get_mut(i) else {
        return;
    };
    entry.reset();
    entry.enabled = true;
    entry.fault = None;
    run(s, i, "open");
}

pub fn disable(s: &mut App, i: usize) {
    if let Some(entry) = s.plugins.entries.get_mut(i) {
        entry.reset();
        entry.enabled = false;
        entry.fault = None;
    }
}

pub fn reload(s: &mut App, i: usize) {
    if s.plugins.entries.get(i).is_some_and(|e| e.enabled || e.fault.is_some()) {
        enable(s, i);
    }
}

pub fn remove(s: &mut App, i: usize) {
    if (2..s.plugins.entries.len()).contains(&i) {
        s.plugins.entries.remove(i);
        s.plugins.dirty = true;
    }
}

// An edit replaces the preview document, not the open document. Use the underlying
// document plus the tab so a reload revokes pending results but undo and redo do not.
type DocumentKey = (u64, u64);

fn current(s: &App) -> Option<DocumentKey> {
    let tab = s.tab()?;
    let doc = tab.doc.as_ref()?;
    Some((
        tab.id,
        tab.edit.editor.as_ref().map_or_else(|| doc.id(), |ed| ed.base.id()),
    ))
}

// Take a bounded excerpt from the page already in hand at pointer-up, never initiate extraction
// (a selection can include a whole book). Recheck both its document and range on delivery.
pub(crate) fn selection(s: &mut App, page: &reader_core::TextPage) {
    s.plugins.selection = s.tab().and_then(|t| {
        let sel = t.view.selection?;
        let (a, b) = sel.range();
        if a.page != page.page || b.page != page.page {
            return None;
        }
        let end = b.index.min(page.chars.len()).min(a.index.saturating_add(256));
        let text = page.chars.get(a.index..end)?.iter().map(|c| c.c).collect::<String>();
        Some((t.doc.as_ref()?.id(), sel, clean(&text, 1024)))
    });
}

fn clean(input: &str, size: usize) -> String {
    input[..input.floor_char_boundary(size)]
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(*c as u32, 0x61c | 0x180e | 0x200b..=0x200f | 0x2028..=0x202e | 0x2060..=0x206f | 0xfeff)
        })
        .collect()
}

fn snapshot(s: &App, selection_action: bool) -> Option<Snapshot> {
    let tab = s.tab()?;
    let doc = tab.doc.as_ref()?;
    let view = &tab.view;
    let page = if selection_action {
        view.selection?.range().0.page
    } else {
        view.current_page(view.viewport)
    };
    let size = view.layout.sizes.get(page)?;
    let selection = s
        .plugins
        .selection
        .as_ref()
        .filter(|(id, sel, _)| doc.id() == *id && view.selection == Some(*sel))
        .map(|(_, _, text)| text.clone())
        .unwrap_or_default();
    Some(Snapshot {
        pages: view.layout.len(),
        page: page + 1,
        width: size.w,
        height: size.h,
        selection,
        title: clean(tab.title.rsplit(['/', '\\']).next().unwrap_or_default(), 256),
    })
}

pub fn run(s: &mut App, i: usize, action: &str) {
    let Some(entry) = s.plugins.entries.get(i).filter(|e| e.enabled) else {
        return;
    };
    let doc = current(s);
    let snapshot = entry
        .package
        .manifest
        .has(Capability::DocumentRead)
        .then(|| {
            snapshot(
                s,
                entry
                    .package
                    .manifest
                    .contributes
                    .selection_actions
                    .iter()
                    .any(|id| id == action),
            )
        })
        .flatten();
    let entry = &mut s.plugins.entries[i];
    if entry.instance.is_some() && entry.document != doc {
        entry.reset();
    }
    entry.serial = entry.serial.wrapping_add(1);
    let ticket = actions::Ticket::for_event(s, i);
    let entry = &mut s.plugins.entries[i];
    entry.ticket = Some(ticket);
    if let Err(fault) = entry.submit(action, doc, snapshot) {
        entry.quarantine(fault);
    }
}

pub fn change(s: &mut App, i: usize, id: String, value: f64) {
    if let Some(entry) = s.plugins.entries.get_mut(i).filter(|e| e.enabled) {
        entry.values.insert(id.clone(), value);
        run(s, i, &id);
    }
}

pub fn draw(s: &mut App, i: usize, point: [f32; 2], down: bool) {
    let Some(entry) = s.plugins.entries.get_mut(i).filter(|e| e.enabled) else {
        return;
    };
    if entry.strokes.iter().map(Vec::len).sum::<usize>() >= MAX_POINTS {
        return;
    }
    if down {
        if entry.strokes.len() >= MAX_STROKES {
            return;
        }
        entry.strokes.push(Vec::new());
    }
    let Some(stroke) = entry.strokes.last_mut() else { return };
    if stroke
        .last()
        .is_some_and(|p| ((p[0] - point[0]) * 448.).hypot((p[1] - point[1]) * 160.) < 1.5)
    {
        return;
    }
    stroke.push(point.map(|v| v.clamp(0., 1.)));
    run(s, i, "draw");
}

pub fn clear(s: &mut App, i: usize) {
    if let Some(entry) = s.plugins.entries.get_mut(i) {
        entry.strokes.clear();
        entry.pixels = None;
        if let Some(frame) = &mut entry.frame {
            frame.texture = None;
        }
        run(s, i, "clear");
    }
}

/// The ambient page, rectangle and edit history belong to the existing signing gesture.
pub fn signature(s: &App, i: usize) -> Option<Signature> {
    let entry = s.plugins.entries.get(i)?;
    if !entry.enabled
        || entry.busy()
        || entry.strokes.is_empty()
        || entry.document != current(s)
        || !entry.package.manifest.has(Capability::DocumentEdit)
    {
        return None;
    }
    let frame = entry.frame.as_ref()?;
    if frame.edit != Some(Edit::Signature) {
        return None;
    }
    let image = frame.texture.as_ref()?;
    let [_, _, w, h] = image.ink_rect()?;
    Some(Signature {
        ink: Ink::Image { png: image.png.clone() },
        size: [w as f32 / 2., h as f32 / 2.],
        color: [0.; 3],
    })
}

impl State {
    fn restore(&mut self, saved: Vec<(Package, Storage)>) {
        for (package, storage) in saved {
            if package.validate().is_err() || reader_plugins::validate_storage(&storage).is_err() {
                continue;
            }
            // A reused id must never inherit another author's data or consent.
            let entry = if let Some(entry) = self
                .entries
                .iter_mut()
                .find(|e| e.package.manifest.id == package.manifest.id)
            {
                if entry.package != package || entry.enabled {
                    continue;
                }
                entry
            } else {
                if self.entries.len() >= MAX_INSTALLED {
                    break;
                }
                self.entries.push(Entry::new(package));
                self.entries.last_mut().unwrap()
            };
            if entry.package.manifest.has(Capability::StorageLocal) {
                entry.storage = storage;
            }
        }
    }

    fn receive(&mut self, doc: Option<DocumentKey>) -> bool {
        let mut changed = false;
        for entry in &mut self.entries {
            if entry.instance.is_some() && entry.document != doc {
                entry.reset();
                entry.reopen = entry.enabled;
                changed = true;
            }
        }
        // One frame transfer at most per poll, rotating the first slot even on a fault.
        for _ in 0..self.entries.len() {
            self.cursor = (self.cursor + 1) % self.entries.len();
            let entry = &mut self.entries[self.cursor];
            let Some(result) = entry.instance.as_mut().and_then(Instance::poll) else {
                continue;
            };
            match result {
                Err(fault) => entry.quarantine(fault),
                Ok(mut frame) => {
                    if let Some(data) = frame.storage.take()
                        && data != entry.storage
                    {
                        entry.storage = data;
                        self.dirty = true;
                    }
                    // Draw intermediate frames during a long gesture. They are not eligible for
                    // placement until the newest request has finished.
                    if entry.strokes.is_empty() {
                        frame.texture = None;
                    }
                    entry.pixels = frame
                        .texture
                        .as_mut()
                        .map(|t| Pixels::from_rgba(t.width, t.height, std::mem::take(&mut t.rgba)));
                    entry.frame = Some(frame);
                }
            }
            return true;
        }
        changed
    }
}

pub(crate) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let mut changed = import::poll(s);
    let doc = current(s);
    let preview = s.tab().and_then(|t| t.doc.as_ref()).map(reader_core::Document::id);
    let state = &mut s.plugins;
    if state.selection.as_ref().is_some_and(|(id, _, _)| Some(*id) != preview) {
        state.selection = None;
    }
    if !state.started && !s.headless && s.settings.open {
        state.started = true;
        state.store.start(s.dirs.clone());
    }
    if let Some(load) = state.store.poll() {
        match load {
            Ok(saved) => state.restore(saved),
            Err(()) => state.error = Some(t::plugins_invalid().into()),
        }
        changed = true;
    }
    changed |= state.save.poll();
    changed |= state.receive(doc);
    // Revoke all old endpoints together, but stagger cold starts (especially module Workers)
    // across polls. The new snapshot comes from the active tab, never the old job.
    if let Some(i) = state.entries.iter().position(|e| e.reopen) {
        run(s, i, "open");
        changed = true;
    }
    let state = &mut s.plugins;
    if state.started && state.dirty && !state.store.busy() {
        state.store.save(
            state
                .entries
                .iter()
                .map(|e| (e.package.clone(), e.storage.clone()))
                .collect(),
        );
        state.dirty = false;
    }
    if state.entries.iter().any(Entry::busy) {
        tx.wake_after(Duration::from_millis(8));
    } else if import::busy(&state.import) || state.store.busy() {
        tx.wake_after(Duration::from_millis(50));
    }
    changed
}
