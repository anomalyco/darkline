//! Form filling: every field kind written, read back by the editor and by the inspector the CLI's
//! `forms` uses, saved as an incremental update, undone; appearances generated and drawn.

use reader_core::{CancelToken, Document, RenderRequest};
use reader_ops::Bytes;
use reader_ops::edit::forms::{self, Value};
use reader_ops::edit::{self, EditDoc, Op, SaveOptions};
use reader_ops::inspect::Inspector;
use std::sync::Arc;

/// One 300 x 400 page with a text field, a multi-line one, a check box (with its own appearances),
/// a radio group of two (without any), a combo box and a list box.
fn doc() -> Vec<u8> {
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R 6 0 R 7 0 R 8 0 R 11 0 R 12 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 13 0 R >> >> >> >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >>",
        "<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Annots [5 0 R 6 0 R 7 0 R 9 0 R 10 0 R 11 0 R 12 0 R] >>",
        "<< /Length 0 >>\nstream\n\nendstream",
        "<< /FT /Tx /T (name) /TU (Your name) /Type /Annot /Subtype /Widget /Rect [20 350 200 370] /P 3 0 R >>",
        "<< /FT /Tx /T (notes) /Ff 4096 /Type /Annot /Subtype /Widget /Rect [20 250 200 340] /P 3 0 R /DA (/Helv 10 Tf 0 0 1 rg) >>",
        "<< /FT /Btn /T (agree) /V /Off /Type /Annot /Subtype /Widget /Rect [20 220 34 234] /P 3 0 R /AS /Off /AP << /N << /Yes 14 0 R /Off 15 0 R >> >> >>",
        "<< /FT /Btn /T (size) /Ff 49152 /Kids [9 0 R 10 0 R] >>",
        "<< /Parent 8 0 R /Type /Annot /Subtype /Widget /Rect [20 190 34 204] /P 3 0 R /MK << >> /AP << /N << /S 14 0 R /Off 15 0 R >> >> /AS /Off >>",
        "<< /Parent 8 0 R /Type /Annot /Subtype /Widget /Rect [60 190 74 204] /P 3 0 R >>",
        "<< /FT /Ch /T (colour) /Ff 131072 /Opt [[(r) (Red)] [(g) (Green)]] /Type /Annot /Subtype /Widget /Rect [20 150 200 170] /P 3 0 R >>",
        "<< /FT /Ch /T (days) /Ff 2097152 /Opt [(Mon) (Tue) (Wed)] /Type /Annot /Subtype /Widget /Rect [20 60 200 140] /P 3 0 R /Q 1 >>",
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
        "<< /Type /XObject /Subtype /Form /BBox [0 0 14 14] /Length 13 >>\nstream\n0 g 2 2 10 10 re f\nendstream",
        "<< /Type /XObject /Subtype /Form /BBox [0 0 14 14] /Length 0 >>\nstream\n\nendstream",
    ];
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let x = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", objs.len() + 1).as_bytes());
    for o in offs {
        out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

/// The form of `doc` in a certified document: /Perms /DocMDP points at the certification's signature
/// (filling allowed, P 2), and a usage-rights signature (/UR3), which filling does break.
fn certified() -> Vec<u8> {
    let plain = String::from_utf8(doc()).unwrap();
    let cat = "<< /Type /Catalog /Pages 2 0 R /AcroForm";
    let at = plain.find(cat).unwrap();
    let certified = plain.replacen(cat, "<< /Type /Catalog /Pages 2 0 R /Perms << /DocMDP << /Type /Sig /Filter /Adobe.PPKLite /Contents <00> /Reference [<< /TransformMethod /DocMDP /TransformParams << /P 2 /V /1.2 >> >>] >> /UR3 << /Type /Sig /Contents <00> >> >> /AcroForm", 1);
    let _ = at;
    // The xref offsets are off by the insertion: rebuilt as the engine reads it (repaired).
    certified.into_bytes()
}

fn open(b: &[u8]) -> EditDoc {
    edit::open(Arc::new(Bytes::Owned(b.to_vec())), None, None).unwrap()
}

fn values(d: &EditDoc) -> Vec<(String, Value)> {
    forms::fields(d).into_iter().map(|f| (f.name, f.value)).collect()
}

fn filled() -> Vec<(&'static str, Value)> {
    vec![
        ("name", Value::Text("Ada Lövelace".into())),
        ("notes", Value::Text("A first line that is long enough to wrap in the box.\nAnd a second.".into())),
        ("agree", Value::On(Some("Yes".into()))),
        ("size", Value::On(Some("Yes".into()))),
        ("colour", Value::Choice(vec!["g".into()])),
        ("days", Value::Choice(vec!["Mon".into(), "Wed".into()])),
    ]
}

fn fill(d: &mut EditDoc) {
    let fs = forms::fields(d);
    let values = filled().into_iter().map(|(n, v)| (fs.iter().find(|f| f.name == n).unwrap().field, v)).collect();
    d.apply(Op::SetFields { values }).unwrap();
}

/// Filling a certified document's form keeps its certification (/Perms /DocMDP, the security
/// review's M-5); only the usage-rights signature, which filling breaks, goes.
fn filling_keeps_the_certification() {
    let mut d = open(&certified());
    assert_eq!(forms::certification(&d), Some(2), "certified, filling allowed");
    assert_eq!(forms::certification(&open(&doc())), None);
    fill(&mut d);
    let out = d.to_bytes(&SaveOptions::default()).unwrap();
    let src = reader_ops::pdf::Source::open(Arc::new(Bytes::Owned(out)), None, 0).unwrap();
    let r = src.root();
    let cat = src.get_dict(r.num, r.gn).unwrap();
    let perms = cat.get(b"Perms").and_then(|p| match p {
        reader_ops::pdf::Obj::Dict(d) => Some(d.clone()),
        reader_ops::pdf::Obj::Ref(r) => src.get_dict(r.num, r.gn),
        _ => None,
    });
    let perms = perms.expect("/Perms is gone: the certification with it");
    assert!(perms.has(b"DocMDP") && !perms.has(b"UR3"), "{perms:?}");
}

/// A signed field whose type it inherits from its parent, and a certification alone, count as
/// signatures (the save policy keeps them valid by appending).
fn signatures_inherit_their_type_and_count_certifications() {
    let plain = String::from_utf8(doc()).unwrap();
    // The radio group's parent becomes a signature field: its kid (with a value) inherits /FT.
    let inherited = plain.replacen("<< /FT /Btn /T (size) /Ff 49152 /Kids [9 0 R 10 0 R] >>", "<< /FT /Sig /T (size) /Kids [9 0 R 10 0 R] >>", 1).replacen("<< /Parent 8 0 R /Type /Annot /Subtype /Widget /Rect [20 190 34 204]", "<< /Parent 8 0 R /T (a) /V << /Type /Sig /Contents <00> >> /Type /Annot /Subtype /Widget /Rect [20 190 34 204]", 1);
    assert_eq!(open(inherited.as_bytes()).signatures(), 1, "a signature field typed by its parent");
    assert!(open(&certified()).signatures() >= 1, "a certified document");
}

fn filled_values_save_incrementally_and_read_back() {
    let base = doc();
    let mut d = open(&base);
    // The radio group's second button has no on-state of its own (it gets "Yes"); choose the first.
    let mut want = filled();
    want[3].1 = Value::On(Some("S".into()));
    let fs = forms::fields(&d);
    let ids: Vec<_> = want.iter().map(|(n, v)| (fs.iter().find(|f| f.name == *n).unwrap().field, v.clone())).collect();
    d.apply(Op::SetFields { values: ids }).unwrap();
    let saved = d.to_bytes(&SaveOptions::default()).unwrap();
    assert!(saved.starts_with(&base), "not an incremental update");
    let want: Vec<(String, Value)> = want.into_iter().map(|(n, v)| (n.to_string(), v)).collect();
    assert_eq!(values(&d), want);
    assert_eq!(values(&open(&saved)), want);
    // The inspector (the CLI's forms) sees the values, and an appearance on every widget.
    let ins = Inspector::open(Arc::new(Bytes::Owned(saved.clone())), None).unwrap();
    let f = ins.form();
    let v: Vec<Option<String>> = f.fields.iter().map(|f| f.value.as_ref().map(|v| v.to_string())).collect();
    assert_eq!(v[0].as_deref(), Some("\"Ada Lövelace\""));
    assert_eq!(f.fields[2].checked, Some(true));
    assert_eq!(f.fields[3].checked, Some(true));
    assert_eq!(v[4].as_deref(), Some("\"g\""));
    let e = open(&saved);
    for fd in forms::fields(&e) {
        for w in fd.widgets {
            let wd = e.get_dict(w.annot).unwrap();
            assert!(wd.has(b"AP"), "{} has no appearance", fd.name);
        }
    }
    // The radio buttons show the chosen one.
    let as_of = |i: usize| e.get_dict(forms::fields(&e)[3].widgets[i].annot).unwrap().name(b"AS").map(|n| n.to_vec());
    assert_eq!((as_of(0), as_of(1)), (Some(b"S".to_vec()), Some(b"Off".to_vec())));
}

fn appearances_draw_the_values() {
    let base = doc();
    let mut d = open(&base);
    fill(&mut d);
    let saved = Document::from_bytes(d.to_bytes(&SaveOptions::default()).unwrap(), None).unwrap();
    let preview = Document::from_bytes(base, None).unwrap().with_overlay(d.overlay().unwrap()).unwrap();
    for doc in [&preview, &saved] {
        let b = doc.render(&RenderRequest::page(0, 2.0), &CancelToken::new()).unwrap();
        // Dark pixels inside a page-space box (top-left origin), at scale 2.
        let ink = |r: [f64; 4]| {
            let mut n = 0;
            for y in (r[1] * 2.0) as u32..(r[3] * 2.0) as u32 {
                for x in (r[0] * 2.0) as u32..(r[2] * 2.0) as u32 {
                    let i = ((y * b.width + x) * 4) as usize;
                    if b.data[i] < 128 && b.data[i + 1] < 128 {
                        n += 1;
                    }
                }
            }
            n
        };
        assert!(ink([20.0, 30.0, 200.0, 50.0]) > 50, "name not drawn");
        assert!(ink([20.0, 60.0, 200.0, 150.0]) > 50, "notes not drawn");
        assert!(ink([20.0, 166.0, 34.0, 180.0]) > 20, "check box not drawn");
        assert!(ink([60.0, 196.0, 74.0, 210.0]) > 10, "radio button not drawn");
        assert!(ink([20.0, 230.0, 200.0, 250.0]) > 50, "combo box not drawn");
        assert!(ink([20.0, 260.0, 200.0, 340.0]) > 50, "list box not drawn");
        assert_eq!(ink([220.0, 30.0, 290.0, 380.0]), 0);
    }
}

/// M-5 (security review): filling keeps a certification signature; signatures inherit their type.
#[test]
fn filling_keeps_certifications() {
    let cases: &[(&str, fn())] = &[
        ("filling_keeps_the_certification", filling_keeps_the_certification),
        ("signatures_inherit_their_type_and_count_certifications", signatures_inherit_their_type_and_count_certifications),
    ];
    for (name, case) in cases {
        eprintln!("case: {name}");
        case();
    }
}

/// Fill forms: values saved incrementally and read back, their appearances drawn.
#[test]
fn forms_fill_and_read_back() {
    let cases: &[(&str, fn())] = &[
        ("filled_values_save_incrementally_and_read_back", filled_values_save_incrementally_and_read_back),
        ("appearances_draw_the_values", appearances_draw_the_values),
    ];
    for (name, case) in cases {
        eprintln!("case: {name}");
        case();
    }
}


// ---- The form model: a widget's own /DA and /Ff, and a field's default value (G22) ----

/// A PDF of `objs`, references 1-based, the catalog first.
fn pdf(objs: Vec<String>) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let x = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", objs.len() + 1).as_bytes());
    for o in offs {
        out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

/// One text field with three widgets: their own /DA at 12 and 8 pt, and one with none (the field's
/// 23 pt). One page, 300 x 400, no appearances.
fn widgets_with_their_own_da() -> Vec<u8> {
    let w = |rect: &str, da: &str| format!("<< /Parent 5 0 R /Type /Annot /Subtype /Widget /Rect {rect} /P 3 0 R{da} >>");
    pdf(vec![
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R] /DA (/Helv 23 Tf 0 g) /DR << /Font << /Helv 9 0 R >> >> >> >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Annots [6 0 R 7 0 R 8 0 R] >>".into(),
        "<< /Length 0 >>\nstream\n\nendstream".into(),
        "<< /FT /Tx /T (visitor) /Kids [6 0 R 7 0 R 8 0 R] /DA (/Helv 23 Tf 0 g) >>".into(),
        w("[20 350 200 370]", " /DA (/Helv 12 Tf 0 g)"),
        w("[20 300 200 320]", " /DA (/Helv 8 Tf 0 g)"),
        w("[20 250 200 270]", ""),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
    ])
}

/// A widget's `/AP /N` content, decoded.
fn normal(d: &EditDoc, annot: reader_ops::pdf::Ref) -> Option<String> {
    let wd = d.get_dict(annot)?;
    let n = d.dget(&wd, b"AP").and_then(|ap| ap.as_dict().and_then(|a| d.dget(a, b"N")))?;
    match n {
        reader_ops::pdf::Obj::Stream(s) => Some(String::from_utf8_lossy(&d.stream_decoded(&s)?).into_owned()),
        _ => None,
    }
}

/// Each widget of a field is set at its own /DA's size: 12, 8, and the field's 23 where it has none.
fn each_widget_keeps_its_own_da() {
    let mut d = open(&widgets_with_their_own_da());
    let fs = forms::fields(&d);
    assert_eq!(fs.len(), 1);
    let sizes: Vec<f64> = fs[0].widgets.iter().map(|w| forms::text_size(&d, &fs[0], w, "Ada")).collect();
    assert_eq!(sizes, vec![12.0, 8.0, 23.0], "text_size follows the widget's /DA, then the field's");
    // What is written is what is typed at: each widget's appearance sets its own size.
    d.apply(Op::SetFields { values: vec![(fs[0].field, Value::Text("Ada".into()))] }).unwrap();
    let fs = forms::fields(&d);
    let drawn: Vec<String> = fs[0].widgets.iter().filter_map(|w| normal(&d, w.annot)).collect();
    assert_eq!(drawn.len(), 3);
    for (ap, size) in drawn.iter().zip(["12.00 Tf", "8.00 Tf", "23.00 Tf"]) {
        assert!(ap.contains(size), "an appearance is not set at {size}: {ap}");
        assert!(ap.contains("(Ada)"), "an appearance doesn't show the value: {ap}");
    }
}

/// One text field `shared` with two widgets, the second carrying its own /Ff bit 1 (read-only).
fn widgets_with_their_own_flags(field_flags: i64) -> Vec<u8> {
    pdf(vec![
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R] /DA (/Helv 12 Tf 0 g) /DR << /Font << /Helv 8 0 R >> >> >> >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Annots [6 0 R 7 0 R] >>".into(),
        "<< /Length 0 >>\nstream\n\nendstream".into(),
        format!("<< /FT /Tx /T (shared) /Kids [6 0 R 7 0 R]{} >>", if field_flags == 0 { String::new() } else { format!(" /Ff {field_flags}") }),
        "<< /Parent 5 0 R /Type /Annot /Subtype /Widget /Rect [20 350 200 370] /P 3 0 R >>".into(),
        "<< /Parent 5 0 R /Type /Annot /Subtype /Widget /Rect [20 300 200 320] /P 3 0 R /Ff 1 >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
    ])
}

/// A widget's own /Ff bit 1 makes that widget read-only: Tab skips it, its sibling stays editable.
fn a_widgets_own_read_only_flag_counts() {
    let d = open(&widgets_with_their_own_flags(0));
    let fs = forms::fields(&d);
    assert!(!fs[0].read_only, "the field isn't read-only");
    assert_eq!((fs[0].widgets[0].read_only, fs[0].widgets[1].read_only), (false, true), "only the second widget is");
    assert_eq!(forms::tab_order(&fs), vec![(0, 0)], "Tab skips the read-only widget");
}

/// The field's own /Ff bit 1 still makes every widget of it read-only.
fn a_fields_read_only_flag_covers_its_widgets() {
    let d = open(&widgets_with_their_own_flags(1));
    let fs = forms::fields(&d);
    assert!(fs[0].read_only);
    assert!(fs[0].widgets.iter().all(|w| w.read_only));
    assert!(forms::tab_order(&fs).is_empty());
}

/// One text field `visitor` with `/DV (Visitor)`, no /V (or an explicit empty one), no appearance.
fn default_value(v: Option<&str>) -> Vec<u8> {
    pdf(vec![
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R] /DA (/Helv 12 Tf 0 g) /DR << /Font << /Helv 6 0 R >> >> >> >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Annots [5 0 R] >>".into(),
        "<< /Length 0 >>\nstream\n\nendstream".into(),
        format!(
            "<< /FT /Tx /T (visitor) /DV (Visitor) /Type /Annot /Subtype /Widget /Rect [20 350 200 370] /P 3 0 R{} >>",
            v.map(|v| format!(" /V ({v})")).unwrap_or_default()
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
    ])
}

/// Dark pixels in a page-space box (top-left origin) of a bitmap rendered at scale 2.
fn ink_of(b: &reader_core::Bitmap, r: [f64; 4]) -> usize {
    let mut n = 0;
    for y in (r[1] * 2.0) as u32 + 1..((r[3] * 2.0) as u32).min(b.height) {
        for x in (r[0] * 2.0) as u32 + 1..((r[2] * 2.0) as u32).min(b.width) {
            let i = ((y * b.width + x) * 4) as usize;
            if b.data[i] < 128 && b.data[i + 1] < 128 {
                n += 1;
            }
        }
    }
    n
}

/// A field with no /V shows its /DV; an explicit empty /V stays empty; /DV survives a value.
fn the_default_value_is_the_fields_until_it_has_one() {
    let base = default_value(None);
    let mut d = open(&base);
    let f = forms::fields(&d).remove(0);
    assert_eq!(f.value, Value::Text("Visitor".into()), "no /V: the default value is the field's");
    // No appearance in the file: one is drawn, showing the default, and it renders.
    assert_eq!(forms::ensure_appearances(&mut d).unwrap(), 1);
    let ap = normal(&d, f.widgets[0].annot).expect("an appearance was drawn");
    assert!(ap.contains("(Visitor)"), "the appearance doesn't show the default: {ap}");
    let doc = Document::from_bytes(base, None).unwrap().with_overlay(d.overlay().unwrap()).unwrap();
    let b = doc.render(&RenderRequest::page(0, 2.0), &CancelToken::new()).unwrap();
    assert!(ink_of(&b, [20.0, 30.0, 200.0, 50.0]) > 50, "the default value isn't drawn");

    // A value set is the field's; the default stays in the file next to it.
    d.apply(Op::SetFields { values: vec![(f.field, Value::Text("Ada".into()))] }).unwrap();
    assert_eq!(forms::fields(&d)[0].value, Value::Text("Ada".into()));
    let fd = d.get_dict(f.field).unwrap();
    assert!(fd.has(b"DV"), "setting a value dropped /DV");
    assert!(normal(&d, f.widgets[0].annot).is_some_and(|ap| ap.contains("(Ada)")));

    // Cleared, the field stays empty: /V is written empty rather than dropped, so the default
    // doesn't come back as the value.
    d.apply(Op::SetFields { values: vec![(f.field, Value::Text(String::new()))] }).unwrap();
    assert_eq!(forms::fields(&d)[0].value, Value::Text(String::new()), "a cleared field shows nothing, not its /DV");
    let fd = d.get_dict(f.field).unwrap();
    assert!(matches!(d.dget(&fd, b"V"), Some(reader_ops::pdf::Obj::Str(s)) if s.is_empty()), "a cleared field has no empty /V");
}

/// An explicit /V () wins over /DV: a field someone cleared on purpose stays empty.
fn an_explicit_empty_value_wins_over_the_default() {
    let mut d = open(&default_value(Some("")));
    let f = forms::fields(&d).remove(0);
    assert_eq!(f.value, Value::Text(String::new()));
    assert_eq!(forms::ensure_appearances(&mut d).unwrap(), 1);
    let ap = normal(&d, f.widgets[0].annot).expect("an appearance was drawn");
    assert!(!ap.contains("Visitor"), "an empty /V drew the default: {ap}");
}

#[test]
fn forms_model() {
    let cases: &[(&str, fn())] = &[
        ("each_widget_keeps_its_own_da", each_widget_keeps_its_own_da),
        ("a_widgets_own_read_only_flag_counts", a_widgets_own_read_only_flag_counts),
        ("a_fields_read_only_flag_covers_its_widgets", a_fields_read_only_flag_covers_its_widgets),
        ("the_default_value_is_the_fields_until_it_has_one", the_default_value_is_the_fields_until_it_has_one),
        ("an_explicit_empty_value_wins_over_the_default", an_explicit_empty_value_wins_over_the_default),
    ];
    // Each case runs, its failure kept, so one run says every gap there is.
    let mut failed = Vec::new();
    for (name, case) in cases {
        eprintln!("case: {name}");
        let ok = std::panic::catch_unwind(case).is_ok();
        eprintln!("case: {name}: {}", if ok { "ok" } else { "FAILED" });
        if !ok {
            failed.push(*name);
        }
    }
    assert!(failed.is_empty(), "{} cases failed: {failed:?}", failed.len());
}
