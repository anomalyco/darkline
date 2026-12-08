//! Reading a document's actions: the JavaScript it would run, and the action chains it would
//! follow, as data. Nothing here executes a script or opens a file.
//!
//! Every source is bounded: at most 1 MiB per script and 8 MiB of decoded scripts per document,
//! so a `/JS` stream that inflates to a gigabyte is refused instead of held. A `/Next` chain may
//! be a single action or an array, 16 links deep, each action dictionary once; a name tree is
//! walked with the limits in [`crate::pdf::names`].

use crate::pdf::doc::EditDoc;
use crate::pdf::names;
use crate::pdf::obj::{Dict, Obj, Ref};
use crate::util::{decode_js_bytes, decode_text_raw};
use reader_core::action::{ActionChain, ActionOwner, ActionTrigger, DocumentAction, HideTarget, NamedAction, OcgStateChange};
use reader_core::LinkTarget;
use reader_core::gotor::{FileSpec, RemoteDest};
use std::collections::{HashMap, HashSet};

/// A script's source cap: one `/JS` string or stream.
pub const MAX_SCRIPT_BYTES: usize = 1 << 20;
/// All scripts read from one document, decoded.
pub const MAX_DOC_BYTES: usize = 8 << 20;
/// The deepest `/Next` chain followed.
const MAX_CHAIN: usize = 16;
/// Fields (and name-tree entries) one pass reads.
const MAX_NODES: usize = 100_000;

/// One script a document carries, and where it is run from.
#[derive(Clone, Debug, PartialEq)]
pub struct Script {
    pub owner: ActionOwner,
    pub trigger: ActionTrigger,
    pub source: String,
}

/// What a document's catalog, pages and form carry: its `/Names /JavaScript` entries in tree
/// order, its `/OpenAction`, and every JavaScript action with its owner and trigger.
#[derive(Clone, Debug, Default)]
pub struct DocumentActions {
    /// `/Names /JavaScript` in tree order: the entry's name and its source.
    pub names: Vec<(String, String)>,
    pub open_action: Option<ActionChain>,
    pub scripts: Vec<Script>,
}

/// Read every action of `doc`, in the order a viewer would meet them: names, open action,
/// catalog, pages, form and outline. Never runs one.
pub fn document_actions(doc: &EditDoc) -> DocumentActions {
    let mut ctx = Ctx::new(doc);
    ctx.names();
    let catalog = doc.catalog();
    if let Some(cat) = &catalog {
        if let Some(open) = cat.get(b"OpenAction") {
            // A destination array (`[page /Fit]`) is an open action too, not a dictionary.
            let chain = ctx.chain(open, 0, &mut HashSet::new()).or_else(|| ctx.dest(open).map(|d| ActionChain { action: DocumentAction::GoTo(d), next: Vec::new() }));
            if let Some(chain) = chain {
                ctx.record(ActionOwner::Catalog, ActionTrigger::OpenAction, &chain);
                ctx.open_action = Some(chain);
            }
        }
        ctx.aa(cat, ActionOwner::Catalog);
        ctx.form(cat);
        ctx.outline(cat);
    }
    ctx.pages();
    DocumentActions { names: ctx.names, open_action: ctx.open_action, scripts: ctx.scripts }
}

/// The action chain of one action object (`/OpenAction`, an annotation's `/A` or `/AA` entry).
pub fn action_chain(doc: &EditDoc, action: &Obj) -> Option<ActionChain> {
    let mut ctx = Ctx::new(doc);
    ctx.chain(action, 0, &mut HashSet::new())
}

struct Ctx<'a> {
    doc: &'a EditDoc,
    /// Bytes of decoded scripts still allowed.
    budget: usize,
    page_of: HashMap<Ref, usize>,
    dests: Option<HashMap<Vec<u8>, Obj>>,
    /// Ids for direct (inline) annotations and fields: above every real object number, unique.
    synthetic: u32,
    names: Vec<(String, String)>,
    open_action: Option<ActionChain>,
    scripts: Vec<Script>,
}

impl<'a> Ctx<'a> {
    fn new(doc: &'a EditDoc) -> Self {
        let page_of = (0..doc.page_count()).filter_map(|i| doc.page(i).ok().map(|r| (r, i))).collect();
        Ctx { doc, budget: MAX_DOC_BYTES, page_of, dests: None, synthetic: 0, names: Vec::new(), open_action: None, scripts: Vec::new() }
    }

    fn id(&mut self, o: &Obj) -> u32 {
        match o {
            Obj::Ref(r) => r.num,
            _ => {
                let id = u32::MAX - self.synthetic;
                self.synthetic += 1;
                id
            }
        }
    }

    fn record(&mut self, owner: ActionOwner, trigger: ActionTrigger, chain: &ActionChain) {
        let mut stack = vec![chain];
        while let Some(c) = stack.pop() {
            if let DocumentAction::JavaScript { source } = &c.action
                && !source.is_empty()
            {
                self.scripts.push(Script { owner, trigger, source: source.clone() });
            }
            stack.extend(c.next.iter().rev());
        }
    }

    // ---- /Names /JavaScript ----

    fn names(&mut self) {
        let Some(cat) = self.doc.catalog() else { return };
        let Some(names) = cat.get(b"Names").map(|n| self.doc.resolve(n)).and_then(|n| n.as_dict().cloned()) else { return };
        let Some(tree) = names.get(b"JavaScript") else { return };
        for (key, value) in names::walk_edit(self.doc, tree) {
            let name = decode_text_raw(&key);
            let mut visited = HashSet::new();
            let Some(chain) = self.chain(&value, 0, &mut visited) else { continue };
            let source = match &chain.action {
                DocumentAction::JavaScript { source } => source.clone(),
                _ => String::new(),
            };
            if !source.is_empty() {
                self.names.push((name, source));
            }
            self.record(ActionOwner::NameTree, ActionTrigger::NamesInit, &chain);
        }
    }

    // ---- Pages, annotations and fields ----

    fn pages(&mut self) {
        for page in 0..self.doc.page_count() {
            let Ok(r) = self.doc.page(page) else { continue };
            let Some(pd) = self.doc.get_dict(r) else { continue };
            self.aa(&pd, ActionOwner::Page(page));
            let Some(annots) = pd.get(b"Annots").map(|a| self.doc.resolve(a)).and_then(|a| match a { Obj::Array(a) => Some(a), _ => None }) else { continue };
            for annot in annots {
                let Some(d) = self.doc.resolve(&annot).as_dict().cloned() else { continue };
                let id = self.id(&annot);
                if let Some(a) = d.get(b"A") {
                    let mut visited = HashSet::new();
                    if let Some(chain) = self.chain(a, 0, &mut visited) {
                        self.record(ActionOwner::Annotation(id), ActionTrigger::Action, &chain);
                    }
                }
                self.aa(&d, ActionOwner::Annotation(id));
            }
        }
    }

    fn form(&mut self, cat: &Dict) {
        let Some(form) = cat.get(b"AcroForm").map(|a| self.doc.resolve(a)).and_then(|a| a.as_dict().cloned()) else { return };
        // An AcroForm's own additional actions use the field triggers.
        self.aa(&form, ActionOwner::Catalog);
        let Some(fields) = form.get(b"Fields").map(|f| self.doc.resolve(f)).and_then(|f| match f { Obj::Array(a) => Some(a), _ => None }) else { return };
        let mut seen = HashSet::new();
        for field in fields {
            self.field(&field, 0, &mut seen);
        }
    }

    fn field(&mut self, node: &Obj, depth: usize, seen: &mut HashSet<Ref>) {
        if depth > 32 || seen.len() > MAX_NODES {
            return;
        }
        if let Obj::Ref(r) = node
            && !seen.insert(*r)
        {
            return;
        }
        let Some(d) = self.doc.resolve(node).as_dict().cloned() else { return };
        let id = self.id(node);
        self.aa(&d, ActionOwner::Field(id));
        let Some(kids) = d.get(b"Kids").map(|k| self.doc.resolve(k)).and_then(|k| match k { Obj::Array(a) => Some(a), _ => None }) else { return };
        for kid in kids {
            self.field(&kid, depth + 1, seen);
        }
    }

    fn outline(&mut self, cat: &Dict) {
        let Some(top) = cat.get(b"Outlines").map(|o| self.doc.resolve(o)).and_then(|o| o.as_dict().cloned()) else { return };
        let Some(first) = top.get(b"First").cloned() else { return };
        self.outline_items(&first, 0, &mut HashSet::new());
    }

    fn outline_items(&mut self, first: &Obj, depth: usize, seen: &mut HashSet<Ref>) {
        if depth > 64 {
            return;
        }
        let mut cur = Some(first.clone());
        while let Some(node) = cur {
            if let Obj::Ref(r) = node
                && !seen.insert(r)
            {
                break;
            }
            let Some(d) = self.doc.resolve(&node).as_dict().cloned() else { break };
            if let Some(a) = d.get(b"A") {
                let mut visited = HashSet::new();
                if let Some(chain) = self.chain(a, 0, &mut visited) {
                    self.record(ActionOwner::Outline, ActionTrigger::Action, &chain);
                }
            }
            if let Some(f) = d.get(b"First").cloned() {
                self.outline_items(&f, depth + 1, seen);
            }
            cur = d.get(b"Next").cloned();
        }
    }

    /// A `/AA` dictionary's actions, matched to the triggers `owner` has.
    fn aa(&mut self, d: &Dict, owner: ActionOwner) {
        let Some(aa) = d.get(b"AA").map(|a| self.doc.resolve(a)).and_then(|a| a.as_dict().cloned()) else { return };
        for (key, value) in aa.iter() {
            let Some(trigger) = trigger_for(key, owner) else { continue };
            let mut visited = HashSet::new();
            if let Some(chain) = self.chain(value, 0, &mut visited) {
                self.record(owner, trigger, &chain);
            }
        }
    }

    // ---- Actions ----

    fn chain(&mut self, o: &Obj, depth: usize, visited: &mut HashSet<Ref>) -> Option<ActionChain> {
        if depth > MAX_CHAIN {
            return None;
        }
        if let Obj::Ref(r) = o
            && !visited.insert(*r)
        {
            return None;
        }
        let d = self.doc.resolve(o).as_dict().cloned()?;
        let action = self.action(&d)?;
        let mut next = Vec::new();
        if let Some(n) = d.get(b"Next") {
            if let Obj::Array(a) = self.doc.resolve(n) {
                for item in a {
                    if let Some(c) = self.chain(&item, depth + 1, visited) {
                        next.push(c);
                    }
                }
            } else if let Some(c) = self.chain(n, depth + 1, visited) {
                next.push(c);
            }
        }
        Some(ActionChain { action, next })
    }

    fn action(&mut self, d: &Dict) -> Option<DocumentAction> {
        let subtype = d.name(b"S")?.to_vec();
        Some(match subtype.as_slice() {
            b"JavaScript" => DocumentAction::JavaScript { source: self.js(d).unwrap_or_default() },
            b"GoTo" => DocumentAction::GoTo(self.dest(d.get(b"D")?)?),
            b"URI" => DocumentAction::Uri { uri: self.string(d.get(b"URI")).unwrap_or_default(), is_map: self.boolean(d.get(b"IsMap")).unwrap_or(false) },
            b"Named" => DocumentAction::Named(named(d.name(b"N")?)),
            b"ResetForm" => {
                let flags = self.integer(d.get(b"Flags")).unwrap_or(0) as u32;
                DocumentAction::ResetForm { fields: self.strings(d.get(b"Fields")), exclude: flags & 1 != 0 }
            }
            b"Hide" => DocumentAction::Hide {
                targets: self.strings(d.get(b"T")).into_iter().map(HideTarget::Name).collect(),
                hide: self.boolean(d.get(b"H")).unwrap_or(true),
            },
            b"SubmitForm" => DocumentAction::SubmitForm {
                url: d.get(b"F").and_then(|f| self.file(f)).unwrap_or_default(),
                fields: self.strings(d.get(b"Fields")),
                flags: self.integer(d.get(b"Flags")).unwrap_or(0) as u32,
            },
            b"GoToR" => {
                // The destination belongs to the other document: its page is kept exactly as
                // written (never clamped to this document's count) and a name is never looked
                // up here, because this document's /Dests says nothing about that one.
                let spec = d.get(b"F").and_then(|f| self.file_spec(f));
                DocumentAction::GoToR {
                    file: spec.as_ref().map_or_else(String::new, |s| s.raw_display().to_string()),
                    spec,
                    dest: d.get(b"D").and_then(|x| self.remote_dest(x, 0)),
                    new_window: self.boolean(d.get(b"NewWindow")),
                }
            }
            b"GoToE" => DocumentAction::GoToE {
                target: d.get(b"T").and_then(|f| self.file(f)).unwrap_or_default(),
                dest: d.get(b"D").and_then(|x| self.dest(x)),
                new_window: self.boolean(d.get(b"NewWindow")),
            },
            b"SetOCGState" => DocumentAction::SetOCGState {
                state_changes: d.get(b"State").map(|s| self.ocg_state(s)).unwrap_or_default(),
                preserve_rb: self.boolean(d.get(b"PreserveRB")).unwrap_or(true),
            },
            b"Rendition" => DocumentAction::Rendition {
                op: self.integer(d.get(b"OP")).unwrap_or(0) as i32,
                rendition: self.string(d.get(b"R")),
                screen_annot: self.ref_num(d.get(b"AN")),
                js: self.js(d),
            },
            b"GoTo3DView" => DocumentAction::GoTo3DView { target_annot: self.ref_num(d.get(b"TA")).unwrap_or(0), view: self.string(d.get(b"V")).unwrap_or_default() },
            b"ImportData" => DocumentAction::ImportData { file: d.get(b"F").and_then(|f| self.file(f)).unwrap_or_default() },
            b"Launch" => DocumentAction::Launch { target: d.get(b"F").and_then(|f| self.file(f)).unwrap_or_default() },
            other => DocumentAction::Unknown { subtype: String::from_utf8_lossy(other).into_owned() },
        })
    }

    /// A JavaScript action's source: a string (bounded to its share of the document's budget) or
    /// a stream decoded with the same bound.
    fn js(&mut self, d: &Dict) -> Option<String> {
        let js = self.doc.resolve(d.get(b"JS")?);
        match js {
            Obj::Str(b) => Some(self.take(&b)),
            Obj::Stream(s) => {
                let max = MAX_SCRIPT_BYTES.min(self.budget);
                let data = self.doc.stream_decoded_bounded(&s, max)?;
                self.budget -= data.len().min(self.budget);
                Some(decode_js_bytes(&data))
            }
            Obj::Name(n) => Some(self.take(&n)),
            _ => None,
        }
    }

    fn take(&mut self, b: &[u8]) -> String {
        let n = b.len().min(MAX_SCRIPT_BYTES).min(self.budget);
        self.budget -= n;
        decode_js_bytes(&b[..n])
    }

    // ---- Destinations ----

    fn dest(&mut self, o: &Obj) -> Option<LinkTarget> {
        self.dest_at(o, 0)
    }

    fn dest_at(&mut self, o: &Obj, depth: usize) -> Option<LinkTarget> {
        if depth > 4 {
            return None;
        }
        match self.doc.resolve(o) {
            Obj::Array(a) => self.explicit_dest(&a),
            Obj::Dict(d) => d.get(b"D").and_then(|x| self.dest_at(x, depth + 1)),
            Obj::Name(n) | Obj::Str(n) => {
                let dest = self.dests().get(&n).cloned()?;
                self.dest_at(&dest, depth + 1)
            }
            _ => None,
        }
    }

    fn explicit_dest(&self, a: &[Obj]) -> Option<LinkTarget> {
        let first = a.first()?;
        let page = match first {
            Obj::Ref(r) => self.page_of.get(r).copied(),
            other => match self.doc.resolve(other) {
                Obj::Int(i) => usize::try_from(i).ok().filter(|&p| p < self.doc.page_count()),
                _ => None,
            },
        }?;
        let fit = a.get(1).and_then(|x| match self.doc.resolve(x) {
            Obj::Name(n) => Some(n),
            _ => None,
        });
        let nums: Vec<Option<f64>> = a.get(2..).unwrap_or_default().iter().map(|x| self.doc.resolve(x).as_f64()).collect();
        let top = match fit.as_deref() {
            Some(b"XYZ") => nums.get(1).copied().flatten().and_then(|y| self.top(page, None, y)),
            Some(b"FitH") | Some(b"FitBH") => nums.first().copied().flatten().and_then(|y| self.top(page, None, y)),
            Some(b"FitR") => nums.get(3).copied().flatten().and_then(|y| self.top(page, nums.first().copied().flatten(), y)),
            _ => None,
        };
        Some(LinkTarget::Page { page, top })
    }

    /// A destination's top in page space (y down): the destination is in the page's user space,
    /// so a rotated or cropped page needs its transform. Only a source page (not an edit's copy)
    /// has one here.
    fn top(&self, page: usize, x: Option<f64>, y: f64) -> Option<f32> {
        let r = self.doc.page(page).ok()?;
        if r.src != 0 {
            return None;
        }
        let source = self.doc.sources.first()?;
        let i = source.page_refs().iter().position(|p| *p == r)?;
        let p = source.pdf.pages().get(i)?;
        let t = crate::inspect::page_transform(p);
        Some(crate::inspect::apply(t, x.unwrap_or(0.0), y).y)
    }

    fn dests(&mut self) -> &HashMap<Vec<u8>, Obj> {
        if self.dests.is_none() {
            let mut found = HashMap::new();
            if let Some(cat) = self.doc.catalog() {
                if let Some(d) = cat.get(b"Dests")
                    && let Obj::Dict(d) = self.doc.resolve(d)
                {
                    for (k, v) in d.iter() {
                        found.insert(k.clone(), v.clone());
                    }
                }
                if let Some(names) = cat.get(b"Names").map(|n| self.doc.resolve(n)).and_then(|n| n.as_dict().cloned())
                    && let Some(tree) = names.get(b"Dests")
                {
                    found.extend(names::walk_edit(self.doc, tree));
                }
            }
            self.dests = Some(found);
        }
        self.dests.as_ref().expect("set above")
    }

    // ---- Small readers ----

    fn string(&self, o: Option<&Obj>) -> Option<String> {
        match self.doc.resolve(o?) {
            Obj::Str(s) => Some(decode_text_raw(&s)),
            Obj::Name(n) => Some(String::from_utf8_lossy(&n).into_owned()),
            _ => None,
        }
    }

    fn file(&self, o: &Obj) -> Option<String> {
        match self.doc.resolve(o) {
            Obj::Str(s) => Some(decode_text_raw(&s)),
            Obj::Dict(d) => d.get(b"UF").or_else(|| d.get(b"F")).and_then(|f| self.file(f)),
            _ => None,
        }
    }

    /// Every key of a file specification, so `gotor` applies the one precedence and every refusal.
    fn file_spec(&self, o: &Obj) -> Option<FileSpec> {
        match self.doc.resolve(o) {
            Obj::Str(s) => Some(FileSpec::from_plain(decode_text_raw(&s))),
            Obj::Dict(d) => {
                let text = |key: &[u8]| d.get(key).and_then(|v| self.string(Some(v)));
                Some(FileSpec { unicode: text(b"UF"), platform: text(b"F"), unix: text(b"Unix"), mac: text(b"Mac"), dos: text(b"DOS"), system: text(b"FS") })
            }
            _ => None,
        }
    }

    /// A `/D` of a `/GoToR`: the other document's page (0-based, not validated here) or its
    /// named destination, which stays a name because this document cannot resolve it.
    fn remote_dest(&self, o: &Obj, depth: usize) -> Option<RemoteDest> {
        if depth > 4 {
            return None;
        }
        match self.doc.resolve(o) {
            Obj::Array(a) => {
                let page = self.doc.resolve(a.first()?).as_f64().filter(|v| v.is_finite() && *v >= 0.0)?;
                let page = page.trunc() as usize;
                let fit = a.get(1).and_then(|x| match self.doc.resolve(x) {
                    Obj::Name(n) => Some(n),
                    _ => None,
                });
                let nums: Vec<Option<f64>> = a.get(2..).unwrap_or_default().iter().map(|x| self.doc.resolve(x).as_f64()).collect();
                // In the other document's user space: this one has no transform for its pages.
                let top = match fit.as_deref() {
                    Some(b"XYZ") => nums.get(1).copied().flatten(),
                    Some(b"FitH") | Some(b"FitBH") => nums.first().copied().flatten(),
                    Some(b"FitR") => nums.get(3).copied().flatten(),
                    _ => None,
                };
                Some(RemoteDest::Explicit { page, top: top.map(|t| t as f32) })
            }
            Obj::Dict(d) => d.get(b"D").and_then(|x| self.remote_dest(x, depth + 1)),
            Obj::Name(n) => Some(RemoteDest::Named(String::from_utf8_lossy(&n).into_owned())),
            Obj::Str(s) => Some(RemoteDest::Named(decode_text_raw(&s))),
            other => other.as_f64().filter(|v| v.is_finite() && *v >= 0.0).map(|v| RemoteDest::Explicit { page: v.trunc() as usize, top: None }),
        }
    }

    fn strings(&self, o: Option<&Obj>) -> Vec<String> {
        let Some(o) = o else { return Vec::new() };
        match self.doc.resolve(o) {
            Obj::Array(a) => a.iter().filter_map(|x| self.string(Some(x))).collect(),
            other => self.string(Some(&other)).into_iter().collect(),
        }
    }

    fn boolean(&self, o: Option<&Obj>) -> Option<bool> {
        match self.doc.resolve(o?) {
            Obj::Bool(b) => Some(b),
            _ => None,
        }
    }

    fn integer(&self, o: Option<&Obj>) -> Option<i64> {
        self.doc.resolve(o?).as_f64().map(|v| v as i64)
    }

    fn ref_num(&self, o: Option<&Obj>) -> Option<u64> {
        match o? {
            Obj::Ref(r) => Some(u64::from(r.num)),
            _ => None,
        }
    }

    /// ISO 32000-1 12.6.4.12: `/State` is a flat array `[/ON ocg1 ocg2 /OFF ocg3 /Toggle ocg4]`
    /// where each group is an OCG dictionary (with `/Name`) or a direct name.
    fn ocg_state(&self, o: &Obj) -> Vec<OcgStateChange> {
        let Obj::Array(a) = self.doc.resolve(o) else { return Vec::new() };
        enum Mode { On, Off, Toggle }
        let mut out = Vec::new();
        let mut mode: Option<Mode> = None;
        let mut group: Vec<String> = Vec::new();
        let flush = |out: &mut Vec<OcgStateChange>, mode: Option<Mode>, group: &mut Vec<String>| {
            if group.is_empty() {
                return;
            }
            let list = std::mem::take(group);
            match mode {
                Some(Mode::On) => out.push(OcgStateChange::On(list)),
                Some(Mode::Off) => out.push(OcgStateChange::Off(list)),
                Some(Mode::Toggle) => out.push(OcgStateChange::Toggle(list)),
                None => {}
            }
        };
        for item in &a {
            match self.doc.resolve(item) {
                Obj::Name(n) if n == b"ON" => {
                    flush(&mut out, mode.take(), &mut group);
                    mode = Some(Mode::On);
                }
                Obj::Name(n) if n == b"OFF" => {
                    flush(&mut out, mode.take(), &mut group);
                    mode = Some(Mode::Off);
                }
                Obj::Name(n) if n == b"Toggle" => {
                    flush(&mut out, mode.take(), &mut group);
                    mode = Some(Mode::Toggle);
                }
                Obj::Dict(d) => {
                    if let Some(name) = self.string(d.get(b"Name")) {
                        group.push(name);
                    }
                }
                Obj::Str(s) => group.push(decode_text_raw(&s)),
                Obj::Name(n) => group.push(String::from_utf8_lossy(&n).into_owned()),
                _ => {}
            }
        }
        flush(&mut out, mode, &mut group);
        out
    }
}

/// The trigger a `/AA` key names for `owner` (`/C` is a page's close and a field's calculate).
fn trigger_for(key: &[u8], owner: ActionOwner) -> Option<ActionTrigger> {
    match owner {
        ActionOwner::Catalog => match key {
            b"WC" => Some(ActionTrigger::DocWillClose),
            b"WS" => Some(ActionTrigger::DocWillSave),
            b"DS" => Some(ActionTrigger::DocDidSave),
            b"WP" => Some(ActionTrigger::DocWillPrint),
            b"DP" => Some(ActionTrigger::DocDidPrint),
            b"K" => Some(ActionTrigger::Keystroke),
            b"F" => Some(ActionTrigger::Format),
            b"V" => Some(ActionTrigger::Validate),
            b"C" => Some(ActionTrigger::Calculate),
            _ => None,
        },
        ActionOwner::Page(_) => match key {
            b"O" => Some(ActionTrigger::PageOpen),
            b"C" => Some(ActionTrigger::PageClose),
            _ => None,
        },
        ActionOwner::Annotation(_) => match key {
            b"E" => Some(ActionTrigger::MouseEnter),
            b"X" => Some(ActionTrigger::MouseExit),
            b"D" => Some(ActionTrigger::MouseDown),
            b"U" => Some(ActionTrigger::MouseUp),
            b"Fo" => Some(ActionTrigger::Focus),
            b"Bl" => Some(ActionTrigger::Blur),
            b"PO" => Some(ActionTrigger::PageOpenAnnot),
            b"PC" => Some(ActionTrigger::PageCloseAnnot),
            b"PV" => Some(ActionTrigger::PageVisible),
            b"PI" => Some(ActionTrigger::PageInvisible),
            _ => None,
        },
        ActionOwner::Field(_) => match key {
            b"K" => Some(ActionTrigger::Keystroke),
            b"F" => Some(ActionTrigger::Format),
            b"V" => Some(ActionTrigger::Validate),
            b"C" => Some(ActionTrigger::Calculate),
            _ => None,
        },
        ActionOwner::NameTree | ActionOwner::Outline => None,
    }
}

fn named(n: &[u8]) -> NamedAction {
    NamedAction::from_pdf_name(&String::from_utf8_lossy(n))
}