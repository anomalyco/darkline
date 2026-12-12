//! Regression tests for core ops audit findings (H01–H03, H09, M01–M02, M14–M16, M19).

use reader_core::{CancelToken, Document};
use reader_ops::Bytes;
use reader_ops::edit::{AssembleOptions, EditDoc, Op, Pick, SaveMode, SaveOptions, blank, compress, media_author};
use reader_ops::pdf::{Dict, Obj, Ref, Source, StreamObj};
use std::sync::Arc;

fn open_bytes(bytes: Vec<u8>) -> EditDoc {
    reader_ops::edit::open(Arc::new(Bytes::Owned(bytes)), None, None).unwrap()
}

fn minimal_wav() -> Vec<u8> {
    let samples = vec![0u8; 32];
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36u32 + samples.len() as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&8000u32.to_le_bytes());
    wav.extend_from_slice(&8000u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&8u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(samples.len() as u32).to_le_bytes());
    wav.extend_from_slice(&samples);
    wav
}

#[test]
fn h01_undo_on_generated_doc_keeps_catalog_and_pages() {
    let mut doc = blank::new_blank(2, [612.0, 792.0]).unwrap();
    assert_eq!(doc.page_count(), 2);
    doc.apply(Op::InsertBlank { at: 1, count: 1, size: [612.0, 792.0] }).unwrap();
    assert_eq!(doc.page_count(), 3);
    doc.undo().unwrap();
    assert_eq!(doc.page_count(), 2);
    assert!(doc.root().is_some(), "catalog must survive undo on a newly created doc");
    let bytes = doc.to_bytes(&SaveOptions::default()).unwrap();
    let reopened = Document::from_bytes(bytes, None).unwrap();
    assert_eq!(reopened.page_count(), 2);
}

#[test]
fn h02_replay_insert_blank_after_set_pages() {
    let base = blank::new_blank(2, [612.0, 792.0]).unwrap().to_bytes(&SaveOptions::default()).unwrap();
    let mut doc = open_bytes(base);
    doc.apply(Op::SetPages {
        picks: vec![Pick { source: 0, page: 1, rotate: 0 }, Pick { source: 0, page: 0, rotate: 0 }],
        options: AssembleOptions::default(),
    })
    .unwrap();
    doc.apply(Op::InsertBlank { at: 1, count: 1, size: [400.0, 500.0] }).unwrap();
    doc.apply(Op::Rotate { pages: vec![1], degrees: 90, absolute: false }).unwrap();
    assert_eq!(doc.page_count(), 3);
    doc.undo().unwrap();
    assert_eq!(doc.page_count(), 3);
    assert_eq!(doc.pages().len(), 3);
    let bytes = doc.to_bytes(&SaveOptions::default()).unwrap();
    assert_eq!(Document::from_bytes(bytes, None).unwrap().page_count(), 3);
    doc.redo().unwrap();
    assert_eq!(doc.page_count(), 3);
    let bytes = doc.to_bytes(&SaveOptions::default()).unwrap();
    let reopened = Document::from_bytes(bytes, None).unwrap();
    assert_eq!(reopened.page_count(), 3);
}

#[test]
fn h03_dedupe_does_not_merge_streams_with_different_source_refs() {
    // Build two PDFs with identical object numbering where stream 4 0 R in each has identical
    // raw bytes and a dict referencing `5 0 R` (which holds DIFFERENT data in each source).
    let make_pdf = |tag: &str| -> Vec<u8> {
        let mut d = blank::new_blank(1, [612.0, 792.0]).unwrap();
        let page = d.page(0).unwrap();
        let mut target_dict = Dict::new();
        target_dict.set("Tag", Obj::Str(tag.as_bytes().to_vec()));
        let target = d.add(Obj::Dict(target_dict));
        let mut sd = Dict::new();
        sd.set("Type", Obj::name(b"XObject"));
        sd.set("Subtype", Obj::name(b"Form"));
        sd.set("BBox", Obj::Array(vec![Obj::Int(0), Obj::Int(0), Obj::Int(10), Obj::Int(10)]));
        sd.set("CustomRef", Obj::Ref(target));
        let stream = d.add(Obj::Stream(Box::new(StreamObj {
            dict: sd,
            data: reader_ops::pdf::Data::Bytes(b"q Q\n".as_slice().into()),
        })));
        let mut pd = d.get_dict(page).unwrap();
        let mut xobj = Dict::new();
        xobj.set("F1", Obj::Ref(stream));
        let mut res = Dict::new();
        res.set("XObject", Obj::Dict(xobj));
        pd.set("Resources", Obj::Dict(res));
        d.set(page, Obj::Dict(pd));
        d.to_bytes(&SaveOptions::default()).unwrap()
    };
    let a = make_pdf("source-A");
    let b = make_pdf("source-B");
    let mut doc = open_bytes(a);
    let s1 = Arc::new(Source::open(Arc::new(Bytes::Owned(b)), None, 1).unwrap());
    doc.add_source(s1);
    doc.apply(Op::SetPages {
        picks: vec![Pick { source: 0, page: 0, rotate: 0 }, Pick { source: 1, page: 0, rotate: 0 }],
        options: AssembleOptions::default(),
    })
    .unwrap();
    let saved = doc.to_bytes(&compress::options()).unwrap();
    let merged = open_bytes(saved);
    let tag_on = |page_idx: usize| -> String {
        let p = merged.page(page_idx).unwrap();
        let pd = merged.get_dict(p).unwrap();
        let res = merged.dget(&pd, b"Resources").unwrap().as_dict().unwrap().clone();
        let xobj = merged.dget(&res, b"XObject").unwrap().as_dict().unwrap().clone();
        let Obj::Stream(st) = merged.dget(&xobj, b"F1").unwrap() else { panic!("expected stream") };
        let custom = merged.dget(&st.dict, b"CustomRef").unwrap().as_dict().unwrap().clone();
        match custom.get(b"Tag") {
            Some(Obj::Str(s)) => String::from_utf8(s.clone()).unwrap(),
            other => panic!("unexpected tag: {other:?}"),
        }
    };
    assert_eq!(tag_on(0), "source-A");
    assert_eq!(tag_on(1), "source-B");
}

#[test]
fn h09_merged_forms_preserve_dr_and_remap_conflicting_fonts() {
    let make_form_pdf = |field_name: &str, font_name: &str, base_font: &str, extra_font: Option<(&str, &str)>| -> Vec<u8> {
        let mut d = blank::new_blank(1, [612.0, 792.0]).unwrap();
        let page = d.page(0).unwrap();
        let mut f1 = Dict::new();
        f1.set("Type", Obj::name(b"Font"));
        f1.set("Subtype", Obj::name(b"Type1"));
        f1.set("BaseFont", Obj::name(base_font.as_bytes()));
        let f1_ref = d.add(Obj::Dict(f1));
        let mut fonts = Dict::new();
        fonts.set(font_name, Obj::Ref(f1_ref));
        if let Some((ek, eb)) = extra_font {
            let mut fe = Dict::new();
            fe.set("Type", Obj::name(b"Font"));
            fe.set("Subtype", Obj::name(b"Type1"));
            fe.set("BaseFont", Obj::name(eb.as_bytes()));
            let fe_ref = d.add(Obj::Dict(fe));
            fonts.set(ek, Obj::Ref(fe_ref));
        }
        let mut dr = Dict::new();
        dr.set("Font", Obj::Dict(fonts));

        let mut field = Dict::new();
        field.set("Type", Obj::name(b"Annot"));
        field.set("Subtype", Obj::name(b"Widget"));
        field.set("FT", Obj::name(b"Tx"));
        field.set("T", Obj::Str(field_name.as_bytes().to_vec()));
        field.set("DA", Obj::Str(format!("/{font_name} 12 Tf 0 g").into_bytes()));
        field.set("Rect", Obj::Array(vec![Obj::Int(50), Obj::Int(700), Obj::Int(200), Obj::Int(720)]));
        field.set("P", Obj::Ref(page));
        let field_ref = d.add(Obj::Dict(field));

        let mut pd = d.get_dict(page).unwrap();
        pd.set("Annots", Obj::Array(vec![Obj::Ref(field_ref)]));
        d.set(page, Obj::Dict(pd));

        let mut af = Dict::new();
        af.set("Fields", Obj::Array(vec![Obj::Ref(field_ref)]));
        af.set("DR", Obj::Dict(dr));
        af.set("DA", Obj::Str(format!("/{font_name} 12 Tf 0 g").into_bytes()));
        let root = d.root().unwrap();
        let mut cat = d.get_dict(root).unwrap();
        cat.set("AcroForm", Obj::Dict(af));
        d.set(root, Obj::Dict(cat));
        d.to_bytes(&SaveOptions::default()).unwrap()
    };

    let pdf_a = make_form_pdf("first", "F1", "Helvetica", None);
    let pdf_b = make_form_pdf("second", "F1", "Courier", Some(("F2", "Times-Roman")));
    let mut doc = open_bytes(pdf_a);
    let s1 = Arc::new(Source::open(Arc::new(Bytes::Owned(pdf_b)), None, 1).unwrap());
    doc.add_source(s1);
    doc.apply(Op::SetPages {
        picks: vec![Pick { source: 0, page: 0, rotate: 0 }, Pick { source: 1, page: 0, rotate: 0 }],
        options: AssembleOptions { forms: true, ..Default::default() },
    })
    .unwrap();
    let merged = open_bytes(doc.to_bytes(&SaveOptions::default()).unwrap());
    let cat = merged.catalog().unwrap();
    let af = merged.dget(&cat, b"AcroForm").unwrap().as_dict().unwrap().clone();
    let dr = merged.dget(&af, b"DR").unwrap().as_dict().unwrap().clone();
    let fonts = merged.dget(&dr, b"Font").unwrap().as_dict().unwrap().clone();
    assert!(fonts.has(b"F1"), "source 0's F1 must remain");
    assert!(fonts.has(b"F2"), "source 1's unique F2 must be merged into /DR /Font");
    assert!(fonts.has(b"F1_2"), "source 1's conflicting F1 must be remapped");
    let base_of = |key: &[u8]| -> Vec<u8> {
        merged.dget(&fonts, key).unwrap().as_dict().unwrap().name(b"BaseFont").unwrap().to_vec()
    };
    assert_eq!(base_of(b"F1"), b"Helvetica");
    assert_eq!(base_of(b"F1_2"), b"Courier");
    assert_eq!(base_of(b"F2"), b"Times-Roman");
    // Verify source 1's field /DA points to /F1_2!
    let fields = merged.dget(&af, b"Fields").unwrap().as_array().unwrap().clone();
    let second_da = fields
        .iter()
        .filter_map(|f| merged.resolve(f).as_dict().cloned())
        .find(|fd| fd.get(b"T") == Some(&Obj::Str(b"second".to_vec())))
        .and_then(|fd| match fd.get(b"DA") {
            Some(Obj::Str(s)) => Some(String::from_utf8(s.clone()).unwrap()),
            _ => None,
        })
        .expect("second field with DA");
    assert!(second_da.contains("/F1_2"), "second field's /DA should reference remapped font /F1_2, got: {second_da}");
}

#[test]
fn m01_m02_save_to_enforces_incremental_and_reports_exact_bytes() {
    let base = blank::new_blank(2, [612.0, 792.0]).unwrap().to_bytes(&SaveOptions::default()).unwrap();
    let mut doc = open_bytes(base);
    doc.apply(Op::Rotate { pages: vec![0], degrees: 90, absolute: false }).unwrap();
    let mut inc_out = Vec::new();
    let inc_rep = doc.save_to(&mut inc_out, &SaveOptions { mode: SaveMode::Incremental, ..Default::default() }).unwrap();
    assert_eq!(inc_rep.mode, "incremental");
    assert_eq!(inc_rep.bytes, inc_out.len() as u64, "incremental save_to must report exact total bytes");

    let mut full_out = Vec::new();
    let full_rep = doc.save_to(&mut full_out, &SaveOptions { mode: SaveMode::Rewrite, ..Default::default() }).unwrap();
    assert_eq!(full_rep.mode, "rewrite");
    assert_eq!(full_rep.bytes, full_out.len() as u64, "rewrite save_to must report exact total bytes");

    // Reorder pages -> incremental is forbidden; save_to must honor SaveMode::Incremental and fail.
    doc.apply(Op::SetPages {
        picks: vec![Pick { source: 0, page: 1, rotate: 0 }],
        options: AssembleOptions::default(),
    })
    .unwrap();
    let err = doc.save_to(&mut Vec::new(), &SaveOptions { mode: SaveMode::Incremental, ..Default::default() }).unwrap_err();
    assert_eq!(err.kind, reader_core::ErrorKind::Unsupported);
}

#[test]
fn m14_m15_m16_m19_edit_assemble_and_compress_fixes() {
    // M14: duplicated Screen annotation remaps /A /AN to the duplicated Screen.
    let base = blank::new_blank(1, [612.0, 792.0]).unwrap().to_bytes(&SaveOptions::default()).unwrap();
    let mut doc = open_bytes(base);
    doc.apply(Op::AddScreenMedia {
        spec: media_author::ScreenMediaSpec {
            page: 0,
            rect: [50.0, 50.0, 150.0, 100.0],
            file_name: "clip.wav".into(),
            bytes: Arc::new(minimal_wav()),
            title: Some("Clip".into()),
            hidden: false,
            show_controls: true,
            volume: Some(1.0),
            repeat: false,
            auto_play: false,
            ocg: None,
            poster: None,
        },
    })
    .unwrap();
    doc.apply(Op::SetPages {
        picks: vec![Pick { source: 0, page: 0, rotate: 0 }, Pick { source: 0, page: 0, rotate: 0 }],
        options: AssembleOptions::default(),
    })
    .unwrap();
    let saved = open_bytes(doc.to_bytes(&SaveOptions::default()).unwrap());
    let screen_and_an = |pi: usize| -> (Ref, Ref) {
        let p = saved.page(pi).unwrap();
        let pd = saved.get_dict(p).unwrap();
        let annots = saved.dget(&pd, b"Annots").unwrap().as_array().unwrap().clone();
        let r = annots[0].as_ref().unwrap();
        let ad = saved.get_dict(r).unwrap();
        let act = saved.dget(&ad, b"A").unwrap().as_dict().unwrap().clone();
        let an = act.get(b"AN").unwrap().as_ref().unwrap();
        (r, an)
    };
    let (s0, an0) = screen_and_an(0);
    let (s1, an1) = screen_and_an(1);
    assert_ne!(s0, s1);
    assert_eq!(an0, s0);
    assert_eq!(an1, s1, "duplicated Screen annotation's /A /AN must point to its own duplicated Screen");

    // M19: compressing an edited doc with newly added media computes media digest from edited doc.
    let (_, reduced) = compress::reduce_to_bytes(&doc, compress::Level::Lossless, &CancelToken::new()).unwrap();
    assert!(reduced.after > 0);

    // M16: absolute rotate after SetPages subtracts source page's existing rotation.
    let base_rot = {
        let mut d = blank::new_blank(1, [612.0, 792.0]).unwrap();
        d.apply(Op::Rotate { pages: vec![0], degrees: 90, absolute: true }).unwrap();
        d.to_bytes(&SaveOptions::default()).unwrap()
    };
    let mut rdoc = open_bytes(base_rot);
    rdoc.apply(Op::SetPages {
        picks: vec![Pick { source: 0, page: 0, rotate: 0 }],
        options: AssembleOptions::default(),
    })
    .unwrap();
    rdoc.apply(Op::Rotate { pages: vec![0], degrees: 0, absolute: true }).unwrap();
    let rsaved = open_bytes(rdoc.to_bytes(&SaveOptions::default()).unwrap());
    let rp = rsaved.page(0).unwrap();
    assert_eq!(reader_ops::edit::PageGeom::of(&rsaved, rp).rotate, 0);

    // M15: layer reassembly preserves /RBGroups.
    let rb_pdf = {
        let mut d = blank::new_blank(1, [612.0, 792.0]).unwrap();
        let mut o1 = Dict::new();
        o1.set("Type", Obj::name(b"OCG"));
        o1.set("Name", Obj::Str(b"LayerA".to_vec()));
        let r1 = d.add(Obj::Dict(o1));
        let mut o2 = Dict::new();
        o2.set("Type", Obj::name(b"OCG"));
        o2.set("Name", Obj::Str(b"LayerB".to_vec()));
        let r2 = d.add(Obj::Dict(o2));
        let mut dd = Dict::new();
        dd.set("BaseState", Obj::name(b"ON"));
        dd.set("OFF", Obj::Array(vec![Obj::Ref(r2)]));
        dd.set("RBGroups", Obj::Array(vec![Obj::Array(vec![Obj::Ref(r1), Obj::Ref(r2)])]));
        let mut ocp = Dict::new();
        ocp.set("OCGs", Obj::Array(vec![Obj::Ref(r1), Obj::Ref(r2)]));
        ocp.set("D", Obj::Dict(dd));
        let root = d.root().unwrap();
        let mut cat = d.get_dict(root).unwrap();
        cat.set("OCProperties", Obj::Dict(ocp));
        d.set(root, Obj::Dict(cat));
        d.to_bytes(&SaveOptions::default()).unwrap()
    };
    let mut ldoc = open_bytes(rb_pdf);
    ldoc.apply(Op::SetPages {
        picks: vec![Pick { source: 0, page: 0, rotate: 0 }],
        options: AssembleOptions::default(),
    })
    .unwrap();
    let lsaved = open_bytes(ldoc.to_bytes(&SaveOptions::default()).unwrap());
    let lcat = lsaved.catalog().unwrap();
    let ocp = lsaved.dget(&lcat, b"OCProperties").unwrap().as_dict().unwrap().clone();
    let dd = lsaved.dget(&ocp, b"D").unwrap().as_dict().unwrap().clone();
    let rb = lsaved.dget(&dd, b"RBGroups").expect("/RBGroups must survive reassembly");
    assert_eq!(rb.as_array().map(Vec::len), Some(1));
}