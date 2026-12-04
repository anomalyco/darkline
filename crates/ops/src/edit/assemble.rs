//! Planning a document made of picked pages: a save-time overlay with the new catalog, page tree,
//! outline, form fields, layers and attachment list, and the set of objects left out (pages not
//! kept, their annotations, links into them). The writer then copies only what the kept pages
//! reach, as stored.

use super::{EditDoc, OutlineMode, Pick};
use crate::pdf::{Dict, Obj, Ref};
use crate::util::{decode_text, encode_text};
use reader_core::Result;
use std::collections::{HashMap, HashSet};

pub struct Plan {
    pub objs: HashMap<Ref, Obj>,
    pub drop: HashSet<Ref>,
    pub root: Ref,
    pub info: Option<Ref>,
    pub warnings: Vec<String>,
}

struct Src {
    all: HashSet<Ref>,
    /// Source page -> its first copy in the output (the same reference).
    kept: HashSet<Ref>,
    annot_page: HashMap<Ref, Ref>,
    names: Option<HashMap<Vec<u8>, Obj>>,
}

pub(super) struct Ctx<'a> {
    pub(super) d: &'a EditDoc,
    srcs: Vec<Src>,
    objs: HashMap<Ref, Obj>,
    next: u32,
}

impl<'a> Ctx<'a> {
    /// Destinations of `d`'s sources, read outside a plan (`outline::read`).
    pub(super) fn new(d: &'a EditDoc) -> Ctx<'a> {
        let srcs = d.sources.iter().map(|_| Src { all: HashSet::new(), kept: HashSet::new(), annot_page: HashMap::new(), names: None }).collect();
        Ctx { d, srcs, objs: HashMap::new(), next: 0 }
    }

    fn add(&mut self, o: Obj) -> Ref {
        let r = Ref::new_obj(self.next);
        self.next += 1;
        self.objs.insert(r, o);
        r
    }

    fn name_tree(&self, node: &Obj, out: &mut Vec<(Vec<u8>, Obj)>) {
        let mut stack = vec![(node.clone(), 0)];
        let mut seen = HashSet::new();
        while let Some((n, depth)) = stack.pop() {
            if depth > 32 {
                continue;
            }
            if let Obj::Ref(r) = n
                && !seen.insert(r)
            {
                continue;
            }
            let Some(d) = self.d.resolve(&n).as_dict().cloned() else { continue };
            if let Some(Obj::Array(a)) = self.d.dget(&d, b"Names") {
                for pair in a.chunks(2) {
                    if let [k, v] = pair
                        && let Obj::Str(k) = self.d.resolve(k)
                    {
                        out.push((k, v.clone()));
                    }
                }
            }
            if let Some(Obj::Array(kids)) = self.d.dget(&d, b"Kids") {
                stack.extend(kids.into_iter().rev().map(|k| (k, depth + 1)));
            }
        }
    }

    fn names(&mut self, s: usize) -> &HashMap<Vec<u8>, Obj> {
        if self.srcs[s].names.is_none() {
            let mut out = HashMap::new();
            let cat = self.d.get_dict(self.d.sources[s].root()).unwrap_or_default();
            if let Some(Obj::Dict(dests)) = self.d.dget(&cat, b"Dests") {
                for (k, v) in dests.iter() {
                    out.insert(k.clone(), v.clone());
                }
            }
            if let Some(Obj::Dict(n)) = self.d.dget(&cat, b"Names")
                && let Some(tree) = n.get(b"Dests")
            {
                let mut v = Vec::new();
                self.name_tree(tree, &mut v);
                out.extend(v);
            }
            self.srcs[s].names = Some(out);
        }
        self.srcs[s].names.as_ref().unwrap()
    }

    /// A destination as an explicit array (names looked up, `/D` dictionaries opened).
    fn explicit(&mut self, s: usize, o: &Obj, depth: usize) -> Option<Vec<Obj>> {
        if depth > 4 {
            return None;
        }
        match self.d.resolve(o) {
            Obj::Array(a) => Some(a),
            Obj::Str(n) | Obj::Name(n) => {
                let v = self.names(s).get(&n).cloned()?;
                self.explicit(s, &v, depth + 1)
            }
            Obj::Dict(d) => d.get(b"D").cloned().and_then(|x| self.explicit(s, &x, depth + 1)),
            _ => None,
        }
    }

    /// Where a link or outline item goes inside its document: `Some(Some(page))`, `Some(None)`
    /// for a destination that resolves to nothing, `None` when it isn't a go-to.
    pub(super) fn target(&mut self, s: usize, d: &Dict) -> Option<Option<(Ref, Vec<Obj>)>> {
        if let Some(dest) = d.get(b"Dest").cloned() {
            return Some(self.explicit(s, &dest, 0).and_then(|e| Some((e.first()?.as_ref()?, e))));
        }
        let a = self.d.dget(d, b"A")?.as_dict()?.clone();
        if a.name(b"S") != Some(b"GoTo") {
            return None;
        }
        Some(a.get(b"D").cloned().and_then(|x| self.explicit(s, &x, 0)).and_then(|e| Some((e.first()?.as_ref()?, e))))
    }
}

struct OItem {
    title: Obj,
    target: Option<(Vec<u8>, Obj)>,
    open: bool,
    extra: Vec<(Vec<u8>, Obj)>,
    children: Vec<OItem>,
}

fn read_outline(c: &mut Ctx, s: usize, first: Option<Ref>, depth: usize, seen: &mut HashSet<Ref>, budget: &mut usize) -> Vec<OItem> {
    let mut out = Vec::new();
    let mut cur = first;
    while let Some(r) = cur {
        if depth > 64 || *budget == 0 || !seen.insert(r) {
            break;
        }
        *budget -= 1;
        let Some(d) = c.d.get_dict(r) else { break };
        let children = read_outline(c, s, d.get(b"First").and_then(|f| f.as_ref()), depth + 1, seen, budget);
        let mut elsewhere = false;
        let target = match c.target(s, &d) {
            Some(Some((p, e))) if c.srcs.get(p.src as usize).is_some_and(|x| x.kept.contains(&p)) => Some((b"Dest".to_vec(), Obj::Array(e))),
            Some(_) => {
                elsewhere = true;
                None
            }
            None => d.get(b"A").map(|a| (b"A".to_vec(), a.clone())),
        };
        let open = d.get(b"Count").and_then(|n| n.as_f64()).is_some_and(|n| n > 0.0);
        let extra = [b"C".as_slice(), b"F"].iter().filter_map(|k| d.get(k).map(|v| (k.to_vec(), v.clone()))).collect();
        if target.is_none() && elsewhere {
            // An entry for a page left out: its kept children take its place.
            out.extend(children);
        } else if target.is_some() || !children.is_empty() {
            out.push(OItem { title: d.get(b"Title").cloned().unwrap_or(Obj::Str(vec![])), target, open, extra, children });
        }
        cur = d.get(b"Next").and_then(|n| n.as_ref());
    }
    out
}

fn visible(items: &[OItem]) -> i64 {
    items.iter().map(|i| 1 + if i.open { visible(&i.children) } else { 0 }).sum()
}

fn write_outline(c: &mut Ctx, items: Vec<OItem>, parent: Ref) -> Option<(Ref, Ref)> {
    let ids: Vec<Ref> = items.iter().map(|_| c.add(Obj::Null)).collect();
    for (i, item) in items.into_iter().enumerate() {
        let mut d = Dict::new();
        d.set("Title", item.title);
        d.set("Parent", parent);
        if i > 0 {
            d.set("Prev", ids[i - 1]);
        }
        if i + 1 < ids.len() {
            d.set("Next", ids[i + 1]);
        }
        if let Some((k, v)) = item.target {
            d.set(k, v);
        }
        for (k, v) in item.extra {
            d.set(k, v);
        }
        let n = visible(&item.children);
        let open = item.open;
        if let Some((f, l)) = write_outline(c, item.children, ids[i]) {
            d.set("First", f);
            d.set("Last", l);
            d.set("Count", Obj::Int(if open { n } else { -n }));
        }
        c.objs.insert(ids[i], Obj::Dict(d));
    }
    Some((*ids.first()?, *ids.last()?))
}

fn field_has(d: &EditDoc, r: Ref, kept: &HashSet<Ref>, depth: usize) -> bool {
    if depth > 32 {
        return false;
    }
    if kept.contains(&r) {
        return true;
    }
    let Some(f) = d.get_dict(r) else { return false };
    match d.dget(&f, b"Kids") {
        Some(Obj::Array(k)) => k.iter().filter_map(|x| x.as_ref()).any(|x| field_has(d, x, kept, depth + 1)),
        _ => false,
    }
}

#[allow(clippy::needless_range_loop)]
pub fn plan(d: &EditDoc) -> Result<Plan> {
    let picks: Vec<Pick> = d.picks();
    let o = d.st.assemble.clone();
    let mut c = Ctx { d, srcs: Vec::new(), objs: HashMap::new(), next: d.st.next };
    let mut warnings = Vec::new();
    for si in 0..d.sources.len() {
        let all: HashSet<Ref> = d.source_pages(si).iter().copied().collect();
        c.srcs.push(Src { all, kept: HashSet::new(), annot_page: HashMap::new(), names: None });
    }
    for p in &picks {
        let r = d.source_pages(p.source)[p.page];
        c.srcs[p.source].kept.insert(r);
    }
    // Annotations by page (to leave out those of pages not kept).
    for si in 0..d.sources.len() {
        for (i, &p) in d.source_pages(si).iter().enumerate() {
            d.relax(i);
            if let Some(pd) = d.get_dict(p)
                && let Some(Obj::Array(a)) = d.dget(&pd, b"Annots")
            {
                for r in a.iter().filter_map(|x| x.as_ref()) {
                    c.srcs[si].annot_page.insert(r, p);
                }
            }
        }
    }
    let mut drop: HashSet<Ref> = HashSet::new();
    for s in &c.srcs {
        drop.extend(s.all.iter().filter(|p| !s.kept.contains(p)));
        drop.extend(s.annot_page.iter().filter(|(_, p)| !s.kept.contains(p)).map(|(a, _)| *a));
    }
    let pages_root = c.add(Obj::Null);
    let mut kids = Vec::new();
    let mut first_page_of: HashMap<usize, Ref> = HashMap::new();
    let mut emitted: HashSet<Ref> = HashSet::new();
    let mut dup_widgets = false;
    let mut heads: HashMap<Ref, Ref> = HashMap::new();
    for (i, p) in picks.iter().enumerate() {
        d.relax(i);
        let src_page = d.source_pages(p.source)[p.page];
        let first = emitted.insert(src_page);
        // A page picked again keeps its widgets on the copy first in the list (`pages::widgets_to_first`).
        let orig = d.st.copy_of.get(&src_page).copied().unwrap_or(src_page);
        match heads.get(&orig) {
            Some(&head) => dup_widgets |= d.get_dict(head).and_then(|hd| d.dget(&hd, b"Annots")).and_then(|a| a.as_array().cloned()).is_some_and(|a| a.iter().any(|x| super::pages::is_widget(d, x))),
            None => {
                heads.insert(orig, src_page);
            }
        }
        let mut pd = d.get_dict(src_page).unwrap_or_default();
        for k in [b"Parent".as_slice(), b"B", b"StructParents"] {
            pd.remove(k);
        }
        for key in [b"Resources".as_slice(), b"MediaBox", b"CropBox"] {
            if !pd.has(key)
                && let Some(v) = d.inherited(src_page, key)
            {
                pd.set(key, v);
            }
        }
        if !pd.has(b"Resources") {
            pd.set("Resources", Obj::Dict(Dict::new()));
        }
        let rot = d.inherited(src_page, b"Rotate").and_then(|r| d.resolve(&r).as_f64()).unwrap_or(0.0) as i32 + p.rotate;
        pd.remove(b"Rotate");
        if rot.rem_euclid(360) != 0 {
            pd.set("Rotate", Obj::Int(rot.rem_euclid(360) as i64));
        }
        let me = if first { src_page } else { c.add(Obj::Null) };
        let annots = d.dget(&pd, b"Annots").and_then(|a| a.as_array().cloned()).unwrap_or_default();
        let mut list = Vec::new();
        for a in annots {
            let Some(ad) = d.resolve(&a).as_dict().cloned() else { continue };
            let is_link = ad.name(b"Subtype") == Some(b"Link");
            let target = c.target(p.source, &ad);
            if is_link && let Some(t) = &target {
                // A link into a page that isn't kept goes nowhere: leave it out.
                if t.as_ref().is_none_or(|(tp, _)| !c.srcs[p.source].kept.contains(tp)) {
                    if let Some(r) = a.as_ref() {
                        drop.insert(r);
                    }
                    continue;
                }
            }
            // Named destinations become explicit, so they survive without the names tree.
            let mut nd = ad.clone();
            let mut changed = false;
            if let Some(Some((_, e))) = target {
                if nd.has(b"Dest") {
                    nd.set("Dest", Obj::Array(e));
                    changed = true;
                } else if let Some(mut act) = d.dget(&nd, b"A").and_then(|x| x.as_dict().cloned())
                    && matches!(act.get(b"D"), Some(Obj::Str(_) | Obj::Name(_)))
                {
                    act.set("D", Obj::Array(e));
                    nd.set("A", Obj::Dict(act));
                    changed = true;
                }
            }
            if first {
                match a.as_ref() {
                    Some(r) if changed => {
                        c.objs.insert(r, Obj::Dict(nd));
                        list.push(a);
                    }
                    Some(_) => list.push(a),
                    None => list.push(Obj::Dict(nd)),
                }
            } else {
                // A duplicate page gets its own copies (an annotation belongs to one page);
                // widgets stay with the first copy.
                if nd.name(b"Subtype") == Some(b"Widget") {
                    dup_widgets = true;
                    continue;
                }
                nd.remove(b"Popup");
                nd.remove(b"Parent");
                nd.set("P", me);
                list.push(Obj::Ref(c.add(Obj::Dict(nd))));
            }
        }
        if list.is_empty() {
            pd.remove(b"Annots");
        } else {
            pd.set("Annots", Obj::Array(list));
        }
        pd.set("Type", Obj::name(b"Page"));
        pd.set("Parent", pages_root);
        c.objs.insert(me, Obj::Dict(pd));
        first_page_of.entry(p.source).or_insert(me);
        kids.push(Obj::Ref(me));
    }
    if dup_widgets {
        warnings.push("form fields on duplicated pages appear on the first copy only".into());
    }
    let mut pages = Dict::new();
    pages.set("Type", Obj::name(b"Pages"));
    pages.set("Count", Obj::Int(kids.len() as i64));
    pages.set("Kids", Obj::Array(kids));
    c.objs.insert(pages_root, Obj::Dict(pages));

    let mut catalog = Dict::new();
    catalog.set("Type", Obj::name(b"Catalog"));
    catalog.set("Pages", pages_root);
    let cats: Vec<Dict> = d.sources.iter().map(|s| d.get_dict(s.root()).unwrap_or_default()).collect();

    // Outline.
    let mut top = Vec::new();
    if !matches!(o.outline, OutlineMode::None) {
        // An edited outline is the whole outline: it already holds what it kept of the others.
        let n = if d.st.outline_set { 1 } else { d.sources.len() };
        for s in 0..n {
            let first = d.dget(&cats[s], b"Outlines").and_then(|ol| ol.as_dict().and_then(|x| x.get(b"First")).and_then(|f| f.as_ref()));
            let mut budget = 200_000;
            let items = read_outline(&mut c, s, first, 0, &mut HashSet::new(), &mut budget);
            match &o.outline {
                OutlineMode::Files(names) if !d.st.outline_set => {
                    let Some(&fp) = first_page_of.get(&s) else { continue };
                    let title = names.get(s).cloned().unwrap_or_else(|| format!("Document {}", s + 1));
                    top.push(OItem { title: Obj::Str(encode_text(&title)), target: Some((b"Dest".to_vec(), Obj::Array(vec![Obj::Ref(fp), Obj::name(b"Fit")]))), open: false, extra: vec![], children: items });
                }
                _ => top.extend(items),
            }
        }
    }
    if !top.is_empty() {
        let root = c.add(Obj::Null);
        let n = visible(&top);
        let mut od = Dict::new();
        od.set("Type", Obj::name(b"Outlines"));
        if let Some((f, l)) = write_outline(&mut c, top, root) {
            od.set("First", f);
            od.set("Last", l);
            od.set("Count", Obj::Int(n));
        }
        c.objs.insert(root, Obj::Dict(od));
        catalog.set("Outlines", root);
    }

    // Form fields with widgets on kept pages.
    if o.forms {
        let mut fields = Vec::new();
        let mut form = Dict::new();
        let mut names = HashSet::new();
        let mut xfa = false;
        for s in 0..d.sources.len() {
            let Some(Obj::Dict(af)) = d.dget(&cats[s], b"AcroForm") else { continue };
            xfa |= af.has(b"XFA");
            let kept: HashSet<Ref> = c.srcs[s].annot_page.iter().filter(|(_, p)| c.srcs[s].kept.contains(p)).map(|(a, _)| *a).collect();
            for k in [b"DR".as_slice(), b"DA", b"Q", b"NeedAppearances"] {
                if !form.has(k)
                    && let Some(v) = af.get(k)
                {
                    form.set(k, v.clone());
                }
            }
            let top_fields: Vec<Ref> = d.dget(&af, b"Fields").and_then(|f| f.as_array().cloned()).unwrap_or_default().iter().filter_map(|x| x.as_ref()).collect();
            for f in top_fields {
                // A damaged tree rebuilt (the same document, every page): every field stays, even
                // one whose widgets no page lists.
                let whole = d.st.pages.is_none() && d.sources.len() == 1;
                if !whole && !field_has(d, f, &kept, 0) {
                    continue;
                }
                // The same name in two merged files would make them one field: rename.
                if let Some(mut fd) = d.get_dict(f)
                    && let Some(Obj::Str(t)) = fd.get(b"T").cloned()
                {
                    let base = decode_text(&t);
                    let mut name = base.clone();
                    let mut n = 2;
                    while !names.insert(name.clone()) {
                        name = format!("{base}_{n}");
                        n += 1;
                    }
                    if name != base {
                        fd.set("T", Obj::Str(encode_text(&name)));
                        c.objs.insert(f, Obj::Dict(fd));
                    }
                }
                fields.push(Obj::Ref(f));
            }
        }
        if xfa {
            warnings.push("XFA form data is not carried over; the AcroForm fields are".into());
        }
        if !fields.is_empty() {
            form.set("Fields", Obj::Array(fields));
            catalog.set("AcroForm", Obj::Dict(form));
        }
    }

    // Layers.
    let (mut ocgs, mut off, mut order) = (Vec::new(), Vec::new(), Vec::new());
    for cat in &cats {
        let Some(Obj::Dict(ocp)) = d.dget(cat, b"OCProperties") else { continue };
        if let Some(Obj::Array(g)) = d.dget(&ocp, b"OCGs") {
            for x in g {
                if !ocgs.contains(&x) {
                    ocgs.push(x);
                }
            }
        }
        if let Some(Obj::Dict(dd)) = d.dget(&ocp, b"D") {
            if let Some(Obj::Array(a)) = d.dget(&dd, b"OFF") {
                off.extend(a);
            }
            if let Some(Obj::Array(a)) = d.dget(&dd, b"Order") {
                order.extend(a);
            }
        }
    }
    if !ocgs.is_empty() {
        let mut dd = Dict::new();
        dd.set("OFF", Obj::Array(off));
        if !order.is_empty() {
            dd.set("Order", Obj::Array(order));
        }
        let mut ocp = Dict::new();
        ocp.set("OCGs", Obj::Array(ocgs));
        ocp.set("D", Obj::Dict(dd));
        catalog.set("OCProperties", Obj::Dict(ocp));
    }

    // Attachments.
    if o.attachments {
        let mut entries: Vec<(Vec<u8>, Obj)> = Vec::new();
        for cat in &cats {
            let Some(Obj::Dict(n)) = d.dget(cat, b"Names") else { continue };
            let Some(tree) = n.get(b"EmbeddedFiles") else { continue };
            let mut v = Vec::new();
            c.name_tree(tree, &mut v);
            for (k, val) in v {
                let mut key = k.clone();
                let mut i = 2;
                while entries.iter().any(|(e, _)| *e == key) {
                    key = [k.as_slice(), format!(" ({i})").as_bytes()].concat();
                    i += 1;
                }
                entries.push((key, val));
            }
        }
        if !entries.is_empty() {
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            let arr: Vec<Obj> = entries.into_iter().flat_map(|(k, v)| [Obj::Str(k), v]).collect();
            let mut tree = Dict::new();
            tree.set("Names", Obj::Array(arr));
            let mut names = Dict::new();
            names.set("EmbeddedFiles", Obj::Dict(tree));
            catalog.set("Names", Obj::Dict(names));
        }
    }

    // Metadata and viewer settings from one source.
    let m = o.metadata_from.min(d.sources.len() - 1);
    if cats.iter().any(|c| c.has(b"StructTreeRoot")) {
        warnings.push("the structure tree (tags for accessibility) is not carried over".into());
    }
    for k in [b"ViewerPreferences".as_slice(), b"PageLayout", b"Lang", b"Metadata"] {
        if let Some(v) = cats[m].get(k) {
            catalog.set(k, v.clone());
        }
    }
    if let Some(mode) = cats[m].name(b"PageMode")
        && (mode != b"UseOutlines" || catalog.has(b"Outlines"))
    {
        catalog.set("PageMode", Obj::name(mode));
    }
    let info = if m == 0 { d.info_ref() } else { d.sources[m].trailer.info };
    let root = c.add(Obj::Dict(catalog));
    Ok(Plan { objs: c.objs, drop, root, info, warnings })
}
