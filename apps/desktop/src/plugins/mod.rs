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
pub use store::{
    GRANTS_FILE, GRANTS_STATE_KEY, Grant, canonical_capabilities, encode_grants, has_grants, load_grants,
    load_grants_from_state, package_digest, parse_grants, save_grants, save_grants_to_state, set_grant,
};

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
    pub consent_revoked: bool,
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
            consent_revoked: false,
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

    pub fn has_worker(&self) -> bool {
        self.instance.is_some()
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
    startup_checked: bool,
    load_failed: bool,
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
            startup_checked: false,
            load_failed: false,
            dirty: false,
            cursor: 0,
            selection: None,
        }
    }
}

pub fn install(s: &mut App, package: Result<Package, Fault>) {
    if !s.headless && (s.plugins.load_failed || s.plugins.store.loading()) {
        s.plugins.error = Some(t::plugins_invalid().into());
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
        let id = package.manifest.id.clone();
        state.entries.push(Entry::new(package));
        state.dirty = true;
        state.error = None;
        if !s.headless && !reader_plugins::is_bundled(&id) {
            store::set_grant(s.dirs.as_ref(), &id, None);
        }
    } else {
        state.error = Some(t::plugins_invalid().into());
    }
}

pub fn enable(s: &mut App, i: usize) {
    if !activate(s, i) {
        return;
    }
    if !s.headless
        && let Some(entry) = s.plugins.entries.get(i)
    {
        let id = entry.package.manifest.id.as_str();
        if reader_plugins::is_bundled(id) {
            crate::config::set_plugin_enabled(id, true);
        } else {
            store::set_grant(s.dirs.as_ref(), id, Some(store::Grant::for_package(&entry.package)));
        }
    }
}

fn activate(s: &mut App, i: usize) -> bool {
    let doc = current(s);
    let rev = revision(s);
    let view = snapshot(s, false);
    let seen = Some((doc, rev, view.clone()));
    let Some(entry) = s.plugins.entries.get_mut(i) else {
        return false;
    };
    let sampled = needs_context(&entry.package.manifest) && view.is_some();
    entry.reset();
    entry.enabled = true;
    entry.fault = None;
    entry.consent_revoked = false;
    entry.document = doc;
    entry.seen = seen;
    reads::refresh(s, i);
    if !sampled {
        run(s, i, "open");
    }
    true
}

fn deactivate(s: &mut App, i: usize) {
    if let Some(entry) = s.plugins.entries.get_mut(i) {
        entry.reset();
        entry.enabled = false;
        entry.fault = None;
        entry.consent_revoked = false;
    }
}

pub fn disable(s: &mut App, i: usize) {
    let Some(id) = s.plugins.entries.get(i).map(|e| e.package.manifest.id.clone()) else {
        return;
    };
    deactivate(s, i);
    if s.headless {
        return;
    }
    if reader_plugins::is_bundled(&id) {
        crate::config::set_plugin_enabled(&id, false);
    } else {
        store::set_grant(s.dirs.as_ref(), &id, None);
    }
}

/// Reconcile bundled plugin switches after app::apply_config changed settings.
pub fn reread(s: &mut App) {
    if s.headless {
        return;
    }
    if !s.plugins.started {
        s.plugins.startup_checked = false;
        let stale: Vec<usize> = s
            .plugins
            .entries
            .iter()
            .enumerate()
            .filter_map(|(i, entry)| {
                let id = entry.package.manifest.id.as_str();
                (reader_plugins::is_bundled(id) && entry.enabled && !crate::config::plugin_enabled(id)).then_some(i)
            })
            .collect();
        for i in stale {
            deactivate(s, i);
        }
        return;
    }
    if s.plugins.store.loading() {
        return;
    }
    for i in 0..s.plugins.entries.len() {
        let (bundled, id, enabled) = {
            let entry = &s.plugins.entries[i];
            (
                reader_plugins::is_bundled(&entry.package.manifest.id),
                entry.package.manifest.id.clone(),
                entry.enabled,
            )
        };
        if !bundled {
            continue;
        }
        let want = crate::config::plugin_enabled(&id);
        if want && !enabled {
            activate(s, i);
        } else if !want && enabled {
            deactivate(s, i);
        }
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
        let id = entry.package.manifest.id.clone();
        delivery::retire(entry.target);
        s.plugins.entries.remove(i);
        s.plugins.dirty = true;
        if !s.headless {
            store::set_grant(s.dirs.as_ref(), &id, None);
        }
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
    pub fn started(&self) -> bool {
        self.started
    }

    pub fn store_busy(&mut self) -> bool {
        self.store.busy()
    }

    pub fn dirty(&self) -> bool {
        self.dirty
    }

    pub fn has_worker(&self, i: usize) -> bool {
        self.entries.get(i).is_some_and(Entry::has_worker)
    }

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
                if installed(&self.entries) >= MAX_INSTALLED {
                    break;
                }
                // Defense in depth: a third-party record can never add or replace a bundled id.
                if reader_plugins::is_bundled(&package.manifest.id) {
                    continue;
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

fn apply_persisted_enabled(s: &mut App, loaded_ok: bool) {
    let mut to_activate: Vec<usize> = s
        .plugins
        .entries
        .iter()
        .enumerate()
        .filter_map(|(i, entry)| {
            (!entry.enabled
                && reader_plugins::is_bundled(&entry.package.manifest.id)
                && crate::config::plugin_enabled(&entry.package.manifest.id))
            .then_some(i)
        })
        .collect();
    if loaded_ok {
        let mut grants = store::load_grants(s.dirs.as_ref());
        if !grants.is_empty() {
            let mut grants_changed = false;
            let snapshot: Vec<(String, store::Grant)> = grants.iter().map(|(id, grant)| (id.clone(), grant.clone())).collect();
            for (id, grant) in snapshot {
                let Some(i) = s
                    .plugins
                    .entries
                    .iter()
                    .position(|entry| entry.package.manifest.id == id && !reader_plugins::is_bundled(&id))
                else {
                    grants.remove(&id);
                    grants_changed = true;
                    continue;
                };
                if s.plugins.entries[i].enabled {
                    continue;
                }
                if grant.matches(&s.plugins.entries[i].package) {
                    to_activate.push(i);
                } else {
                    s.plugins.entries[i].consent_revoked = true;
                    grants.remove(&id);
                    grants_changed = true;
                    tracing::warn!(plugin = %id, "refusing to auto-enable modified plugin; fresh consent required");
                }
            }
            if grants_changed {
                store::save_grants(s.dirs.as_ref(), &grants);
            }
        }
    }
    for i in to_activate {
        activate(s, i);
    }
}

pub(crate) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let mut changed = import::poll(s);
    let doc = current(s);
    let rev = revision(s);
    let selected = selection_key(s);
    {
        let state = &mut s.plugins;
        if state
            .selection
            .as_ref()
            .is_some_and(|(key, _, _)| selected != Some(*key))
        {
            state.selection = None;
        }
        // Zero-overhead startup: without an enabled bundled plugin, a consent grant, an open
        // Settings page or dirty imports, never spawn the store or any worker.
        let mut start_for_enabled = false;
        if !s.headless && !state.startup_checked {
            state.startup_checked = true;
            start_for_enabled = crate::config::any_bundled_plugin_enabled() || store::has_grants(s.dirs.as_ref());
        }
        if !state.started && !s.headless && (start_for_enabled || s.settings.open || state.dirty) {
            state.started = true;
            state.store.start(s.dirs.clone());
        }
    }
    if let Some(load) = s.plugins.store.poll() {
        match load {
            Ok(saved) => {
                s.plugins.load_failed = false;
                s.plugins.restore(saved);
                apply_persisted_enabled(s, true);
            }
            Err(()) => {
                s.plugins.load_failed = true;
                s.plugins.error = Some(t::plugins_invalid().into());
                apply_persisted_enabled(s, false);
            }
        }
        changed = true;
    }
    changed |= s.plugins.save.poll();
    changed |= s.plugins.receive(doc);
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
    if state.started && !state.load_failed && state.dirty && !state.store.busy() && state.store.can_save() {
        let saved = state.store.save(
            state
                .entries
                .iter()
                // A bundled package is already in the executable. Never serialize
                // or copy its binary assets on every unrelated setting change.
                .filter(|e| !reader_plugins::is_bundled(&e.package.manifest.id) || !e.storage.is_empty())
                .map(|e| (e.package.clone(), e.storage.clone()))
                .collect(),
        );
        if saved {
            state.dirty = false;
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("reader-plugins-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn dirs(&self) -> rune::dirs::AppDirs {
            rune::dirs::AppDirs::rooted(self.0.clone(), crate::brand::BUNDLE_ID)
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const THIRD_ID: &str = "consent-probe";
    const THIRD_MANIFEST: &str = "api_version = 1\nid = \"consent-probe\"\nname = \"Consent probe\"\nversion = \"1.0.0\"\nentry = \"main.js\"\ncapabilities = [\"ui.surface\"]";
    const THIRD_MANIFEST_READ: &str = "api_version = 1\nid = \"consent-probe\"\nname = \"Consent probe\"\nversion = \"1.0.0\"\nentry = \"main.js\"\ncapabilities = [\"ui.surface\", \"document.read\"]";

    fn third_package() -> Package {
        Package::new(THIRD_MANIFEST, "return {};", None).unwrap()
    }

    fn fresh_runtime(dirs: rune::dirs::AppDirs) -> rune::Runtime<App> {
        let mut app = crate::app::init_headless();
        app.headless = false;
        app.dirs = Some(dirs);
        app.settings.open = false;
        rune::Runtime::new(app, crate::view, (800.0, 600.0), rune::Env::new(false, 1.0))
    }

    fn shutdown(rt: &mut rune::Runtime<App>) {
        rt.update(|s, _| {
            s.plugins.entries.clear();
        });
    }

    fn poll_frame(rt: &mut rune::Runtime<App>) -> bool {
        let mut changed = false;
        rt.update(|s, tx| {
            changed = crate::plugins::poll(s, tx);
        });
        changed
    }

    fn pump(rt: &mut rune::Runtime<App>) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            poll_frame(rt);
            let busy = rt.state.plugins.store_busy();
            let dirty = rt.state.plugins.dirty();
            if !busy && !dirty {
                return;
            }
            assert!(Instant::now() < deadline, "plugin store did not settle");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn index_of(rt: &rune::Runtime<App>, id: &str) -> Option<usize> {
        rt.state.plugins.entries.iter().position(|e| e.package.manifest.id == id)
    }

    fn install_and_enable(rt: &mut rune::Runtime<App>) -> usize {
        let package = third_package();
        rt.update(|s, _| crate::plugins::install(s, Ok(package)));
        let i = index_of(rt, THIRD_ID).expect("installed");
        rt.update(|s, _| crate::plugins::enable(s, i));
        pump(rt);
        i
    }

    fn plugins_json_path(dirs: &rune::dirs::AppDirs) -> PathBuf {
        dirs.data().join("plugins.json")
    }

    fn grants_path(dirs: &rune::dirs::AppDirs) -> PathBuf {
        dirs.state().join(GRANTS_FILE)
    }

    fn tamper_plugins_json(dirs: &rune::dirs::AppDirs, edit: impl FnOnce(&mut serde_json::Value)) {
        let path = plugins_json_path(dirs);
        let mut value: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let records = value.get_mut("plugins").and_then(|v| v.as_array_mut()).unwrap();
        let record = records
            .iter_mut()
            .find(|r| r["package"]["manifest"]["id"] == THIRD_ID)
            .expect("plugin record");
        edit(record);
        std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
    }

    #[test]
    fn zero_enabled_plugins_never_starts_store() {
        let root = TempRoot::new("zero");
        let dirs = root.dirs();
        crate::config::with_test("version = 1\n", || {
            let mut rt = fresh_runtime(dirs.clone());
            pump(&mut rt);
            assert!(!rt.state.plugins.started());
            assert!(rt.state.plugins.entries.iter().all(|e| !e.enabled));
            assert!((0..rt.state.plugins.entries.len()).all(|i| !rt.state.plugins.has_worker(i)));
            // The startup gate checks for grants once, not on every frame: planting one now
            // must not start the store later.
            std::fs::create_dir_all(dirs.state()).unwrap();
            std::fs::write(grants_path(&dirs), b"not even valid").unwrap();
            for _ in 0..3 {
                poll_frame(&mut rt);
            }
            assert!(!rt.state.plugins.started(), "startup check must run once");
            assert!(rt.state.plugins.entries.iter().all(|e| !e.enabled));
            shutdown(&mut rt);
        });
    }

    #[test]
    fn bundled_plugin_persistence_and_startup() {
        let root = TempRoot::new("bundled");
        let dirs = root.dirs();
        let exported = crate::config::with_test("# keep me\nversion = 1\n", || {
            let mut rt = fresh_runtime(dirs.clone());
            let i = index_of(&rt, "inspector").expect("bundled inspector");
            rt.update(|s, _| crate::plugins::enable(s, i));
            assert!(crate::config::plugin_enabled("inspector"));
            assert!(crate::config::any_bundled_plugin_enabled());
            assert!(crate::config::problems().is_empty(), "{:?}", crate::config::problems());
            let exported = crate::config::export();
            assert!(exported.contains("# keep me"), "comments must be preserved: {exported}");
            assert!(exported.contains("[plugins.enabled]"), "{exported}");
            shutdown(&mut rt);
            exported
        });
        crate::config::with_test(&exported, || {
            assert!(crate::config::plugin_enabled("inspector"));
            assert!(crate::config::problems().is_empty(), "{:?}", crate::config::problems());
        });
        crate::config::with_test(&exported, || {
            let mut rt = fresh_runtime(dirs.clone());
            assert!(!rt.state.settings.open);
            pump(&mut rt);
            assert!(rt.state.plugins.started(), "enabled bundled plugin starts the store without opening Settings");
            let i = index_of(&rt, "inspector").expect("bundled inspector");
            assert!(rt.state.plugins.entries[i].enabled);
            assert!(rt.state.plugins.has_worker(i));
            rt.update(|s, _| {
                let i = s.plugins.entries.iter().position(|e| e.package.manifest.id == "inspector").unwrap();
                crate::plugins::disable(s, i);
            });
            assert!(!crate::config::plugin_enabled("inspector"));
            assert!(!crate::config::any_bundled_plugin_enabled());
            assert!(crate::config::problems().is_empty(), "{:?}", crate::config::problems());
            assert!(crate::config::export().contains("# keep me"));
            shutdown(&mut rt);
        });
        crate::config::with_test(
            "version = 1\n[plugins.enabled]\nnot-a-bundled-plugin = true\ninspector = \"yes\"\n",
            || {
                let problems = crate::config::problems();
                assert_eq!(
                    problems,
                    vec![
                        reader_i18n::t::settings_file_unknown("plugins.enabled.not-a-bundled-plugin"),
                        reader_i18n::t::settings_file_not_switch("plugins.enabled.inspector"),
                    ]
                );
                assert!(!crate::config::any_bundled_plugin_enabled());
            },
        );
        crate::config::with_test(
            "version = 1\n[plugins.enabled]\ninspector = true\nnot-a-bundled-plugin = true\n",
            || {
                let problems = crate::config::problems();
                assert_eq!(
                    problems,
                    vec![reader_i18n::t::settings_file_unknown("plugins.enabled.not-a-bundled-plugin")]
                );
                assert!(crate::config::any_bundled_plugin_enabled());
            },
        );
    }

    #[test]
    fn third_party_consent_pinning_and_tamper() {
        let root = TempRoot::new("consent");
        let dirs = root.dirs();
        let backups = root.0.join("backups");
        std::fs::create_dir_all(&backups).unwrap();
        crate::config::with_test("version = 1\n", || {
            let mut rt = fresh_runtime(dirs.clone());
            let i = install_and_enable(&mut rt);
            assert!(rt.state.plugins.entries[i].enabled);
            assert!(has_grants(Some(&dirs)));
            assert!(grants_path(&dirs).is_file());
            assert!(plugins_json_path(&dirs).is_file());
            let saved_grant = std::fs::read(grants_path(&dirs)).unwrap();
            let saved_plugins = std::fs::read(plugins_json_path(&dirs)).unwrap();
            shutdown(&mut rt);
            drop(rt);

            // Unmodified restart restores and authorizes the exact same package.
            let mut rt = fresh_runtime(dirs.clone());
            pump(&mut rt);
            let i = index_of(&rt, THIRD_ID).expect("restored");
            assert!(rt.state.plugins.entries[i].enabled);
            assert!(!rt.state.plugins.entries[i].consent_revoked);
            assert!(rt.state.plugins.has_worker(i));
            std::fs::write(backups.join("grants.bak"), &saved_grant).unwrap();
            std::fs::write(backups.join("plugins.bak"), &saved_plugins).unwrap();
            shutdown(&mut rt);
            drop(rt);

            // One byte of script tampering refuses consent and drops the stale grant.
            tamper_plugins_json(&dirs, |record| {
                record["package"]["source"] = serde_json::Value::String("return { };".into());
            });
            let mut rt = fresh_runtime(dirs.clone());
            pump(&mut rt);
            let i = index_of(&rt, THIRD_ID).expect("restored tampered");
            assert!(!rt.state.plugins.entries[i].enabled);
            assert!(rt.state.plugins.entries[i].consent_revoked);
            assert!(!rt.state.plugins.has_worker(i));
            assert!(!has_grants(Some(&dirs)));
            assert!(!grants_path(&dirs).exists());

            // Fresh explicit consent for the tampered package is recorded.
            rt.update(|s, _| crate::plugins::enable(s, i));
            assert!(rt.state.plugins.entries[i].enabled);
            assert!(!rt.state.plugins.entries[i].consent_revoked);
            assert!(has_grants(Some(&dirs)));
            pump(&mut rt);
            shutdown(&mut rt);
            drop(rt);

            // Manifest name tampering also breaks pinning.
            tamper_plugins_json(&dirs, |record| {
                record["package"]["manifest"]["name"] = serde_json::Value::String("Consent qrobe".into());
            });
            let mut rt = fresh_runtime(dirs.clone());
            pump(&mut rt);
            let i = index_of(&rt, THIRD_ID).expect("restored with new name");
            assert!(!rt.state.plugins.entries[i].enabled);
            assert!(rt.state.plugins.entries[i].consent_revoked);
            assert!(!rt.state.plugins.has_worker(i));
            assert!(!has_grants(Some(&dirs)));

            rt.update(|s, _| crate::plugins::enable(s, i));
            assert!(rt.state.plugins.entries[i].enabled);
            assert!(!rt.state.plugins.entries[i].consent_revoked);
            assert!(has_grants(Some(&dirs)));
            pump(&mut rt);
            shutdown(&mut rt);
            drop(rt);

            // A newly added capability also refuses the old grant.
            tamper_plugins_json(&dirs, |record| {
                let capabilities = record["package"]["manifest"]["capabilities"].as_array_mut().unwrap();
                capabilities.push(serde_json::Value::String("document.read".into()));
            });
            let mut rt = fresh_runtime(dirs.clone());
            pump(&mut rt);
            let i = index_of(&rt, THIRD_ID).expect("restored with new capability");
            assert!(!rt.state.plugins.entries[i].enabled);
            assert!(rt.state.plugins.entries[i].consent_revoked);
            assert!(!rt.state.plugins.has_worker(i));
            assert!(!has_grants(Some(&dirs)));
            shutdown(&mut rt);
            drop(rt);

            #[cfg(unix)]
            {
                use std::os::unix::fs::symlink;
                let backup_grants = backups.join("grants.bak");
                let backup_plugins = backups.join("plugins.bak");
                let restore = || {
                    let _ = std::fs::remove_file(grants_path(&dirs));
                    let _ = std::fs::remove_file(plugins_json_path(&dirs));
                    std::fs::copy(&backup_grants, grants_path(&dirs)).unwrap();
                    std::fs::copy(&backup_plugins, plugins_json_path(&dirs)).unwrap();
                };
                restore();
                // Symlinked grants file is refused by has_grants and load_grants.
                std::fs::remove_file(grants_path(&dirs)).unwrap();
                symlink(&backup_grants, grants_path(&dirs)).unwrap();
                let mut rt = fresh_runtime(dirs.clone());
                rt.update(|s, _| s.settings.open = true);
                pump(&mut rt);
                assert!(rt.state.plugins.started());
                let i = index_of(&rt, THIRD_ID).expect("plugins.json restored");
                assert!(!rt.state.plugins.entries[i].enabled);
                assert!(!rt.state.plugins.has_worker(i));
                assert!(!has_grants(Some(&dirs)));
                shutdown(&mut rt);
                drop(rt);

                // Symlinked plugins.json fails the bounded no-follow load closed.
                restore();
                std::fs::remove_file(plugins_json_path(&dirs)).unwrap();
                symlink(&backup_plugins, plugins_json_path(&dirs)).unwrap();
                let mut rt = fresh_runtime(dirs.clone());
                pump(&mut rt);
                assert!(rt.state.plugins.started());
                assert_eq!(
                    rt.state.plugins.error.as_deref(),
                    Some(reader_i18n::t::plugins_invalid())
                );
                assert!(index_of(&rt, THIRD_ID).is_none());
                assert!(rt.state.plugins.entries.iter().all(|e| !e.enabled));
                assert!(has_grants(Some(&dirs)), "a failed load keeps grants for a repaired store");
                shutdown(&mut rt);
                drop(rt);
                let _ = std::fs::remove_file(plugins_json_path(&dirs));
            }

            // Disable and remove revoke the grant; removing the last grant deletes the file.
            let root2 = TempRoot::new("consent-remove");
            let dirs2 = root2.dirs();
            let mut rt = fresh_runtime(dirs2.clone());
            let i = install_and_enable(&mut rt);
            assert!(has_grants(Some(&dirs2)));
            assert!(grants_path(&dirs2).is_file());
            rt.update(|s, _| crate::plugins::disable(s, i));
            assert!(!has_grants(Some(&dirs2)));
            assert!(!grants_path(&dirs2).exists());
            rt.update(|s, _| crate::plugins::enable(s, i));
            assert!(has_grants(Some(&dirs2)));
            pump(&mut rt);
            rt.update(|s, _| crate::plugins::remove(s, i));
            assert!(!has_grants(Some(&dirs2)));
            assert!(index_of(&rt, THIRD_ID).is_none());
            pump(&mut rt);
            let saved: serde_json::Value =
                serde_json::from_slice(&std::fs::read(plugins_json_path(&dirs2)).unwrap()).unwrap();
            assert!(
                !saved["plugins"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|r| r["package"]["manifest"]["id"] == THIRD_ID)
            );
            shutdown(&mut rt);
        });
    }

    #[test]
    fn grants_state_roundtrip_and_validation() {
        let root = TempRoot::new("grants-state");
        let dirs = root.dirs();
        let package = third_package();
        let id = package.manifest.id.clone();
        let grant = Grant::for_package(&package);
        let mut grants = BTreeMap::new();
        grants.insert(id.clone(), grant.clone());

        let mut state = crate::store::state_at(Some(&dirs));
        save_grants_to_state(&mut state, &grants);
        assert_eq!(load_grants_from_state(&crate::store::state_at(Some(&dirs))), grants);

        let mut state = crate::store::state_at(Some(&dirs));
        save_grants_to_state(&mut state, &BTreeMap::new());
        assert!(load_grants_from_state(&crate::store::state_at(Some(&dirs))).is_empty());

        let mut upper = grant.clone();
        upper.sha256 = upper.sha256.to_ascii_uppercase();
        let grants_file = |version: u32, grant_id: &str, grant: &Grant, extra: bool| -> String {
            let mut root = serde_json::Map::new();
            root.insert("version".into(), version.into());
            if extra {
                root.insert("extra".into(), 1.into());
            }
            let mut inner = serde_json::Map::new();
            inner.insert(grant_id.to_owned(), serde_json::to_value(grant).unwrap());
            root.insert("grants".into(), serde_json::Value::Object(inner));
            serde_json::to_string(&serde_json::Value::Object(root)).unwrap()
        };
        let raw_cases = [
            "not json".to_owned(),
            grants_file(1, &id, &grant, true),
            grants_file(1, "inspector", &grant, false),
            grants_file(1, &id, &upper, false),
            grants_file(2, &id, &grant, false),
        ];
        for raw in &raw_cases {
            let mut st = crate::store::state_at(Some(&dirs));
            st.set(GRANTS_STATE_KEY, raw).unwrap();
            assert!(load_grants_from_state(&crate::store::state_at(Some(&dirs))).is_empty(), "must reject {raw}");
            assert!(parse_grants(raw.as_bytes()).is_none(), "must reject {raw}");
        }
        assert!(parse_grants(&vec![b' '; 64 * 1024 + 1]).is_none());
        assert_eq!(load_grants_from_state(&crate::store::state_at(Some(&dirs))).len(), 0);

        let bundled = reader_plugins::bundled()
            .into_iter()
            .find(|p| p.manifest.id == "inspector")
            .unwrap();
        assert!(!Grant::for_package(&bundled).matches(&bundled));
        assert!(grant.matches(&package));

        let tampered_source = Package::new(THIRD_MANIFEST, "return { };", None).unwrap();
        assert!(!grant.matches(&tampered_source));
        assert_ne!(package_digest(&package), package_digest(&tampered_source));

        let with_read = Package::new(THIRD_MANIFEST_READ, "return {};", None).unwrap();
        let new_grant = Grant::for_package(&with_read);
        assert!(!grant.matches(&with_read));
        assert!(new_grant.matches(&with_read));
        let sha_only = Grant {
            sha256: package_digest(&with_read),
            capabilities: grant.capabilities.clone(),
        };
        assert!(!sha_only.matches(&with_read), "new sha with stale capabilities must fail");
        let caps_only = Grant {
            sha256: grant.sha256.clone(),
            capabilities: new_grant.capabilities.clone(),
        };
        assert!(!caps_only.matches(&with_read), "new capabilities with stale sha must fail");
        let mut unsorted = grant.clone();
        unsorted.capabilities = vec!["ui.surface".into(), "document.read".into()];
        assert!(!unsorted.is_well_formed());
    }

    #[test]
    fn corrupt_files_are_never_overwritten_and_inline_config_applies() {
        let root = TempRoot::new("audit");
        let dirs = root.dirs();
        crate::config::with_test("version = 1\n", || {
            let mut rt = fresh_runtime(dirs.clone());
            let i = install_and_enable(&mut rt);
            assert!(rt.state.plugins.entries[i].enabled);
            let grants = std::fs::read(grants_path(&dirs)).unwrap();
            shutdown(&mut rt);
            drop(rt);

            std::fs::write(plugins_json_path(&dirs), b"not json").unwrap();
            let mut rt = fresh_runtime(dirs.clone());
            rt.update(|s, _| s.settings.open = true);
            pump(&mut rt);
            assert!(rt.state.plugins.load_failed);
            assert_eq!(
                rt.state.plugins.error.as_deref(),
                Some(reader_i18n::t::plugins_invalid())
            );
            rt.update(|s, _| s.plugins.dirty = true);
            poll_frame(&mut rt);
            assert_eq!(std::fs::read(plugins_json_path(&dirs)).unwrap(), b"not json");
            assert_eq!(std::fs::read(grants_path(&dirs)).unwrap(), grants);
            rt.update(|s, _| crate::plugins::install(s, Ok(third_package())));
            assert!(index_of(&rt, THIRD_ID).is_none());
            assert_eq!(
                rt.state.plugins.error.as_deref(),
                Some(reader_i18n::t::plugins_invalid())
            );
            shutdown(&mut rt);
            drop(rt);

            std::fs::write(grants_path(&dirs), b"corrupt grants").unwrap();
            assert!(load_grants(Some(&dirs)).is_empty());
            let package = third_package();
            set_grant(Some(&dirs), &package.manifest.id, Some(Grant::for_package(&package)));
            assert_eq!(std::fs::read(grants_path(&dirs)).unwrap(), b"corrupt grants");
        });

        crate::config::with_test(
            "version = 1\nplugins = { enabled = { inspector = true, bogus = true } }\n",
            || {
                assert_eq!(
                    crate::config::problems(),
                    vec![reader_i18n::t::settings_file_unknown("plugins.enabled.bogus")]
                );
                assert!(crate::config::plugin_enabled("inspector"));
                crate::config::set_plugin_enabled("inspector", false);
                assert!(!crate::config::plugin_enabled("inspector"));
                assert!(!crate::config::any_bundled_plugin_enabled());
            },
        );

        let root = TempRoot::new("reread");
        let dirs = root.dirs();
        crate::config::with_test("version = 1\n", || {
            let mut rt = fresh_runtime(dirs.clone());
            crate::config::set_plugin_enabled("inspector", true);
            rt.update(|s, _| crate::plugins::reread(s));
            pump(&mut rt);
            let i = index_of(&rt, "inspector").expect("inspector");
            assert!(rt.state.plugins.started());
            assert!(rt.state.plugins.entries[i].enabled);
            crate::config::set_plugin_enabled("inspector", false);
            rt.update(|s, _| crate::plugins::reread(s));
            assert!(!rt.state.plugins.entries[i].enabled);
            crate::config::set_plugin_enabled("inspector", true);
            rt.update(|s, _| crate::plugins::reread(s));
            assert!(rt.state.plugins.entries[i].enabled);
            shutdown(&mut rt);
        });
    }
}
