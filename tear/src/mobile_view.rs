//! The embeddable reader in Rune's real headless runtime, including contact capture.
//! The planted regression starts a selection on finger down, before the drag threshold.
use reader_core::Point;
use reader_desktop::rune::{
    Env, Key, KeyEvent, Mods, Runtime,
    TouchPhase::{Ended, Moved, Started},
};
use reader_mobile_view::{MobileView, Request};
use serde::{Deserialize, Serialize};
use std::sync::mpsc::{Receiver, Sender, channel};
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "mobile-view";
const BUG: &str = "mobile-drag-selects";
const PHONE: (f32, f32) = (390., 844.);
const FRAME: f64 = 1. / 60.;
type Window = Runtime<MobileView>;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
enum Action {
    Open(u8),
    Drag(u8),
    Press(bool),
    Pinch,
    Tap,
    DoubleTap,
    Rotate(u8),
    Sheet(u8),
    Edit,
    Form,
    Redact,
    Note,
    Save(bool),
    Find,
}
struct Suite;
impl Test for Suite {
    type State = usize;
    type Action = Action;
    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some("Touch pan, selection, zoom, editing and sheets in a Rune mobile reader".into()),
            max_steps: Some(16),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }
    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, Suite)
    }
    fn state(&self) -> usize {
        0
    }
    fn choices(&self, w: &World<'_, usize>) -> Vec<Choice<Action>> {
        use Action::*;
        if *w.state == 0 {
            return vec![Choice::exact(Open(0))];
        }
        if *w.state == 1 {
            return [40, 90, 128].map(|d| Choice::exact(Drag(d))).into();
        }
        let mut v = vec![
            Open(0),
            Open(1),
            Open(2),
            Drag(50),
            Drag(100),
            Press(true),
            Press(false),
            Pinch,
            Tap,
            DoubleTap,
            Rotate(0),
            Rotate(1),
            Rotate(2),
            Edit,
            Form,
            Redact,
            Note,
            Save(false),
            Save(true),
            Find,
        ];
        v.extend((0..10).map(Sheet));
        v.into_iter().map(Choice::exact).collect()
    }
    fn act(&self, w: &mut World<'_, usize>, action: Action) -> Result<(), Failure> {
        *w.state += 1;
        w.send(HOST, action);
        Ok(())
    }
}

// Runtime is !Send. Only the trial thread touches Rune or its state.
struct Runner {
    tx: Sender<(Action, bool)>,
    rx: Receiver<Result<(), String>>,
}
impl Host for Suite {
    type App = Runner;
    type Action = Action;
    type Reply = ();
    type Snap = ();
    fn open(&self, _: &HostCtx) -> Result<Runner, Failure> {
        let (tx, requests) = channel();
        let (replies, rx) = channel();
        std::thread::Builder::new()
            .name(HOST.into())
            .spawn(move || {
                reader_desktop::init_headless_process();
                let mut rt = Runtime::new(MobileView::new(), |s, _| s.view(reader_mobile_view::kit(s.dark)), PHONE, Env::new(false, 1.));
                let mut time = 1.;
                while let Ok((action, bug)) = requests.recv() {
                    let result = step(&mut rt, action, time, bug);
                    time += 2.;
                    if replies.send(result).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| Failure::assert("mobile-thread", e.to_string()))?;
        Ok(Runner { tx, rx })
    }
    fn act(&self, r: &mut Runner, a: Action, ctx: &HostCtx) -> Result<(), Failure> {
        r.tx.send((a, ctx.bug.as_deref() == Some(BUG))).map_err(|e| Failure::assert("mobile-runtime", e.to_string()))?;
        r.rx.recv().map_err(|e| Failure::assert("mobile-runtime", e.to_string()))?.map_err(|e| Failure::assert("mobile-property", format!("{a:?}: {e}")))
    }
    fn observe(&self, _: &Runner, _: &HostCtx) -> Option<()> {
        Some(())
    }
}

fn paint(rt: &mut Window) {
    rt.invalidate();
    // Inspect the settled viewport, not the previous orientation during Rune’s resize motion.
    for _ in 0..3 {
        rt.frame(FRAME);
        rt.settle_all();
    }
}
fn open(rt: &mut Window, kind: u8) -> Result<(), String> {
    let (name, bytes) = match kind {
        1 => ("form.pdf", form_pdf()),
        2 => ("scan.pdf", scan_pdf()),
        _ => ("report", text_pdf(4)),
    };
    rt.state.open(name, bytes.into())?;
    paint(rt);
    if rt.state.name() != name || rt.find("mobile-canvas").is_none() {
        return Err("missing document canvas".into());
    }
    Ok(())
}

fn click(rt: &mut Window, label: &str) -> Result<(), String> {
    rt.try_click_by_role("button", label).map_err(|e| format!("{label}: {e}"))?;
    paint(rt);
    Ok(())
}
fn type_value(rt: &mut Window, words: &str) -> Result<(), String> {
    rt.try_click("mobile-input").map_err(|e| e.to_string())?;
    rt.frame(FRAME);
    rt.key(KeyEvent { key: Key::Text("a".into()), mods: Mods { cmd: true, ..Default::default() } });
    rt.frame(FRAME);
    rt.paste(words);
    paint(rt);
    rt.try_click_by_role_in("mobile-sheet", "button", "Done").map_err(|e| e.to_string())?;
    paint(rt);
    Ok(())
}

fn step(rt: &mut Window, action: Action, time: f64, bug: bool) -> Result<(), String> {
    use Action::*;
    rt.state.show(None);
    if rt.state.reading {
        rt.state.back();
    }
    if rt.state.selection().is_some() || rt.state.tool().is_some() {
        rt.state.back();
    }
    if matches!(action, Drag(_) | Press(_) | Edit | Find | Tap | DoubleTap | Pinch) {
        rt.set_viewport(PHONE, 1.);
        paint(rt);
        if rt.state.document().is_none_or(|d| d.page_count() != 4) {
            open(rt, 0)?;
        }
        rt.state.zoom_at(0.001, Point::new(0., 0.));
        rt.state.goto(0);
    }
    paint(rt);
    let z = rt.state.zoom();
    let at = Point::new(8. + 64. * z, 12. + 194. * z);
    match action {
        Open(kind) => open(rt, kind)?,
        Drag(distance) => {
            let before = rt.state.scroll()[1];
            rt.touch(1, Started, at.x, at.y, time);
            rt.frame(FRAME);
            if bug {
                rt.state.select_word(at);
            }
            for i in 1..=4 {
                rt.touch(1, Moved, at.x, at.y - distance as f32 * i as f32 / 4., time + i as f64 * 0.02);
                rt.frame(FRAME);
                if rt.state.selection().is_some() {
                    return Err("one finger drag selected text".into());
                }
            }
            rt.touch(1, Ended, at.x, at.y - distance as f32, time + 0.1);
            rt.frame(FRAME);
            if rt.state.scroll()[1] < before + distance as f32 - 2. || rt.state.selection().is_some() {
                return Err(format!("expected pan from {before}, got {:?}", rt.state.scroll()));
            }
            let released = rt.state.scroll()[1];
            rt.state.tick(time + 0.12);
            if rt.state.scroll()[1] <= released {
                return Err("pan had no momentum".into());
            }
        }
        Redact | Note => {
            rt.set_viewport(PHONE, 1.);
            paint(rt);
            open(rt, 0)?;
            let redact = matches!(action, Redact);
            let (x, y) = if redact { (65., 184.) } else { (245., 310.) };
            rt.state.select_tool(if redact { reader_mobile_view::Tool::Redact } else { reader_mobile_view::Tool::Note });
            paint(rt);
            rt.touch(8, Started, x, y, time);
            rt.touch(8, Ended, x, y, time + 0.06);
            paint(rt);
            if redact {
                if rt.state.dirty() {
                    return Err("redaction ran before confirmation".into());
                }
                click(rt, "Apply redactions")?;
            } else {
                type_value(rt, "A note")?;
            }
            let bytes = rt.state.save_bytes()?;
            let reopened = reader_core::Document::from_bytes(bytes, None).map_err(|e| e.to_string())?;
            if redact {
                let words = reopened.text_page(0).map_err(|e| e.to_string())?.text();
                if words.contains("Sample") || !words.contains("text") {
                    return Err("redaction did not isolate the marked word".into());
                }
            } else {
                if !reopened.annots(0).iter().any(|a| a.note() && a.contents.as_deref() == Some("A note")) {
                    return Err("saved note missing".into());
                }
                rt.touch(8, Started, x + 5., y + 5., time + 0.6);
                rt.touch(8, Ended, x + 5., y + 5., time + 0.66);
                paint(rt);
                if rt.state.sheet() != Some(reader_mobile_view::Sheet::Note) {
                    return Err("note could not be opened".into());
                }
                rt.state.back();
            }
            rt.state.undo();
        }
        Form => {
            rt.set_viewport(PHONE, 1.);
            open(rt, 1)?;
            rt.touch(4, Started, 115., 126., time);
            rt.touch(4, Ended, 115., 126., time + 0.06);
            paint(rt);
            type_value(rt, "Bob")?;
            if !rt.state.dirty() {
                return Err("field edit did not change the document".into());
            }
            let bytes = rt.state.save_bytes()?;
            let doc = reader_ops::edit::open(std::sync::Arc::new(reader_ops::Bytes::Owned(bytes)), None, None).map_err(|e| e.to_string())?;
            if !reader_ops::edit::forms::fields(&doc).iter().any(|f| matches!(&f.value,reader_ops::edit::forms::Value::Text(value) if value=="Bob")) {
                return Err("field did not round trip".into());
            }
            rt.state.undo();
        }
        Save(drive) => {
            rt.set_viewport(PHONE, 1.);
            paint(rt);
            click(rt, "Save")?;
            click(rt, if drive { "Save to Google Drive" } else { "Download" })?;
            let bytes = match rt.state.take_request() {
                Some(Request::Download(name, data)) if !drive && name.ends_with(".pdf") => data,
                Some(Request::DriveSave(name, data)) if drive && name.ends_with(".pdf") => data,
                _ => return Err("wrong host request".into()),
            };
            let reopened = reader_core::Document::from_bytes(bytes, None).map_err(|e| e.to_string())?;
            if reopened.page_count() != rt.state.document().unwrap().page_count() {
                return Err("save changed the page count".into());
            }
        }
        Press(_) | Edit => {
            rt.touch(2, Started, at.x, at.y, time);
            rt.frame(FRAME);
            rt.state.tick(time + 0.55);
            rt.touch(2, Ended, at.x, at.y, time + 0.6);
            paint(rt);
            if rt.state.selected_text() != "Sample" || rt.find("selection-actions").is_none() {
                return Err(format!("long press selected {:?}", rt.state.selected_text()));
            }
            match action {
                Press(false) => {
                    click(rt, "Copy")?;
                    if !matches!(rt.state.take_request(),Some(Request::Copy(s)) if s=="Sample") {
                        return Err("copy lost the selected word".into());
                    }
                }
                Press(true) => {
                    click(rt, "Edit text")?;
                    if rt.state.sheet() != Some(reader_mobile_view::Sheet::Input) {
                        return Err("no text editor".into());
                    }
                    type_value(rt, "Simple")?;
                    if !rt.state.document().unwrap().text_page(0).map_err(|e| e.to_string())?.text().contains("Simple") {
                        return Err(format!("text edit was not previewed: {:?}", rt.state.error()));
                    }
                    rt.state.undo();
                }
                _ => {
                    let before = rt.state.document().unwrap().annots(0).len();
                    click(rt, "Highlight")?;
                    if !rt.state.dirty() || rt.state.document().unwrap().annots(0).len() != before + 1 {
                        return Err("highlight missing".into());
                    }
                    rt.state.undo();
                    if rt.state.dirty() || rt.state.document().unwrap().annots(0).len() != before {
                        return Err("undo lost clean state".into());
                    }
                    rt.state.redo();
                    if !rt.state.dirty() {
                        return Err("redo lost edit".into());
                    }
                    let bytes = rt.state.save_bytes()?;
                    rt.state.saved(rt.state.revision());
                    rt.state.open("saved.pdf", bytes.into())?;
                    if rt.state.dirty() || rt.state.document().unwrap().annots(0).len() != before + 1 {
                        return Err("save lost highlight".into());
                    }
                }
            }
        }
        Pinch => {
            for (id, x) in [(1, 145.), (2, 245.)] {
                rt.touch(id, Started, x, 330., time);
            }
            rt.frame(FRAME);
            for (id, x) in [(1, 95.), (2, 295.)] {
                rt.touch(id, Moved, x, 330., time + 0.1);
            }
            rt.frame(FRAME);
            for (id, x) in [(1, 95.), (2, 295.)] {
                rt.touch(id, Ended, x, 330., time + 0.2);
            }
            rt.frame(FRAME);
            // At fit width, the first sheet starts at (8,12); at 2x it has the full 12pt gutter on both axes.
            let scroll = rt.state.scroll();
            let focal = Point::new((scroll[0] + 195. - 12.) / rt.state.zoom(), (scroll[1] + 330. - 12.) / rt.state.zoom());
            if (focal.x - (195. - 8.) / z).abs() > 2. || (focal.y - (330. - 12.) / z).abs() > 2. {
                return Err(format!("pinch moved the focal point: {scroll:?}"));
            }
            if (rt.state.zoom() / z - 2.).abs() > 0.03 {
                return Err(format!("pinch: {z} -> {}", rt.state.zoom()));
            }
        }
        Tap | DoubleTap => {
            let before = rt.state.chrome();
            for i in 0..if matches!(action, Tap) { 1 } else { 2 } {
                let t = time + i as f64 * 0.15;
                rt.touch(3, Started, 250., 330., t);
                rt.touch(3, Ended, 250., 330., t + 0.05);
                rt.frame(FRAME);
            }
            if matches!(action, Tap) && before == rt.state.chrome() {
                return Err("tap did not toggle chrome".into());
            }
            if matches!(action, DoubleTap) && rt.state.zoom() <= z {
                return Err("double tap did not zoom".into());
            }
        }
        Rotate(i) => {
            let (w, h) = [PHONE, (844., 390.), (768., 1024.)][i as usize];
            rt.set_viewport((w, h), 1.);
            paint(rt);
            for key in ["mobile-canvas", "mobile-find", "mobile-more", "mobile-back"] {
                let (x, y) = rt.find(key).ok_or_else(|| format!("missing {key}"))?;
                if !(0.0..w).contains(&x) || !(0.0..h).contains(&y) {
                    return Err(format!("{key} outside {w} x {h}"));
                }
            }
            rt.state.dark = !rt.state.dark;
        }
        Sheet(i) => {
            use reader_mobile_view::Sheet::*;
            let which = [Pages, Outline, Bookmarks, Find, Read, Tools, Save, Arrange, Layers, Export][i as usize];
            rt.state.show(Some(which));
            paint(rt);
            if rt.find(if which == Find { "mobile-input" } else { "mobile-sheet" }).is_none() {
                return Err(format!("missing {which:?}"));
            }
            if which == Read {
                rt.state.tick(time);
                let before = rt.state.serif;
                click(rt, if before { "Sans" } else { "Serif" })?;
                click(rt, "Sepia")?;
                if rt.state.serif == before || rt.state.paper != 1 {
                    return Err("reading controls did not apply".into());
                }
                paint(rt);
            }
        }
        Find => {
            rt.state.show(Some(reader_mobile_view::Sheet::Find));
            rt.state.find("Sample");
            rt.state.step_hit(true);
            if rt.state.page() == 0 {
                return Err("search failed to reach next page".into());
            }
        }
    }
    paint(rt);
    let s = &rt.state;
    if s.document().is_none_or(|d| s.page() >= d.page_count())
        || !(0.001..=16.01).contains(&s.zoom())
        || s.scroll().iter().any(|v| !v.is_finite() || *v < 0.)
    {
        return Err("page, scroll or zoom escaped its bounds".into());
    }
    if let Some(e) = s.error() {
        return Err(e.into());
    }
    Ok(())
}
pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(Suite)]
}
fn pdf(objs: &[String]) -> Vec<u8> {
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

fn text_content() -> String {
    "BT /F1 20 Tf 56 300 Td (Sample text) Tj ET".into()
}
fn content_obj(content: &str) -> String {
    format!("<< /Length {} >>\nstream\n{}\nendstream", content.len(), content)
}

fn text_pdf(n: usize) -> Vec<u8> {
    let content = text_content();
    let content_ref = 4 + n;
    let mut objs = vec!["<< /Type /Catalog /Pages 2 0 R >>".to_string()];
    let kids: Vec<String> = (0..n).map(|i| format!("{} 0 R", i + 4)).collect();
    objs.push(format!("<< /Type /Pages /Kids [{}] /Count {n} >>", kids.join(" ")));
    objs.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string());
    for _ in 0..n {
        objs.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 420 500] /Resources << /Font << /F1 3 0 R >> >> /Contents {content_ref} 0 R >>"));
    }
    objs.push(content_obj(&content));
    pdf(&objs)
}

fn form_pdf() -> Vec<u8> {
    let content = text_content();
    let objs = vec![
        "<< /Type /Catalog /Pages 2 0 R /AcroForm 6 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 420 500] /Resources << /Font << /F1 5 0 R >> >> /Contents 7 0 R /Annots [8 0 R] >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 420 500] /Resources << /Font << /F1 5 0 R >> >> /Contents 9 0 R >>".to_string(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        "<< /Fields [8 0 R] /DR << /Font << /Helv 5 0 R >> >> /DA (/Helv 0 Tf 0 g) >>".to_string(),
        content_obj(&content),
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /Rect [60 360 320 384] /P 3 0 R /V (Alice) /DA (/Helv 12 Tf 0 g) >>".to_string(),
        content_obj(&content),
    ];
    pdf(&objs)
}

fn scan_pdf() -> Vec<u8> {
    let mut content = String::new();
    content.push_str("q 200 0 0 200 110 120 cm /Im0 Do Q\n");
    let objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 420 500] /Resources << /XObject << /Im0 5 0 R >> /Font << /F1 6 0 R >> >> /Contents 4 0 R >>"
            .to_string(),
        content_obj(&content),
        "<< /Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length 4 >>\nstream\nAAAA\nendstream"
            .to_string(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
    ];
    pdf(&objs)
}
