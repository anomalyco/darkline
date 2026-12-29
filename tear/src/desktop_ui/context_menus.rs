//! Remove a picked object through its real menu, reopen the result and undo the edit.
//! --plant-bug redirects a strike-through's action to the other annotation on the page.

use super::{Desktop, FRAME, Pdf, Rt, settle, stream};
use crate::common;
use reader_core::{CancelToken, Document, RenderRequest};
use reader_desktop::rune::rune_json::Value;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};
use reader_ops::edit::{annots::{self, Markup, Shape}, sign, stamps};
use reader_core::measure::{MeasureData, MeasureKind};
use reader_desktop::edit::markup::{self, Tool};

const CASES: &[(&str, &str)] = &[
    ("strike", "Remove strike-through"), ("highlight", "Remove highlight"), ("underline", "Remove underline"), ("squiggly", "Remove wavy underline"),
    ("note", "Delete note"), ("comment", "Remove highlight"), ("ink", "Delete drawing"), ("pressure", "Delete drawing"),
    ("line", "Delete shape"), ("arrow", "Delete shape"), ("rectangle", "Delete shape"), ("ellipse", "Delete shape"),
    ("polygon", "Delete shape"), ("polyline", "Delete shape"), ("caret", "Delete annotation"), ("cloud", "Delete shape"),
    ("box", "Delete text box"), ("typing", "Delete text box"), ("callout", "Delete callout"), ("free-text", "Delete text box"),
    ("stamp", "Delete stamp"), ("imported-stamp", "Delete stamp"), ("signature", "Delete signature"), ("redaction", "Remove redaction mark"),
    ("length", "Delete measurement"), ("area", "Delete measurement"), ("perimeter", "Delete measurement"), ("count", "Delete measurement"),
    ("other", "Delete annotation"), ("image", "Delete image"), ("text", "Delete text"),
    ("bubble", "Remove highlight"), ("sidebar", "Remove highlight"), ("legacy-signature", "Delete signature"),
    ("typing-callout", "Delete callout"), ("replaced-stamp", "Delete stamp"), ("stamp-over-text", "Delete stamp"),
];

fn fixture(case: &str, plain: bool) -> Vec<u8> {
    let replace = case == "replaced-stamp";
    let case = match case {
        "bubble" | "sidebar" => "comment",
        "stamp-over-text" => "stamp",
        "replaced-stamp" => "imported-stamp",
        _ => case,
    };
    let mut p = Pdf::new();
    p.str(1, "<< /Type /Catalog /Pages 2 0 R >>");
    p.str(2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    let extra = match case {
        "legacy-signature" => Some("/Subtype /Stamp /NM (reader-old) /Contents (Signature)"),
        "typing-callout" => Some("/Subtype /FreeText /IT 10 0 R /NM (reader-box) /Contents (Check pricing) /DA (/Helv 16 Tf 0 0.3 0.7 rg)"),
        "callout" => Some("/Subtype /FreeText /IT /FreeTextCallout /CL [62 610 82 625 100 625] /Contents (Check pricing) /DA (/Helv 16 Tf 0 0.3 0.7 rg)"),
        "free-text" => Some("/Subtype /FreeText /Contents (Check pricing) /DA (/Helv 16 Tf 0 0.3 0.7 rg)"),
        "cloud" => Some("/Subtype /Square /BE << /S /C /I 1 >>"),
        "imported-stamp" => Some("/Subtype /Stamp /Name /Draft /AP << /N 9 0 R >>"),
        "redaction" => Some("/Subtype /Redact /IC [0 0 0] /AP << /N 9 0 R >>"),
        "other" => Some("/Subtype /FileAttachment /Name /Paperclip"),
        _ => None,
    };
    if case == "typing-callout" { p.str(10, "/FreeTextCallout"); }
    if matches!(case, "redaction" | "imported-stamp") {
        let words = if case == "redaction" { "" } else { "BT /F1 20 Tf 42 9 Td (DRAFT) Tj ET" };
        p.str(9, stream(&format!("0.78 0.1 0.1 RG 0.78 0.1 0.1 rg 2 w 1 1 156 29 re S {words}"), "/Type /XObject /Subtype /Form /BBox [0 0 158 31] /Resources << /Font << /F1 4 0 R >> >>"));
    }
    let annots = if let Some(fields) = extra.filter(|_| !plain) {
        p.str(6, format!("<< /Type /Annot {fields} /Rect [100 604 258 635] /F 4 /C [0.1 0.38 0.76] >>"));
        "/Annots [6 0 R]"
    } else { "" };
    p.str(3, format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Resources << /Font << /F1 4 0 R /F2 7 0 R >> /XObject << /Im 8 0 R >> >> /Contents 5 0 R {annots} >>"));
    p.str(4, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>");
    p.str(7, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>");
    p.str(8, stream("215CA905527627ACA864CAD5>", "/Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /ASCIIHexDecode"));
    let image = if case == "image" && !plain { "q 118 0 0 62 112 602 cm /Im Do Q" } else { "" };
    let heading = if (case == "text" && plain) || matches!(case, "box" | "typing" | "free-text" | "callout" | "typing-callout" | "signature" | "stamp" | "imported-stamp" | "image") { "" } else { "BT /F1 24 Tf 100 612 Td (Reifenangebot f\\374r) Tj ET" };
    p.str(5, stream(&format!("0.09 0.12 0.16 rg {heading}
BT /F2 14 Tf 100 570 Td (Sehr geehrte Frau Weber,) Tj 0 -30 Td (vielen Dank f\\374r Ihre Anfrage. Gerne bieten wir Ihnen die) Tj 0 -22 Td (folgenden Reifen inklusive Montage und Auswuchten an.) Tj ET
BT /F1 15 Tf 100 460 Td (Sommerreifen) Tj ET
BT /F2 14 Tf 100 432 Td (4 St\\374ck, inklusive Lieferung) Tj ET {image}"), ""));
    if plain { return p.finish(); }
    let mut d = reader_ops::edit::open(std::sync::Arc::new(reader_ops::Bytes::Owned(p.finish())), None, None).unwrap();
    let date = "D:20260303140000Z";
    let add = |d: &mut reader_ops::edit::EditDoc, m: Markup, id| annots::add(d, 0, &m, id, date).unwrap();
    // A second, unrelated mark must survive every operation.
    add(&mut d, Markup { shape: Shape::Underline(vec![[100., 326., 210., 342.]]), ..Default::default() }, "reader-keep");
    let rect = [100., 167., 267., 193.];
    let (a, b) = ([100., 181.], [267., 181.]);
    let points = vec![[100., 195.], [150., 163.], [267., 182.], [210., 202.]];
    let id = "reader-menu";
    match case {
        "stamp" => {
            let look = stamps::resolve(&stamps::Design::Standard(stamps::Standard::Approved), &stamps::Fill { word: "Approved".into(), ..Default::default() });
            stamps::add(&mut d, 0, [182., 180.], 158., 0., &look, "", id, date).unwrap();
        }
        "signature" => {
            let sig = sign::drawn(&[vec![[0., 30.], [21., 5.], [14., 29.], [36., 9.], [28., 28.], [54., 23.], [66., 5.], [48., 34.], [88., 21.], [122., 22.]]], 2., [0.05, 0.23, 0.56]).unwrap();
            sign::add(&mut d, 0, [100., 150., 268., 196.], &sig, id, date).unwrap();
        }
        _ if extra.is_some() || matches!(case, "image" | "text") => {}
        _ => {
            let shape = match case {
                "strike" => Shape::StrikeOut(vec![rect]),
                "underline" => Shape::Underline(vec![rect]),
                "highlight" | "comment" => Shape::Highlight(vec![rect]),
                "squiggly" => Shape::Squiggly(vec![rect]),
                "note" => Shape::Note([170., 170.]),
                "ink" => Shape::Ink(vec![vec![a, [162., 171.], [190., 191.], b]]),
                "pressure" => Shape::PressureInk(vec![vec![[100., 181., 0.4], [180., 176., 1.], [267., 192., 0.5]]]),
                "box" | "typing" => Shape::FreeText { rect: [100., 165., 285., 202.], size: 22., align: None, border_color: None, fill_color: None, font: None, fit: false },
                "rectangle" => Shape::Square(rect),
                "ellipse" | "count" => Shape::Circle(rect),
                "polygon" | "area" => Shape::Polygon(points),
                "polyline" | "perimeter" => Shape::PolyLine(points),
                "arrow" => Shape::Arrow(a, b),
                "line" | "length" => Shape::Line { from: a, to: b, start_end: Default::default(), end_end: Default::default() },
                "caret" => Shape::Caret(rect),
                _ => unreachable!(),
            };
            let measure = MeasureKind::parse(case).map(|kind| MeasureData { kind, scale: None, unit: Default::default(), depth: None, label: None, count_index: None });
            let contents = match case {
                "box" | "typing" => Some("Check pricing".into()),
                "comment" | "note" => Some("Confirm quantity".into()),
                _ => None,
            };
            let color = if matches!(case, "highlight" | "comment" | "note") { [1., 0.83, 0.16] } else { [0., 0.31, 0.78] };
            add(&mut d, Markup { shape, measure, contents, color, width: 2., ..Default::default() }, id);
        }
    }
    if replace {
        use reader_ops::edit::{replace_pages, source};
        use std::sync::Arc;
        let revised = Arc::new(reader_ops::Bytes::Owned(fixture(case, true)));
        let src = source(revised, None, None, d.source_count() as u16).unwrap();
        let index = d.add_source(Arc::new(src));
        replace_pages::apply_replace_pages(&mut d, index, &[(0, 0)], false).unwrap();
    }
    d.to_bytes(&reader_ops::edit::SaveOptions { new_file: true, ..Default::default() }).unwrap()
}

fn show(rt: &mut Rt, case: &str) -> Result<(), String> {
    if matches!(case, "image" | "text" | "stamp-over-text") {
        markup::set_tool(&mut rt.state, Tool::Text);
        settle(rt);
    }
    if case == "stamp-over-text" {
        // A stamp has its own menu even in Edit mode. Pick a text block first: the
        // general Delete command gives it precedence over the stamp.
        let vp = rt.presented("viewport").ok_or("no viewport")?.0;
        let tab = rt.state.tab().ok_or("no tab")?;
        let p = tab.view.layout.to_view(0, reader_core::Point::new(155., 226.));
        let (x, y) = (vp[0] + p.x - tab.view.scroll[0], vp[1] + p.y - tab.view.scroll[1]);
        rt.pointer_move(x, y);
        rt.frame(FRAME);
        rt.pointer_down(x, y);
        rt.frame(FRAME);
        rt.pointer_up(x, y);
        settle(rt);
        if !reader_desktop::edit::elements::picked(&rt.state) { return Err("text block was not picked".into()); }
    }
    if matches!(case, "typing" | "typing-callout") {
        markup::click(&mut rt.state, 0, [180., 180.]);
        markup::edit_picked(&mut rt.state);
        settle(rt);
    }
    let vp = rt.presented("viewport").ok_or("no viewport")?.0;
    let tab = rt.state.tab().ok_or("no tab")?;
    let point = if case == "note" { [179., 179.] } else { [202., 184.] };
    let p = tab.view.layout.to_view(0, reader_core::Point::new(point[0], point[1]));
    let (x, y) = (vp[0] + p.x - tab.view.scroll[0], vp[1] + p.y - tab.view.scroll[1]);
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    settle(rt);
    if case == "bubble" {
        rt.try_click("own-menu-words").map_err(|e| e.to_string())?;
        settle(rt);
    } else if matches!(case, "sidebar" | "legacy-signature") {
        reader_desktop::own_menu::close(&mut rt.state);
        reader_desktop::edit::notes::toggle(&mut rt.state);
        settle(rt);
    }
    Ok(())
}

fn key(case: &str) -> &'static str {
    match case {
        "bubble" => "note-delete",
        "sidebar" | "legacy-signature" => "note-row-delete",
        _ => "own-menu-delete",
    }
}

fn label<'a>(node: &'a Value, key: &str) -> Option<&'a str> {
    if node.get("key").and_then(|v| v.as_str()) == Some(key) {
        return node.get("name")?.as_str();
    }
    node.get("children")?.as_array()?.iter().find_map(|n| label(n, key))
}

fn check_shortcut_alignment(rt: &Rt, case: &str) -> Result<(), String> {
    let elems = rt.elements();
    let menu = elems
        .iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some("own-menu-menu"))
        .ok_or_else(|| format!("{case}: missing own-menu-menu surface"))?;
    let menu_prefix = format!("{}/", menu.path);
    let row = elems
        .iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some("own-menu-delete") && e.path.starts_with(&menu_prefix))
        .ok_or_else(|| format!("{case}: missing own-menu-delete element"))?;
    let row_prefix = format!("{}/", row.path);
    let shortcut = elems
        .iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some("shortcut") && e.path.starts_with(&row_prefix))
        .ok_or_else(|| format!("{case}: missing shortcut element under own-menu-delete"))?;
    if shortcut.text.as_deref() != Some("⌫") {
        return Err(format!("{case}: expected destructive shortcut '⌫', got {:?}", shortcut.text));
    }
    for slot_key in ["trailing-slot", "chevron-slot", "indicator-slot"] {
        if elems.iter().any(|e| !e.exiting && e.key.as_deref() == Some(slot_key) && e.path.starts_with(&row_prefix)) {
            return Err(format!("{case}: own-menu-delete unexpectedly reserved a {slot_key}"));
        }
    }
    let shortcut_right = shortcut.rect[0] + shortcut.rect[2];
    let expected_right = row.rect[0] + row.rect[2] - row.inset[2];
    if (shortcut_right - expected_right).abs() > 1.0 {
        return Err(format!(
            "{case}: shortcut right edge {shortcut_right:.2} not flush with row right edge {expected_right:.2} (row={:?}, inset={:?})",
            row.rect, row.inset
        ));
    }
    // Any sibling shortcut row in the same menu must share the same flush-right trailing edge.
    for sibling in elems.iter().filter(|e| !e.exiting && e.key.as_deref() == Some("shortcut") && e.path.starts_with(&menu_prefix)) {
        let sib_right = sibling.rect[0] + sibling.rect[2];
        if (sib_right - expected_right).abs() > 1.0 {
            return Err(format!(
                "{case}: sibling shortcut {:?} right edge {sib_right:.2} not flush with menu right edge {expected_right:.2}",
                sibling.text
            ));
        }
    }
    // Every sibling submenu chevron in the menu must align flush with the shortcut right edge.
    let chevrons: Vec<_> = elems
        .iter()
        .filter(|e| !e.exiting && e.key.as_deref() == Some("chevron") && e.path.starts_with(&menu_prefix))
        .collect();
    let expects_submenu = matches!(
        case,
        "strike" | "highlight" | "underline" | "squiggly" | "note" | "comment"
            | "ink" | "pressure" | "line" | "arrow" | "rectangle" | "ellipse"
            | "polygon" | "polyline" | "cloud" | "box"
            | "length" | "area" | "perimeter" | "count"
    );
    if expects_submenu && chevrons.is_empty() {
        return Err(format!("{case}: expected at least one sibling submenu chevron inside own-menu-menu"));
    }
    for chevron in chevrons {
        let chevron_right = chevron.rect[0] + chevron.rect[2];
        if (shortcut_right - chevron_right).abs() > 1.0 {
            return Err(format!(
                "{case}: shortcut right edge {shortcut_right:.2} did not align with sibling chevron right edge {chevron_right:.2}"
            ));
        }
    }
    Ok(())
}

fn saved(rt: &Rt) -> Result<Document, String> {
    let editor = rt.state.tab().and_then(|t| t.edit.editor.as_ref()).ok_or("no editor")?;
    let bytes = editor.doc.to_bytes(&reader_ops::edit::SaveOptions { new_file: true, ..Default::default() }).map_err(|e| e.to_string())?;
    Document::from_bytes(bytes, None).map_err(|e| e.to_string())
}

fn text(d: &Document) -> Result<String, String> {
    d.text_page(0).map(|p| p.text()).map_err(|e| e.to_string())
}

fn pixels(d: &Document) -> Result<Vec<u8>, String> {
    d.render(&RenderRequest { annotations: false, ..RenderRequest::page(0, 0.5) }, &CancelToken::new()).map(|b| b.data).map_err(|e| e.to_string())
}

fn exercise(rt: &mut Rt, path: std::path::PathBuf, (case, expected): (&str, &str), planted: bool) -> Result<(), String> {
    let pdf = fixture(case, false);
    std::fs::write(&path, &pdf).map_err(|e| e.to_string())?;
    let original = Document::from_bytes(pdf, None).map_err(|e| e.to_string())?;
    rt.state.open_path(path);
    settle(rt);
    for _ in 0..600 {
        if rt.state.tab().is_some_and(|t| t.doc.is_some()) { break; }
        rt.frame(FRAME);
        std::thread::yield_now();
    }
    settle(rt);
    show(rt, case)?;
    let tree = rt.accessibility_json();
    let actual = label(&tree, key(case));
    if actual != Some(expected) || rt.presented(key(case)).is_none() {
        return Err(format!("expected visible action {expected:?}, got {actual:?}"));
    }
    if matches!(case, "note" | "comment") && label(&tree, "own-menu-words") != Some("Edit note") {
        return Err("wrong edit target".into());
    }
    if case == "highlight" && label(&tree, "own-menu-words") != Some("Add note") {
        return Err("highlight has no action to add a note".into());
    }
    if key(case) == "own-menu-delete" && !matches!(case, "typing" | "typing-callout") {
        check_shortcut_alignment(rt, case)?;
    }
    if planted && case == "strike" {
        let ed = rt.state.tab().unwrap().edit.editor.as_ref().unwrap();
        rt.state.edit.mk.picked = Some((0, annots::at(&ed.doc, 0, 0).unwrap()));
    }
    rt.try_click(key(case)).map_err(|e| e.to_string())?;
    settle(rt);
    let after = saved(rt)?;
    let leftover = after.annots(0);
    let marks = original.annots(0);
    let keep = marks.iter().find(|a| a.rect[1] > 300.).ok_or("missing second mark")?;
    if leftover.len() != 1 || leftover[0].subtype != keep.subtype || leftover[0].rect != keep.rect {
        return Err(format!("expected only the unrelated underline, got {leftover:?}"));
    }
    // Text extraction also reads type from an annotation's appearance. Compare against
    // the same page without the target, including when it was an image or the heading.
    let bare = Document::from_bytes(fixture(case, true), None).map_err(|e| e.to_string())?;
    if text(&after)? != text(&bare)? || pixels(&after)? != pixels(&bare)? {
        return Err(format!("wrong page content after removal: {:?}", text(&after)?));
    }
    reader_desktop::edit::undo(&mut rt.state);
    settle(rt);
    let restored = saved(rt)?;
    if text(&restored)? != text(&original)? || pixels(&restored)? != pixels(&original)? || restored.annots(0) != marks {
        return Err("undo did not restore the original page and annotations".into());
    }
    if reader_desktop::edit::notes::shown(&rt.state) {
        reader_desktop::edit::notes::toggle(&mut rt.state);
    }
    markup::set_tool(&mut rt.state, Tool::Select);
    settle(rt);
    Ok(())
}

const HOST: &str = "desktop-ui-context-menus";
const BUG: &str = "context-menu-wrong-annotation";

struct MenuHost;

impl Host for MenuHost {
    type App = Desktop;
    type Action = usize;
    type Reply = ();
    type Snap = ();

    fn open(&self, ctx: &HostCtx) -> Result<Desktop, Failure> {
        Desktop::start(common::trial_dir(ctx, HOST)?)
    }

    fn act(&self, app: &mut Desktop, index: usize, ctx: &HostCtx) -> Result<(), Failure> {
        let planted = ctx.bug.as_deref() == Some(BUG);
        let case = CASES[index];
        let path = app.dir.join(format!("{}.pdf", case.0));
        app.run(move |rt| {
            exercise(rt, path, case, planted)?;
            Ok(super::Snap::default())
        }).map(drop).map_err(|e| Failure::assert(format!("{HOST}/{}", case.0), e))
    }
}

pub(super) struct ContextMenus;

impl Test for ContextMenus {
    type State = Vec<bool>;
    type Action = usize;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some("Remove each picked object in a shuffled order, checking page content, remaining annotations and undo".into()),
            max_steps: Some(CASES.len() as u32),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, MenuHost)
    }

    fn state(&self) -> Vec<bool> {
        vec![false; CASES.len()]
    }

    fn choices(&self, w: &World<'_, Self::State>) -> Vec<Choice<usize>> {
        (0..CASES.len()).filter(|&i| !w.state[i]).map(Choice::exact).collect()
    }

    fn act(&self, w: &mut World<'_, Self::State>, index: usize) -> Result<(), Failure> {
        w.send(HOST, index);
        w.state[index] = true;
        Ok(())
    }
}
