//! Asynchronous document samples for plugins with `document.read` or a scoped read grant.
//!
//! A sample can read page text, annotations, links, outline, query geometry and tables, so it runs
//! off the UI thread and carries the shown document, edit revision, page and granted capabilities
//! as its key. Results are accepted only while that whole key and the plugin generation still
//! match; refresh never feeds its own delivery back into a new job.

use super::{Entry, Target};
use crate::app::App;
use crate::background::Lane;
use reader_core::Document;
use rune::Waker;
use serde_json::Value;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Weak};

#[derive(Clone, PartialEq, Eq)]
struct ContextKey {
    /// The shown document (a preview edit has a fresh id).
    document: u64,
    /// The tab's edit revision, as agents and the read context see it.
    revision: u64,
    /// Zero-based page for the read API; the snapshot itself is one-based.
    page: usize,
    /// Granted manifest codes in manifest order.
    caps: Vec<String>,
}

struct Request {
    key: ContextKey,
    snapshot: reader_plugins::Snapshot,
    document: Document,
}

enum Phase {
    /// One background sample is in flight. Dropping this receiver makes a late send fail.
    Pending { receive: Receiver<Value>, _job: Arc<Job> },
    /// The context is in `Entry::context`; `opened` is the snapshot last delivered with it,
    /// `value` lets a host clearing stale context for a snapshot-only change restore it, and
    /// `due` carries a newer snapshot waiting for one open delivery.
    Ready {
        opened: Option<reader_plugins::Snapshot>,
        value: Value,
        due: Option<reader_plugins::Snapshot>,
    },
}

struct Record {
    target: Target,
    key: ContextKey,
    phase: Phase,
}

/// One sample per plugin generation; never more than the installed plugin count.
#[derive(Default)]
pub struct State {
    records: Vec<Record>,
    lane: Option<Lane<Weak<Job>>>,
}

fn caps(entry: &Entry) -> Vec<String> {
    entry
        .package
        .manifest
        .capabilities
        .iter()
        .map(|c| c.code().to_owned())
        .collect()
}

/// The current snapshot and the key of the sample it needs, or `None` when the plugin is
/// disabled, faulted, has no context read grant or has no document/layout yet.
fn request(s: &App, i: usize) -> Option<Request> {
    let entry = s.plugins.entries.get(i)?;
    if !entry.enabled || entry.fault.is_some() || !super::needs_context(&entry.package.manifest) {
        return None;
    }
    let snapshot = super::snapshot(s, false)?;
    let tab = s.tab()?;
    let document = tab.doc.as_ref()?.clone();
    let page = snapshot.page.checked_sub(1)?;
    let revision = tab.edit.rev();
    let caps = caps(entry);
    Some(Request {
        key: ContextKey {
            document: document.id(),
            revision,
            page,
            caps,
        },
        snapshot,
        document,
    })
}

// Queue only weak handles. Changing the page drops the old PDF and its reply
// channel immediately, even when the previous page is still being sampled.
struct Job {
    key: ContextKey,
    doc: Document,
    reply: mpsc::SyncSender<Value>,
    wake: Option<Waker>,
}

fn start(state: &mut State, key: &ContextKey, document: &Document, waker: Option<Waker>) -> Option<Phase> {
    if state.lane.is_none() {
        state.lane = Some(
            Lane::new("plugin-reads", |queued: Weak<Job>| {
                if let Some(job) = queued.upgrade() {
                    let caps: Vec<_> = job.key.caps.iter().map(String::as_str).collect();
                    let value = reader_ops::plugin::context(&job.doc, job.key.page, job.key.revision, &caps);
                    if job.reply.try_send(value).is_ok()
                        && let Some(wake) = &job.wake
                    {
                        wake();
                    }
                }
                true
            })
            .ok()?,
        );
    }
    let (reply, receive) = mpsc::sync_channel(1);
    let job = Arc::new(Job {
        key: key.clone(),
        doc: document.clone(),
        reply,
        wake: waker,
    });
    state.lane.as_ref()?.send(Arc::downgrade(&job));
    Some(Phase::Pending { receive, _job: job })
}

fn cancel(s: &mut App, target: Target, i: Option<usize>) {
    s.plugins.reads.records.retain(|record| record.target != target);
    if let Some(entry) = i.and_then(|i| s.plugins.entries.get_mut(i))
        && !entry.context.is_null()
    {
        entry.context = Value::Null;
    }
}

fn refresh_target(s: &mut App, i: usize, target: Target, request: Option<Request>) {
    let Some(request) = request else {
        cancel(s, target, Some(i));
        return;
    };
    let existing = s
        .plugins
        .reads
        .records
        .iter()
        .position(|record| record.target == target);
    if let Some(index) = existing
        && s.plugins.reads.records[index].key == request.key
    {
        // The host may have cleared context when it marked a snapshot stale. If the context key
        // is unchanged (title/selection/layout only), restore the cached sample instead of
        // resampling the page and schedule one open with the newer snapshot.
        let clear = s.plugins.entries.get(i).is_some_and(|entry| entry.context.is_null());
        let mut restore = None;
        if let Phase::Ready { opened, value, due } = &mut s.plugins.reads.records[index].phase {
            if clear {
                restore = Some(value.clone());
            }
            if clear || opened.as_ref() != Some(&request.snapshot) {
                *due = Some(request.snapshot.clone());
            }
        }
        if let Some(value) = restore
            && let Some(entry) = s.plugins.entries.get_mut(i)
        {
            entry.context = value;
        }
        return;
    }
    s.plugins.reads.records.retain(|record| record.target != target);
    // The old sample belongs to another page, document or revision; never pass it along while
    // the replacement is in flight.
    if let Some(entry) = s.plugins.entries.get_mut(i)
        && !entry.context.is_null()
    {
        entry.context = Value::Null;
    }
    if let Some(phase) = start(&mut s.plugins.reads, &request.key, &request.document, s.waker.clone()) {
        // A request is busy from sampling until its reducer has acknowledged the page.
        s.plugins.entries[i].reopen = true;
        s.plugins.reads.records.push(Record {
            target,
            key: request.key,
            phase,
        });
    } else {
        s.plugins.entries[i].quarantine(reader_plugins::Fault::Unavailable);
    }
}

/// Schedule a fresh sample for plugin `i` when its snapshot, document revision, page or grants
/// changed. Cheap and idempotent, so the host may call it on every poll, every run and on enable.
pub(super) fn refresh(s: &mut App, i: usize) {
    let Some(entry) = s.plugins.entries.get(i) else {
        return;
    };
    let target = Target::new(entry);
    let request = request(s, i);
    refresh_target(s, i, target, request);
}

fn accepted(value: &Value, revision: u64) -> bool {
    let expected = revision.to_string();
    value
        .as_object()
        .and_then(|object| object.get("revision"))
        .and_then(Value::as_str)
        == Some(expected.as_str())
}

/// Poll in-flight samples, validate them against the current generation/revision/snapshot and
/// deliver each accepted context or refreshed snapshot with one `open` run.
pub(super) fn poll(s: &mut App) -> bool {
    let mut changed = false;
    let mut complete: Vec<(Target, ContextKey, Option<Value>)> = Vec::new();
    {
        let entries = &s.plugins.entries;
        let records = &mut s.plugins.reads.records;
        let mut i = 0;
        while i < records.len() {
            let target = records[i].target;
            let valid = entries
                .iter()
                .find(|entry| entry.target == target)
                .is_some_and(|entry| {
                    entry.enabled && entry.fault.is_none() && super::needs_context(&entry.package.manifest)
                });
            if !valid {
                records.remove(i);
                continue;
            }
            let mut result = None;
            if let Phase::Pending { receive, .. } = &mut records[i].phase {
                match receive.try_recv() {
                    Err(TryRecvError::Empty) => {}
                    Ok(value) => result = Some(Some(value)),
                    Err(TryRecvError::Disconnected) => result = Some(None),
                }
            }
            let Some(result) = result else {
                i += 1;
                continue;
            };
            let record = records.remove(i);
            complete.push((target, record.key, result));
        }
    }
    for (target, key, result) in complete {
        let Some(i) = target.index(s) else { continue };
        let Some(current) = request(s, i) else { continue };
        // Generation (target) plus shown document, revision, page and grants must all still
        // match. A late frame from a closed tab or an undone edit is simply dropped.
        if current.key != key {
            continue;
        }
        // A failed sample still opens the plugin once with a null context rather than leaving
        // a document-reading plugin waiting forever; the key stays recorded for this page.
        let value = result
            .filter(|value| accepted(value, key.revision))
            .unwrap_or(Value::Null);
        let Some(entry) = s.plugins.entries.get_mut(i) else {
            continue;
        };
        if !entry.enabled || entry.fault.is_some() {
            continue;
        }
        entry.context = value.clone();
        s.plugins.reads.records.push(Record {
            target,
            key,
            phase: Phase::Ready {
                opened: Some(current.snapshot),
                value,
                due: None,
            },
        });
        super::run(s, i, "open");
        changed = true;
    }
    // A context whose context key still matches but whose snapshot changed (title, selection,
    // layout size) is re-delivered without resampling the page.
    let targets: Vec<Target> = s.plugins.reads.records.iter().map(|record| record.target).collect();
    for target in targets {
        let Some(i) = target.index(s) else {
            s.plugins.reads.records.retain(|record| record.target != target);
            continue;
        };
        let valid = s.plugins.entries.get(i).is_some_and(|entry| {
            entry.enabled && entry.fault.is_none() && super::needs_context(&entry.package.manifest)
        });
        if !valid {
            s.plugins.reads.records.retain(|record| record.target != target);
            continue;
        }
        let due = s
            .plugins
            .reads
            .records
            .iter_mut()
            .find(|record| record.target == target)
            .is_some_and(|record| match &mut record.phase {
                Phase::Ready { opened, due, .. } if due.is_some() => {
                    *opened = due.take();
                    true
                }
                _ => false,
            });
        if due {
            super::run(s, i, "open");
            changed = true;
        }
    }
    changed
}
