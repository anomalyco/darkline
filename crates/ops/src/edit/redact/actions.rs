//! Iterative O(V + E) action sweeping for redaction: prunes actions targeting removed annotations,
//! dead field names, or dead movie titles across all owners while preserving live `/Next` chains.

use crate::edit::tree::{
    is_field_or_widget_dict, is_field_or_widget_ref, is_non_annot_obj, put_sub_safe,
    resolve_array_once, unique_annot_holders,
};
use crate::pdf::{Dict, EditDoc, Obj, Ref};
use std::collections::{HashMap, HashSet};

fn is_non_action(d: &EditDoc, r: Ref) -> bool {
    is_non_annot_obj(d, r, true)
}

fn decode_str_obj(d: &EditDoc, o: Option<&Obj>) -> Option<String> {
    let Obj::Str(t) = d.resolve(o?) else { return None };
    let s = crate::util::decode_text(&t);
    (!s.is_empty()).then_some(s)
}

/// Compact O(N) trie for qualified PDF field names (`parent.child`), avoiding quadratic string
/// allocation on deeply nested field chains.
#[derive(Default)]
struct FieldNameTrie {
    nodes: Vec<(usize, String)>,
    intern: HashMap<(usize, String), usize>,
}

impl FieldNameTrie {
    fn intern(&mut self, parent: usize, seg: &str) -> usize {
        let key = (parent, seg.to_string());
        if let Some(&id) = self.intern.get(&key) {
            return id;
        }
        let id = self.nodes.len() + 1;
        self.nodes.push(key.clone());
        self.intern.insert(key, id);
        id
    }

    fn name_of(&self, mut id: usize) -> String {
        let mut parts = Vec::new();
        while id > 0 {
            let (par, seg) = &self.nodes[id - 1];
            parts.push(seg.as_str());
            id = *par;
        }
        parts.reverse();
        parts.join(".")
    }
}

fn field_name_id(d: &EditDoc, trie: &mut FieldNameTrie, ids: &mut HashMap<Ref, usize>, r: Option<Ref>) -> usize {
    let (mut path, mut seen, mut id, mut cur) = (Vec::new(), HashSet::new(), 0usize, r);
    while let Some(node) = cur.filter(|n| seen.insert(*n)) {
        if let Some(&known) = ids.get(&node) {
            id = known;
            break;
        }
        if is_non_action(d, node) {
            break;
        }
        path.push(node);
        cur = d.key_ref(node, b"Parent");
    }
    for node in path.into_iter().rev() {
        if let Some(seg) = decode_str_obj(d, d.key(node, b"T").as_ref()) {
            id = trie.intern(id, &seg);
        }
        ids.insert(node, id);
    }
    id
}

fn inline_field_name_id(d: &EditDoc, trie: &mut FieldNameTrie, ids: &mut HashMap<Ref, usize>, ad: &Dict) -> usize {
    let par = d.dict_ref(ad, b"Parent");
    let pid_id = field_name_id(d, trie, ids, par);
    if let Some(seg) = decode_str_obj(d, ad.get(b"T")) {
        return trie.intern(pid_id, &seg);
    }
    pid_id
}

#[derive(Clone)]
enum ActionEdit {
    Unchanged,
    MutatedInPlace,
    Dropped,
    Replaced(Obj),
}

#[derive(Clone)]
enum ArrayEdit {
    Unchanged,
    Emptied,
    Filtered(Vec<Obj>),
}

#[derive(Clone)]
enum AaEdit {
    Unchanged,
    Mutated { count: usize },
    Dropped { count: usize },
    Replaced { obj: Obj, count: usize },
}

struct ActionSweeper<'a> {
    removed: &'a HashSet<Ref>,
    dead_names: HashSet<String>,
    dead_movies: HashSet<String>,
    memo: HashMap<Ref, ActionEdit>,
    next_arr_memo: HashMap<Ref, ActionEdit>,
    arr_refs_cache: HashMap<Ref, Vec<Ref>>,
    aa_cache: HashMap<Ref, AaEdit>,
    array_cache: HashMap<Ref, ArrayEdit>,
    seen_nav: HashSet<Ref>,
    pending_cycle_recheck: Vec<Ref>,
    hit_dead_back_edge: bool,
}

impl<'a> ActionSweeper<'a> {
    fn new(
        d: &EditDoc,
        removed: &'a HashSet<Ref>,
        removed_inline_widgets: &[Dict],
        removed_inline_movies: &[String],
        cats: &[Ref],
    ) -> Self {
        let mut dead_names = HashSet::new();
        let mut dead_movies: HashSet<String> = removed_inline_movies.iter().cloned().collect();
        let mut removed_named: Vec<Ref> = Vec::new();
        for &r in removed {
            if is_non_action(d, r) {
                continue;
            }
            let Some(t) = d.key(r, b"T") else { continue };
            if d.key_is_name(r, b"Subtype", b"Movie") {
                dead_movies.extend(decode_str_obj(d, Some(&t)));
            } else if is_field_or_widget_ref(d, r) {
                removed_named.push(r);
            }
        }
        if !removed_named.is_empty() || !removed_inline_widgets.is_empty() || !dead_movies.is_empty() {
            let mut trie = FieldNameTrie::default();
            let mut ids = HashMap::new();
            let mut dead_ids: HashSet<usize> = removed_named
                .iter()
                .map(|&r| field_name_id(d, &mut trie, &mut ids, Some(r)))
                .filter(|&id| id > 0)
                .collect();
            for wd in removed_inline_widgets {
                let id = inline_field_name_id(d, &mut trie, &mut ids, wd);
                if id > 0 {
                    dead_ids.insert(id);
                }
            }
            for (_, _, list) in unique_annot_holders(d) {
                for item in &list {
                    if let Some(r) = d.resolve_ref(item) {
                        if removed.contains(&r) || is_non_action(d, r) {
                            continue;
                        }
                        if !dead_movies.is_empty()
                            && d.key_is_name(r, b"Subtype", b"Movie")
                            && let Some(s) = decode_str_obj(d, d.key(r, b"T").as_ref())
                        {
                            dead_movies.remove(&s);
                        }
                        if !dead_ids.is_empty()
                            && is_field_or_widget_ref(d, r)
                            && (d.key(r, b"T").is_some() || d.key(r, b"Parent").is_some())
                        {
                            let id = field_name_id(d, &mut trie, &mut ids, Some(r));
                            if id > 0 {
                                dead_ids.remove(&id);
                            }
                        }
                    } else if let Obj::Dict(ad) = item {
                        if !dead_movies.is_empty()
                            && d.dict_is_name(ad, b"Subtype", b"Movie")
                            && let Some(s) = decode_str_obj(d, ad.get(b"T"))
                        {
                            dead_movies.remove(&s);
                        }
                        if !dead_ids.is_empty()
                            && is_field_or_widget_dict(d, ad)
                            && (ad.has(b"T") || ad.has(b"Parent"))
                        {
                            let id = inline_field_name_id(d, &mut trie, &mut ids, ad);
                            if id > 0 {
                                dead_ids.remove(&id);
                            }
                        }
                    }
                }
            }
            if !dead_ids.is_empty() {
                if d.is_whole_single_source() {
                    let mut stack: Vec<Ref> = Vec::new();
                    let mut seen_f = HashSet::new();
                    for &cr in cats {
                        let Some(af) = d
                            .get_only_dict(cr)
                            .and_then(|c| c.get(b"AcroForm").and_then(|o| d.resolve_only_dict(o)))
                        else {
                            continue;
                        };
                        if let Some(Obj::Array(fields)) = af.get(b"Fields").map(|f| d.resolve(f)) {
                            for o in fields {
                                if let Some(r) = d.resolve_ref(&o) {
                                    stack.push(r);
                                }
                            }
                        }
                    }
                    while let Some(r) = stack.pop() {
                        if !seen_f.insert(r) || is_non_action(d, r) {
                            continue;
                        }
                        if !removed.contains(&r) && d.key(r, b"T").is_some() {
                            dead_ids.remove(&field_name_id(d, &mut trie, &mut ids, Some(r)));
                        }
                        if let Some(Obj::Array(kids)) = d.key(r, b"Kids").map(|k| d.resolve(&k)) {
                            let mut kstack: Vec<(Obj, usize)> = kids.into_iter().map(|k| (k, 0usize)).collect();
                            while let Some((k, depth)) = kstack.pop() {
                                if let Some(kr) = d.resolve_ref(&k) {
                                    stack.push(kr);
                                } else if depth < 32
                                    && let Obj::Dict(sub) = k
                                    && let Some(Obj::Array(sk)) = sub.get(b"Kids").map(|x| d.resolve(x))
                                {
                                    for item in sk {
                                        kstack.push((item, depth + 1));
                                    }
                                }
                            }
                        }
                    }
                }
                for id in dead_ids {
                    dead_names.insert(trie.name_of(id));
                }
            }
        }
        Self {
            removed,
            dead_names,
            dead_movies,
            memo: HashMap::new(),
            next_arr_memo: HashMap::new(),
            arr_refs_cache: HashMap::new(),
            aa_cache: HashMap::new(),
            array_cache: HashMap::new(),
            seen_nav: HashSet::new(),
            pending_cycle_recheck: Vec::new(),
            hit_dead_back_edge: false,
        }
    }

    fn target_name_dead(&self, d: &EditDoc, o: &Obj) -> bool {
        if self.dead_names.is_empty() {
            return false;
        }
        match d.resolve(o) {
            Obj::Str(s) => self.dead_names.contains(&crate::util::decode_text(&s)),
            Obj::Name(n) => self.dead_names.contains(String::from_utf8_lossy(&n).as_ref()),
            _ => false,
        }
    }

    fn target_item_dead(&self, d: &EditDoc, o: &Obj) -> bool {
        d.resolve_ref(o).is_some_and(|r| self.removed.contains(&r)) || self.target_name_dead(d, o)
    }

    fn filter_target_array(&mut self, d: &EditDoc, arr_obj: &Obj) -> ArrayEdit {
        if let Some(ar) = d.resolve_ref(arr_obj) {
            if let Some(cached) = self.array_cache.get(&ar) {
                return cached.clone();
            }
            let res = self.filter_array_inner(d, arr_obj);
            self.array_cache.insert(ar, res.clone());
            return res;
        }
        self.filter_array_inner(d, arr_obj)
    }

    fn filter_array_inner(&self, d: &EditDoc, arr_obj: &Obj) -> ArrayEdit {
        let Obj::Array(items) = d.resolve(arr_obj) else { return ArrayEdit::Unchanged };
        if items.is_empty() {
            return ArrayEdit::Unchanged;
        }
        let mut kept = Vec::with_capacity(items.len());
        let mut dropped = false;
        for item in items {
            if self.target_item_dead(d, &item) {
                dropped = true;
            } else {
                kept.push(item);
            }
        }
        if !dropped {
            ArrayEdit::Unchanged
        } else if kept.is_empty() {
            ArrayEdit::Emptied
        } else {
            ArrayEdit::Filtered(kept)
        }
    }

    /// Check whether an action dictionary itself (ignoring `/Next`) must be dropped or modified.
    fn eval_self(&mut self, d: &EditDoc, ad: &Dict) -> (bool, Option<Dict>) {
        for k in [b"AN".as_slice(), b"TA", b"Annotation"] {
            if d.dict_ref(ad, k).is_some_and(|r| self.removed.contains(&r)) {
                return (true, None);
            }
        }
        let subtype = ad.get(b"S").map(|o| d.resolve(o));
        match subtype.as_ref().and_then(|o| o.as_name()) {
            Some(b"Movie") => {
                if !self.dead_movies.is_empty()
                    && let Some(t) = decode_str_obj(d, ad.get(b"T"))
                    && self.dead_movies.contains(&t)
                {
                    if ad.has(b"Annotation") {
                        let mut out = ad.clone();
                        out.remove(b"T");
                        return (false, Some(out));
                    }
                    return (true, None);
                }
            }
            Some(b"Hide") => {
                if let Some(t) = ad.get(b"T") {
                    let arr_ref = d.resolve_ref(t);
                    let cached = arr_ref.is_some_and(|ar| self.array_cache.contains_key(&ar));
                    if !cached && arr_ref.is_some_and(|ar| self.removed.contains(&ar)) {
                        return (true, None);
                    }
                    if cached || matches!(d.resolve(t), Obj::Array(_)) {
                        match self.filter_target_array(d, t) {
                            ArrayEdit::Unchanged => {}
                            ArrayEdit::Emptied => return (true, None),
                            ArrayEdit::Filtered(kept) => {
                                let mut out = ad.clone();
                                out.set("T", Obj::Array(kept));
                                return (false, Some(out));
                            }
                        }
                    } else if self.target_item_dead(d, t) {
                        return (true, None);
                    }
                }
            }
            Some(b"ResetForm" | b"SubmitForm" | b"ImportData") => {
                if let Some(f) = ad.get(b"Fields") {
                    match self.filter_target_array(d, f) {
                        ArrayEdit::Unchanged => {}
                        ArrayEdit::Emptied => {
                            let flags = ad.get(b"Flags").map(|o| d.resolve(o)).and_then(|o| o.as_f64()).unwrap_or(0.0) as i64;
                            if flags & 1 == 0 {
                                return (true, None);
                            }
                            let mut out = ad.clone();
                            out.remove(b"Fields");
                            return (false, Some(out));
                        }
                        ArrayEdit::Filtered(kept) => {
                            let mut out = ad.clone();
                            out.set("Fields", Obj::Array(kept));
                            return (false, Some(out));
                        }
                    }
                }
            }
            _ => {}
        }
        (false, None)
    }

    fn self_dead_ref(&mut self, d: &EditDoc, r: Ref) -> bool {
        if is_non_action(d, r) {
            return false;
        }
        let Some(ad) = d.get_only_dict(r) else { return false };
        self.eval_self(d, &ad).0
    }

    /// Collect indirect `/Next` refs reachable from `o`, memoizing indirect `/Next` arrays so
    /// shared DAG arrays still report their target refs to every caller while breaking cycles.
    fn push_next_refs(&mut self, d: &EditDoc, o: &Obj, out: &mut Vec<Ref>, active_arrs: &mut HashSet<Ref>, depth: usize) {
        if depth >= 32 {
            return;
        }
        if let Some(r) = d.resolve_ref(o) {
            if let Some(cached) = self.arr_refs_cache.get(&r) {
                out.extend_from_slice(cached);
                return;
            }
            if let Some(Obj::Array(arr)) = d.get(r) {
                if !active_arrs.insert(r) {
                    return;
                }
                let mut local = Vec::new();
                for el in &arr {
                    self.push_next_refs(d, el, &mut local, active_arrs, depth + 1);
                }
                active_arrs.remove(&r);
                let mut uniq = HashSet::with_capacity(local.len());
                local.retain(|x| uniq.insert(*x));
                if active_arrs.is_empty() {
                    self.arr_refs_cache.insert(r, local.clone());
                }
                out.extend(local);
            } else {
                out.push(r);
            }
            return;
        }
        match o {
            Obj::Array(arr) => {
                for el in arr {
                    self.push_next_refs(d, el, out, active_arrs, depth + 1);
                }
            }
            Obj::Dict(ad) => {
                if let Some(next) = ad.get(b"Next") {
                    self.push_next_refs(d, next, out, active_arrs, depth + 1);
                }
            }
            _ => {}
        }
    }

    /// Evaluate every indirect action reachable from `root` in iterative post-order, populating `self.memo`.
    fn ensure_evaluated(&mut self, d: &mut EditDoc, root: &Obj) {
        enum Frame {
            Visit(Ref),
            Post(Ref),
        }
        let mut seeds = Vec::new();
        let mut active_arrs = HashSet::new();
        self.push_next_refs(d, root, &mut seeds, &mut active_arrs, 0);
        let mut work: Vec<Frame> = seeds.into_iter().map(Frame::Visit).collect();
        let mut expanded: HashSet<Ref> = HashSet::new();
        self.pending_cycle_recheck.clear();
        while let Some(frame) = work.pop() {
            match frame {
                Frame::Visit(r) => {
                    if self.memo.contains_key(&r) || !expanded.insert(r) {
                        continue;
                    }
                    if is_non_action(d, r) {
                        self.memo.insert(r, ActionEdit::Unchanged);
                        continue;
                    }
                    work.push(Frame::Post(r));
                    if let Some(next) = d.key(r, b"Next") {
                        let mut kids = Vec::new();
                        active_arrs.clear();
                        self.push_next_refs(d, &next, &mut kids, &mut active_arrs, 0);
                        for kr in kids {
                            if !self.memo.contains_key(&kr) && !expanded.contains(&kr) {
                                work.push(Frame::Visit(kr));
                            }
                        }
                    }
                }
                Frame::Post(r) => {
                    if self.memo.contains_key(&r) {
                        continue;
                    }
                    let Some(ad) = d.get_only_dict(r) else {
                        self.memo.insert(r, ActionEdit::Unchanged);
                        continue;
                    };
                    self.hit_dead_back_edge = false;
                    let mut seen_arrs = HashSet::new();
                    let edit = self.rewrite_dict(d, ad, Some(r), &mut seen_arrs, 0);
                    if self.hit_dead_back_edge && !matches!(edit, ActionEdit::Dropped | ActionEdit::Replaced(_)) {
                        self.pending_cycle_recheck.push(r);
                    }
                    self.memo.insert(r, edit);
                }
            }
        }
        // Re-evaluate live nodes whose first pass hit an unmemoized self-dead cycle ancestor so
        // they receive the ancestor's promoted live exit continuations instead of dropping `/Next`.
        if !self.pending_cycle_recheck.is_empty() {
            let recheck = std::mem::take(&mut self.pending_cycle_recheck);
            for r in recheck {
                if let Some(ad) = d.get_only_dict(r) {
                    let mut seen_arrs = HashSet::new();
                    let edit = self.rewrite_dict(d, ad, Some(r), &mut seen_arrs, 0);
                    self.memo.insert(r, edit);
                }
            }
        }
    }

    fn promote_next(d: &EditDoc, next: Obj) -> ActionEdit {
        match d.resolve(&next) {
            Obj::Array(mut arr) => match arr.len() {
                0 => ActionEdit::Dropped,
                1 => ActionEdit::Replaced(arr.remove(0)),
                _ => {
                    let mut stub = Dict::new();
                    stub.set("S", Obj::name(b"Hide"));
                    stub.set("T", Obj::Array(Vec::new()));
                    stub.set("Next", next);
                    ActionEdit::Replaced(Obj::Dict(stub))
                }
            },
            _ => ActionEdit::Replaced(next),
        }
    }

    fn rewrite_next(&mut self, d: &mut EditDoc, next: &Obj, seen_arrs: &mut HashSet<Ref>, depth: usize) -> ActionEdit {
        if depth >= 32 {
            return ActionEdit::Unchanged;
        }
        if let Some(r) = d.resolve_ref(next) {
            if let Some(cached) = self.next_arr_memo.get(&r) {
                return cached.clone();
            }
            if let Some(Obj::Array(arr)) = d.get(r) {
                if !seen_arrs.insert(r) {
                    return ActionEdit::Unchanged;
                }
                let res = self.rewrite_next_array(d, &arr, seen_arrs, depth + 1);
                seen_arrs.remove(&r);
                if seen_arrs.is_empty() && !self.hit_dead_back_edge {
                    self.next_arr_memo.insert(r, res.clone());
                }
                return res;
            }
            return self.lookup_indirect(d, r);
        }
        match next {
            Obj::Array(arr) => self.rewrite_next_array(d, arr, seen_arrs, depth + 1),
            Obj::Dict(ad) => self.rewrite_dict(d, ad.clone(), None, seen_arrs, depth + 1),
            _ => ActionEdit::Unchanged,
        }
    }

    fn rewrite_next_array(&mut self, d: &mut EditDoc, arr: &[Obj], seen_arrs: &mut HashSet<Ref>, depth: usize) -> ActionEdit {
        let mut out = Vec::with_capacity(arr.len());
        let mut changed = false;
        let mut mutated = false;
        for el in arr {
            match self.rewrite_next(d, el, seen_arrs, depth) {
                ActionEdit::Unchanged => out.push(el.clone()),
                ActionEdit::MutatedInPlace => {
                    mutated = true;
                    out.push(el.clone());
                }
                ActionEdit::Dropped => changed = true,
                ActionEdit::Replaced(rep) => {
                    changed = true;
                    out.push(rep);
                }
            }
        }
        if !changed {
            if mutated { ActionEdit::MutatedInPlace } else { ActionEdit::Unchanged }
        } else if out.is_empty() {
            ActionEdit::Dropped
        } else if out.len() == 1 {
            ActionEdit::Replaced(out.remove(0))
        } else {
            ActionEdit::Replaced(Obj::Array(out))
        }
    }

    fn lookup_indirect(&mut self, d: &EditDoc, r: Ref) -> ActionEdit {
        if let Some(ed) = self.memo.get(&r) {
            return ed.clone();
        }
        // Back-edge inside a cycle: drop if the target itself directly hits a removed annotation,
        // and flag for a post-memo recheck so live continuations on that ancestor can be preserved.
        if self.self_dead_ref(d, r) {
            self.hit_dead_back_edge = true;
            ActionEdit::Dropped
        } else {
            ActionEdit::Unchanged
        }
    }

    fn rewrite_dict(
        &mut self,
        d: &mut EditDoc,
        ad: Dict,
        self_ref: Option<Ref>,
        seen_arrs: &mut HashSet<Ref>,
        depth: usize,
    ) -> ActionEdit {
        let (self_dead, edited) = self.eval_self(d, &ad);
        let self_changed = edited.is_some();
        let mut out = edited.unwrap_or(ad);
        let next_raw = out.get(b"Next").cloned();
        let next_edit = next_raw.as_ref().map(|n| self.rewrite_next(d, n, seen_arrs, depth));

        if self_dead {
            return match (next_raw, next_edit) {
                (Some(orig), Some(ActionEdit::Unchanged | ActionEdit::MutatedInPlace)) => Self::promote_next(d, orig),
                (_, Some(ActionEdit::Replaced(rep))) => Self::promote_next(d, rep),
                _ => ActionEdit::Dropped,
            };
        }

        let mut changed = self_changed;
        let mut mutated = false;
        if let Some(ne) = next_edit {
            match ne {
                ActionEdit::Unchanged => {}
                ActionEdit::MutatedInPlace => mutated = true,
                ActionEdit::Dropped => {
                    out.remove(b"Next");
                    changed = true;
                }
                ActionEdit::Replaced(rep) => {
                    out.set("Next", rep);
                    changed = true;
                }
            }
        }
        if !changed {
            return if mutated { ActionEdit::MutatedInPlace } else { ActionEdit::Unchanged };
        }
        if let Some(r) = self_ref {
            d.set(r, Obj::Dict(out));
            ActionEdit::MutatedInPlace
        } else {
            ActionEdit::Replaced(Obj::Dict(out))
        }
    }

    fn sweep_obj(&mut self, d: &mut EditDoc, o: &Obj) -> ActionEdit {
        self.ensure_evaluated(d, o);
        if let Some(r) = d.resolve_ref(o) {
            self.memo.get(&r).cloned().unwrap_or(ActionEdit::Unchanged)
        } else if let Obj::Dict(ad) = o {
            let mut seen_arrs = HashSet::new();
            self.rewrite_dict(d, ad.clone(), None, &mut seen_arrs, 0)
        } else {
            ActionEdit::Unchanged
        }
    }

    fn sweep_a_and_aa(&mut self, d: &mut EditDoc, dict: &mut Dict) -> (bool, usize) {
        let (c1, n1) = self.sweep_action_key(d, dict, b"A");
        let (c2, n2) = self.sweep_aa_key(d, dict);
        (c1 || c2, n1 + n2)
    }

    fn sweep_action_key(&mut self, d: &mut EditDoc, owner: &mut Dict, key: &[u8]) -> (bool, usize) {
        let Some(orig) = owner.get(key).cloned() else { return (false, 0) };
        match self.sweep_obj(d, &orig) {
            ActionEdit::Unchanged => (false, 0),
            ActionEdit::MutatedInPlace => (false, 1),
            ActionEdit::Dropped => {
                owner.remove(key);
                (true, 1)
            }
            ActionEdit::Replaced(rep) => {
                owner.set(key, rep);
                (true, 1)
            }
        }
    }

    fn sweep_kv_entries(
        &mut self,
        d: &mut EditDoc,
        entries: Vec<(Vec<u8>, Obj)>,
    ) -> (Vec<(Vec<u8>, Obj)>, bool, usize) {
        let mut kept: Vec<(Vec<u8>, Obj)> = Vec::with_capacity(entries.len());
        let mut changed = false;
        let mut count = 0usize;
        for (k, v) in entries {
            match self.sweep_obj(d, &v) {
                ActionEdit::Unchanged => kept.push((k, v)),
                ActionEdit::MutatedInPlace => {
                    count += 1;
                    kept.push((k, v));
                }
                ActionEdit::Dropped => {
                    changed = true;
                    count += 1;
                }
                ActionEdit::Replaced(rep) => {
                    changed = true;
                    count += 1;
                    kept.push((k, rep));
                }
            }
        }
        (kept, changed, count)
    }

    fn eval_aa_dict(&mut self, d: &mut EditDoc, aa: &Dict, aa_ref: Option<Ref>) -> AaEdit {
        let (kept, changed, count) = self.sweep_kv_entries(d, aa.0.clone());
        if !changed {
            return if count > 0 { AaEdit::Mutated { count } } else { AaEdit::Unchanged };
        }
        if kept.is_empty() {
            return AaEdit::Dropped { count };
        }
        let dict = Dict(kept);
        let obj = if aa_ref.is_some() {
            Obj::Ref(d.add(Obj::Dict(dict)))
        } else {
            Obj::Dict(dict)
        };
        AaEdit::Replaced { obj, count }
    }

    fn sweep_aa_key(&mut self, d: &mut EditDoc, owner: &mut Dict) -> (bool, usize) {
        let Some(aa_raw) = owner.get(b"AA").cloned() else { return (false, 0) };
        let edit = if let Some(ar) = d.resolve_ref(&aa_raw) {
            if let Some(cached) = self.aa_cache.get(&ar) {
                cached.clone()
            } else {
                let res = if is_non_action(d, ar) {
                    AaEdit::Unchanged
                } else if let Some(aa) = d.get_only_dict(ar) {
                    self.eval_aa_dict(d, &aa, Some(ar))
                } else {
                    AaEdit::Unchanged
                };
                self.aa_cache.insert(ar, res.clone());
                res
            }
        } else if let Obj::Dict(aa) = &aa_raw {
            self.eval_aa_dict(d, aa, None)
        } else {
            AaEdit::Unchanged
        };
        match edit {
            AaEdit::Unchanged => (false, 0),
            AaEdit::Mutated { count } => (false, count),
            AaEdit::Dropped { count } => {
                owner.remove(b"AA");
                (true, count)
            }
            AaEdit::Replaced { obj, count } => {
                owner.set("AA", obj);
                (true, count)
            }
        }
    }

    fn sweep_nav_dict(&mut self, d: &mut EditDoc, nav: &mut Dict, work: &mut Vec<Ref>) -> (bool, usize) {
        let mut changed = false;
        let mut n = 0usize;
        for k in [b"NA".as_slice(), b"PA"] {
            let (ch, c) = self.sweep_action_key(d, nav, k);
            changed |= ch;
            n += c;
        }
        for link in [b"Next".as_slice(), b"Prev"] {
            if let Some(nr) = d.dict_ref(nav, link) {
                work.push(nr);
            }
        }
        (changed, n)
    }

    fn sweep_nav_worklist(&mut self, d: &mut EditDoc, mut work: Vec<Ref>) -> usize {
        let mut n = 0usize;
        while let Some(r) = work.pop() {
            if !self.seen_nav.insert(r) || is_non_action(d, r) {
                continue;
            }
            let Some(mut nav) = d.get_only_dict(r) else { continue };
            let (changed, c) = self.sweep_nav_dict(d, &mut nav, &mut work);
            n += c;
            if changed {
                d.set(r, Obj::Dict(nav));
            }
        }
        n
    }

    fn sweep_pres_steps(&mut self, d: &mut EditDoc, pd: &mut Dict) -> (bool, usize) {
        let Some(root_raw) = pd.get(b"PresSteps").cloned() else { return (false, 0) };
        if let Some(start) = d.resolve_ref(&root_raw) {
            return (false, self.sweep_nav_worklist(d, vec![start]));
        }
        if let Obj::Dict(mut nav) = root_raw {
            let mut work = Vec::new();
            let (changed, mut n) = self.sweep_nav_dict(d, &mut nav, &mut work);
            if !work.is_empty() {
                n += self.sweep_nav_worklist(d, work);
            }
            if changed {
                pd.set("PresSteps", Obj::Dict(nav));
            }
            return (changed, n);
        }
        (false, 0)
    }

    fn sweep_field_kids(
        &mut self,
        d: &mut EditDoc,
        kids: &mut [Obj],
        stack: &mut Vec<Ref>,
        seen_arrs: &mut HashSet<Ref>,
        depth: usize,
    ) -> (bool, usize) {
        let mut changed = false;
        let mut n = 0usize;
        for item in kids {
            if let Some(kr) = d.resolve_ref(item) {
                stack.push(kr);
            } else if let Obj::Dict(sub) = item {
                let (ch, cnt) = self.sweep_inline_field(d, sub, stack, seen_arrs, depth);
                changed |= ch;
                n += cnt;
            }
        }
        (changed, n)
    }

    fn sweep_inline_field(
        &mut self,
        d: &mut EditDoc,
        fd: &mut Dict,
        stack: &mut Vec<Ref>,
        seen_arrs: &mut HashSet<Ref>,
        depth: usize,
    ) -> (bool, usize) {
        if depth >= 32 {
            return (false, 0);
        }
        let (mut changed, mut n) = self.sweep_a_and_aa(d, fd);
        let mut kids = resolve_array_once(d, fd.get(b"Kids"), seen_arrs);
        if !kids.is_empty() {
            let (kids_changed, cnt) = self.sweep_field_kids(d, &mut kids, stack, seen_arrs, depth + 1);
            n += cnt;
            if kids_changed {
                fd.set("Kids", Obj::Array(kids));
                changed = true;
            }
        }
        (changed, n)
    }

    fn sweep_annot_list(&mut self, d: &mut EditDoc, list: &mut [Obj], seen_annots: &mut HashSet<Ref>) -> (bool, usize) {
        let mut n = 0usize;
        let mut list_changed = false;
        for item in list {
            if let Some(a) = d.resolve_ref(item) {
                if !seen_annots.insert(a) || is_non_action(d, a) {
                    continue;
                }
                if d.key(a, b"A").is_none() && d.key(a, b"AA").is_none() {
                    continue;
                }
                let Some(mut ad) = d.get_only_dict(a) else { continue };
                let (changed, cnt) = self.sweep_a_and_aa(d, &mut ad);
                n += cnt;
                if changed {
                    d.set(a, Obj::Dict(ad));
                }
            } else if let Obj::Dict(ad) = item {
                let (changed, cnt) = self.sweep_a_and_aa(d, ad);
                n += cnt;
                list_changed |= changed;
            }
        }
        (list_changed, n)
    }
}

/// Write a child entry under `cat /Names` without corrupting chained or non-dict `/Names` refs.
/// Returns whether `cat` itself changed.
fn put_names_child_safe(d: &mut EditDoc, cat: &mut Dict, key: &[u8], entries: Vec<(Vec<u8>, Obj)>) -> bool {
    let names_raw = cat.get(b"Names").cloned();
    let names_ref = names_raw.as_ref().and_then(|o| d.resolve_ref(o));
    let mut names = names_raw.as_ref().and_then(|o| d.resolve_only_dict(o)).unwrap_or_default();
    if entries.is_empty() {
        names.remove(key);
    } else {
        let root = crate::pdf::trees::write_name_tree(d, entries);
        names.set(key, Obj::Ref(root));
    }
    if names.0.is_empty() {
        cat.remove(b"Names");
        true
    } else {
        put_sub_safe(d, cat, b"Names", names_ref, names, true)
    }
}

/// Actions across pages, annotations, `/PresSteps` navigation nodes, catalogs, outlines, form
/// fields, and `/Names /JavaScript` that target a removed annotation are pruned in O(V + E) while
/// preserving surviving targets and live `/Next` chains.
pub(super) fn sweep_actions(d: &mut EditDoc, removed: &HashSet<Ref>, inline: &super::annots::RemovedInline) -> usize {
    if removed.is_empty() && inline.widgets.is_empty() && inline.movies.is_empty() {
        return 0;
    }
    let cats = d.catalog_refs(false);
    let mut sw = ActionSweeper::new(d, removed, &inline.widgets, &inline.movies, &cats);
    let mut n = 0usize;

    // Collect page `/Contents` refs so inline `/Annots` updates never mutate a shared `/Contents` array.
    let pages = d.unique_pages();
    let content_refs: HashSet<Ref> = pages.iter().filter_map(|&pid| d.key_ref(pid, b"Contents")).collect();

    // 1. Page annotations (indirect and inline) + page `/OpenAction`, `/AA`, `/PresSteps`.
    let mut seen_annots: HashSet<Ref> = HashSet::new();
    let mut seen_holders: HashSet<Ref> = HashSet::new();
    let mut aliased_holder_lists: HashMap<Ref, Option<Vec<Obj>>> = HashMap::new();
    for &pid in &pages {
        let (holder, mut list) = crate::edit::annots::annots_on(d, pid);
        let hkey = holder.unwrap_or(pid);
        let is_content_aliased = holder.is_some_and(|h| content_refs.contains(&h));
        if is_content_aliased {
            if let Some(cached) = aliased_holder_lists.get(&hkey) {
                if let Some(rewritten) = cached {
                    let _ = crate::edit::annots::set_annots_on(d, pid, None, rewritten.clone());
                }
            } else if !list.is_empty() {
                let (list_changed, cnt) = sw.sweep_annot_list(d, &mut list, &mut seen_annots);
                n += cnt;
                if list_changed {
                    aliased_holder_lists.insert(hkey, Some(list.clone()));
                    let _ = crate::edit::annots::set_annots_on(d, pid, None, list);
                } else {
                    aliased_holder_lists.insert(hkey, None);
                }
            }
        } else if !list.is_empty() && seen_holders.insert(hkey) {
            let (list_changed, cnt) = sw.sweep_annot_list(d, &mut list, &mut seen_annots);
            n += cnt;
            if list_changed {
                let _ = crate::edit::annots::set_annots_on(d, pid, holder, list);
            }
        }
        if d.key(pid, b"OpenAction").is_some() || d.key(pid, b"AA").is_some() || d.key(pid, b"PresSteps").is_some() {
            let Some(mut pd) = d.get_only_dict(pid) else { continue };
            let (c1, n1) = sw.sweep_action_key(d, &mut pd, b"OpenAction");
            let (c2, n2) = sw.sweep_aa_key(d, &mut pd);
            let (c3, n3) = sw.sweep_pres_steps(d, &mut pd);
            n += n1 + n2 + n3;
            if c1 || c2 || c3 {
                d.set(pid, Obj::Dict(pd));
            }
        }
    }

    // 2. All source catalogs: `/OpenAction`, `/AA`, `/Outlines`, `/AcroForm` (`/AA` & `/Fields`), `/Names /JavaScript`.
    let mut seen_outlines: HashSet<Ref> = HashSet::new();
    let mut seen_fields: HashSet<Ref> = HashSet::new();
    let mut seen_af: HashSet<Ref> = HashSet::new();
    for &cat_ref in &cats {
        let Some(mut cat) = d.get_only_dict(cat_ref) else { continue };
        let mut cat_changed = false;
        let (c1, n1) = sw.sweep_action_key(d, &mut cat, b"OpenAction");
        let (c2, n2) = sw.sweep_aa_key(d, &mut cat);
        n += n1 + n2;
        cat_changed |= c1 || c2;

        // Outlines.
        if let Some(first) = cat
            .get(b"Outlines")
            .and_then(|o| d.resolve_only_dict(o))
            .and_then(|ol| d.dict_ref(&ol, b"First"))
        {
            let mut work = vec![first];
            while let Some(r) = work.pop() {
                if !seen_outlines.insert(r) || is_non_action(d, r) {
                    continue;
                }
                if let Some(next) = d.key_ref(r, b"Next") {
                    work.push(next);
                }
                if let Some(child) = d.key_ref(r, b"First") {
                    work.push(child);
                }
                if d.key(r, b"A").is_some()
                    && let Some(mut item) = d.get_only_dict(r)
                {
                    let (ch, cnt) = sw.sweep_action_key(d, &mut item, b"A");
                    n += cnt;
                    if ch {
                        d.set(r, Obj::Dict(item));
                    }
                }
            }
        }

        // AcroForm `/AA` and `/Fields` (skipping widgets already swept via page `/Annots` or removed).
        if let Some(af_obj) = cat.get(b"AcroForm").cloned() {
            let af_ref = d.resolve_ref(&af_obj);
            let skip_af = af_ref.is_some_and(|ar| !seen_af.insert(ar));
            if !skip_af && let Some(mut af) = d.resolve_only_dict(&af_obj) {
                let (mut af_changed, cnt) = sw.sweep_aa_key(d, &mut af);
                n += cnt;
                let mut fstack: Vec<Ref> = Vec::new();
                let mut seen_arrs: HashSet<Ref> = HashSet::new();
                let mut fields = resolve_array_once(d, af.get(b"Fields"), &mut seen_arrs);
                if !fields.is_empty() {
                    let (fields_changed, cnt) = sw.sweep_field_kids(d, &mut fields, &mut fstack, &mut seen_arrs, 0);
                    n += cnt;
                    if fields_changed {
                        af.set("Fields", Obj::Array(fields));
                        af_changed = true;
                    }
                }
                if af_changed {
                    cat_changed |= put_sub_safe(d, &mut cat, b"AcroForm", af_ref, af, true);
                }
                while let Some(r) = fstack.pop() {
                    if !seen_fields.insert(r) || is_non_action(d, r) {
                        continue;
                    }
                    if removed.contains(&r) || seen_annots.contains(&r) {
                        // Removed hybrid parents may be retained as containers in `scrub_form`;
                        // already-seen annots had `/A` and `/AA` swept via page `/Annots`. Still
                        // walk `/Kids` (including inline) so surviving descendants' actions are swept.
                        let mut kseen = HashSet::new();
                        let mut kids = resolve_array_once(d, d.key(r, b"Kids").as_ref(), &mut kseen);
                        if !kids.is_empty() {
                            let (kids_changed, cnt) = sw.sweep_field_kids(d, &mut kids, &mut fstack, &mut kseen, 0);
                            n += cnt;
                            if kids_changed
                                && let Some(mut fd) = d.get_only_dict(r)
                            {
                                fd.set("Kids", Obj::Array(kids));
                                d.set(r, Obj::Dict(fd));
                            }
                        }
                        continue;
                    }
                    if d.key(r, b"A").is_none() && d.key(r, b"AA").is_none() && d.key(r, b"Kids").is_none() {
                        continue;
                    }
                    let Some(mut fd) = d.get_only_dict(r) else { continue };
                    let mut kseen = HashSet::new();
                    let (ch, cnt) = sw.sweep_inline_field(d, &mut fd, &mut fstack, &mut kseen, 0);
                    n += cnt;
                    if ch {
                        d.set(r, Obj::Dict(fd));
                    }
                }
            }
        }

        // `/Names /JavaScript` name tree (uncapped read so large trees are never truncated on rewrite).
        if let Some(js_tree) = cat
            .get(b"Names")
            .and_then(|o| d.resolve_only_dict(o))
            .and_then(|names| names.get(b"JavaScript").cloned())
        {
            let entries = crate::pdf::trees::read_name_tree_obj(d, &js_tree);
            if !entries.is_empty() {
                let (mut kept, js_changed, count) = sw.sweep_kv_entries(d, entries);
                n += count;
                if js_changed {
                    let mut used_keys: HashSet<Vec<u8>> = HashSet::with_capacity(kept.len());
                    let mut next_suffix: HashMap<Vec<u8>, usize> = HashMap::new();
                    for (k, _) in &mut kept {
                        if !used_keys.insert(k.clone()) {
                            let i = next_suffix.entry(k.clone()).or_insert(2);
                            loop {
                                let cand = [k.as_slice(), format!(" ({i})").as_bytes()].concat();
                                *i += 1;
                                if used_keys.insert(cand.clone()) {
                                    *k = cand;
                                    break;
                                }
                            }
                        }
                    }
                    cat_changed |= put_names_child_safe(d, &mut cat, b"JavaScript", kept);
                }
            }
        }

        if cat_changed {
            d.set(cat_ref, Obj::Dict(cat));
        }
    }
    n
}
