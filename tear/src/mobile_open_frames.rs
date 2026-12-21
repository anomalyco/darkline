//! Opening the first document on the touch surface: Home stays up until every page visible
//! in the new viewport has its whole-page preview, then the document appears already covered.
//! Covers both the file-open bytes path and reopening from recents at its saved page.
//! --plant-bug presents the document immediately before its previews are ready; the checks
//! must catch the bare paper frame.
use crate::common;
use reader_desktop::rune::{Env, PaintCommand, Runtime, Tx};
use reader_mobile_view::MobileView;
use serde::{Deserialize, Serialize};
use std::sync::mpsc::{Receiver, Sender, channel};
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "mobile-open-frames";
const BUG: &str = "mobile-open-blank-page";
const PHONE: (f32, f32) = (390., 844.);
const FRAME: f64 = 1. / 60.;

type Window = Runtime<MobileView>;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
enum Action {
    OpenFile,
    Close,
    OpenRecent,
    CloseRecent,
}

struct Suite;

impl Test for Suite {
    type State = usize;
    type Action = Action;
    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some(
                "First open from file bytes and from recents keeps Home until every visible page has its whole preview, then never shows bare paper or a partial page".into(),
            ),
            max_steps: Some(4),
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
        match *w.state {
            0 => vec![Choice::exact(Action::OpenFile)],
            1 => vec![Choice::exact(Action::Close)],
            2 => vec![Choice::exact(Action::OpenRecent)],
            3 => vec![Choice::exact(Action::CloseRecent)],
            _ => Vec::new(),
        }
    }
    fn act(&self, w: &mut World<'_, usize>, action: Action) -> Result<(), Failure> {
        w.send(HOST, action);
        *w.state += 1;
        Ok(())
    }
}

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
        let (ready_tx, ready_rx) = channel::<Result<(), String>>();
        std::thread::Builder::new()
            .name(HOST.into())
            .spawn(move || {
                reader_desktop::init_headless_process();
                let mut rt = Runtime::new(MobileView::new(), |s, _| s.view(reader_mobile_view::kit(s.dark)), PHONE, Env::new(false, 1.));
                let mut now = 1.;
                let setup = setup(&mut rt, &mut now);
                let failed = setup.is_err();
                let _ = ready_tx.send(setup);
                if failed {
                    return;
                }
                let mut saved = None;
                while let Ok((action, planted)) = requests.recv() {
                    let result = step(&mut rt, action, &mut now, planted, &mut saved);
                    if replies.send(result).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| Failure::assert("mobile-open-frames-thread", e.to_string()))?;
        ready_rx
            .recv()
            .map_err(|e| Failure::assert("mobile-open-frames-start", e.to_string()))?
            .map_err(|e| Failure::assert("mobile-open-frames-setup", e))?;
        Ok(Runner { tx, rx })
    }
    fn act(&self, r: &mut Runner, action: Action, ctx: &HostCtx) -> Result<(), Failure> {
        let planted = ctx.bug.as_deref() == Some(BUG);
        r.tx.send((action, planted)).map_err(|e| Failure::assert("mobile-open-frames-runtime", e.to_string()))?;
        r.rx.recv()
            .map_err(|e| Failure::assert("mobile-open-frames-runtime", e.to_string()))?
            .map_err(|e| Failure::assert("mobile-open-frames-property", format!("{action:?}: {e}")))
    }
    fn observe(&self, _: &Runner, _: &HostCtx) -> Option<()> {
        Some(())
    }
}

fn fixture() -> Vec<u8> {
    let stream = |dict: &str, body: &str| format!("<< {dict} /Length {} >>\nstream\n{body}\nendstream", body.len());
    // Eight rows of an RGB 8x8 image: bright warm left half, blue right half.
    let image = stream(
        "/Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /ASCIIHexDecode",
        &format!("{}>", "CC4020CC4020CC4020CC40202060D02060D02060D02060D0".repeat(8)),
    );
    let page0 = stream("", "0.2 0.3 0.5 rg BT /F1 20 Tf 32 520 Td (Text page) Tj ET 0.8 0.2 0.2 rg 40 80 120 40 re f");
    let page1 = stream("", "q 300 0 0 420 60 100 cm /Photo Do Q 0.1 0.1 0.1 rg BT /F1 18 Tf 32 540 Td (Photo page) Tj ET");
    let res = "<< /Font << /F1 5 0 R >> /XObject << /Photo 6 0 R >> >>";
    common::pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 420 600] >>".into(),
        format!("<< /Type /Page /Parent 2 0 R /Resources {res} /Contents 7 0 R >>"),
        format!("<< /Type /Page /Parent 2 0 R /Resources {res} /Contents 8 0 R >>"),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        image,
        page0,
        page1,
    ])
}

#[derive(Default)]
struct Seen {
    canvas: bool,
    home: bool,
    pages: Vec<(usize, bool)>,
}

fn present(rt: &mut Window, now: &mut f64, poll: bool) -> Seen {
    if poll {
        let mut tx = Tx::default();
        rt.state.poll(*now, &mut tx);
    }
    rt.invalidate();
    let snap = rt.frame_snapshot(FRAME).snapshot;
    rt.settle_all();
    *now += FRAME;
    let elements = rt.elements();
    let canvas = elements.iter().any(|e| !e.exiting && e.key.as_deref() == Some("mobile-canvas"));
    let home = elements.iter().any(|e| !e.exiting && e.key.as_deref() == Some("mobile-home"));
    let mut pages = Vec::new();
    for e in &elements {
        if e.exiting {
            continue;
        }
        let Some(key) = e.key.as_deref() else { continue };
        let Some(page) = key.strip_prefix("page-").and_then(|s| s.parse::<usize>().ok()) else { continue };
        let want = [e.rect[0], e.rect[1], e.rect[0] + e.rect[2], e.rect[1] + e.rect[3]];
        let page_key = format!("page-{page}");
        let covered = snap.commands.iter().any(|c| {
            let PaintCommand::Image { element_index: Some(i), rect, rgba8, .. } = c else { return false };
            let Some(el) = elements.get(*i) else { return false };
            el.path.split('/').any(|s| s == page_key)
                && rect[0] <= want[0] + 1.5
                && rect[1] <= want[1] + 1.5
                && rect[0] + rect[2] >= want[2] - 1.5
                && rect[1] + rect[3] >= want[3] - 1.5
                && rgba8.len() >= 8
                && rgba8.chunks_exact(4).any(|px| px != &rgba8[..4])
        });
        pages.push((page, covered));
    }
    pages.sort_by_key(|p| p.0);
    Seen { canvas, home, pages }
}

fn check_frame(seen: &Seen, when: &str) -> Result<(), String> {
    if !seen.canvas {
        return Ok(());
    }
    if seen.pages.is_empty() {
        return Err(format!("{when}: document canvas has no visible pages"));
    }
    for &(page, covered) in &seen.pages {
        if !covered {
            return Err(format!("{when}: page {page} is visible before its whole preview is ready"));
        }
    }
    Ok(())
}

fn setup(rt: &mut Window, now: &mut f64) -> Result<(), String> {
    // One poll marks the host as driving updates, as the browser host does.
    let mut tx = Tx::default();
    rt.state.poll(*now, &mut tx);
    *now += FRAME;
    rt.invalidate();
    let _ = rt.frame_snapshot(FRAME);
    rt.settle_all();
    *now += FRAME;
    let home = present(rt, now, false);
    if !home.home || home.canvas {
        return Err("initial view is not Home".into());
    }
    Ok(())
}

fn wait_reveal(rt: &mut Window, now: &mut f64, what: &str) -> Result<(), String> {
    for _ in 0..180 {
        let seen = present(rt, now, true);
        check_frame(&seen, what)?;
        if seen.canvas {
            return Ok(());
        }
        if !seen.home {
            return Err(format!("{what}: unexpected view before the document appeared"));
        }
    }
    Err(format!("{what}: document did not appear"))
}

fn close_home(rt: &mut Window, now: &mut f64) -> Result<(), String> {
    rt.state.back();
    for _ in 0..60 {
        let seen = present(rt, now, true);
        if seen.home && !seen.canvas {
            return Ok(());
        }
    }
    Err("closing the document did not return to Home".into())
}

fn open_file(rt: &mut Window, now: &mut f64, planted: bool) -> Result<(), String> {
    let bytes = fixture();
    rt.state.hold_home = !planted;
    rt.state.open_bytes("guide.pdf", bytes)?;
    let first = present(rt, now, false);
    check_frame(&first, "first frame after open")?;
    if !planted && !first.home {
        return Err("open switched away from Home before its previews were ready".into());
    }
    wait_reveal(rt, now, "open")?;
    for _ in 0..6 {
        let seen = present(rt, now, true);
        check_frame(&seen, "settled open")?;
    }
    rt.state.goto(1);
    for _ in 0..6 {
        let seen = present(rt, now, true);
        check_frame(&seen, "after turning to page 2")?;
    }
    Ok(())
}

fn open_recent(rt: &mut Window, now: &mut f64, planted: bool, saved: Option<(usize, [f32; 2], f32)>) -> Result<(), String> {
    let entry = rt.state.recent_files().first().cloned().ok_or("no recent file")?;
    if entry.name != "guide.pdf" {
        return Err(format!("unexpected recent file {}", entry.name));
    }
    rt.state.hold_home = !planted;
    rt.try_click_by_role("button", "guide.pdf").map_err(|e| e.to_string())?;
    let first = present(rt, now, false);
    check_frame(&first, "first frame after recent open")?;
    if !planted && !first.home {
        return Err("recent open switched away from Home before its previews were ready".into());
    }
    wait_reveal(rt, now, "recent open")?;
    if let Some((page, scroll, zoom)) = saved {
        if rt.state.page() != page {
            return Err(format!("recent open landed on page {}, not {page}", rt.state.page()));
        }
        let now_scroll = rt.state.scroll();
        if (now_scroll[0] - scroll[0]).abs() > 0.6 || (now_scroll[1] - scroll[1]).abs() > 0.6 {
            return Err(format!("recent open moved scroll from {scroll:?} to {now_scroll:?}"));
        }
        if (rt.state.zoom() - zoom).abs() > 0.001 {
            return Err(format!("recent open changed zoom from {zoom} to {}", rt.state.zoom()));
        }
    }
    Ok(())
}

fn step(rt: &mut Window, action: Action, now: &mut f64, planted: bool, saved: &mut Option<(usize, [f32; 2], f32)>) -> Result<(), String> {
    match action {
        Action::OpenFile => open_file(rt, now, planted),
        Action::Close => {
            if rt.state.page() != 1 {
                return Err(format!("expected page 2 before closing, got {}", rt.state.page()));
            }
            *saved = Some((rt.state.page(), rt.state.scroll(), rt.state.zoom()));
            close_home(rt, now)?;
            if rt.state.recent_files().len() != 1 {
                return Err("closing did not keep the recent file".into());
            }
            Ok(())
        }
        Action::OpenRecent => open_recent(rt, now, planted, *saved),
        Action::CloseRecent => close_home(rt, now),
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(Suite)]
}
