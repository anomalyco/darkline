use super::content::Added;
use crate::edit::EditDoc;
use crate::edit::content::Operation;
use crate::pdf::{Dict, Obj, Ref};
use kurbo::Affine;
use std::collections::{HashMap, HashSet};

/// A resource entry the content no longer names: category, name, value.
pub(super) type Dropped = (&'static [u8], Vec<u8>, Obj);

/// Resource categories whose entries hold what's drawn: kept only while the content still names
/// them, so an original a redaction replaced (a form, a pattern, a soft mask) doesn't stay behind.
const PRUNED: [&[u8]; 6] = [b"XObject", b"Font", b"ExtGState", b"Pattern", b"Shading", b"Properties"];

/// The resource names `ops` uses, by category.
fn names_used(ops: &[Operation]) -> HashMap<&'static [u8], std::collections::HashSet<Vec<u8>>> {
    let mut used: HashMap<&'static [u8], std::collections::HashSet<Vec<u8>>> = HashMap::new();
    let mut add = |cat: &'static [u8], o: Option<&Obj>| {
        if let Some(n) = o.and_then(|x| x.as_name()) {
            used.entry(cat).or_default().insert(n.to_vec());
        }
    };
    for op in ops {
        let o = &op.operands;
        match op.operator.as_str() {
            "Tf" => add(b"Font", o.first()),
            "Do" => add(b"XObject", o.first()),
            "gs" => add(b"ExtGState", o.first()),
            "sh" => add(b"Shading", o.first()),
            "scn" | "SCN" => add(b"Pattern", o.last()),
            "BDC" | "DP" => add(b"Properties", o.get(1)),
            _ => {}
        }
    }
    used
}

/// Pick a resource name `{prefix}{n}` not present in `existing` or already allocated in `taken`
/// for `cat`. Keeps per-rewrite taken names so adding many copies stays linear.
pub(super) fn fresh_res_name(
    existing: &Dict,
    added: &[Added],
    taken: &mut HashMap<&'static [u8], HashSet<Vec<u8>>>,
    cat: &'static [u8],
    prefix: &str,
    start: u32,
) -> Vec<u8> {
    let names = taken.entry(cat).or_insert_with(|| {
        let mut names: HashSet<Vec<u8>> = existing.0.iter().map(|(k, _)| k.clone()).collect();
        for (c, n, _) in added {
            if *c == cat {
                names.insert(n.clone());
            }
        }
        names
    });
    for k in 0u64.. {
        let name = format!("{prefix}{}", u64::from(start) + k).into_bytes();
        if names.insert(name.clone()) {
            return name;
        }
    }
    unreachable!()
}

/// Resolve an optional `/Matrix` or `/FontMatrix` array (which may be indirect, with indirect
/// elements) to an `Affine`, defaulting to identity.
pub(super) fn dict_matrix(d: &EditDoc, dict: &Dict, key: &[u8]) -> Affine {
    d.dget(dict, key)
        .and_then(|m| m.as_array().cloned())
        .map(|a| a.iter().map(|x| d.resolve(x)).collect::<Vec<_>>())
        .and_then(|a| super::content::affine_of(&a))
        .unwrap_or(Affine::IDENTITY)
}

/// `res` (resolved) for the rewritten content `ops`, with `added` in, in the pruned categories
/// only what `ops`, `appearance` (the surviving annotations' appearance streams, which may
/// inherit this dictionary), or inheriting sub-streams (Form XObjects, tiling patterns, Type 3
/// fonts, soft-mask groups without their own `/Resources`) name. Also what was dropped: category,
/// name, value.
pub(super) fn prune_resources(d: &EditDoc, res: &Dict, ops: &[Operation], added: &[Added], appearance: &[Operation]) -> (Dict, Vec<Dropped>) {
    let mut used: std::collections::HashSet<Named> = std::collections::HashSet::new();
    for (cat, names) in names_used(ops) {
        for n in names {
            used.insert((cat, n));
        }
    }
    if !appearance.is_empty() {
        for (cat, names) in names_used(appearance) {
            for n in names {
                used.insert((cat, n));
            }
        }
    }
    let mut gone: Vec<Dropped> = Vec::new();
    let mut built: Vec<Option<Dict>> = (0..PRUNED.len()).map(|_| None).collect();
    let merged_owned = if added.is_empty() {
        None
    } else {
        let mut m = res.clone();
        for (i, &cat) in PRUNED.iter().enumerate() {
            if !added.iter().any(|(c, ..)| *c == cat) {
                continue;
            }
            let mut cd = d.dget(res, cat).and_then(|c| c.as_dict().cloned()).unwrap_or_default();
            for (c, n, r) in added.iter().filter(|(c, ..)| *c == cat) {
                let _ = c;
                if let Some(old) = cd.get(n)
                    && canonical_res_val(d, old) != Obj::Ref(*r)
                {
                    gone.push((cat, n.clone(), old.clone()));
                }
                cd.set(n.clone(), Obj::Ref(*r));
            }
            m.set(cat, Obj::Dict(cd.clone()));
            built[i] = Some(cd);
        }
        Some(m)
    };
    let merged = merged_owned.as_ref().unwrap_or(res);
    let mut sub_cache = HashMap::new();
    expand_inheriting(d, merged, &mut used, &mut sub_cache);
    // Keep only standard non-pruned /Resources entries (ISO 32000-1 Table 33) so a
    // self-referential /Resources dict (/XObject pointing to /Resources itself) cannot carry
    // retired top-level entries onto the rewritten page.
    let mut out = Dict::new();
    for keep_key in [b"ColorSpace".as_slice(), b"ProcSet"] {
        if let Some(v) = res.get(keep_key) {
            out.set(keep_key, v.clone());
        }
    }
    for (i, &cat) in PRUNED.iter().enumerate() {
        let cd = built[i].take().unwrap_or_else(|| d.dget(res, cat).and_then(|c| c.as_dict().cloned()).unwrap_or_default());
        let (kept, dropped): (Vec<_>, Vec<_>) = cd.0.into_iter().partition(|(k, _)| used.contains(&(cat, k.clone())));
        gone.extend(dropped.into_iter().map(|(k, v)| (cat, k, v)));
        if !kept.is_empty() {
            out.set(cat, Obj::Dict(Dict(kept)));
        }
    }
    (out, gone)
}

/// A resource's category and name.
pub(super) type Named = (&'static [u8], Vec<u8>);

/// What the rewritten pages dropped: the values each name had.
pub(super) type Retired = HashMap<Named, Vec<Obj>>;

/// The object as it is identified in `Retired`: the final `Ref` of an indirect chain, else the
/// value itself.
pub(super) fn canonical_res_val(d: &EditDoc, val: &Obj) -> Obj {
    d.resolve_ref(val).map(Obj::Ref).unwrap_or_else(|| val.clone())
}

/// Identity of a `/Resources` dictionary in the page tree: either an indirect object, or a direct
/// dictionary stored on a specific page or `/Pages` node.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum ResKey {
    Indirect(Ref),
    DirectOn(Ref),
}

/// Cached view of one `/Resources` dictionary for `retire`: the entries that matched `gone` when
/// first read, and the resolved dictionary for lazy inspection of inheriting sub-streams.
struct ResInfo {
    held: Vec<(Named, Obj)>,
    dict: Option<Dict>,
}

impl ResInfo {
    fn from_obj(d: &EditDoc, res_obj: &Obj, gone: &Retired) -> Self {
        let res = d.resolve(res_obj);
        let Some(res) = res.as_dict() else { return ResInfo { held: Vec::new(), dict: None } };
        let mut held = Vec::new();
        for cat in PRUNED {
            let Some(Obj::Dict(cd)) = res.get(cat).map(|c| d.resolve(c)) else { continue };
            for (name, val) in cd.0 {
                let key = (cat, name);
                if let Some(vs) = gone.get(&key) {
                    let val = canonical_res_val(d, &val);
                    if vs.contains(&val) {
                        held.push((key, val));
                    }
                }
            }
        }
        let dict = (!held.is_empty()).then(|| res.clone());
        ResInfo { held, dict }
    }
}

/// Find `page`'s inherited `/Resources` dictionary without re-cloning a parent's direct dictionary
/// on every child page. `parent_res` caches the resolved key for each ancestor `/Pages` node.
fn find_resources(
    d: &EditDoc,
    page: Ref,
    parent_res: &mut HashMap<Ref, Option<ResKey>>,
    shared: &mut HashMap<ResKey, ResInfo>,
    gone: &Retired,
) -> Option<ResKey> {
    if let Some(v) = d.key(page, b"Resources")
        && !matches!(v, Obj::Null)
    {
        let key = match &v {
            Obj::Ref(r) => ResKey::Indirect(*r),
            _ => ResKey::DirectOn(page),
        };
        shared.entry(key).or_insert_with(|| ResInfo::from_obj(d, &v, gone));
        return Some(key);
    }
    let mut cur = d.key(page, b"Parent")?.as_ref()?;
    let mut trail = Vec::new();
    let mut found = None;
    for _ in 0..64 {
        if let Some(&cached) = parent_res.get(&cur) {
            found = cached;
            break;
        }
        trail.push(cur);
        if let Some(v) = d.key(cur, b"Resources")
            && !matches!(v, Obj::Null)
        {
            let key = match &v {
                Obj::Ref(r) => ResKey::Indirect(*r),
                _ => ResKey::DirectOn(cur),
            };
            shared.entry(key).or_insert_with(|| ResInfo::from_obj(d, &v, gone));
            found = Some(key);
            break;
        }
        let Some(next) = d.key(cur, b"Parent").and_then(|p| p.as_ref()) else { break };
        if trail.contains(&next) {
            break;
        }
        cur = next;
    }
    for anc in trail {
        parent_res.insert(anc, found);
    }
    found
}

/// Resource names the rewritten pages no longer use (`gone`): taken out of every resources
/// dictionary in the document that maps them to the same thing, unless a page's content (or an
/// inheriting appearance stream, Form XObject, Type 3 font, or soft-mask group) still uses one,
/// so what they held leaves the file. Once, after every page is rewritten (those have dictionaries
/// of their own by then), each shared dictionary read once: asked page by page and name by name,
/// 100 pages sharing one dictionary took 10 s, and twice the pages 13 times as long.
pub(super) fn retire(d: &mut EditDoc, mut gone: Retired) {
    if gone.is_empty() {
        return;
    }
    let mut parent_res: HashMap<Ref, Option<ResKey>> = HashMap::new();
    let mut shared: HashMap<ResKey, ResInfo> = HashMap::new();
    let mut sub_cache: HashMap<(&'static [u8], Ref), Vec<Named>> = HashMap::new();
    let mut seen = std::collections::HashSet::new();
    for i in 0..d.page_count() {
        if gone.is_empty() {
            return;
        }
        let Ok(page) = d.page(i) else { continue };
        if !seen.insert(page) {
            continue;
        }
        d.relax(i);
        let Some(res_key) = find_resources(d, page, &mut parent_res, &mut shared, &gone) else { continue };
        let Some(info) = shared.get_mut(&res_key) else { continue };
        info.held.retain(|(k, v)| gone.get(k).is_some_and(|vs| vs.contains(v)));
        if info.held.is_empty() {
            info.dict = None;
            continue;
        }
        let mut used: std::collections::HashSet<Named> = std::collections::HashSet::new();
        scan_used_names(&page_content(d, page), &mut used);
        scan_inheriting_appearances(d, page, &mut used);
        let needs_expand = info.held.iter().any(|(k, _)| !used.contains(k));
        if needs_expand
            && let Some(res_dict) = &info.dict
        {
            expand_inheriting(d, res_dict, &mut used, &mut sub_cache);
        }
        // This page's value of each stays; another dictionary's under the same name may go.
        for (key, val) in &info.held {
            if !used.contains(key) {
                continue;
            }
            if let Some(vals) = gone.get_mut(key) {
                vals.retain(|v| v != val);
                if vals.is_empty() {
                    gone.remove(key);
                }
            }
        }
    }
    if gone.is_empty() {
        return;
    }
    // Every resources dictionary in the document: all sources' page trees, the active catalog,
    // and every active page (including unlinked copies made by `pages::copy`).
    let mut stack = Vec::new();
    if let Some(root) = d.catalog().and_then(|c| c.get(b"Pages").and_then(|p| p.as_ref())) {
        stack.push(root);
    }
    for s in 0..d.sources.len() {
        let root = d.sources[s].root();
        if let Some(pages) = d.get_dict(root).and_then(|c| c.get(b"Pages").and_then(|p| p.as_ref())) {
            stack.push(pages);
        }
    }
    for i in 0..d.page_count() {
        if let Ok(page) = d.page(i) {
            stack.push(page);
        }
    }
    let mut seen = std::collections::HashSet::new();
    let mut done_res = std::collections::HashSet::new();
    let mut done_cat: std::collections::HashSet<(&'static [u8], Ref)> = std::collections::HashSet::new();
    while let Some(n) = stack.pop() {
        if !seen.insert(n) || seen.len() > 1_000_000 {
            continue;
        }
        let Some(nd) = d.get_dict(n) else { continue };
        if let Some(Obj::Array(kids)) = nd.get(b"Kids").map(|k| d.resolve(k)) {
            stack.extend(kids.iter().filter_map(|k| k.as_ref()));
        }
        if let Some(parent) = nd.get(b"Parent").and_then(|p| p.as_ref()) {
            stack.push(parent);
        }
        let Some(res_obj) = nd.get(b"Resources").cloned() else { continue };
        if res_obj.as_ref().is_some_and(|r| !done_res.insert(r)) {
            continue;
        }
        let Some(res_snap) = d.resolve(&res_obj).as_dict().cloned() else { continue };
        let mut direct_updates: Vec<(&'static [u8], Dict)> = Vec::new();
        for cat in PRUNED {
            let Some(cat_obj) = res_snap.get(cat).cloned() else { continue };
            if cat_obj.as_ref().is_some_and(|r| !done_cat.insert((cat, r))) {
                continue;
            }
            let Some(mut cd) = d.resolve(&cat_obj).as_dict().cloned() else { continue };
            let had = cd.0.len();
            cd.0.retain(|(name, val)| match gone.get(&(cat, name.clone())) {
                Some(vs) => !vs.contains(&canonical_res_val(d, val)),
                None => true,
            });
            if cd.0.len() == had {
                continue;
            }
            match cat_obj {
                Obj::Ref(r) => d.set(r, Obj::Dict(cd)),
                _ => direct_updates.push((cat, cd)),
            }
        }
        if !direct_updates.is_empty() {
            // Re-read `res_obj` and `n` from `d` so an indirect `cat_obj` aliased with `res_obj`
            // or `n` doesn't get overwritten by a pre-loop snapshot.
            let mut res = d.resolve(&res_obj).as_dict().cloned().unwrap_or_default();
            for (cat, cd) in direct_updates {
                res.set(cat, Obj::Dict(cd));
            }
            match res_obj {
                Obj::Ref(r) => d.set(r, Obj::Dict(res)),
                _ => {
                    let mut nd = d.get_dict(n).unwrap_or_default();
                    nd.set("Resources", Obj::Dict(res));
                    d.set(n, Obj::Dict(nd));
                }
            }
        }
    }
}

/// Retire resource entry `name` in category `XObject` whose resource value is `val`: taken out of
/// every resources dictionary in the document that maps the name to the same object, unless a
/// page still uses it (as a redaction's pruned resources are, [`retire`]).
pub(crate) fn retire_xobject(d: &mut EditDoc, name: Vec<u8>, val: Obj) {
    let mut gone = Retired::new();
    let val = canonical_res_val(d, &val);
    gone.insert((b"XObject", name), vec![val]);
    retire(d, gone);
}

/// Scan surviving annotations' `/AP` streams on `page` that omit their own `/Resources` (and thus
/// inherit the page's `/Resources`).
fn scan_inheriting_appearances(d: &EditDoc, page: Ref, out: &mut std::collections::HashSet<Named>) {
    fn walk(d: &EditDoc, o: &Obj, out: &mut std::collections::HashSet<Named>, depth: usize) {
        if depth > 4 {
            return;
        }
        match o {
            Obj::Stream(s) => {
                if d.dget(&s.dict, b"Resources").is_none()
                    && let Some(bytes) = d.stream_decoded(s)
                {
                    scan_used_names(&bytes, out);
                }
            }
            Obj::Dict(m) => {
                for (_, v) in &m.0 {
                    walk(d, &d.resolve(v), out, depth + 1);
                }
            }
            _ => {}
        }
    }
    let Some(annots) = d.key(page, b"Annots").map(|a| d.resolve(&a)) else { return };
    let Some(list) = annots.as_array() else { return };
    for a in list.iter().take(1_000) {
        let Some(ad) = d.resolve(a).as_dict().cloned() else { continue };
        let Some(ap) = d.dget(&ad, b"AP").and_then(|o| o.as_dict().cloned()) else { continue };
        for k in [b"N".as_slice(), b"R", b"D"] {
            if let Some(v) = ap.get(k) {
                walk(d, &d.resolve(v), out, 0);
            }
        }
    }
}

/// Transitively add resource names used by inheriting sub-streams referenced in `used`: Form
/// XObjects, tiling patterns, Type 3 font `/CharProcs`, and ExtGState `/SMask /G` groups that
/// omit `/Resources`.
fn expand_inheriting(d: &EditDoc, res: &Dict, used: &mut std::collections::HashSet<Named>, cache: &mut HashMap<(&'static [u8], Ref), Vec<Named>>) {
    let mut queue: Vec<Named> = used.iter().filter(|(cat, _)| matches!(*cat, b"XObject" | b"Font" | b"ExtGState" | b"Pattern")).cloned().collect();
    if queue.is_empty() {
        return;
    }
    let mut visited: std::collections::HashSet<Named> = queue.iter().cloned().collect();
    let mut cat_dicts: [Option<Dict>; 4] = [None, None, None, None];
    let mut cat_loaded = [false; 4];
    let mut steps = 0usize;
    while let Some((cat, name)) = queue.pop() {
        steps += 1;
        if steps > 1024 {
            break;
        }
        let slot = match cat {
            b"XObject" => 0,
            b"Font" => 1,
            b"ExtGState" => 2,
            b"Pattern" => 3,
            _ => continue,
        };
        if !cat_loaded[slot] {
            cat_loaded[slot] = true;
            cat_dicts[slot] = d.dget(res, cat).and_then(|c| c.as_dict().cloned());
        }
        let Some(cd) = &cat_dicts[slot] else { continue };
        let Some(entry) = cd.get(&name) else { continue };
        let found: Vec<Named> = match d.resolve_ref(entry) {
            Some(r) => cache.entry((cat, r)).or_insert_with(|| inheriting_sub_names(d, cat, entry)).clone(),
            None => inheriting_sub_names(d, cat, entry),
        };
        for item in found {
            used.insert(item.clone());
            if matches!(item.0, b"XObject" | b"Font" | b"ExtGState" | b"Pattern") && visited.insert(item.clone()) {
                queue.push(item);
            }
        }
    }
}

/// Direct resource names drawn by an inheriting sub-stream entry (`XObject` Form, `Pattern` tiling
/// cell, `Font` Type 3, or `ExtGState` `/SMask /G`) when it omits its own `/Resources`.
fn inheriting_sub_names(d: &EditDoc, cat: &[u8], entry: &Obj) -> Vec<Named> {
    let mut out = std::collections::HashSet::new();
    match (cat, d.resolve(entry)) {
        (b"XObject", Obj::Stream(s)) => {
            if s.dict.name(b"Subtype") == Some(b"Form")
                && d.dget(&s.dict, b"Resources").is_none()
                && let Some(bytes) = d.stream_decoded(&s)
            {
                scan_used_names(&bytes, &mut out);
            }
        }
        (b"Font", Obj::Dict(fd)) => {
            if fd.name(b"Subtype") == Some(b"Type3")
                && d.dget(&fd, b"Resources").is_none()
                && let Some(procs) = d.dget(&fd, b"CharProcs").and_then(|p| p.as_dict().cloned())
            {
                for (_, pv) in &procs.0 {
                    if let Obj::Stream(ps) = d.resolve(pv)
                        && d.dget(&ps.dict, b"Resources").is_none()
                        && let Some(bytes) = d.stream_decoded(&ps)
                    {
                        scan_used_names(&bytes, &mut out);
                    }
                }
            }
        }
        (b"ExtGState", Obj::Dict(eg)) => {
            if let Some(sm) = d.dget(&eg, b"SMask").and_then(|s| s.as_dict().cloned())
                && let Some(Obj::Stream(g)) = d.dget(&sm, b"G")
                && d.dget(&g.dict, b"Resources").is_none()
                && let Some(bytes) = d.stream_decoded(&g)
            {
                scan_used_names(&bytes, &mut out);
            }
        }
        (b"Pattern", Obj::Stream(s)) => {
            if s.dict.get(b"PatternType").and_then(|t| t.as_f64()) == Some(1.0)
                && d.dget(&s.dict, b"Resources").is_none()
                && let Some(bytes) = d.stream_decoded(&s)
            {
                scan_used_names(&bytes, &mut out);
            }
        }
        _ => {}
    }
    out.into_iter().collect()
}

/// A page's content, its streams decoded and joined.
fn page_content(d: &EditDoc, page: Ref) -> Vec<u8> {
    let parts: Vec<Obj> = match d.get_dict(page).and_then(|p| p.get(b"Contents").map(|c| d.resolve(c))) {
        Some(Obj::Array(a)) => a,
        Some(s @ Obj::Stream(_)) => vec![s],
        _ => vec![],
    };
    let mut out = Vec::new();
    for p in parts {
        if let Obj::Stream(s) = d.resolve(&p) {
            out.extend(d.stream_decoded(&s).unwrap_or_default());
            out.push(b'\n');
        }
    }
    out
}

/// Decode a PDF name token's `#XX` hex escapes, matching `hayro-syntax`.
fn decode_pdf_name(raw: &[u8]) -> Vec<u8> {
    let hex = |b: Option<&u8>| b.and_then(|b| (*b as char).to_digit(16)).map(|v| v as u8);
    let mut name = Vec::with_capacity(raw.len());
    let mut k = 0;
    while k < raw.len() {
        match (raw[k], hex(raw.get(k + 1)), hex(raw.get(k + 2))) {
            (b'#', Some(a), Some(b)) => {
                name.push(a << 4 | b);
                k += 3;
            }
            (c, ..) => {
                name.push(c);
                k += 1;
            }
        }
    }
    name
}

/// Lex a PDF content stream without building an AST and record `(category, name)` for every
/// resource-consuming operator (`Tf`, `Do`, `gs`, `sh`, `scn`/`SCN`, `BDC`/`DP`). Skips literal
/// strings, hex strings, comments, inline dictionaries/arrays, and inline image bodies (`BI..EI`)
/// so `/Name` bytes inside text or comments never keep a retired resource alive.
fn scan_used_names(content: &[u8], out: &mut std::collections::HashSet<Named>) {
    let ws = |b: u8| matches!(b, 0 | b' ' | b'\t' | b'\n' | b'\r' | 0x0c);
    let delim = |b: u8| matches!(b, b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%');
    let mut args: Vec<Option<&[u8]>> = Vec::with_capacity(8);
    let mut nest = 0usize;
    let mut i = 0;
    while i < content.len() {
        let b = content[i];
        if ws(b) {
            i += 1;
            continue;
        }
        match b {
            b'%' => {
                i += 1;
                while i < content.len() && !matches!(content[i], b'\n' | b'\r') {
                    i += 1;
                }
            }
            b'(' => {
                i += 1;
                let mut depth = 1usize;
                while i < content.len() && depth > 0 {
                    match content[i] {
                        b'\\' => i = (i + 2).min(content.len()),
                        b'(' => {
                            depth += 1;
                            i += 1;
                        }
                        b')' => {
                            depth -= 1;
                            i += 1;
                        }
                        _ => i += 1,
                    }
                }
                if nest == 0 {
                    args.push(None);
                }
            }
            b'<' if content.get(i + 1) == Some(&b'<') => {
                if nest == 0 {
                    args.push(None);
                }
                nest += 1;
                i += 2;
            }
            b'<' => {
                i += 1;
                while i < content.len() && content[i] != b'>' {
                    i += 1;
                }
                if i < content.len() {
                    i += 1;
                }
                if nest == 0 {
                    args.push(None);
                }
            }
            b'>' if content.get(i + 1) == Some(&b'>') => {
                nest = nest.saturating_sub(1);
                i += 2;
            }
            b'[' => {
                if nest == 0 {
                    args.push(None);
                }
                nest += 1;
                i += 1;
            }
            b']' => {
                nest = nest.saturating_sub(1);
                i += 1;
            }
            b'/' => {
                i += 1;
                let s = i;
                while i < content.len() && !ws(content[i]) && !delim(content[i]) {
                    i += 1;
                }
                if nest == 0 {
                    args.push(Some(&content[s..i]));
                }
            }
            b')' | b'>' | b'{' | b'}' => i += 1,
            _ => {
                let s = i;
                while i < content.len() && !ws(content[i]) && !delim(content[i]) {
                    i += 1;
                }
                if nest > 0 {
                    continue;
                }
                let word = &content[s..i];
                if matches!(word[0], b'0'..=b'9' | b'+' | b'-' | b'.') || matches!(word, b"true" | b"false" | b"null") {
                    args.push(None);
                } else if word == b"BI" {
                    // Skip inline image dict (`BI..ID`) and binary payload (`ID..EI`).
                    let mut j = i;
                    let mut found_id = false;
                    while j + 2 <= content.len() {
                        if &content[j..j + 2] == b"ID"
                            && (j == i || ws(content[j - 1]) || delim(content[j - 1]))
                            && content.get(j + 2).is_some_and(|&c| ws(c))
                        {
                            j += 3;
                            found_id = true;
                            break;
                        }
                        j += 1;
                    }
                    if !found_id {
                        j = i;
                    }
                    let end = loop {
                        if j + 2 > content.len() {
                            break content.len();
                        }
                        if &content[j..j + 2] == b"EI" && j > 0 && ws(content[j - 1]) && content.get(j + 2).is_none_or(|&c| ws(c) || delim(c)) {
                            break j + 2;
                        }
                        j += 1;
                    };
                    i = end;
                    args.clear();
                } else {
                    match word {
                        b"Tf" => {
                            if let Some(Some(n)) = args.first() {
                                out.insert((b"Font", decode_pdf_name(n)));
                            }
                        }
                        b"Do" => {
                            if let Some(Some(n)) = args.first() {
                                out.insert((b"XObject", decode_pdf_name(n)));
                            }
                        }
                        b"gs" => {
                            if let Some(Some(n)) = args.first() {
                                out.insert((b"ExtGState", decode_pdf_name(n)));
                            }
                        }
                        b"sh" => {
                            if let Some(Some(n)) = args.first() {
                                out.insert((b"Shading", decode_pdf_name(n)));
                            }
                        }
                        b"scn" | b"SCN" => {
                            if let Some(Some(n)) = args.last() {
                                out.insert((b"Pattern", decode_pdf_name(n)));
                            }
                        }
                        b"BDC" | b"DP" => {
                            if let Some(Some(n)) = args.get(1) {
                                out.insert((b"Properties", decode_pdf_name(n)));
                            }
                        }
                        _ => {}
                    }
                    args.clear();
                }
            }
        }
    }
}

/// Whether `target` (an image `Ref`) is still reachable anywhere from page `pid`'s `/Resources`
/// graph (through Form XObjects, tiling patterns, Type 3 fonts, and ExtGState `/SMask` groups).
/// Used to guard the fallback path so a stale ref already replaced on `pid` never mutates a shared
/// image still used by another page.
pub(super) fn ref_reachable_from_page(d: &EditDoc, pid: Ref, target: Ref) -> bool {
    let Some(res_obj) = d.inherited(pid, b"Resources") else { return false };
    let Some(res) = d.resolve(&res_obj).as_dict().cloned() else { return false };
    let mut stack = vec![res];
    let mut seen: HashSet<Ref> = HashSet::new();
    let mut seen_res: HashSet<Ref> = HashSet::new();
    let mut seen_g: HashSet<Ref> = HashSet::new();
    if let Some(r) = d.resolve_ref(&res_obj) {
        seen_res.insert(r);
    }
    let mut steps = 0usize;
    while let Some(res) = stack.pop() {
        steps += 1;
        if steps > 4096 {
            break;
        }
        if let Some(xo) = d.dget(&res, b"XObject").and_then(|o| o.as_dict().cloned()) {
            for (_, v) in xo.iter() {
                let r = d.resolve_ref(v);
                if r == Some(target) {
                    return true;
                }
                if r.is_some_and(|r| !seen.insert(r)) {
                    continue;
                }
                if let Obj::Stream(s) = d.resolve(v)
                    && s.dict.name(b"Subtype") == Some(b"Form")
                    && let Some(fres_obj) = s.dict.get(b"Resources").filter(|o| !matches!(o, Obj::Null))
                {
                    let fresh = match d.resolve_ref(fres_obj) {
                        Some(r) => seen_res.insert(r),
                        None => true,
                    };
                    if fresh
                        && let Some(fres) = d.resolve(fres_obj).as_dict().cloned()
                    {
                        stack.push(fres);
                    }
                }
            }
        }
        if let Some(patterns) = d.dget(&res, b"Pattern").and_then(|o| o.as_dict().cloned()) {
            for (_, v) in patterns.iter() {
                if d.resolve_ref(v).is_some_and(|r| !seen.insert(r)) {
                    continue;
                }
                if let Obj::Stream(s) = d.resolve(v)
                    && s.dict.get(b"PatternType").and_then(|t| t.as_f64()) == Some(1.0)
                    && let Some(pres_obj) = s.dict.get(b"Resources").filter(|o| !matches!(o, Obj::Null))
                {
                    let fresh = match d.resolve_ref(pres_obj) {
                        Some(r) => seen_res.insert(r),
                        None => true,
                    };
                    if fresh
                        && let Some(pres) = d.resolve(pres_obj).as_dict().cloned()
                    {
                        stack.push(pres);
                    }
                }
            }
        }
        if let Some(fonts) = d.dget(&res, b"Font").and_then(|o| o.as_dict().cloned()) {
            for (_, v) in fonts.iter() {
                if d.resolve_ref(v).is_some_and(|r| !seen.insert(r)) {
                    continue;
                }
                if let Obj::Dict(fd) = d.resolve(v)
                    && fd.name(b"Subtype") == Some(b"Type3")
                    && let Some(fres_obj) = fd.get(b"Resources").filter(|o| !matches!(o, Obj::Null))
                {
                    let fresh = match d.resolve_ref(fres_obj) {
                        Some(r) => seen_res.insert(r),
                        None => true,
                    };
                    if fresh
                        && let Some(fres) = d.resolve(fres_obj).as_dict().cloned()
                    {
                        stack.push(fres);
                    }
                }
            }
        }
        if let Some(egs) = d.dget(&res, b"ExtGState").and_then(|o| o.as_dict().cloned()) {
            for (_, v) in egs.iter() {
                if d.resolve_ref(v).is_some_and(|r| !seen.insert(r)) {
                    continue;
                }
                if let Obj::Dict(eg) = d.resolve(v)
                    && let Some(sm) = d.dget(&eg, b"SMask").and_then(|o| o.as_dict().cloned())
                    && let Some(raw_g) = sm.get(b"G")
                {
                    let fresh_g = match d.resolve_ref(raw_g) {
                        Some(r) => seen_g.insert(r),
                        None => true,
                    };
                    if fresh_g
                        && let Obj::Stream(g) = d.resolve(raw_g)
                        && let Some(gres_obj) = g.dict.get(b"Resources").filter(|o| !matches!(o, Obj::Null))
                    {
                        let fresh = match d.resolve_ref(gres_obj) {
                            Some(r) => seen_res.insert(r),
                            None => true,
                        };
                        if fresh
                            && let Some(gres) = d.resolve(gres_obj).as_dict().cloned()
                        {
                            stack.push(gres);
                        }
                    }
                }
            }
        }
    }
    false
}
