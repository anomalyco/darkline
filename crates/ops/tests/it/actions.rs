//! Actions and scripts, read statically: name trees, open actions, additional actions and
//! `/Next` chains (with their cycles), the encodings a script comes in, bounded stream decoding,
//! the incremental save's object numbering, and undo/redo leaving the document whole.

use crate::common::Tmp;
use reader_core::action::{ActionOwner, ActionTrigger, DocumentAction, JsProbe};
use reader_core::{Document, decode_js_bytes, decode_text_raw};
use reader_ops::Bytes;
use reader_ops::action::document_actions;
use reader_ops::edit::{self, Op, Pick, SaveMode, SaveOptions};
use reader_ops::pdf::{Data, Dict, Obj, Ref, Source, StreamObj};
use reader_ops::print::{self, PrintOptions};
use std::io::Write;
use std::sync::Arc;

/// A PDF from object bodies (`None` is a free object), numbered 1 on, with `/Size` as given (or
/// the truthful count + 1).
fn build(objs: &[Option<Vec<u8>>], size: Option<u32>) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::new();
    for (i, body) in objs.iter().enumerate() {
        match body {
            Some(b) => {
                offs.push(out.len());
                out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
                out.extend_from_slice(b);
                out.extend_from_slice(b"\nendobj\n");
            }
            None => offs.push(0),
        }
    }
    let x = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", objs.len() + 1).as_bytes());
    for o in offs {
        if o == 0 {
            out.extend_from_slice(b"0000000000 00000 f\r\n");
        } else {
            out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
        }
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", size.unwrap_or(objs.len() as u32 + 1)).as_bytes());
    out
}

fn action(s: &str) -> Vec<u8> {
    format!("<< /S /JavaScript /JS ({s}) >>").into_bytes()
}

/// One page with a widget, an AcroForm with a field, every kind of additional action, a name
/// tree of two scripts (one a stream), an open action whose `/Next` loops back, and an outline.
fn scripted() -> Vec<u8> {
    let mut o: Vec<Option<Vec<u8>>> = vec![None; 23];
    o[0] = Some(b"<< /Type /Catalog /Pages 2 0 R /Names << /JavaScript << /Names [(first) 6 0 R (second) 7 0 R] >> >> /OpenAction 8 0 R /AA << /WC 23 0 R >> /AcroForm 5 0 R /Outlines 20 0 R >>".to_vec());
    o[1] = Some(b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".to_vec());
    o[2] = Some(b"<< /Type /Page /Parent 2 0 R /Annots [4 0 R] /AA << /O 10 0 R >> >>".to_vec());
    o[3] = Some(b"<< /Type /Annot /Subtype /Widget /Rect [10 10 50 50] /T (field1) /A 12 0 R /AA << /E 13 0 R >> >>".to_vec());
    o[4] = Some(b"<< /Fields [14 0 R] /AA << /K 15 0 R >> >>".to_vec());
    o[5] = Some(action("first()"));
    o[6] = Some(b"<< /S /JavaScript /JS 16 0 R >>".to_vec());
    o[7] = Some(b"<< /S /JavaScript /JS (open()) /Next [9 0 R 17 0 R] >>".to_vec());
    o[8] = Some(b"<< /S /Named /N /NextPage /Next 8 0 R >>".to_vec());
    o[9] = Some(action("pageopen"));
    o[11] = Some(b"<< /S /URI /URI (https://example.com/) >>".to_vec());
    o[12] = Some(action("mouseenter"));
    o[13] = Some(b"<< /FT /Tx /T (field1) /AA << /K 18 0 R /V 19 0 R >> /Kids [4 0 R] >>".to_vec());
    o[14] = Some(action("formcalc"));
    let stream = b"second\nline";
    let mut js = format!("<< /Length {} >>\nstream\n", stream.len()).into_bytes();
    js.extend_from_slice(stream);
    js.extend_from_slice(b"\nendstream");
    o[15] = Some(js);
    o[16] = Some(action("next"));
    o[17] = Some(action("keystroke"));
    o[18] = Some(action("validate"));
    o[19] = Some(b"<< /Type /Outlines /First 21 0 R >>".to_vec());
    o[20] = Some(b"<< /Title (Item) /A 22 0 R >>".to_vec());
    o[21] = Some(action("outline"));
    o[22] = Some(action("willclose"));
    build(&o, None)
}

/// Two pages whose catalog, page and form carry every kind of script a rewrite must keep: a name
/// tree whose value is an action with a /JS stream, an open action into page 2, a will-close
/// action, a calculation order and /SigFlags, a certification, and a page action whose
/// destination is page 2.
fn scripted_pages() -> Vec<u8> {
    let mut o: Vec<Option<Vec<u8>>> = vec![None; 12];
    o[0] = Some(b"<< /Type /Catalog /Pages 2 0 R /Names << /JavaScript << /Names [(named) 5 0 R] >> >> /OpenAction 6 0 R /AA << /WC 7 0 R >> /AcroForm 8 0 R /Perms << /DocMDP 12 0 R >> >>".to_vec());
    o[1] = Some(b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_vec());
    o[2] = Some(b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] /Annots [9 0 R] /AA << /O << /S /GoTo /D [4 0 R /Fit] >> >> >>".to_vec());
    o[3] = Some(b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] /Annots [10 0 R] >>".to_vec());
    o[4] = Some(b"<< /S /JavaScript /JS 11 0 R >>".to_vec());
    o[5] = Some(b"<< /S /GoTo /D [4 0 R /Fit] >>".to_vec());
    o[6] = Some(action("wc()"));
    o[7] = Some(b"<< /Fields [9 0 R 10 0 R] /CO [10 0 R 9 0 R] /SigFlags 1 >>".to_vec());
    o[8] = Some(b"<< /Type /Annot /Subtype /Widget /FT /Tx /T (one) /Rect [10 10 50 50] /P 3 0 R >>".to_vec());
    o[9] = Some(b"<< /Type /Annot /Subtype /Widget /FT /Tx /T (two) /Rect [10 10 50 50] /P 4 0 R >>".to_vec());
    let js = b"named()";
    let mut s = format!("<< /Length {} >>\nstream\n", js.len()).into_bytes();
    s.extend_from_slice(js);
    s.extend_from_slice(b"\nendstream");
    o[10] = Some(s);
    o[11] = Some(b"<< /Type /Sig /Filter /Adobe.PPKLite /Contents <00> /Reference [<< /TransformMethod /DocMDP /TransformParams << /P 2 /V /1.2 >> >>] >>".to_vec());
    build(&o, None)
}

fn tiny(pages: usize) -> Vec<u8> {
    let kids: Vec<String> = (0..pages).map(|i| format!("{} 0 R", 3 + i)).collect();
    let mut o: Vec<Option<Vec<u8>>> = vec![
        Some(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        Some(format!("<< /Type /Pages /Kids [{}] /Count {pages} /MediaBox [0 0 200 300] >>", kids.join(" ")).into_bytes()),
    ];
    for _ in 0..pages {
        o.push(Some(b"<< /Type /Page /Parent 2 0 R >>".to_vec()));
    }
    o.push(Some(b"<< /Length 0 >>\nstream\n\nendstream".to_vec()));
    build(&o, None)
}

fn open(b: &[u8]) -> reader_ops::edit::EditDoc {
    edit::open(Arc::new(Bytes::Owned(b.to_vec())), None, None).unwrap()
}

fn scripts_include(d: &reader_ops::edit::EditDoc, owner: ActionOwner, trigger: ActionTrigger, source: &str) -> bool {
    document_actions(d).scripts.iter().any(|s| s.owner == owner && s.trigger == trigger && s.source == source)
}

fn names_open_action_and_aa() {
    let d = open(&scripted());
    let a = document_actions(&d);
    let names: Vec<(&str, &str)> = a.names.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    assert_eq!(names, vec![("first", "first()"), ("second", "second\nline")], "name tree order and a stream source");
    let open = a.open_action.as_ref().expect("open action");
    assert_eq!(open.action, DocumentAction::JavaScript { source: "open()".into() });
    assert_eq!(open.next.len(), 2, "a /Next array");
    assert_eq!(open.next[0].action, DocumentAction::Named(reader_core::NamedAction::NextPage));
    assert!(open.next[0].next.is_empty(), "the /Next cycle back to the open action is cut");
    assert_eq!(open.next[1].action, DocumentAction::JavaScript { source: "next".into() });
    assert!(scripts_include(&d, ActionOwner::NameTree, ActionTrigger::NamesInit, "first()"));
    assert!(scripts_include(&d, ActionOwner::Catalog, ActionTrigger::DocWillClose, "willclose"));
    assert!(scripts_include(&d, ActionOwner::Page(0), ActionTrigger::PageOpen, "pageopen"));
    assert!(scripts_include(&d, ActionOwner::Annotation(4), ActionTrigger::MouseEnter, "mouseenter"));
    assert!(scripts_include(&d, ActionOwner::Field(14), ActionTrigger::Keystroke, "keystroke"));
    assert!(scripts_include(&d, ActionOwner::Field(14), ActionTrigger::Validate, "validate"));
    assert!(scripts_include(&d, ActionOwner::Catalog, ActionTrigger::Keystroke, "formcalc"));
    assert!(scripts_include(&d, ActionOwner::Outline, ActionTrigger::Action, "outline"));

    // Non-JavaScript actions are still decoded as data.
    let uri = d.get(Ref { src: 0, num: 12, gn: 0 }).unwrap();
    match reader_ops::action::action_chain(&d, &uri).unwrap().action {
        DocumentAction::Uri { uri, .. } => assert_eq!(uri, "https://example.com/"),
        other => panic!("{other:?}"),
    }
}

/// A `/GoToR` destination belongs to the other document: its page is never clamped to this
/// document's count, and its named destination is never looked up in this document's `/Dests`.
fn remote_go_to_keeps_its_own_pages() {
    let mut o: Vec<Option<Vec<u8>>> = vec![None; 8];
    o[0] = Some(b"<< /Type /Catalog /Pages 2 0 R /Dests << /Annex [3 0 R /Fit] >> >>".to_vec());
    o[1] = Some(b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec());
    o[2] = Some(b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>".to_vec());
    o[3] = Some(b"<< /S /GoToR /F (other.pdf) /D [5 /Fit] >>".to_vec());
    o[4] = Some(b"<< /S /GoToR /F << /UF (uebung.pdf) /F (fallback.pdf) >> /D (Annex) /NewWindow false >>".to_vec());
    let d = open(&build(&o, None));

    match reader_ops::action::action_chain(&d, &d.get(Ref { src: 0, num: 4, gn: 0 }).unwrap()).unwrap().action {
        DocumentAction::GoToR { file, spec, dest, new_window } => {
            assert_eq!(file, "other.pdf");
            assert!(spec.is_some_and(|s| s.unicode.is_none() && s.platform.is_some()));
            assert_eq!(dest, Some(reader_core::gotor::RemoteDest::Explicit { page: 5, top: None }), "page 5 in a one-page document");
            assert_eq!(new_window, None);
        }
        other => panic!("{other:?}"),
    }
    match reader_ops::action::action_chain(&d, &d.get(Ref { src: 0, num: 5, gn: 0 }).unwrap()).unwrap().action {
        DocumentAction::GoToR { file, dest, new_window, .. } => {
            assert_eq!(file, "uebung.pdf", "/UF first");
            assert_eq!(dest, Some(reader_core::gotor::RemoteDest::Named("Annex".into())), "the other file's name, not this one's page");
            assert_eq!(new_window, Some(false));
        }
        other => panic!("{other:?}"),
    }
}

fn text_encodings() {
    assert_eq!(decode_text_raw(&[0xFE, 0xFF, 0x00, 0x41, 0x00, 0x00, 0x00, 0x42]), "A\0B", "a NUL ends nothing");
    assert_eq!(decode_text_raw(&[0xEF, 0xBB, 0xBF, b'h', 0xC3, 0xA9]), "hé");
    assert_eq!(decode_text_raw(&[0x18, 0x19, 0x1A, 0x1B, 0x1C, 0x1D, 0x1E, 0x1F]), "\u{2D8}\u{2C7}\u{2C6}\u{2D9}\u{2DD}\u{2DB}\u{2DA}\u{2DC}");
    assert_eq!(decode_text_raw(&[0x80]), "•");
    assert_eq!(decode_js_bytes("héllo".as_bytes()), "héllo", "UTF-8 without a BOM");
    assert_eq!(decode_js_bytes(b" a\nb "), " a\nb ", "whitespace is kept");
    assert_eq!(decode_text_raw(&[0xFE, 0xFF, 0xD8, 0x00, 0x00, 0x41]), "\u{FFFD}A", "a lone surrogate doesn't cut the string");
}

fn flate(data: &[u8]) -> Vec<u8> {
    let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(6));
    enc.write_all(data).unwrap();
    enc.finish().unwrap()
}

fn bounded_streams() {
    // A 2 MiB stream that compresses to a few KiB: the cap refuses it, a larger one reads it whole.
    let plain = vec![b'A'; 2 << 20];
    let packed = flate(&plain);
    let body = {
        let mut b = format!("<< /Length {} /Filter /FlateDecode >>\nstream\n", packed.len()).into_bytes();
        b.extend_from_slice(&packed);
        b.extend_from_slice(b"\nendstream");
        b
    };
    let o = [Some(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()), Some(b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 100 100] >>".to_vec()), Some(b"<< /Type /Page /Parent 2 0 R >>".to_vec()), Some(body)];
    let pdf = build(&o, None);
    let src = Source::open(Arc::new(Bytes::Owned(pdf)), None, 0).unwrap();
    assert!(src.decoded_bounded(4, 0, 1 << 20).is_none(), "a bomb is refused, not cut");
    assert_eq!(src.decoded_bounded(4, 0, 4 << 20).unwrap().len(), plain.len());

    let d = reader_ops::edit::EditDoc::blank();
    let mut dict = Dict::new();
    dict.set("Filter", Obj::name(b"FlateDecode"));
    let s = StreamObj { dict, data: Data::Bytes(packed.into()) };
    assert!(d.stream_decoded_bounded(&s, 1 << 20).is_none());
    assert_eq!(d.stream_decoded_bounded(&s, 4 << 20).unwrap().len(), plain.len());
}

fn a_stale_size_does_not_shadow_objects() {
    // Its trailer lies: `/Size 2` while objects 1-4 exist.
    let o = [Some(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()), Some(b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".to_vec()), Some(b"<< /Type /Page /Parent 2 0 R >>".to_vec()), Some(b"<< /Length 0 >>\nstream\n\nendstream".to_vec())];
    let mut d = open(&build(&o, Some(2)));
    let mut test = Dict::new();
    test.set("Type", Obj::name(b"Test"));
    let new = d.add(Obj::Dict(test));
    let cat = d.root().unwrap();
    let mut c = d.get_dict(cat).unwrap();
    c.set("Test", new);
    d.set(cat, Obj::Dict(c));
    let out = d.to_bytes(&SaveOptions::default()).unwrap();
    let src = Source::open(Arc::new(Bytes::Owned(out)), None, 0).unwrap();
    assert_eq!(src.page_refs().len(), 1, "the page is still a page");
    let cat = src.root();
    let c = src.get_dict(cat.num, cat.gn).unwrap();
    let r = c.get(b"Test").and_then(|t| t.as_ref()).expect("the new object");
    let t = src.get_dict(r.num, r.gn).unwrap();
    assert_eq!(t.name(b"Type"), Some(b"Test".as_slice()));
    assert_eq!(r.num, 5, "numbered above every object, not at the stale /Size");
}

fn undo_and_redo_keep_the_document_whole() {
    let mut d = open(&tiny(2));
    let rot = |d: &reader_ops::edit::EditDoc| d.inherited(d.page(0).unwrap(), b"Rotate").and_then(|o| o.as_f64()).map(|v| v as i32);
    d.apply(reader_ops::edit::Op::Rotate { pages: vec![0], degrees: 90, absolute: false }).unwrap();
    assert_eq!(rot(&d), Some(90));
    d.undo().unwrap();
    assert_eq!(rot(&d), None);
    assert!(d.can_redo());
    d.redo().unwrap();
    assert_eq!(rot(&d), Some(90));
    // A failing operation leaves the state, the history and the revision as they were.
    let (rev, history) = (d.revision(), d.history().len());
    let err = d.apply(reader_ops::edit::Op::SetPages { picks: vec![Pick { source: 0, page: 9, rotate: 0 }], options: Default::default() });
    assert!(err.is_err());
    assert_eq!(d.revision(), rev);
    assert_eq!(d.history().len(), history);
    assert_eq!(rot(&d), Some(90));
    assert_eq!(d.page_count(), 2);
    d.undo_many(10).unwrap();
    assert_eq!(rot(&d), None);
    assert!(!d.can_undo());
}

/// A non-sanitizing full rewrite keeps the scripts and the form's calculation order, remapping
/// every reference they hold; a page left out of a destination is clamped, never cut out of the
/// array; print still strips everything interactive.
fn a_rewrite_keeps_scripts_and_print_strips_them() {
    let tmp = Tmp::new("actions-rewrite-keeps-scripts");
    let mut d = open(&scripted_pages());
    let path = tmp.path("rewritten.pdf");
    d.save(&path, false, &SaveOptions { mode: SaveMode::Rewrite, ..Default::default() }).unwrap();
    let r = open(&std::fs::read(&path).unwrap());
    let a = document_actions(&r);
    assert_eq!(a.names, vec![("named".to_string(), "named()".to_string())], "the name tree, its action and /JS stream renamed with it");
    assert_eq!(a.open_action.as_ref().map(|c| c.action.clone()), Some(DocumentAction::GoTo(reader_core::LinkTarget::Page { page: 1, top: None })));
    assert!(scripts_include(&r, ActionOwner::Catalog, ActionTrigger::DocWillClose, "wc()"));
    let cat = r.catalog().unwrap();
    let af = r.dget(&cat, b"AcroForm").and_then(|o| o.as_dict().cloned()).expect("the form");
    assert_eq!(af.get(b"SigFlags").and_then(|s| r.resolve(s).as_f64()), Some(1.0));
    let co = r.dget(&af, b"CO").and_then(|o| o.as_array().cloned()).expect("/CO");
    assert_eq!(co.len(), 2, "the calculation order kept");
    assert!(co.iter().all(|f| r.get_dict(f.as_ref().unwrap()).unwrap().has(b"T")));
    let perms = r.dget(&cat, b"Perms").and_then(|o| o.as_dict().cloned()).expect("the certification");
    let mdp = r.dget(&perms, b"DocMDP").and_then(|o| o.as_dict().cloned()).expect("/DocMDP");
    assert_eq!(mdp.name(b"Type"), Some(b"Sig".as_slice()));

    // Page 2 left out: the open action into it goes; the kept page's /AA destination is clamped
    // to the page that stayed, so its array keeps its shape and still parses.
    d.apply(Op::SetPages { picks: vec![Pick { source: 0, page: 0, rotate: 0 }], options: Default::default() }).unwrap();
    let path = tmp.path("subset.pdf");
    d.save(&path, false, &SaveOptions { mode: SaveMode::Rewrite, ..Default::default() }).unwrap();
    let sub = open(&std::fs::read(&path).unwrap());
    let a = document_actions(&sub);
    assert!(a.open_action.is_none(), "an open action into a page left out goes with it");
    assert_eq!(a.names.len(), 1, "the scripts stay");
    assert!(scripts_include(&sub, ActionOwner::Catalog, ActionTrigger::DocWillClose, "wc()"));
    let page = sub.page(0).unwrap();
    let aa = sub.key(page, b"AA").and_then(|o| sub.resolve(&o).as_dict().cloned()).expect("the page's /AA");
    let chain = reader_ops::action::action_chain(&sub, aa.get(b"O").unwrap()).expect("the destination kept its page entry");
    assert_eq!(chain.action, DocumentAction::GoTo(reader_core::LinkTarget::Page { page: 0, top: None }), "clamped to the page kept, not shifted");
    let cat = sub.catalog().unwrap();
    let af = sub.dget(&cat, b"AcroForm").and_then(|o| o.as_dict().cloned()).expect("the form");
    let fields = sub.dget(&af, b"Fields").and_then(|o| o.as_array().cloned()).expect("the fields");
    assert_eq!(fields.len(), 1, "the field on the page left out went");
    let co = sub.dget(&af, b"CO").and_then(|o| o.as_array().cloned()).expect("/CO");
    assert_eq!(co.len(), 1, "its calculation order entry went with it");
    assert_eq!(co[0].as_ref(), fields[0].as_ref());

    // Page 2 alone: the open action into it comes along, its page remapped to the one there is.
    let mut d = open(&scripted_pages());
    d.apply(Op::SetPages { picks: vec![Pick { source: 0, page: 1, rotate: 0 }], options: Default::default() }).unwrap();
    let path = tmp.path("page2.pdf");
    d.save(&path, false, &SaveOptions { mode: SaveMode::Rewrite, ..Default::default() }).unwrap();
    let two = open(&std::fs::read(&path).unwrap());
    let a = document_actions(&two);
    assert_eq!(a.open_action.as_ref().map(|c| c.action.clone()), Some(DocumentAction::GoTo(reader_core::LinkTarget::Page { page: 0, top: None })));
    assert_eq!(a.names.len(), 1, "the scripts stay");
    let cat = two.catalog().unwrap();
    let af = two.dget(&cat, b"AcroForm").and_then(|o| o.as_dict().cloned()).expect("the form");
    let fields = two.dget(&af, b"Fields").and_then(|o| o.as_array().cloned()).expect("the fields");
    let co = two.dget(&af, b"CO").and_then(|o| o.as_array().cloned()).expect("/CO");
    assert_eq!((fields.len(), co.len()), (1, 1));
    assert_eq!(co[0].as_ref(), fields[0].as_ref());

    // A print job is stripped: its catalog holds no names, open action or additional actions, on
    // the pages either.
    let job = tmp.path("job.pdf");
    print::print_document(&open(&scripted_pages()), &PrintOptions::all(2), &job).unwrap();
    let bytes = std::fs::read(&job).unwrap();
    assert!(!bytes.windows(11).any(|w| w == b"/JavaScript"), "the print job kept a script");
    let p = open(&bytes);
    let pa = document_actions(&p);
    assert!(pa.names.is_empty() && pa.open_action.is_none() && pa.scripts.is_empty(), "{pa:?}");
}

fn js_probe_sees_the_catalog() {
    let plain = Document::from_bytes(tiny(1), None).unwrap();
    assert!(plain.js_probe().is_empty());
    assert!(!plain.js_probe().has_any_js_hint());

    let doc = Document::from_bytes(scripted(), None).unwrap();
    let p = doc.js_probe();
    assert!(p.contains(JsProbe::HAS_NAMES_JS));
    assert!(p.contains(JsProbe::HAS_OPEN_ACTION));
    assert!(p.contains(JsProbe::HAS_OPEN_ACTION_JS));
    assert!(p.contains(JsProbe::HAS_DOC_AA));
    assert!(p.contains(JsProbe::HAS_ACROFORM));
    assert!(p.has_any_js_hint());

    // An edit's overlay is probed again: a script added to a scriptless catalog is seen.
    let mut d = open(&tiny(1));
    let mut js = Dict::new();
    js.set("S", Obj::name(b"JavaScript"));
    js.set("JS", Obj::Str(b"after()".to_vec()));
    let js = d.add(Obj::Dict(js));
    let cat = d.root().unwrap();
    let mut c = d.get_dict(cat).unwrap();
    c.set("OpenAction", js);
    d.set(cat, Obj::Dict(c));
    let edited = Document::from_bytes(tiny(1), None).unwrap().with_overlay(d.overlay().unwrap()).unwrap();
    assert!(edited.js_probe().contains(JsProbe::HAS_OPEN_ACTION_JS), "the edited catalog is probed");
}

/// T03-001: Repeated annotation references, large `/Annots` arrays, large `/AA` dicts, and
/// high-count 1-byte scripts must be deduplicated and count-bounded so pre-VM action collection
/// cannot amplify into millions of allocations.
fn repeated_annots_and_script_count_are_bounded() {
    // 1. Same annotation ref repeated 50,000 times in /Annots: deduplication collapses it to 1
    //    script and never re-parses or re-records 50,000 copies; per-page cap marks truncation.
    let repeated = vec!["4 0 R"; 50_000].join(" ");
    let mut o: Vec<Option<Vec<u8>>> = vec![None; 5];
    o[0] = Some(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    o[1] = Some(b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".to_vec());
    o[2] = Some(format!("<< /Type /Page /Parent 2 0 R /Annots [{repeated}] >>").into_bytes());
    o[3] = Some(b"<< /Type /Annot /Subtype /Widget /Rect [10 10 50 50] /A 5 0 R >>".to_vec());
    o[4] = Some(action("x"));
    let d = open(&build(&o, None));
    let a = document_actions(&d);
    assert_eq!(a.scripts.len(), 1, "repeated indirect annotation ref must be deduplicated, got {}", a.scripts.len());
    assert!(a.truncated, "exceeding per-page /Annots cap must report truncation");

    // 2. Distinct inline annotations exceeding MAX_SCRIPTS (5,000 inline annots each carrying
    //    a 1-byte script): script collection stops at MAX_SCRIPTS and reports truncation.
    let inline = vec!["<< /Type /Annot /Subtype /Widget /Rect [0 0 1 1] /A << /S /JavaScript /JS (x) >> >>"; 5_000].join(" ");
    let mut o2: Vec<Option<Vec<u8>>> = vec![None; 3];
    o2[0] = Some(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    o2[1] = Some(b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".to_vec());
    o2[2] = Some(format!("<< /Type /Page /Parent 2 0 R /Annots [{inline}] >>").into_bytes());
    let d2 = open(&build(&o2, None));
    let a2 = document_actions(&d2);
    assert_eq!(a2.scripts.len(), reader_ops::action::MAX_SCRIPTS, "script count must stop at MAX_SCRIPTS, got {}", a2.scripts.len());
    assert!(a2.truncated, "exceeding MAX_SCRIPTS must report truncation");

    // 3. Oversized /AA dictionary with hundreds of entries is capped and reports truncation.
    let mut aa_entries = String::new();
    for i in 0..200 {
        aa_entries.push_str(&format!("/K{i} 4 0 R "));
    }
    let mut o3: Vec<Option<Vec<u8>>> = vec![None; 4];
    o3[0] = Some(format!("<< /Type /Catalog /Pages 2 0 R /AA << {aa_entries}>> >>").into_bytes());
    o3[1] = Some(b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".to_vec());
    o3[2] = Some(b"<< /Type /Page /Parent 2 0 R >>".to_vec());
    o3[3] = Some(action("x"));
    let d3 = open(&build(&o3, None));
    let a3 = document_actions(&d3);
    assert!(a3.truncated, "oversized /AA dictionary must report truncation");
}
/// Actions are read as data: name trees, open actions, additional actions, encodings and bounds.
#[test]
fn actions_parse_scripts_and_encodings() {
    let cases: &[(&str, fn())] = &[
        ("names_open_action_and_aa", names_open_action_and_aa),
        ("remote_go_to_keeps_its_own_pages", remote_go_to_keeps_its_own_pages),
        ("text_encodings", text_encodings),
        ("bounded_streams", bounded_streams),
        ("a_stale_size_does_not_shadow_objects", a_stale_size_does_not_shadow_objects),
        ("undo_and_redo_keep_the_document_whole", undo_and_redo_keep_the_document_whole),
        ("a_rewrite_keeps_scripts_and_print_strips_them", a_rewrite_keeps_scripts_and_print_strips_them),
        ("js_probe_sees_the_catalog", js_probe_sees_the_catalog),
        ("repeated_annots_and_script_count_are_bounded", repeated_annots_and_script_count_are_bounded),
        ("fitr_destinations_agree_across_inspector_actions_and_outline_edit", fitr_destinations_agree_across_inspector_actions_and_outline_edit),
    ];
    for (name, case) in cases {
        eprintln!("case: {name}");
        case();
    }
}

fn fitr_destinations_agree_across_inspector_actions_and_outline_edit() {
    let o: Vec<Option<Vec<u8>>> = vec![
        // 1: Catalog with reversed /FitR OpenAction, Outlines, and /Names /Dests with indirect number ref
        Some(b"<< /Type /Catalog /Pages 2 0 R /OpenAction << /S /GoTo /D [4 0 R /FitR 0 640 500 0] >> /Outlines 16 0 R /Names << /Dests << /Names [(indirect_fitr) [4 0 R /FitR 0 21 0 R 500 0]] >> >> >>".to_vec()),
        // 2: Pages
        Some(b"<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R 6 0 R 7 0 R 8 0 R] /Count 6 >>".to_vec()),
        // 3 (page 0): 500x640, Rotate 0, holds links
        Some(b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 640] /Annots [9 0 R 10 0 R 11 0 R 12 0 R 13 0 R 14 0 R 15 0 R 19 0 R 20 0 R] /AA << /O << /S /GoTo /D [7 0 R /FitR 300 500 100 200] >> >> >>".to_vec()),
        // 4 (page 1): 500x640, Rotate 0
        Some(b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 640] >>".to_vec()),
        // 5 (page 2): 500x640, Rotate 90
        Some(b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 640] /Rotate 90 >>".to_vec()),
        // 6 (page 3): 500x640, Rotate 180
        Some(b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 640] /Rotate 180 >>".to_vec()),
        // 7 (page 4): 500x640, Rotate 270
        Some(b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 640] /Rotate 270 >>".to_vec()),
        // 8 (page 5): strictly smaller shifted CropBox inside MediaBox
        Some(b"<< /Type /Page /Parent 2 0 R /MediaBox [-100 -200 400 440] /CropBox [-100 -200 400 400] >>".to_vec()),
        // 9: Link A (reversed vertical /FitR)
        Some(b"<< /Type /Annot /Subtype /Link /Rect [20 560 200 580] /A << /S /GoTo /D [4 0 R /FitR 0 640 500 0] >> >>".to_vec()),
        // 10: Link B (control /FitR)
        Some(b"<< /Type /Annot /Subtype /Link /Rect [20 520 200 540] /A << /S /GoTo /D [4 0 R /FitR 0 0 500 640] >> >>".to_vec()),
        // 11: Rotate 90 reversed /FitR
        Some(b"<< /Type /Annot /Subtype /Link /Rect [20 480 200 500] /Dest [5 0 R /FitR 300 500 100 200] >>".to_vec()),
        // 12: Rotate 180 normal /FitR
        Some(b"<< /Type /Annot /Subtype /Link /Rect [20 440 200 460] /Dest [6 0 R /FitR 100 200 300 500] >>".to_vec()),
        // 13: Rotate 270 normal /FitR
        Some(b"<< /Type /Annot /Subtype /Link /Rect [20 400 200 420] /Dest [7 0 R /FitR 100 200 300 500] >>".to_vec()),
        // 14: Strictly smaller CropBox with reversed /FitR extending above CropBox top (clamped to 0.0)
        Some(b"<< /Type /Annot /Subtype /Link /Rect [20 360 200 380] /Dest [8 0 R /FitR -100 440 400 -200] >>".to_vec()),
        // 15: Remote GoToR reversed /FitR
        Some(b"<< /Type /Annot /Subtype /Link /Rect [20 320 200 340] /A << /S /GoToR /F (other.pdf) /D [0 /FitR 0 640 500 0] >> >>".to_vec()),
        // 16: Outlines root
        Some(b"<< /Type /Outlines /First 17 0 R /Last 18 0 R >>".to_vec()),
        // 17: Outline entry reversed /FitR on page 1
        Some(b"<< /Title (Reversed) /Parent 16 0 R /Next 18 0 R /Dest [4 0 R /FitR 0 640 500 0] >>".to_vec()),
        // 18: Outline entry normal /FitR on rotated 270 page 4
        Some(b"<< /Title (Rotated) /Parent 16 0 R /Prev 17 0 R /Dest [7 0 R /FitR 100 200 300 500] >>".to_vec()),
        // 19: Named destination pointing to /Names /Dests with indirect coordinate ref 21 0 R
        Some(b"<< /Type /Annot /Subtype /Link /Rect [20 280 200 300] /Dest (indirect_fitr) >>".to_vec()),
        // 20: Partial /FitR with null right on page 1 (for spec_of visible-box fallback test)
        Some(b"<< /Type /Annot /Subtype /Link /Rect [20 240 200 260] /Dest [4 0 R /FitR 100 200 null 500] >>".to_vec()),
        // 21: Indirect number 640
        Some(b"640".to_vec()),
    ];
    let bytes = build(&o, None);
    let ins_links_first = reader_ops::inspect::Inspector::open(Arc::new(Bytes::Owned(bytes.clone())), None).unwrap();
    let ins_dests_first = reader_ops::inspect::Inspector::open(Arc::new(Bytes::Owned(bytes.clone())), None).unwrap();
    let _ = ins_dests_first.destinations();
    let core_doc = Document::from_bytes(bytes.clone(), None).unwrap();
    let insp_links = ins_links_first.links(0).unwrap();
    let insp_links_after_dests = ins_dests_first.links(0).unwrap();
    let core_links = core_doc.links(0);
    assert_eq!(insp_links.len(), 9);

    // Every internal /FitR link must agree between Inspector::links (regardless of call order)
    // and core Document::links.
    let expected: [(usize, Option<f32>, Option<f32>); 8] = [
        (2, Some(0.0), Some(0.0)),     // 0: Link A reversed
        (2, Some(0.0), Some(0.0)),     // 1: Link B control
        (3, Some(200.0), Some(100.0)), // 2: Rotate 90
        (4, Some(200.0), Some(200.0)), // 3: Rotate 180
        (5, Some(140.0), Some(200.0)), // 4: Rotate 270
        (6, Some(0.0), Some(0.0)),     // 5: Strictly smaller CropBox clamped to 0.0
        (2, Some(0.0), Some(0.0)),     // 7: Named dest with indirect coordinate ref (skip 6 = GoToR)
        (2, None, Some(140.0)),        // 8: Partial /FitR with null right (x=None, y=140)
    ];
    let indices = [0, 1, 2, 3, 4, 5, 7, 8];
    for (&i, &(exp_page, exp_x, exp_y)) in indices.iter().zip(expected.iter()) {
        let d = insp_links[i].action.dest.as_ref().expect("dest");
        let d2 = insp_links_after_dests[i].action.dest.as_ref().expect("dest2");
        assert_eq!(d.page, Some(exp_page), "inspector link {i} page");
        assert_eq!(d.fit, "FitR", "inspector link {i} fit");
        assert_eq!(d.x, exp_x, "inspector link {i} x");
        assert_eq!(d.y, exp_y, "inspector link {i} y");
        assert_eq!((d.x, d.y), (d2.x, d2.y), "inspector link {i} call-order mismatch");
        assert_eq!(
            core_links[i].target,
            reader_core::LinkTarget::Page { page: exp_page - 1, top: exp_y },
            "core link {i} target"
        );
    }

    // document_actions OpenAction, action_chain rotated GoTo, and remote GoToR agree.
    let edit_doc = open(&bytes);
    let actions = document_actions(&edit_doc);
    assert_eq!(
        actions.open_action.as_ref().map(|c| c.action.clone()),
        Some(DocumentAction::GoTo(reader_core::LinkTarget::Page { page: 1, top: Some(0.0) })),
        "OpenAction reversed /FitR top must be 0.0, not 640.0"
    );
    let page0 = edit_doc.get_dict(Ref { src: 0, num: 3, gn: 0 }).unwrap();
    let aa_o = edit_doc.dget(&page0, b"AA").and_then(|o| o.as_dict().cloned()).and_then(|d| d.get(b"O").cloned()).unwrap();
    assert_eq!(
        reader_ops::action::action_chain(&edit_doc, &aa_o).unwrap().action,
        DocumentAction::GoTo(reader_core::LinkTarget::Page { page: 4, top: Some(200.0) }),
        "page /AA /O rotated 270 /FitR must normalize top to 200.0"
    );
    let gotor_annot = edit_doc.get_dict(Ref { src: 0, num: 15, gn: 0 }).unwrap();
    let gotor_act = gotor_annot.get(b"A").unwrap();
    match reader_ops::action::action_chain(&edit_doc, gotor_act).unwrap().action {
        DocumentAction::GoToR { dest: Some(reader_core::gotor::RemoteDest::Explicit { page: 0, top: Some(y) }), .. } => {
            assert!((y - 640.0).abs() < 0.01, "remote GoToR reversed /FitR top {y} != 640.0");
        }
        other => panic!("expected GoToR with normalized top 640.0, got {other:?}"),
    }

    // edit::outline::read normalizes /FitR top for both reversed and rotated targets.
    let outline = edit::outline::read(&edit_doc);
    assert_eq!(outline.len(), 2);
    assert!(matches!(outline[0].target, edit::outline::Target::Kept { page: Some(1), top: Some(t), .. } if t.abs() < 0.01), "outline[0]: {:?}", outline[0].target);
    assert!(matches!(outline[1].target, edit::outline::Target::Kept { page: Some(4), top: Some(t), .. } if (t - 200.0).abs() < 0.01), "outline[1]: {:?}", outline[1].target);

    // edit::links::spec_of transforms destination coords using the TARGET page's geometry (Rotate 90)
    // and fills missing/null /FitR slots from the target page's visible box rather than 0.0.
    let spec = edit::links::spec_of(&edit_doc, 0, Ref { src: 0, num: 11, gn: 0 }).unwrap();
    match spec.target {
        edit::links::LinkTarget::GoTo { page: 2, fit: edit::links::DestFit::FitR { rect } } => {
            for (got, want) in rect.into_iter().zip([200.0, 100.0, 500.0, 300.0]) {
                assert!((got - want).abs() < 0.01, "spec_of FitR rect {rect:?} != [200, 100, 500, 300]");
            }
        }
        other => panic!("expected GoTo FitR on rotated page 2, got {other:?}"),
    }
    let partial = edit::links::spec_of(&edit_doc, 0, Ref { src: 0, num: 20, gn: 0 }).unwrap();
    match partial.target {
        edit::links::LinkTarget::GoTo { page: 1, fit: edit::links::DestFit::FitR { rect } } => {
            for (got, want) in rect.into_iter().zip([100.0, 140.0, 500.0, 440.0]) {
                assert!((got - want).abs() < 0.01, "partial spec_of FitR rect {rect:?} != [100, 140, 500, 440]");
            }
        }
        other => panic!("expected partial GoTo FitR on page 1, got {other:?}"),
    }
}
