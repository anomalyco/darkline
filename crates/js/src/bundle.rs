//! The one module a document's scripts compile into.
//!
//! A PDF's scripts do not live in one place: `/Names/JavaScript` entries, an `/OpenAction`, a
//! field's `/AA`, a page's, an annotation's. Psychoscript's module top level is a lexical scope,
//! so compiling them together is what lets a document-level helper (`function total() {…}`) be
//! visible to the field script that calls it — and what makes each distinct handler compile once
//! even when four hundred fields share the same `AFNumber_Format(2,0,2,0,"$",true)` source.
//!
//! The module this builds has one entry function:
//!
//! ```text
//! function __bundle(event) {
//!   <every /Names/JavaScript source, in name-tree order>
//!   var __h = [];
//!   __h[0] = function (event) { <unique source 0> };
//!   …
//!   return __h;
//! }
//! __bundle
//! ```
//!
//! Calling `__bundle.call(doc, event)` at open runs the document scripts with `this` = the
//! document, exactly as the reference viewer does, and gives back the handler closures; they keep
//! the document scripts' declarations in their scope. Every later event is one direct call into
//! `__h[n]`, with no compilation and no trampoline.
//!
//! Fault isolation: a single malformed legacy script must not take the document's working scripts
//! with it. If the combined module does not compile, each unique source is probed on its own; the
//! ones that fail are dropped (and reported) and the module is rebuilt. Only sources the engine
//! rejects are lost.

use std::collections::HashMap;

use psychoscript::Runtime;
use reader_core::action::{ActionOwner, ActionTrigger};
use reader_ops::action::DocumentActions;

use crate::compat;

/// Which object a handler belongs to. The ids are object numbers (or the reader's synthetic ids
/// for direct objects); `Page` is 0-based.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Owner {
    Catalog,
    NameTree,
    Page(u32),
    Annotation(u32),
    Field(u32),
    Outline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Trigger {
    NamesInit,
    OpenAction,
    Action,
    DocWillClose,
    DocWillSave,
    DocDidSave,
    DocWillPrint,
    DocDidPrint,
    PageOpen,
    PageClose,
    MouseEnter,
    MouseExit,
    MouseDown,
    MouseUp,
    Focus,
    Blur,
    PageOpenAnnot,
    PageCloseAnnot,
    PageVisible,
    PageInvisible,
    Keystroke,
    Format,
    Validate,
    Calculate,
}

impl Trigger {
    pub fn key(self) -> u8 {
        match self {
            Trigger::NamesInit => 0,
            Trigger::OpenAction => 1,
            Trigger::Action => 2,
            Trigger::DocWillClose => 3,
            Trigger::DocWillSave => 4,
            Trigger::DocDidSave => 5,
            Trigger::DocWillPrint => 6,
            Trigger::DocDidPrint => 7,
            Trigger::PageOpen => 8,
            Trigger::PageClose => 9,
            Trigger::MouseEnter => 10,
            Trigger::MouseExit => 11,
            Trigger::MouseDown => 12,
            Trigger::MouseUp => 13,
            Trigger::Focus => 14,
            Trigger::Blur => 15,
            Trigger::PageOpenAnnot => 16,
            Trigger::PageCloseAnnot => 17,
            Trigger::PageVisible => 18,
            Trigger::PageInvisible => 19,
            Trigger::Keystroke => 20,
            Trigger::Format => 21,
            Trigger::Validate => 22,
            Trigger::Calculate => 23,
        }
    }
}

impl Owner {
    pub fn key(self) -> (u8, u32) {
        match self {
            Owner::Catalog => (0, 0),
            Owner::NameTree => (1, 0),
            Owner::Page(p) => (2, p),
            Owner::Annotation(id) => (3, id),
            Owner::Field(id) => (4, id),
            Owner::Outline => (5, 0),
        }
    }
}

impl From<ActionOwner> for Owner {
    fn from(value: ActionOwner) -> Self {
        match value {
            ActionOwner::Catalog => Owner::Catalog,
            ActionOwner::NameTree => Owner::NameTree,
            ActionOwner::Page(page) => Owner::Page(page as u32),
            ActionOwner::Annotation(id) => Owner::Annotation(id),
            ActionOwner::Field(id) => Owner::Field(id),
            ActionOwner::Outline => Owner::Outline,
        }
    }
}

impl From<ActionTrigger> for Trigger {
    fn from(value: ActionTrigger) -> Self {
        match value {
            ActionTrigger::NamesInit => Trigger::NamesInit,
            ActionTrigger::OpenAction => Trigger::OpenAction,
            ActionTrigger::Action => Trigger::Action,
            ActionTrigger::DocWillClose => Trigger::DocWillClose,
            ActionTrigger::DocWillSave => Trigger::DocWillSave,
            ActionTrigger::DocDidSave => Trigger::DocDidSave,
            ActionTrigger::DocWillPrint => Trigger::DocWillPrint,
            ActionTrigger::DocDidPrint => Trigger::DocDidPrint,
            ActionTrigger::PageOpen => Trigger::PageOpen,
            ActionTrigger::PageClose => Trigger::PageClose,
            ActionTrigger::MouseEnter => Trigger::MouseEnter,
            ActionTrigger::MouseExit => Trigger::MouseExit,
            ActionTrigger::MouseDown => Trigger::MouseDown,
            ActionTrigger::MouseUp => Trigger::MouseUp,
            ActionTrigger::Focus => Trigger::Focus,
            ActionTrigger::Blur => Trigger::Blur,
            ActionTrigger::PageOpenAnnot => Trigger::PageOpenAnnot,
            ActionTrigger::PageCloseAnnot => Trigger::PageCloseAnnot,
            ActionTrigger::PageVisible => Trigger::PageVisible,
            ActionTrigger::PageInvisible => Trigger::PageInvisible,
            ActionTrigger::Keystroke => Trigger::Keystroke,
            ActionTrigger::Format => Trigger::Format,
            ActionTrigger::Validate => Trigger::Validate,
            ActionTrigger::Calculate => Trigger::Calculate,
        }
    }
}

/// The compiled document: its module source, where each handler index came from, and what had to
/// be dropped.
#[derive(Clone, Debug)]
pub struct Bundle {
    pub source: String,
    /// `(owner, trigger)` to handler index.
    pub by_key: HashMap<(u8, u32, u8), usize>,
    /// Sources dropped because the engine rejected them, with why.
    pub removed: Vec<String>,
}

/// One script to place in the module.
#[derive(Clone)]
struct Piece {
    source: String,
    label: String,
}

/// Build the module. `runtime` is used only if fault isolation is needed: a document whose scripts
/// all compile pays one compile.
pub fn build(runtime: &Runtime, actions: &DocumentActions) -> Bundle {
    let mut removed = Vec::new();
    if actions.truncated {
        removed.push("document action collection exceeded the safety budget and was truncated".to_string());
    }

    let names: Vec<Piece> = actions
        .names
        .iter()
        .filter(|(_, source)| !source.trim().is_empty())
        .map(|(name, source)| Piece {
            source: compat::prepare_script(source),
            label: format!("document script {name}"),
        })
        .collect();

    // Deduplicate handlers by prepared source: identical scripts share one closure.
    let mut unique: Vec<Piece> = Vec::new();
    let mut index_of: HashMap<String, usize> = HashMap::new();
    let mut by_key = HashMap::new();
    for script in &actions.scripts {
        if script.source.trim().is_empty() {
            continue;
        }
        let prepared = compat::prepare_script(&script.source);
        let index = match index_of.get(&prepared) {
            Some(&i) => i,
            None => {
                let i = unique.len();
                index_of.insert(prepared.clone(), i);
                unique.push(Piece {
                    source: prepared,
                    label: format!("{:?} {:?}", script.owner, script.trigger),
                });
                i
            }
        };
        by_key.insert(key_of(script.owner, script.trigger), index);
    }

    let mut source = render(&names, &unique);
    if !compiles(runtime, &source) {
        // Fault isolation: drop the sources the engine refuses, one at a time, and rebuild.
        let kept_names = keep(runtime, &names, &mut removed);
        let kept_handlers = keep(runtime, &unique, &mut removed);
        // The handler indexes shift when a duplicate-free source is dropped; rebuild the map from
        // the surviving labels.
        let mut remap = HashMap::new();
        for (new, old) in kept_handlers.iter().enumerate() {
            remap.insert(*old, new);
        }
        let handlers: Vec<Piece> = kept_handlers.iter().map(|&i| unique[i].clone()).collect();
        let names: Vec<Piece> = kept_names.iter().map(|&i| names[i].clone()).collect();
        by_key = by_key
            .into_iter()
            .filter_map(|(key, index)| remap.get(&index).map(|&new| (key, new)))
            .collect();
        source = render(&names, &handlers);
        if !compiles(runtime, &source) {
            // Last resort: document scripts alone, then handlers alone, then nothing.
            removed.push(
                "the combined document module did not compile; only individually valid scripts run"
                    .to_string(),
            );
            source = render(&[], &handlers);
            if !compiles(runtime, &source) {
                by_key.clear();
                source = render(&[], &[]);
            }
        }
    }

    Bundle {
        source,
        by_key,
        removed,
    }
}

fn key_of(owner: ActionOwner, trigger: ActionTrigger) -> (u8, u32, u8) {
    let (o, id) = Owner::from(owner).key();
    (o, id, Trigger::from(trigger).key())
}

fn render(names: &[Piece], handlers: &[Piece]) -> String {
    let mut out = String::with_capacity(
        64 + names.iter().map(|p| p.source.len() + 2).sum::<usize>()
            + handlers.iter().map(|p| p.source.len() + 40).sum::<usize>(),
    );
    out.push_str("function __bundle(event) {\n");
    for piece in names {
        out.push_str(&piece.source);
        out.push('\n');
    }
    out.push_str("var __h = [];\n");
    for (i, piece) in handlers.iter().enumerate() {
        out.push_str(&format!("__h[{i}] = function (event) {{\n"));
        out.push_str(&piece.source);
        out.push_str("\n};\n");
    }
    out.push_str("return __h;\n}\nreturn __bundle;");
    out
}

fn compiles(runtime: &Runtime, source: &str) -> bool {
    runtime.compile_module(source, "document").is_ok()
}

/// Which of `pieces` compile on their own (`function __probe(event) { … }`), and a note for each
/// that does not.
fn keep(runtime: &Runtime, pieces: &[Piece], removed: &mut Vec<String>) -> Vec<usize> {
    let mut kept = Vec::new();
    for (i, piece) in pieces.iter().enumerate() {
        let wrapper = format!("function __probe(event) {{\n{}\n}}\n__probe", piece.source);
        match runtime.compile_module(&wrapper, "probe") {
            Ok(_) => kept.push(i),
            Err(diagnostic) => {
                removed.push(format!("{}: {}", piece.label, diagnostic.message_lossy()))
            }
        }
    }
    kept
}
