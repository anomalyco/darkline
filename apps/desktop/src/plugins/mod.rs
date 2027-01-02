//! Only explicit user actions drive tools. The shell owns all input, consent, pixels and edit
//! gestures. A worker receives no handles (including file paths) and cannot schedule another run.

mod actions;
mod controls;
mod delivery;
mod import;
pub(crate) mod overlay;
mod reads;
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

fn installed(entries: &[Entry]) -> usize {
    entries
        .iter()
        .filter(|entry| !reader_plugins::is_bundled(&entry.package.manifest.id))
        .count()
}

// A callback may outlive the tree it was built for. Neither the vector slot nor a package
// id distinguishes a removed and re-imported tool from the one whose permissions were shown.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Target(u64);

impl Target {
    fn fresh() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }

    pub(crate) fn new(entry: &Entry) -> Self {
        entry.target
    }

    fn index(self, s: &App) -> Option<usize> {
        s.plugins.entries.iter().position(|entry| entry.target == self)
    }
}

pub struct Entry {
    // Resolve the read-only graph and pressure tables once per generation, not on
    // every layout, animation frame and keystroke.
    pub(crate) signature_graph: std::sync::OnceLock<Option<&'static reader_plugin_gpu::Graph>>,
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
    seen: Option<(Option<DocumentKey>, u64, Option<Snapshot>)>,
    pub(super) context: serde_json::Value,
}

impl Drop for Entry {
    fn drop(&mut self) {
        delivery::retire(self.target);
    }
}

impl Entry {
    fn new(package: Package) -> Self {
        Self {
            package,
            target: Target::fresh(),
            signature_graph: Default::default(),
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
            seen: None,
            context: serde_json::Value::Null,
        }
    }

    pub fn busy(&self) -> bool {
        self.reopen || self.instance.as_ref().is_some_and(Instance::busy)
    }

    fn reset(&mut self) {
        delivery::retire(self.target);
        self.target = Target::fresh();
        self.signature_graph.take();
        self.ticket = None;
        self.reopen = false;
        self.instance = None;
        self.frame = None;
        self.pixels = None;
        self.context = serde_json::Value::Null;
        self.document = None;
        self.strokes.clear();
        self.values.clear();
    }

    // Drop pending work and anything shown for the previous snapshot, without retiring the
    // plugin's identity or its stored data. In-flight frames must not survive a revision change.
    // Context is dropped only when its document, revision or page key changed; a same-key
    // snapshot update (title, selection) reuses the sampled context.
    fn stale(&mut self, clear_context: bool) {
        delivery::retire(self.target);
        self.ticket = None;
        self.serial = self.serial.wrapping_add(1);
        self.instance = None;
        self.frame = None;
        self.pixels = None;
        if clear_context {
            self.context = serde_json::Value::Null;
        }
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
            context: self.context.clone(),
            text: String::new(),
        })
    }
}

pub struct State {
    pub entries: Vec<Entry>,
    pub error: Option<String>,
    active: Option<Action>,
    save: actions::Save,
    import: import::Import,
    reads: reads::State,
    store: store::Store,
    started: bool,
    dirty: bool,
    cursor: usize,
    selection: Option<(SelectionKey, reader_core::Selection, String)>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            entries: reader_plugins::bundled().into_iter().map(Entry::new).collect(),
            error: None,
            active: None,
            save: Default::default(),
            import: Default::default(),
            reads: Default::default(),
            store: Default::default(),
            started: false,
            dirty: false,
            cursor: 0,
            selection: None,
        }
    }
}

pub fn install(s: &mut App, package: Result<Package, Fault>) {
    // App Store builds ship only the bundled plugins: no external packages are installed.
    if cfg!(feature = "mas") {
        return;
    }
    let state = &mut s.plugins;
    if let Ok(package) = package
        && package.validate().is_ok()
        && installed(&state.entries) < MAX_INSTALLED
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
    let doc = current(s);
    let rev = revision(s);
    let view = snapshot(s, false);
    let seen = Some((doc, rev, view.clone()));
    let Some(entry) = s.plugins.entries.get_mut(i) else {
        return;
    };
    let sampled = needs_context(&entry.package.manifest) && view.is_some();
    entry.reset();
    entry.enabled = true;
    entry.fault = None;
    entry.document = doc;
    entry.seen = seen;
    reads::refresh(s, i);
    if !sampled {
        run(s, i, "open");
    }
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
    let Some(entry) = s.plugins.entries.get(i) else {
        return;
    };
    if !reader_plugins::is_bundled(entry.package.manifest.id.as_str()) {
        delivery::retire(entry.target);
        s.plugins.entries.remove(i);
        s.plugins.dirty = true;
    }
}

/// Capabilities that receive a host-sampled event context. The legacy document snapshot
/// remains limited to document.read; scoped read grants get only their own context fields.
pub(super) fn needs_context(manifest: &reader_plugins::Manifest) -> bool {
    manifest.has(Capability::DocumentRead)
        || manifest.has(Capability::AnnotationsRead)
        || manifest.has(Capability::OutlineRead)
        || manifest.has(Capability::PageText)
        || manifest.has(Capability::LinksResolve)
        || manifest.has(Capability::PagePreview)
        || manifest.has(Capability::PdfQuery)
        || manifest.has(Capability::TableCompute)
}

// An edit replaces the preview document, not the open document. Use the underlying
// document plus the tab so a reload revokes pending results but undo and redo do not.
type DocumentKey = (u64, u64);

// A selection also belongs to one edit revision: it is revoked by every change, undo and save.
type SelectionKey = (u64, u64, u64);

fn current(s: &App) -> Option<DocumentKey> {
    let tab = s.tab()?;
    let doc = tab.doc.as_ref()?;
    Some((
        tab.id,
        tab.edit.editor.as_ref().map_or_else(|| doc.id(), |ed| ed.base.id()),
    ))
}

fn revision(s: &App) -> u64 {
    s.tab().map_or(0, |tab| tab.edit.rev())
}

fn selection_key(s: &App) -> Option<SelectionKey> {
    let (tab, doc) = current(s)?;
    Some((tab, doc, revision(s)))
}

pub(crate) fn lens(s: &App) -> Option<(&Package, u8)> {
    s.plugins.entries.iter().find_map(|entry| {
        if !entry.enabled || entry.fault.is_some() || !entry.package.manifest.has(Capability::PageShader) {
            return None;
        }
        let lens = entry.frame.as_ref()?.effects.lens?;
        (lens != 0).then_some((&entry.package, lens))
    })
}

// Take a bounded excerpt from the page already in hand at pointer-up, never initiate extraction
// (a selection can include a whole book). Recheck both its document and range on delivery.
pub(crate) fn selection(s: &mut App, page: &reader_core::TextPage) {
    let key = selection_key(s);
    s.plugins.selection = key.and_then(|key| {
        let tab = s.tab()?;
        let sel = tab.view.selection?;
        let (a, b) = sel.range();
        if a.page != page.page || b.page != page.page {
            return None;
        }
        let end = b.index.min(page.chars.len()).min(a.index.saturating_add(256));
        let regions = reader_ops::query::widget_regions(tab.doc.as_ref()?, page.page)?;
        if !regions.is_empty()
            && page
                .range_rects(a.index..end)
                .iter()
                .any(|r| regions.iter().any(|b| b.intersects(r)))
        {
            return None;
        }
        let text = page.chars.get(a.index..end)?.iter().map(|c| c.c).collect::<String>();
        Some((key, sel, clean(&text, 1024)))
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
    let key = (
        tab.id,
        tab.edit.editor.as_ref().map_or_else(|| doc.id(), |ed| ed.base.id()),
        tab.edit.rev(),
    );
    let selection = s
        .plugins
        .selection
        .as_ref()
        .filter(|(k, sel, _)| key == *k && view.selection == Some(*sel))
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
    if (entry.instance.is_some() || entry.document.is_some()) && entry.document != doc {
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
            if cfg!(feature = "mas") && !reader_plugins::is_bundled(package.manifest.id.as_str()) {
                continue;
            }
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
                if cfg!(feature = "mas") {
                    continue;
                }
                if installed(&self.entries) >= MAX_INSTALLED {
                    break;
                }
                self.entries.push(Entry::new(package));
                self.entries.last_mut().unwrap()
            };
            entry.storage = if entry.package.manifest.has(Capability::StorageLocal) {
                storage
            } else {
                Storage::new()
            };
        }
    }

    fn receive(&mut self, doc: Option<DocumentKey>) -> bool {
        let mut changed = false;
        for entry in &mut self.entries {
            if (entry.instance.is_some() || entry.enabled) && entry.document != doc {
                entry.reset();
                // Keep the new generation alive while its snapshot is in flight. Leaving
                // this unset would retire the just-started sampler again on every wake.
                entry.document = doc;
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
                        && entry.package.manifest.has(Capability::StorageLocal)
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
    // Plugins follow the focused window's active document and selection; a parked window's
    // poll must not revoke or resample the shared plugin context for its own tab.
    if !s.windows.is_focused() {
        return changed;
    }
    let doc = current(s);
    let rev = revision(s);
    let selected = selection_key(s);
    let state = &mut s.plugins;
    if state
        .selection
        .as_ref()
        .is_some_and(|(key, _, _)| selected != Some(*key))
    {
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
    // A new snapshot or revision revokes the old context and effects at once. Context readers
    // rebuild their sample asynchronously; other plugins keep working without a document.
    let sample = (doc, rev, snapshot(s, false));
    let mut refresh = Vec::new();
    for (i, entry) in s.plugins.entries.iter_mut().enumerate() {
        if !entry.enabled || entry.fault.is_some() || entry.seen.as_ref() == Some(&sample) {
            continue;
        }
        let context_changed = match &entry.seen {
            Some((old_doc, old_rev, old_snapshot)) => {
                *old_doc != doc
                    || *old_rev != rev
                    || old_snapshot.as_ref().map(|s| s.page) != sample.2.as_ref().map(|s| s.page)
            }
            None => true,
        };
        entry.seen = Some(sample.clone());
        let manifest = &entry.package.manifest;
        if needs_context(manifest) {
            entry.stale(context_changed);
        } else if context_changed
            && [
                Capability::PageOverlay,
                Capability::ExportImage,
                Capability::OcrRequest,
                Capability::VectorRecipe,
                Capability::MetadataPropose,
                Capability::DocumentEdit,
            ]
            .iter()
            .any(|&cap| manifest.has(cap))
        {
            entry.stale(true);
            entry.reopen = true;
        }
        refresh.push(i);
        changed = true;
    }
    for i in refresh {
        reads::refresh(s, i);
    }
    changed |= reads::poll(s);
    // Revoke all old endpoints together, but stagger cold starts (especially module Workers)
    // across polls. The new snapshot comes from the active tab, never the old job.
    let has_document = sample.2.is_some();
    let state = &mut s.plugins;
    if let Some(i) = state
        .entries
        .iter()
        .position(|e| e.reopen && !(needs_context(&e.package.manifest) && has_document))
    {
        run(s, i, "open");
        changed = true;
    }
    let state = &mut s.plugins;
    if state.started && state.dirty && !state.store.busy() {
        state.store.save(
            state
                .entries
                .iter()
                // A bundled package is already in the executable. Never serialize
                // or copy its binary assets on every unrelated setting change.
                .filter(|e| !reader_plugins::is_bundled(&e.package.manifest.id) || !e.storage.is_empty())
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

/// A late device fault must never disable a replacement package in the same slot.
pub(crate) fn gpu_fault(s: &mut App, target: Target) {
    if let Some(i) = target.index(s) {
        s.plugins.entries[i].quarantine(Fault::Shader);
        crate::boot::wake();
    }
}
