//! Switch page colours independently in a desktop tab and on a phone sharing the same PDF.
//! The planted regression looks up a daylight preview after switching to night.
use crate::common;
use reader_core::{Bitmap, CancelToken, Document, PageTheme, PixelRect, RenderRequest, TileKey, display::ListOptions};
use reader_desktop::{app::App, tab::Tab, tiles};
use reader_mobile_view::MobileView;
use reader_rune_view::{Layout, View};
use serde::{Deserialize, Serialize};
use std::sync::mpsc::{Receiver, Sender, channel};
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "night-mode";
const BUG: &str = "daylight-preview";
const VIEWPORT: [f32; 2] = [320., 320.];

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
enum Action {
    Desktop(bool),
    Phone(bool),
    SystemDark(bool),
    Zoom(u8),
    ReopenPhone,
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
struct Model {
    desktop: bool,
    phone: bool,
    system: bool,
}

struct Suite;
impl Test for Suite {
    type State = Model;
    type Action = Action;
    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some("Night pages: independent desktop and mobile switches, cached tiles and previews, text, photos, scans and byte-identical saves".into()),
            max_steps: Some(12),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }
    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, Suite)
    }
    fn state(&self) -> Model {
        Model::default()
    }
    fn choices(&self, w: &World<'_, Model>) -> Vec<Choice<Action>> {
        use Action::*;
        vec![
            Choice::exact(Desktop(!w.state.desktop)).weight(4),
            Choice::exact(Phone(!w.state.phone)).weight(3),
            Choice::exact(SystemDark(!w.state.system)),
            Choice::exact(Zoom(1)),
            Choice::exact(Zoom(2)),
            Choice::exact(ReopenPhone),
        ]
    }
    fn act(&self, w: &mut World<'_, Model>, action: Action) -> Result<(), Failure> {
        match action {
            Action::Desktop(on) => w.state.desktop = on,
            Action::Phone(on) => w.state.phone = on,
            Action::SystemDark(on) => w.state.system = on,
            Action::ReopenPhone => w.state.phone = false,
            Action::Zoom(_) => {}
        }
        w.send(HOST, (action, *w.state));
        Ok(())
    }
}

// Keep Rune state on its trial thread and finish dropping it before the next trial starts.
struct Runner {
    tx: Sender<(Action, Model)>,
    rx: Receiver<Result<(), String>>,
    thread: std::thread::JoinHandle<()>,
}

impl Host for Suite {
    type App = Runner;
    type Action = (Action, Model);
    type Reply = ();
    type Snap = ();
    fn open(&self, ctx: &HostCtx) -> Result<Runner, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        let bug = ctx.bug.as_deref() == Some(BUG);
        let (tx, requests) = channel();
        let (replies, rx) = channel();
        let thread = std::thread::Builder::new().name(HOST.into()).spawn(move || {
            // SAFETY: tear runs one trial at a time, as in desktop_ui.
            unsafe { std::env::set_var("RUNE_DIRS_ROOT", dir.join("dirs")) };
            reader_desktop::init_headless_process();
            let mut trial = match Trial::open() {
                Ok(t) => t,
                Err(e) => {
                    let _ = replies.send(Err(e));
                    return;
                }
            };
            if replies.send(trial.check(Model::default(), false)).is_err() {
                return;
            }
            while let Ok((action, model)) = requests.recv() {
                let result = trial.apply(action).and_then(|_| trial.check(model, bug));
                if replies.send(result).is_err() {
                    break;
                }
            }
        }).map_err(|e| Failure::assert(HOST, e.to_string()))?;
        let runner = Runner { tx, rx, thread };
        runner.rx.recv().map_err(|e| Failure::assert(HOST, e.to_string()))?.map_err(|e| Failure::assert("night-mode/open", e))?;
        Ok(runner)
    }
    fn act(&self, r: &mut Runner, (action, model): Self::Action, _: &HostCtx) -> Result<(), Failure> {
        r.tx.send((action, model)).map_err(|e| Failure::assert(HOST, e.to_string()))?;
        r.rx.recv().map_err(|e| Failure::assert(HOST, e.to_string()))?.map_err(|e| Failure::assert("night-mode/property", format!("{action:?}: {e}")))
    }
    fn close(&self, r: Runner, _: &HostCtx) {
        drop(r.tx);
        let _ = r.thread.join();
    }
}

struct Trial {
    desktop: App,
    phone: MobileView,
    bytes: Vec<u8>,
    paper: u8,
}

impl Trial {
    fn open() -> Result<Self, String> {
        let bytes = pages();
        let doc = Document::from_bytes(bytes.clone(), None).map_err(|e| e.to_string())?;
        let mut phone = MobileView::new();
        phone.open_document("book.pdf", doc.clone())?;
        let paper = phone.paper;
        let mut desktop = reader_desktop::app::init_headless();
        desktop.viewport = VIEWPORT;
        desktop.scale = 1.;
        let mut tab = Tab::new(1, "book.pdf".into());
        tab.view.viewport = VIEWPORT;
        tab.view.layout = Layout::new(doc.page_sizes().into(), 1., VIEWPORT, 1.);
        tab.view.placed = true;
        tab.doc = Some(doc);
        tab.second = Some(View::new());
        desktop.tabs.push(tab);
        let mut other = Tab::new(2, "other.pdf".into());
        other.doc = Some(Document::from_bytes(bytes.clone(), None).map_err(|e| e.to_string())?);
        desktop.tabs.push(other);
        Ok(Self { desktop, phone, bytes, paper })
    }

    fn apply(&mut self, action: Action) -> Result<(), String> {
        match action {
            Action::Desktop(on) => self.desktop.set_dark_pages(0, on),
            Action::Phone(on) => self.phone.set_dark_pages(on),
            Action::SystemDark(on) => { self.phone.set_system_dark(on); }
            Action::ReopenPhone => self.phone.open_bytes("copy.pdf", self.bytes.clone())?,
            Action::Zoom(z) => self.desktop.set_zoom(z.into(), None),
        }
        Ok(())
    }

    fn check(&mut self, model: Model, bug: bool) -> Result<(), String> {
        let theme = if model.desktop { PageTheme::Night } else { PageTheme::Original };
        let tab = &self.desktop.tabs[0];
        if tab.view.page_theme != theme || tab.second.as_ref().map(|v| v.page_theme) != Some(theme)
            || self.desktop.tabs[1].view.page_theme != PageTheme::Original || tab.edit.dirty()
        {
            return Err(format!("desktop panes or other tab changed unexpectedly, wanted {theme:?} on the first tab only"));
        }
        if self.phone.dark_pages() != model.phone || self.phone.dark != model.system || self.phone.paper != self.paper || self.phone.dirty() {
            return Err("phone page colours, system appearance, reading paper or edit state diverged".into());
        }

        // Headless sync finishes the viewport. Return any pixels on loan to the renderer
        // so both previews and sharp tiles can be read through the same cache.
        tiles::sync(&mut self.desktop);
        tiles::let_go(&mut self.desktop);
        let tab = &self.desktop.tabs[0];
        let doc = tab.doc.as_ref().ok_or("desktop lost the document")?;
        let layout = &tab.view.layout;
        let preview = tiles::preview_key(layout, doc.id(), 0, doc.layer_generation());
        let sharp = TileKey::tile(doc.id(), 0, layout.zoom, 0, 0).with_layers(doc.layer_generation());
        for key in [preview, sharp] {
            let night = key.with_theme(PageTheme::Night);
            if key.theme != PageTheme::Original || key == night {
                return Err(format!("theme collision for {key:?}"));
            }
            let lookup = if bug && key == preview { key } else { key.with_theme(theme) };
            let tile = self.desktop.renderer.get(&lookup).ok_or_else(|| format!("missing {lookup:?}"))?;
            pixels(&tile.bitmap, theme).map_err(|e| format!("{lookup:?}: {e}"))?;
        }
        let list = doc.display_list(0, layout.zoom, ListOptions { theme, ..Default::default() }).ok_or("missing display list")?;
        if list.theme() != theme {
            return Err(format!("display list has {:?}, wanted {theme:?}", list.theme()));
        }

        let doc = self.phone.document().ok_or("phone lost the document")?;
        let cancel = CancelToken::new();
        let phone_theme = PageTheme::from_dark(self.phone.dark_pages());
        let request = RenderRequest { theme: phone_theme, ..RenderRequest::page(0, 1.) };
        // Leave off the last row to exercise CPU display-list replay even on this tiny page.
        let region = request.region(PixelRect::new(0, 0, 128, 63));
        pixels(&doc.render(&region, &cancel).map_err(|e| e.to_string())?, phone_theme)?;
        let scan = doc.render(&RenderRequest { page: 1, ..request }, &cancel).map_err(|e| e.to_string())?;
        contrast(&scan, phone_theme, 12, 100)?;
        let strips = doc.render(&RenderRequest { page: 2, ..request }, &cancel).map_err(|e| e.to_string())?;
        contrast(&strips, phone_theme, 12, 100)?;
        contrast(&strips, phone_theme, 40, 62)?;
        // An ordinary render of this same document must still use the file's colours.
        pixels(&doc.render(&RenderRequest::page(0, 1.), &cancel).map_err(|e| e.to_string())?, PageTheme::Original)?;
        if self.phone.save_bytes()? != self.bytes {
            return Err("a view change altered the saved bytes".into());
        }
        Ok(())
    }
}

// A 128 × 64 page: unpainted paper, a black H, black ink on a white fill, and an
// opaque RGB image covering half the page. Then a gray scan, and a cream scan in
// narrow bands with a transparent black diagram on top (including the hole in it).
fn pages() -> Vec<u8> {
    let stream = |dict: &str, s: &str| format!("<< {dict} /Length {} >>\nstream\n{s}\nendstream", s.len());
    let image = |space: &str, row: &str| stream(
        &format!("/Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace /{space} /BitsPerComponent 8 /Filter /ASCIIHexDecode"),
        &format!("{}>", row.repeat(8)),
    );
    common::pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R 10 0 R] /Count 3 /MediaBox [0 0 128 64] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Resources << /Font << /F 5 0 R >> /XObject << /Photo 6 0 R >> >> /Contents 7 0 R >>".into(),
        "<< /Type /Page /Parent 2 0 R /Resources << /XObject << /Scan 8 0 R >> >> /Contents 9 0 R >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        image("DeviceRGB", "CC4020CC4020CC4020CC40202060D02060D02060D02060D0"),
        stream("", "BT /F 28 Tf 6 22 Td (H) Tj ET 1 g 32 0 32 64 re f 0 g 36 16 12 32 re f q 64 0 0 64 64 0 cm /Photo Do Q"),
        image("DeviceGray", "0000FFFFFFFFFFFF"),
        stream("", "q 128 0 0 64 0 0 cm /Scan Do Q"),
        "<< /Type /Page /Parent 2 0 R /Resources << /XObject << /Band 11 0 R /Ink 12 0 R >> >> /Contents 14 0 R >>".into(),
        image("DeviceRGB", &format!("000000000000{}", "F8ECD4".repeat(6))),
        stream("/Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace /DeviceGray /SMask 13 0 R /BitsPerComponent 8 /Filter /ASCIIHexDecode", &format!("{}>", "00".repeat(64))),
        image("DeviceGray", "FFFFFFFF00000000"),
        stream("", "q 128 0 0 16 0 0 cm /Band Do Q q 128 0 0 16 0 16 cm /Band Do Q q 128 0 0 16 0 32 cm /Band Do Q q 128 0 0 16 0 48 cm /Band Do Q q 32 0 0 32 36 16 cm /Ink Do Q"),
    ])
}

fn sample(b: &Bitmap, x: u32, y: u32) -> &[u8] {
    let offset = ((y * b.height / 64 * b.width + x * b.width / 128) * 4) as usize;
    &b.data[offset..offset + 3]
}

fn contrast(b: &Bitmap, theme: PageTheme, ink: u32, paper: u32) -> Result<(), String> {
    let (ink, paper) = (sample(b, ink, 32), sample(b, paper, 32));
    let (light, dark) = if theme == PageTheme::Night { (ink, paper) } else { (paper, ink) };
    if light.iter().any(|&c| c < 190) || dark.iter().any(|&c| c > 60) {
        return Err(format!("{theme:?}: ink {ink:?}, paper {paper:?}"));
    }
    Ok(())
}

fn pixels(b: &Bitmap, theme: PageTheme) -> Result<(), String> {
    if b.data.is_empty() || b.truncated || sample(b, 2, 32) != &theme.paper()[..3] {
        return Err(format!("{theme:?}: missing image or wrong page background"));
    }
    contrast(b, theme, 42, 56)?;
    // Look for the glyph's interior without depending on the exact font outline.
    if !(16..48).any(|y| (5..30).any(|x| {
        let c = sample(b, x, y)[0];
        if theme == PageTheme::Night { c > 190 } else { c < 60 }
    })) {
        return Err(format!("{theme:?}: no contrasting text"));
    }
    for (x, expected) in [(80, [204, 64, 32]), (112, [32, 96, 208])] {
        let rgb = sample(b, x, 32);
        if rgb.iter().zip(expected).any(|(&a, b)| a.abs_diff(b) > 4) {
            return Err(format!("{theme:?}: photo at {x} is {rgb:?}, expected {expected:?}"));
        }
    }
    Ok(())
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(Suite)]
}
