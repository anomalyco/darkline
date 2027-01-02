//! Page appearance themes across a desktop tab, its split pane and a phone sharing the same PDF.
//! The planted regression looks up a daylight preview after switching to night. Trials pick from
//! every PageTheme variant (Original, Sepia, Sage, Night, NightInverted, and varied light, dark,
//! inverted and equal-luminance Custom colours) on both desktop and phone, with system appearance,
//! zoom, keep-images and reopen actions. Every step checks real rendered pixels: paper and ink
//! contrast, vector text and shapes, black/white fills, an off-white callout with dark ink, a
//! Multiply highlight, an opaque RGB photo, a 1-bit /ImageMask stencil, CPU <-> GPU parity for
//! every variant on the appearance page and page 0, cached preview/sharp tiles and display lists
//! after rapid theme switches (with no TileKey collisions), CPU region/tile replay, and that
//! image export and print rendering stay Original while a non-Original theme is active.
//!
//! In both colours and at whole and fractional zooms, every step still draws the shared pages the
//! way the views do: images placed edge to edge, also each clipped to its own rectangle, show no
//! lighter line where they meet (#642), and a luminosity soft mask whose group has no /CS fades
//! as the same mask with one does (#643), and an enlarged image with /Interpolate whose soft mask
//! has none draws as the same picture whose mask has it (#660). --bug-name plants one of the
//! faults instead of the default: seams-antialiased-clip clips the images to rectangles drawn as
//! paths (a point mid-edge), which clip antialiased as every rectangle did before #642;
//! mask-dropped leaves the second bar's mask out, as a mask without /CS was before #643;
//! mask-nearest repeats each pixel of the first picture's mask 4 x 4 times, which draws its steps
//! as nearest-neighbour drew every mask without /Interpolate before #660 (taking the flag off the
//! picture no longer does: small enlargements are smoothed without it, #1264); edges-thick gives the
//! fourth framed image a tiny shear that bypasses rectilinear grid-fitting, reproducing the
//! thickened edge pixel of #667; stencil-uninverted replaces the 1-bit /ImageMask with an opaque
//! RGB black/white image so dark keep-images themes leave the stencil dark on dark paper;
//! keep-images-ignored renders a keep-images dark theme with with_keep_images(false), inverting
//! the photo; invert-images-ignored renders an inverting dark theme with with_keep_images(true),
//! leaving the photo unchanged; custom-stale-cache looks up the previous theme's preview/sharp
//! tile after a desktop theme switch; light-tint-ignored renders Sepia, Sage and light Custom
//! with Original; export-themed passes the active theme into the image export render path;
//! gpu-theme-mismatch passes the wrong theme to the GPU scene, caught by CPU <-> GPU parity when
//! READER_TEAR_GPU=1 is set (without it the fault is warned and inactive rather than false-caught).
use crate::common;
use reader_core::{
    Bitmap, CancelToken, Document, PagePreset, PageTheme, PixelRect, RenderRequest, TileKey,
    contrast_ratio, display::ListOptions, relative_luminance,
};
use reader_desktop::{app::App, tab::Tab, tiles};
use reader_export::images::{PageImageFormat, encode_rgba, render_page_image};
use reader_mobile_view::MobileView;
use reader_ops::print::{PrintOptions, print_to};
use reader_rune_view::{Layout, View};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, OnceLock};
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "night-mode";
const BUG: &str = "daylight-preview";
const SEAMS_BUG: &str = "seams-antialiased-clip";
const MASK_BUG: &str = "mask-dropped";
const NEAREST_BUG: &str = "mask-nearest";
const EDGES_BUG: &str = "edges-thick";
const STENCIL_BUG: &str = "stencil-uninverted";
const KEEP_BUG: &str = "keep-images-ignored";
const INVERT_BUG: &str = "invert-images-ignored";
const STALE_BUG: &str = "custom-stale-cache";
const LIGHT_BUG: &str = "light-tint-ignored";
const EXPORT_BUG: &str = "export-themed";
const GPU_BUG: &str = "gpu-theme-mismatch";
const VIEWPORT: [f32; 2] = [320., 320.];
/// The pages `pages` adds for #642, #643, #660 and #667, and the appearance fixture.
const SEAMS_PAGE: usize = 3;
const MASK_PAGE: usize = 4;
const PICTURES_PAGE: usize = 5;
const EDGES_PAGE: usize = 6;
const APPEARANCE_PAGE: usize = 7;
const APPEARANCE_W: f32 = 192.;
const APPEARANCE_H: f32 = 112.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bug {
    None,
    DaylightPreview,
    StencilUninverted,
    KeepImagesIgnored,
    InvertImagesIgnored,
    CustomStaleCache,
    LightTintIgnored,
    ExportThemed,
    GpuThemeMismatch,
}

impl Bug {
    fn named(name: Option<&str>) -> Self {
        match name {
            Some(BUG) => Self::DaylightPreview,
            Some(STENCIL_BUG) => Self::StencilUninverted,
            Some(KEEP_BUG) => Self::KeepImagesIgnored,
            Some(INVERT_BUG) => Self::InvertImagesIgnored,
            Some(STALE_BUG) => Self::CustomStaleCache,
            Some(LIGHT_BUG) => Self::LightTintIgnored,
            Some(EXPORT_BUG) => Self::ExportThemed,
            Some(GPU_BUG) => Self::GpuThemeMismatch,
            _ => Self::None,
        }
    }

    /// The theme a CPU render request uses for `expected`, mutated only by planted request bugs.
    fn render_theme(self, expected: PageTheme) -> PageTheme {
        match self {
            Bug::KeepImagesIgnored if expected.is_dark() && expected.keep_images() => {
                expected.with_keep_images(false)
            }
            Bug::InvertImagesIgnored if expected.is_dark() && !expected.keep_images() => {
                expected.with_keep_images(true)
            }
            Bug::LightTintIgnored
                if matches!(expected, PageTheme::Sepia | PageTheme::Sage)
                    || (expected.is_custom() && !expected.is_dark()) =>
            {
                PageTheme::Original
            }
            _ => expected,
        }
    }

    /// The theme handed to the GPU scene; gpu-theme-mismatch deliberately disagrees with the CPU.
    fn gpu_theme(self, expected: PageTheme) -> PageTheme {
        match self {
            Bug::GpuThemeMismatch => {
                if expected == PageTheme::Original {
                    PageTheme::Night
                } else {
                    PageTheme::Original
                }
            }
            _ => self.render_theme(expected),
        }
    }
}

/// A serializable page theme choice (every PageTheme variant plus custom colours and keep-images).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
enum ThemeSpec {
    #[default]
    Original,
    Sepia,
    Sage,
    Night(bool),
    Custom { paper: [u8; 3], ink: [u8; 3], keep: bool },
}

impl ThemeSpec {
    fn theme(self) -> PageTheme {
        match self {
            Self::Original => PageTheme::Original,
            Self::Sepia => PageTheme::Sepia,
            Self::Sage => PageTheme::Sage,
            Self::Night(keep) => PageTheme::dark(keep),
            Self::Custom { paper, ink, keep } => PageTheme::custom(paper, ink, keep),
        }
    }

    fn with_keep(self, keep: bool) -> Self {
        match self {
            Self::Night(_) => Self::Night(keep),
            Self::Custom { paper, ink, .. } => Self::Custom { paper, ink, keep },
            other => other,
        }
    }
}

fn mix64(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn custom_pair(seed: u64, salt: u64, dark: bool) -> ([u8; 3], [u8; 3]) {
    let h = |k: u64| mix64(seed.wrapping_add(salt.wrapping_mul(0x9E37_79B9_7F4A_7C15)).wrapping_add(k));
    let a = h(1);
    let b = h(2);
    if dark {
        let paper = [
            (8 + (a % 32)) as u8,
            (8 + ((a >> 8) % 32)) as u8,
            (8 + ((a >> 16) % 32)) as u8,
        ];
        let ink = [
            (205 + (b % 37)) as u8,
            (205 + ((b >> 8) % 37)) as u8,
            (205 + ((b >> 16) % 37)) as u8,
        ];
        (paper, ink)
    } else {
        let paper = [
            (224 + ((a >> 24) % 28)) as u8,
            (224 + ((a >> 32) % 28)) as u8,
            (224 + ((a >> 40) % 28)) as u8,
        ];
        let ink = [
            (8 + ((b >> 24) % 43)) as u8,
            (8 + ((b >> 32) % 43)) as u8,
            (8 + ((b >> 40) % 43)) as u8,
        ];
        (paper, ink)
    }
}

fn theme_specs(seed: u64) -> Vec<ThemeSpec> {
    let sw = PageTheme::CUSTOM_SWATCHES;
    let mut specs = vec![
        ThemeSpec::Original,
        ThemeSpec::Sepia,
        ThemeSpec::Sage,
        ThemeSpec::Night(true),
        ThemeSpec::Night(false),
        ThemeSpec::Custom { paper: sw[0].0, ink: sw[0].1, keep: false },
        ThemeSpec::Custom { paper: sw[1].0, ink: sw[1].1, keep: true },
        ThemeSpec::Custom { paper: sw[2].0, ink: sw[2].1, keep: false },
        ThemeSpec::Custom { paper: sw[3].0, ink: sw[3].1, keep: true },
        ThemeSpec::Custom { paper: sw[3].0, ink: sw[3].1, keep: false },
        ThemeSpec::Custom { paper: sw[4].0, ink: sw[4].1, keep: true },
        ThemeSpec::Custom { paper: sw[4].0, ink: sw[4].1, keep: false },
        ThemeSpec::Custom { paper: sw[5].0, ink: sw[5].1, keep: true },
        ThemeSpec::Custom { paper: sw[5].0, ink: sw[5].1, keep: false },
    ];
    let (lp, li) = custom_pair(seed, 1, false);
    specs.push(ThemeSpec::Custom { paper: lp, ink: li, keep: false });
    let (lp2, li2) = custom_pair(seed, 2, false);
    specs.push(ThemeSpec::Custom { paper: lp2, ink: li2, keep: true });
    for salt in [10, 20] {
        let (dp, di) = custom_pair(seed, salt, true);
        specs.push(ThemeSpec::Custom { paper: dp, ink: di, keep: true });
        // Distinct requested keep on the same dark colours: bit 8 separates the two themes.
        specs.push(ThemeSpec::Custom { paper: dp, ink: di, keep: false });
    }
    // Equal-luminance custom colours: PageTheme::custom must force invert_images false even when
    // keep=false is requested.
    specs.push(ThemeSpec::Custom { paper: [0x80, 0x80, 0x80], ink: [0x80, 0x80, 0x80], keep: false });
    specs
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
enum Action {
    Desktop(ThemeSpec),
    Phone(ThemeSpec),
    SystemDark(bool),
    /// Percent.
    Zoom(u16),
    ReopenPhone,
    KeepImages(bool),
}

/// Settings and the appearance choice are process-wide (config's cached document and
/// appearance::CHOSEN), so every trial starts and ends with their defaults, even on early exit.
fn reset_appearance_config() {
    for key in ["appearance", "page-theme", "dark-pages", "page-paper", "page-ink", "preserve-images"] {
        reader_desktop::config::set(key, None::<bool>);
    }
    let _ = reader_desktop::appearance::reread();
}

struct AppearanceGuard;
impl Drop for AppearanceGuard {
    fn drop(&mut self) {
        reset_appearance_config();
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
struct Model {
    desktop: ThemeSpec,
    phone: ThemeSpec,
    system: bool,
}

impl Default for Model {
    fn default() -> Self {
        Self { desktop: ThemeSpec::Original, phone: ThemeSpec::Original, system: false }
    }
}

struct Suite;
impl Test for Suite {
    type State = Model;
    type Action = Action;
    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some("Page appearance themes: every PageTheme variant on desktop and phone, palettes, photos, stencils, multiply highlights, CPU/GPU parity, cached tiles and stale-cache pressure, text, saved bytes and Original-only export/print".into()),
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
        let mut choices = Vec::new();
        for spec in theme_specs(w.seed) {
            if spec != w.state.desktop {
                choices.push(Choice::exact(Action::Desktop(spec)).weight(2));
            }
            if spec != w.state.phone {
                choices.push(Choice::exact(Action::Phone(spec)).weight(2));
            }
        }
        for z in [100, 164, 200, 258] {
            choices.push(Choice::exact(Action::Zoom(z)).weight(1));
        }
        choices.push(Choice::exact(Action::SystemDark(!w.state.system)).weight(2));
        choices.push(Choice::exact(Action::KeepImages(true)).weight(1));
        choices.push(Choice::exact(Action::KeepImages(false)).weight(1));
        choices.push(Choice::exact(Action::ReopenPhone).weight(1));
        choices
    }
    fn act(&self, w: &mut World<'_, Model>, action: Action) -> Result<(), Failure> {
        match action {
            Action::Desktop(spec) => w.state.desktop = spec,
            Action::Phone(spec) => w.state.phone = spec,
            Action::SystemDark(on) => w.state.system = on,
            Action::Zoom(_) => {}
            Action::ReopenPhone => w.state.phone = ThemeSpec::Original,
            Action::KeepImages(on) => {
                w.state.desktop = w.state.desktop.with_keep(on);
                w.state.phone = w.state.phone.with_keep(on);
            }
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
        let bug = Bug::named(ctx.bug.as_deref());
        let plant = ctx
            .bug
            .clone()
            .filter(|b| [SEAMS_BUG, MASK_BUG, NEAREST_BUG, EDGES_BUG, STENCIL_BUG].contains(&b.as_str()));
        if bug == Bug::GpuThemeMismatch && !crate::ink_materials::gpu_requested() {
            eprintln!("warning: night-mode: gpu-theme-mismatch requires READER_TEAR_GPU=1; GPU parity is inactive without it");
        }
        let (tx, requests) = channel();
        let (replies, rx) = channel();
        let thread = std::thread::Builder::new()
            .name(HOST.into())
            .spawn(move || {
                // SAFETY: tear runs one trial at a time, as in desktop_ui.
                unsafe { std::env::set_var("RUNE_DIRS_ROOT", dir.join("dirs")) };
                reader_desktop::init_headless_process();
                reset_appearance_config();
                let _appearance_guard = AppearanceGuard;
                let mut trial = match Trial::open(plant.as_deref(), bug) {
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
                    let result = trial.apply(action).and_then(|_| trial.check(model, true));
                    if replies.send(result).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| Failure::assert(HOST, e.to_string()))?;
        let runner = Runner { tx, rx, thread };
        runner.rx.recv().map_err(|e| Failure::assert(HOST, e.to_string()))?.map_err(|e| Failure::assert("night-mode/open", e))?;
        Ok(runner)
    }
    fn act(&self, r: &mut Runner, (action, model): Self::Action, _: &HostCtx) -> Result<(), Failure> {
        r.tx.send((action, model)).map_err(|e| Failure::assert(HOST, e.to_string()))?;
        r.rx.recv()
            .map_err(|e| Failure::assert(HOST, e.to_string()))?
            .map_err(|e| Failure::assert("night-mode/property", format!("{action:?}: {e}")))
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
    bug: Bug,
    last_theme: Option<PageTheme>,
    seen: Vec<PageTheme>,
    bits: BTreeMap<u64, PageTheme>,
    matrix_bug_done: bool,
    exported: Vec<u64>,
}

impl Trial {
    fn open(plant: Option<&str>, bug: Bug) -> Result<Self, String> {
        let bytes = pages(plant);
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
        Ok(Self {
            desktop,
            phone,
            bytes,
            paper,
            bug,
            last_theme: None,
            seen: Vec::new(),
            bits: BTreeMap::new(),
            matrix_bug_done: false,
            exported: Vec::new(),
        })
    }

    fn apply(&mut self, action: Action) -> Result<(), String> {
        match action {
            Action::Desktop(spec) => match spec.theme() {
                PageTheme::Original => self.desktop.set_page_preset(0, Some(PagePreset::Original)),
                PageTheme::Sepia => self.desktop.set_page_preset(0, Some(PagePreset::Sepia)),
                PageTheme::Sage => self.desktop.set_page_preset(0, Some(PagePreset::Sage)),
                PageTheme::Night | PageTheme::NightInverted => {
                    self.desktop.set_keep_image_colours(spec.theme().keep_images());
                    self.desktop.set_page_preset(0, Some(PagePreset::Dark));
                }
                PageTheme::Custom { paper, ink, .. } => {
                    let keep = match spec {
                        ThemeSpec::Custom { keep, .. } => keep,
                        _ => true,
                    };
                    self.desktop.set_keep_image_colours(keep);
                    self.desktop.set_custom_page_colours(paper, ink, false);
                    self.desktop.set_page_preset(0, Some(PagePreset::Custom));
                }
            },
            Action::Phone(spec) => match spec.theme() {
                PageTheme::Original => self.phone.set_page_preset(Some(PagePreset::Original)),
                PageTheme::Sepia => self.phone.set_page_preset(Some(PagePreset::Sepia)),
                PageTheme::Sage => self.phone.set_page_preset(Some(PagePreset::Sage)),
                PageTheme::Night | PageTheme::NightInverted => {
                    self.phone.set_keep_images(spec.theme().keep_images());
                    self.phone.set_page_preset(Some(PagePreset::Dark));
                }
                PageTheme::Custom { paper, ink, .. } => {
                    let keep = match spec {
                        ThemeSpec::Custom { keep, .. } => keep,
                        _ => true,
                    };
                    self.phone.set_keep_images(keep);
                    self.phone.set_custom_page_colours(paper, ink, false);
                    self.phone.set_page_preset(Some(PagePreset::Custom));
                }
            },
            Action::SystemDark(on) => {
                self.desktop.set_system_dark(on);
                self.phone.set_system_dark(on);
            }
            Action::Zoom(z) => self.desktop.set_zoom(f32::from(z) / 100., None),
            Action::ReopenPhone => self.phone.open_bytes("copy.pdf", self.bytes.clone())?,
            Action::KeepImages(on) => {
                self.desktop.set_keep_image_colours(on);
                self.phone.set_keep_images(on);
            }
        }
        Ok(())
    }

    fn note_theme(&mut self, theme: PageTheme) -> Result<(), String> {
        if PageTheme::from_bits(theme.to_bits()) != theme {
            return Err(format!("theme bits do not round-trip for {theme:?}"));
        }
        if let Some(&other) = self.bits.get(&theme.to_bits()) {
            if other != theme {
                return Err(format!("theme bit collision between {other:?} and {theme:?}: {}", theme.to_bits()));
            }
        } else {
            self.bits.insert(theme.to_bits(), theme);
        }
        if !self.seen.contains(&theme) {
            self.seen.push(theme);
        }
        Ok(())
    }

    fn check(&mut self, model: Model, apply_bugs: bool) -> Result<(), String> {
        let bug = if apply_bugs { self.bug } else { Bug::None };
        let render_bug = matches!(
            bug,
            Bug::StencilUninverted | Bug::KeepImagesIgnored | Bug::InvertImagesIgnored | Bug::LightTintIgnored | Bug::GpuThemeMismatch
        );
        if bug == Bug::None {
            clean_matrix()?;
        } else if render_bug && !self.matrix_bug_done {
            let doc = self.desktop.tabs[0].doc.clone().ok_or("desktop lost the document")?;
            check_matrix(&doc, bug)?;
            self.matrix_bug_done = true;
        }

        let theme = check_spec(model.desktop)?;
        let phone_theme = check_spec(model.phone)?;
        self.note_theme(theme)?;
        self.note_theme(phone_theme)?;
        if self.phone.document().is_none() {
            return Err("phone lost the document".into());
        }

        let tab = &self.desktop.tabs[0];
        if tab.view.page_theme != theme || tab.second.as_ref().map(|v| v.page_theme) != Some(theme) {
            return Err(format!(
                "desktop panes changed unexpectedly, wanted {theme:?} on both panes (view {:?}, second {:?})",
                tab.view.page_theme,
                tab.second.as_ref().map(|v| v.page_theme)
            ));
        }
        if self.desktop.tabs[1].view.page_theme != PageTheme::Original || self.desktop.tabs[1].edit.dirty() || tab.edit.dirty() {
            return Err("the other desktop tab or edit state changed unexpectedly".into());
        }
        if self.desktop.system_dark != model.system
            || self.phone.page_theme() != phone_theme
            || self.phone.dark != model.system
            || self.phone.paper != self.paper
            || self.phone.dirty()
        {
            return Err(format!(
                "phone page colours or state diverged: theme {:?} wanted {phone_theme:?}, system dark {}, paper {}, dirty {}",
                self.phone.page_theme(), self.phone.dark, self.phone.paper, self.phone.dirty()
            ));
        }

        // Headless sync finishes the viewport. Return any pixels on loan to the renderer
        // so both previews and sharp tiles can be read through the same cache.
        tiles::sync(&mut self.desktop);
        tiles::let_go(&mut self.desktop);
        let (preview_base, sharp_base, zoom, doc) = {
            let tab = &self.desktop.tabs[0];
            let doc = tab.doc.clone().ok_or("desktop lost the document")?;
            let layout = &tab.view.layout;
            let preview = tiles::preview_key(layout, doc.id(), 0, doc.layer_generation());
            let sharp = TileKey::tile(doc.id(), 0, layout.zoom, 0, 0).with_layers(doc.layer_generation());
            (preview, sharp, layout.zoom, doc)
        };
        if preview_base.theme != PageTheme::Original || sharp_base.theme != PageTheme::Original {
            return Err(format!("base tile keys not Original: {preview_base:?} {sharp_base:?}"));
        }
        for old in self.seen.clone() {
            if old != theme
                && (preview_base.with_theme(theme) == preview_base.with_theme(old)
                    || sharp_base.with_theme(theme) == sharp_base.with_theme(old))
            {
                return Err(format!("TileKey collision between {old:?} and {theme:?}"));
            }
        }
        for key in [preview_base, sharp_base] {
            let wanted = key.with_theme(theme);
            let lookup = if bug == Bug::DaylightPreview && key == preview_base {
                key
            } else if bug == Bug::CustomStaleCache
                && self
                    .last_theme
                    .is_some_and(|previous| previous != theme && (theme.is_custom() || previous.is_custom()))
            {
                key.with_theme(self.last_theme.unwrap())
            } else {
                wanted
            };
            let tile = self.desktop.renderer.get(&lookup).ok_or_else(|| format!("missing {lookup:?}"))?;
            page0_pixels(&tile.bitmap, theme).map_err(|e| format!("{lookup:?}: {e}"))?;
        }
        let list = doc.display_list(0, zoom, ListOptions { theme, ..Default::default() }).ok_or("missing display list")?;
        if list.theme() != theme {
            return Err(format!("display list has {:?}, wanted {theme:?}", list.theme()));
        }
        let list = doc.display_list(APPEARANCE_PAGE, zoom, ListOptions { theme, ..Default::default() }).ok_or("missing appearance display list")?;
        if list.theme() != theme {
            return Err(format!("appearance display list has {:?}, wanted {theme:?}", list.theme()));
        }

        let cancel = CancelToken::new();
        let phone_doc = self.phone.document().ok_or("phone lost the document")?.clone();
        let req0 = RenderRequest { theme: bug.render_theme(phone_theme), ..RenderRequest::page(0, 1.) };
        // Leave off the last row to exercise CPU display-list replay even on this tiny page.
        let region = req0.region(PixelRect::new(0, 0, 128, 63));
        let page0 = phone_doc.render(&region, &cancel).map_err(|e| e.to_string())?;
        page0_pixels(&page0, phone_theme).map_err(|e| format!("phone page 1: {e}"))?;
        let scan = phone_doc.render(&RenderRequest { page: 1, ..req0 }, &cancel).map_err(|e| e.to_string())?;
        contrast(&scan, phone_theme, 12, 100)?;
        let strips = phone_doc.render(&RenderRequest { page: 2, ..req0 }, &cancel).map_err(|e| e.to_string())?;
        contrast(&strips, phone_theme, 12, 100)?;
        contrast(&strips, phone_theme, 40, 62)?;
        // An ordinary render of this same document must still use the file's colours.
        let default0 = phone_doc.render(&RenderRequest::page(0, 1.), &cancel).map_err(|e| e.to_string())?;
        page0_pixels(&default0, PageTheme::Original)?;
        let phone_app_req = RenderRequest { theme: bug.render_theme(phone_theme), ..RenderRequest::page(APPEARANCE_PAGE, 1.) };
        let phone_app = phone_doc.render(&phone_app_req, &cancel).map_err(|e| e.to_string())?;
        appearance(&phone_app, phone_theme).map_err(|e| format!("phone appearance at 1: {e}"))?;
        if self.phone.save_bytes()? != self.bytes {
            return Err("a view change altered the saved bytes".into());
        }

        // The desktop's appearance page at its zoom, whole, replayed from two CPU tiles, and on
        // the GPU at the active theme and zoom (including fractional zooms and Custom colours).
        let desk_req = RenderRequest { theme: bug.render_theme(theme), ..RenderRequest::page(APPEARANCE_PAGE, zoom) };
        let whole = doc.render(&desk_req, &cancel).map_err(|e| e.to_string())?;
        appearance(&whole, theme).map_err(|e| format!("desktop appearance at {zoom}: {e}"))?;
        let gpu = page_gpu()?;
        let mut gpu_guard = match gpu {
            Some(m) => Some(m.lock().map_err(|_| "GPU poisoned".to_string())?),
            None => None,
        };
        if let Some(gpu) = gpu_guard.as_mut() {
            let (data, width, height) = gpu.draw(&doc, APPEARANCE_PAGE, zoom, bug.gpu_theme(theme))?;
            if (width, height) != (whole.width, whole.height) {
                return Err(format!(
                    "desktop appearance at {zoom} on the GPU, {theme:?}: GPU {width}x{height} != CPU {}x{}",
                    whole.width, whole.height
                ));
            }
            parity_active_appearance(&whole, &data, width, height, theme)
                .map_err(|e| format!("desktop appearance at {zoom} on the GPU, {theme:?}: {e}"))?;
        }
        let split = ((APPEARANCE_W * zoom) / 2.) as u32;
        let mut tiled = vec![0; whole.data.len()];
        for (x, w) in [(0, split), (split, whole.width - split)] {
            let tile = doc.render(&desk_req.region(PixelRect::new(x, 0, w, whole.height)), &cancel).map_err(|e| e.to_string())?;
            if (tile.width, tile.height, tile.data.len()) != (w, whole.height, 4 * (w * whole.height) as usize) {
                return Err(format!("desktop appearance at {zoom}: a {w} x {} tile came back {} x {}", whole.height, tile.width, tile.height));
            }
            for (row, line) in tile.data.chunks_exact(4 * tile.width as usize).enumerate() {
                let at = 4 * (row * whole.width as usize + x as usize);
                tiled[at..at + line.len()].copy_from_slice(line);
            }
        }
        let tile_diff = max_channel_diff(&whole.data, &tiled).ok_or("desktop appearance tile mismatch size")?;
        if tile_diff > 2 {
            return Err(format!("desktop appearance at {zoom} CPU tiles differ from the whole render by {tile_diff}"));
        }
        appearance_data(&tiled, whole.width, whole.height, theme)
            .map_err(|e| format!("desktop appearance at {zoom} in CPU tiles: {e}"))?;

        // Export/print paths always render Original, even while a non-Original theme is active.
        if !theme.is_original() && !self.exported.contains(&theme.to_bits()) {
            export_is_original(&doc, &self.bytes, theme, bug)?;
            self.exported.push(theme.to_bits());
        }

        // Shared #642/#643/#660/#667 pages: phone at 1, desktop at its zoom, CPU whole/tiles/GPU.
        for (who, source, expected_theme, scale) in [("phone", &phone_doc, phone_theme, 1.), ("desktop", &doc, theme, zoom)] {
            if theme_contrast(expected_theme) < 2.0 {
                continue;
            }
            let render_theme = bug.render_theme(expected_theme);
            for page in [SEAMS_PAGE, MASK_PAGE, PICTURES_PAGE, EDGES_PAGE] {
                if page == EDGES_PAGE && !matches!(expected_theme, PageTheme::Original | PageTheme::Night) {
                    continue;
                }
                let request = RenderRequest { theme: render_theme, ..RenderRequest::page(page, scale) };
                let whole = source.render(&request, &cancel).map_err(|e| e.to_string())?;
                let run = |data: &[u8], width: u32| match page {
                    SEAMS_PAGE => joins(data, width, scale, expected_theme),
                    MASK_PAGE => fades(data, width, scale),
                    PICTURES_PAGE => pictures(data, width, scale),
                    EDGES_PAGE => edges(data, width, scale),
                    _ => unreachable!(),
                };
                run(&whole.data, whole.width).map_err(|e| format!("{who} page {} at {scale}, {expected_theme:?}: {e}", page + 1))?;
                // The tile's edge on the middle join's pixel.
                let split = (58.6 * scale) as u32;
                let mut tiled = vec![0; whole.data.len()];
                for (x, w) in [(0, split), (split, whole.width - split)] {
                    let tile = source.render(&request.region(PixelRect::new(x, 0, w, whole.height)), &cancel).map_err(|e| e.to_string())?;
                    if (tile.width, tile.height, tile.data.len()) != (w, whole.height, 4 * (w * whole.height) as usize) {
                        return Err(format!("{who} page {} at {scale}: a {w} x {} tile came back {} x {}", page + 1, whole.height, tile.width, tile.height));
                    }
                    for (row, line) in tile.data.chunks_exact(4 * tile.width as usize).enumerate() {
                        let at = 4 * (row * whole.width as usize + x as usize);
                        tiled[at..at + line.len()].copy_from_slice(line);
                    }
                }
                run(&tiled, whole.width).map_err(|e| format!("{who} page {} at {scale} in tiles, {expected_theme:?}: {e}", page + 1))?;
                if let Some(gpu) = gpu_guard.as_mut() {
                    let (data, width, height) = gpu.draw(source, page, scale, bug.gpu_theme(expected_theme))?;
                    if height != whole.height {
                        return Err(format!("{who} page {} GPU height {height} != CPU {}", page + 1, whole.height));
                    }
                    run(&data, width).map_err(|e| format!("{who} page {} at {scale} on the GPU, {expected_theme:?}: {e}", page + 1))?;
                }
            }
        }
        self.last_theme = Some(theme);
        Ok(())
    }
}

fn check_spec(spec: ThemeSpec) -> Result<PageTheme, String> {
    let theme = spec.theme();
    if PageTheme::from_bits(theme.to_bits()) != theme {
        return Err(format!("theme bits do not round-trip for {spec:?} -> {theme:?}"));
    }
    if let ThemeSpec::Custom { paper, ink, keep } = spec {
        let dark = relative_luminance(paper) < relative_luminance(ink);
        let PageTheme::Custom { invert_images, .. } = theme else {
            return Err(format!("custom spec resolved to {theme:?}"));
        };
        let want = dark && !keep;
        if invert_images != want {
            return Err(format!("{spec:?}: invert_images {invert_images}, wanted {want}"));
        }
        if !dark && invert_images {
            return Err(format!("{spec:?}: light/equal custom forced invert_images true"));
        }
        if theme.is_dark() != dark {
            return Err(format!("{spec:?}: is_dark {} != {dark}", theme.is_dark()));
        }
    }
    if matches!(spec, ThemeSpec::Night(false)) && theme != PageTheme::NightInverted {
        return Err(format!("Night(false) resolved to {theme:?}"));
    }
    if matches!(spec, ThemeSpec::Night(true)) && theme != PageTheme::Night {
        return Err(format!("Night(true) resolved to {theme:?}"));
    }
    if theme.with_keep_images(theme.keep_images()) != theme {
        return Err(format!("{spec:?}: with_keep_images changed the canonical theme"));
    }
    Ok(theme)
}

fn matrix_themes() -> [PageTheme; 9] {
    let sw = PageTheme::CUSTOM_SWATCHES;
    [
        PageTheme::Original,
        PageTheme::Sepia,
        PageTheme::Sage,
        PageTheme::Night,
        PageTheme::NightInverted,
        PageTheme::custom(sw[0].0, sw[0].1, true),
        PageTheme::custom(sw[2].0, sw[2].1, false),
        PageTheme::custom(sw[3].0, sw[3].1, true),
        PageTheme::custom(sw[3].0, sw[3].1, false),
    ]
}

fn clean_matrix() -> Result<(), String> {
    static CACHE: OnceLock<Result<(), String>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let doc = Document::from_bytes(pages(None), None).map_err(|e| e.to_string())?;
            check_matrix(&doc, Bug::None)
        })
        .clone()
}

fn check_matrix(doc: &Document, bug: Bug) -> Result<(), String> {
    // Canonical light custom: keep_images true/false collapse to one theme without bit 8.
    let cream = PageTheme::CUSTOM_SWATCHES[0];
    let cream_t = PageTheme::custom(cream.0, cream.1, true);
    let cream_f = PageTheme::custom(cream.0, cream.1, false);
    if cream_t != cream_f || cream_t.to_bits() != cream_f.to_bits() || cream_f.to_bits() & 8 != 0 {
        return Err("light Custom did not force invert_images false".into());
    }

    let themes = matrix_themes();
    let mut bits = BTreeMap::new();
    for theme in themes {
        if PageTheme::from_bits(theme.to_bits()) != theme {
            return Err(format!("matrix theme bits do not round-trip: {theme:?}"));
        }
        if let Some(&other) = bits.get(&theme.to_bits()) {
            return Err(format!("matrix theme bit collision between {other:?} and {theme:?}"));
        }
        bits.insert(theme.to_bits(), theme);
        for page in [0, APPEARANCE_PAGE] {
            let list = doc.display_list(page, 1., ListOptions { theme, ..Default::default() }).ok_or("missing display list")?;
            if list.theme() != theme {
                return Err(format!("page {page} display list has {:?}, wanted {theme:?}", list.theme()));
            }
        }
    }
    let gpu = page_gpu()?;
    let mut gpu_guard = match gpu {
        Some(m) => Some(m.lock().map_err(|_| "GPU poisoned".to_string())?),
        None => None,
    };
    let cancel = CancelToken::new();
    for theme in themes {
        for page in [0, APPEARANCE_PAGE] {
            let cpu_theme = bug.render_theme(theme);
            let req = RenderRequest { theme: cpu_theme, ..RenderRequest::page(page, 1.) };
            let cpu = doc.render(&req, &cancel).map_err(|e| e.to_string())?;
            if page == 0 {
                page0_pixels(&cpu, theme).map_err(|e| format!("matrix page 1 {theme:?}: {e}"))?;
            } else {
                appearance(&cpu, theme).map_err(|e| format!("matrix appearance {theme:?}: {e}"))?;
            }
            if let Some(gpu) = gpu_guard.as_mut() {
                let gpu_theme = bug.gpu_theme(theme);
                let (data, width, height) = gpu.draw(doc, page, 1., gpu_theme)?;
                if page == 0 {
                    parity_page0(&cpu, &data, width, height, theme)
                        .map_err(|e| format!("matrix page 1 {theme:?} GPU parity: {e}"))?;
                } else {
                    parity_appearance(&cpu, &data, width, height, theme)
                        .map_err(|e| format!("matrix appearance {theme:?} GPU parity: {e}"))?;
                }
            }
        }
    }
    Ok(())
}

/// Page 4: four images of one gray placed edge to edge at x = 4 + 27.3 i (joins inside a pixel at
/// most zooms), above (top-down y 4..28) the same four each clipped to its own rectangle (y 36..60).
/// Both rows are drawn, alike, and every pixel across a row is the images' colour: no lighter line
/// where two meet.
fn joins(data: &[u8], width: u32, scale: f32, theme: PageTheme) -> Result<(), String> {
    let s = f64::from(scale);
    let at = |x: u32, y: u32| &data[4 * (y * width + x) as usize..][..3];
    let (left, right) = ((4. * s).ceil() as u32 + 1, (113.2 * s).floor() as u32 - 1);
    let (paper, images) = (at(1, (16. * s) as u32), at(left + 2, (16. * s) as u32));
    // Original and Night keep the strict #642 guard; tinted/inverted themes can map the 0x30
    // gray closer to their paper, so only assume an undrawn image when paper and image match.
    let threshold = if matches!(theme, PageTheme::Original | PageTheme::Night) { 20 } else { 4 };
    if paper.iter().zip(images).all(|(a, b)| a.abs_diff(*b) < threshold) {
        return Err(format!("the images aren't drawn: {images:?} on paper {paper:?}"));
    }
    for (row, top, bottom) in [("images", 4., 28.), ("clipped images", 36., 60.)] {
        let (y0, y1) = ((top * s).ceil() as u32 + 1, (bottom * s).floor() as u32 - 1);
        let inside = at(left + 2, (y0 + y1) / 2);
        if inside.iter().zip(images).any(|(a, b)| a.abs_diff(*b) > 2) {
            return Err(format!("{row} are {inside:?}, the images above {images:?}"));
        }
        for y in [y0, (y0 + y1) / 2, y1 - 1] {
            for x in left..right {
                let p = at(x, y);
                if p.iter().zip(inside).any(|(a, b)| a.abs_diff(*b) > 2) {
                    return Err(format!("{row}: {p:?} at x {:.1} pt where they're {inside:?}", f64::from(x) / s));
                }
            }
        }
    }
    Ok(())
}

/// Page 5: one red bar under a luminosity mask fading left to right whose group has /CS (top-down
/// y 8..28), another under the same mask without it (y 36..56). Both fade, alike.
fn fades(data: &[u8], width: u32, scale: f32) -> Result<(), String> {
    let s = f64::from(scale);
    let at = |x: f64, y: f64| &data[4 * ((y * s) as u32 * width + (x * s) as u32) as usize..][..3];
    for x in [10., 34., 64., 94., 118.] {
        let (with, without) = (at(x, 18.), at(x, 46.));
        if with.iter().zip(without).any(|(a, b)| a.abs_diff(*b) > 3) {
            return Err(format!("at x {x} pt the bar whose mask has no /CS is {without:?}, the other {with:?}"));
        }
    }
    let (faint, full) = (at(10., 46.), at(118., 46.));
    if faint.iter().zip(full).all(|(a, b)| a.abs_diff(*b) < 100) {
        return Err(format!("the bars don't fade: {faint:?} at the left end, {full:?} at the right"));
    }
    Ok(())
}

/// Page 6: a black image with /Interpolate true and its soft mask (a ring and four bars, 32 x 20
/// pixels) drawn 45 x 28 pt at x 4.3 (the mask without /Interpolate) and 68.3 (the mask with it),
/// top-down y 18..46: enlarged 1.4 to 3.6 times, both pictures alike. 64 pt apart, a whole number
/// of pixels at the views' zooms (in 64ths), so both sit on the same pixel phase.
fn pictures(data: &[u8], width: u32, scale: f32) -> Result<(), String> {
    let s = f64::from(scale);
    let at = |x: u32, y: u32| &data[4 * (y * width + x) as usize..][..3];
    let offset = (64. * s).round() as u32;
    let (paper, mut drawn, mut most) = (at(1, (2. * s) as u32), false, (0, 0, 0));
    for y in (18. * s) as u32..(46. * s) as u32 {
        for x in (4.3 * s) as u32..(49.3 * s) as u32 + 1 {
            let (left, right) = (at(x, y), at(x + offset, y));
            drawn |= left.iter().zip(paper).any(|(a, b)| a.abs_diff(*b) > 60);
            let d = left.iter().zip(right).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
            if d > most.0 {
                most = (d, x, y);
            }
        }
    }
    if !drawn {
        return Err(format!("the pictures aren't drawn on paper {paper:?}"));
    }
    let (d, x, y) = most;
    if d > 2 {
        return Err(format!("the picture whose mask has no /Interpolate is {:?} at ({:.1}, {:.1}) pt, the other {:?}", at(x, y), f64::from(x) / s, f64::from(y) / s, at(x + offset, y)));
    }
    Ok(())
}

/// Page 7: a 200 x 96 white RGB image with a 4-pixel red frame (1.00 pt when drawn at 50 x 24 pt),
/// placed four times at integer and fractional point origins (#667). Red-over-green chroma is 0 on
/// both light and dark paper and on the white interior, so every side's thickness measures alike in
/// Original and Night themes across CPU pages, tiles and GPU scenes.
fn edges(data: &[u8], width: u32, scale: f32) -> Result<(), String> {
    let s = f64::from(scale);
    let height = data.len() / (4 * width as usize);
    let chroma = |x: usize, y: usize| {
        let p = &data[4 * (y * width as usize + x)..][..3];
        f64::from(p[0].saturating_sub(p[1])) / 255.
    };
    let pad = (4. * s).ceil() as isize;
    for (i, (x_pt, y_pdf)) in [(12., 36.), (72.25, 36.25), (12.5, 4.5), (72.9, 4.9)].into_iter().enumerate() {
        let top_pt = 64. - (y_pdf + 24.);
        let bot_pt = 64. - y_pdf;
        let mid_x = ((x_pt + 25.) * s).round() as usize;
        let mid_y = ((top_pt + 12.) * s).round() as usize;
        for (side, center, vertical) in [
            ("top", top_pt * s, true),
            ("bottom", bot_pt * s, true),
            ("left", x_pt * s, false),
            ("right", (x_pt + 50.) * s, false),
        ] {
            let c = center.round() as isize;
            let limit = if vertical { height } else { width as usize } as isize;
            let lo = (c - pad).max(0) as usize;
            let hi = (c + pad).min(limit - 1) as usize;
            let ink: f64 = (lo..=hi).map(|p| if vertical { chroma(mid_x, p) } else { chroma(p, mid_y) }).sum();
            let thick = ink / s;
            if !(0.92..=1.10).contains(&thick) {
                return Err(format!("frame {i} {side} is {thick:.2} pt (expected ~1.00 pt)"));
            }
        }
    }
    Ok(())
}

/// The GPU renderer the views use (reader-render-gpu: the display list replayed by vello), for
/// trials run with READER_TEAR_GPU=1; one for the process.
struct PageGpu {
    gpu: reader_render_gpu::Gpu,
    renderer: reader_render_gpu::Renderer,
}

fn page_gpu() -> Result<Option<&'static Mutex<PageGpu>>, String> {
    static GPU: OnceLock<Result<Mutex<PageGpu>, String>> = OnceLock::new();
    if !crate::ink_materials::gpu_requested() {
        return Ok(None);
    }
    GPU.get_or_init(|| PageGpu::new().map(Mutex::new)).as_ref().map(Some).map_err(Clone::clone)
}

impl PageGpu {
    fn new() -> Result<Self, String> {
        use reader_render_gpu::wgpu;
        reader_desktop::rune::gpu::register_wgsl_compiler();
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = crate::ink_materials::poll_once(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .ok_or("GPU adapter request didn't finish")?
            .map_err(|e| format!("no GPU adapter: {e}"))?;
        let (device, queue) = crate::ink_materials::poll_once(adapter.request_device(&wgpu::DeviceDescriptor::default()))
            .ok_or("GPU device request didn't finish")?
            .map_err(|e| format!("no GPU device: {e}"))?;
        let renderer = reader_render_gpu::Renderer::new(&device).map_err(|e| e.to_string())?;
        Ok(Self { gpu: reader_render_gpu::Gpu { device, queue, adapter: adapter.get_info().name }, renderer })
    }

    /// `page` drawn at `scale` over its paper, RGBA rows, width and height.
    fn draw(&mut self, doc: &Document, page: usize, scale: f32, theme: PageTheme) -> Result<(Vec<u8>, u32, u32), String> {
        use reader_core::display::vello_cpu::{kurbo::Affine, peniko::Color};
        use reader_render_gpu::{PageScene, Placement, wgpu};
        let scene = PageScene::build_with(doc, page, scale, ListOptions { theme, ..Default::default() }).map_err(|e| e.to_string())?;
        let size = doc.page_size(page).map_err(|e| e.to_string())?;
        let (width, height) = RenderRequest::full_pixels(size, scale);
        let device = &self.gpu.device;
        let target = reader_render_gpu::target_texture(device, width, height);
        let view = target.create_view(&Default::default());
        let [r, g, b, a] = theme.paper();
        let placement = Placement { scene: &scene, transform: Affine::scale(f64::from(scale)), clip: None };
        self.renderer.render_complete(&self.gpu, &view, width, height, Color::from_rgba8(r, g, b, a), &[placement]).map_err(|e| e.to_string())?;
        let row = (width * 4).div_ceil(256) * 256;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: u64::from(row * height), usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo { buffer: &buffer, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: None } },
            target.size(),
        );
        self.gpu.queue.submit([encoder.finish()]);
        let (tx, rx) = channel();
        buffer.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        device.poll(wgpu::PollType::wait_indefinitely()).map_err(|e| e.to_string())?;
        rx.recv().map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
        let mapped = buffer.slice(..).get_mapped_range().map_err(|e| e.to_string())?;
        Ok((mapped.chunks(row as usize).flat_map(|r| &r[..(width * 4) as usize]).copied().collect(), width, height))
    }
}

// A 128 × 64 page: unpainted paper, a black H, black ink on a white fill, and an
// opaque RGB image covering half the page. Then a gray scan, and a cream scan in
// narrow bands with a transparent black diagram on top (including the hole in it). Then
// `joins`, `fades` and `pictures` pages, `edges`, and the 192 x 112 appearance fixture,
// with `plant`'s fault if any.
fn pages(plant: Option<&str>) -> Vec<u8> {
    let stream = |dict: &str, s: &str| format!("<< {dict} /Length {} >>\nstream\n{s}\nendstream", s.len());
    let image = |space: &str, row: &str| stream(
        &format!("/Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace /{space} /BitsPerComponent 8 /Filter /ASCIIHexDecode"),
        &format!("{}>", row.repeat(8)),
    );
    common::pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R 10 0 R 15 0 R 18 0 R 25 0 R 31 0 R 34 0 R] /Count 8 /MediaBox [0 0 128 64] >>".into(),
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
        "<< /Type /Page /Parent 2 0 R /Resources << /XObject << /I 16 0 R >> >> /Contents 17 0 R >>".into(),
        image("DeviceGray", "3030303030303030"),
        stream("", &(0..4).map(|i| {
            let x = 4. + 27.3 * f64::from(i);
            let clip = if plant == Some(SEAMS_BUG) {
                format!("{x:.1} 4 m {:.1} 4 l {:.1} 28 l {:.2} 28 l {x:.1} 28 l h", x + 27.3, x + 27.3, x + 13.65)
            } else {
                format!("{x:.1} 4 27.3 24 re")
            };
            format!("q 27.3 0 0 24 {x:.1} 36 cm /I Do Q q {clip} W n 27.3 0 0 24 {x:.1} 4 cm /I Do Q\n")
        }).collect::<String>()),
        "<< /Type /Page /Parent 2 0 R /Resources << /ExtGState << /A 19 0 R /B 20 0 R >> >> /Contents 21 0 R >>".into(),
        "<< /Type /ExtGState /SMask << /Type /Mask /S /Luminosity /G 22 0 R >> >>".into(),
        if plant == Some(MASK_BUG) { "<< /Type /ExtGState >>".into() } else { "<< /Type /ExtGState /SMask << /Type /Mask /S /Luminosity /G 23 0 R >> >>".into() },
        stream("", "q /A gs 1 0 0 rg 4 36 120 20 re f Q q /B gs 1 0 0 rg 4 8 120 20 re f Q"),
        stream("/Type /XObject /Subtype /Form /BBox [0 0 128 64] /Group << /S /Transparency /CS /DeviceGray >> /Resources << /Shading << /S 24 0 R >> >>", "/S sh"),
        stream("/Type /XObject /Subtype /Form /BBox [0 0 128 64] /Group << /S /Transparency >> /Resources << /Shading << /S 24 0 R >> >>", "/S sh"),
        "<< /ShadingType 2 /ColorSpace /DeviceGray /Coords [4 0 124 0] /Extend [true true] /Function << /FunctionType 2 /Domain [0 1] /C0 [0] /C1 [1] /N 1 >> >>".into(),
        "<< /Type /Page /Parent 2 0 R /Resources << /XObject << /A 27 0 R /B 28 0 R >> >> /Contents 26 0 R >>".into(),
        stream("", "q 45 0 0 28 4.3 18 cm /A Do Q q 45 0 0 28 68.3 18 cm /B Do Q"),
        picture("/Interpolate true /SMask 29 0 R"),
        picture("/Interpolate true /SMask 30 0 R"),
        if plant == Some(NEAREST_BUG) {
            stream("/Type /XObject /Subtype /Image /Width 128 /Height 80 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /ASCIIHexDecode", &ring_and_bars(4))
        } else {
            stream("/Type /XObject /Subtype /Image /Width 32 /Height 20 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /ASCIIHexDecode", &ring_and_bars(1))
        },
        stream("/Type /XObject /Subtype /Image /Width 32 /Height 20 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /ASCIIHexDecode /Interpolate true", &ring_and_bars(1)),
        "<< /Type /Page /Parent 2 0 R /Resources << /XObject << /F 33 0 R >> >> /Contents 32 0 R >>".into(),
        stream("", &format!(
            "q 50 0 0 24 12 36 cm /F Do Q q 50 0 0 24 72.25 36.25 cm /F Do Q q 50 0 0 24 12.5 4.5 cm /F Do Q q 50 {} 0 24 72.9 4.9 cm /F Do Q",
            if plant == Some(EDGES_BUG) { "0.0001" } else { "0" }
        )),
        stream("/Type /XObject /Subtype /Image /Width 200 /Height 96 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter [/ASCIIHexDecode /RunLengthDecode]", &frame_image()),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 192 112] /Resources << /Font << /F 5 0 R >> /XObject << /PhotoA 35 0 R /Stencil 36 0 R >> /ExtGState << /Hl 37 0 R >> >> /Contents 38 0 R >>".into(),
        appearance_photo(),
        appearance_stencil(plant == Some(STENCIL_BUG)),
        "<< /Type /ExtGState /BM /Multiply >>".into(),
        stream("", appearance_content()),
    ])
}

fn appearance_photo() -> String {
    let row = concat!(
        "FF0000", "00DC00", "0000FF", "F0DC96",
        "140A1E", "961414", "145A14", "FFF078"
    );
    format!(
        "<< /Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /ASCIIHexDecode /Length {} >>\nstream\n{}>\nendstream",
        row.len() * 8 + 1,
        row.repeat(8)
    )
}

fn appearance_stencil(rgb: bool) -> String {
    if rgb {
        let row = format!("{}{}", "000000".repeat(4), "FFFFFF".repeat(4));
        let data = format!("{}>", row.repeat(4));
        format!(
            "<< /Type /XObject /Subtype /Image /Width 8 /Height 4 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /ASCIIHexDecode /Length {} >>\nstream\n{data}\nendstream",
            data.len()
        )
    } else {
        let data = "0F0F0F0F>";
        format!(
            "<< /Type /XObject /Subtype /Image /Width 8 /Height 4 /ImageMask true /BitsPerComponent 1 /Filter /ASCIIHexDecode /Length {} >>\nstream\n{data}\nendstream",
            data.len()
        )
    }
}

fn appearance_content() -> &'static str {
    "0 g BT /F 28 Tf 8 74 Td (H) Tj ET\n     0.95 0.94 0.91 rg 36 76 64 28 re f\n     0.12 0.12 0.12 rg 42 84 30 12 re f\n     0 g BT /F 14 Tf 80 84 Td (M) Tj ET\n     0 0.35 0.9 rg 108 92 20 12 re f\n     0.1 0.65 0.25 rg 132 92 20 12 re f\n     0.9 0.12 0.1 rg 156 92 20 12 re f\n     0 g 108 74 20 14 re f\n     0 0.25 0.55 rg 132 74 44 14 re f\n     1 g 144 77 20 8 re f\n     0.15 0.15 0.15 rg 8 50 48 16 re f\n     q /Hl gs 1 0.85 0 rg 8 48 84 20 re f Q\n     q 48 0 0 32 8 8 cm /PhotoA Do Q\n     0 g q 32 0 0 30 64 10 cm /Stencil Do Q"
}

/// `edges`' 200 x 96 white RGB image with a 4-pixel red frame (1.00 pt when drawn at 50 x 24 pt),
/// run-length + hex encoded.
fn frame_image() -> String {
    let mut hex = String::new();
    let literal = |hex: &mut String, bytes: &[u8]| {
        for chunk in bytes.chunks(128) {
            hex.push_str(&format!("{:02x}", chunk.len() - 1));
            for b in chunk {
                hex.push_str(&format!("{b:02x}"));
            }
        }
    };
    let mut border_row = Vec::with_capacity(200 * 3);
    for _ in 0..200 {
        border_row.extend_from_slice(&[255, 0, 0]);
    }
    let mut mid_row = Vec::with_capacity(200 * 3);
    for x in 0..200 {
        if x < 4 || x >= 196 {
            mid_row.extend_from_slice(&[255, 0, 0]);
        } else {
            mid_row.extend_from_slice(&[255, 255, 255]);
        }
    }
    for y in 0..96 {
        literal(&mut hex, if y < 4 || y >= 92 { &border_row } else { &mid_row });
    }
    hex.push_str("80>");
    hex
}

/// A black 32 x 20 image with `extra` in its dictionary.
fn picture(extra: &str) -> String {
    let data = format!("{}>", "00".repeat(32 * 20));
    format!("<< /Type /XObject /Subtype /Image /Width 32 /Height 20 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /ASCIIHexDecode {extra} /Length {} >>\nstream\n{data}\nendstream", data.len())
}

/// `pictures`' 32 x 20 soft mask, hex: a ring and four bars 1.4 pixels thick, each pixel its
/// coverage, repeated `times` across and down.
fn ring_and_bars(times: usize) -> String {
    let mut hex = String::new();
    for y in 0..20 {
        let mut row = String::new();
        for x in 0..32 {
            let mut covered = 0;
            for j in 0..8 {
                for i in 0..8 {
                    let (u, v) = (f64::from(x) + (f64::from(i) + 0.5) / 8., f64::from(y) + (f64::from(j) + 0.5) / 8.);
                    let r = (u - 9.).hypot(v - 10.);
                    if (5.5..7.5).contains(&r) || (u > 19. && u < 30. && v > 2. && v < 17. && (v - 2.) % 4.5 < 1.4) {
                        covered += 1;
                    }
                }
            }
            row += &format!("{:02x}", (covered * 255 + 32) / 64).repeat(times);
        }
        hex += &row.repeat(times);
    }
    hex + ">"
}

fn theme_contrast(theme: PageTheme) -> f32 {
    let p = theme.paper();
    let i = theme.ink_color();
    contrast_ratio([p[0], p[1], p[2]], [i[0], i[1], i[2]])
}

fn luma(p: [u8; 3]) -> f32 {
    0.2126 * f32::from(p[0]) + 0.7152 * f32::from(p[1]) + 0.0722 * f32::from(p[2])
}

fn max_diff(a: [u8; 3], b: [u8; 3]) -> u8 {
    a[0].abs_diff(b[0]).max(a[1].abs_diff(b[1])).max(a[2].abs_diff(b[2]))
}

fn rgb3(p: [u8; 4]) -> [u8; 3] {
    [p[0], p[1], p[2]]
}

fn sample_at(data: &[u8], width: u32, height: u32, page_w: f32, page_h: f32, x: f32, y: f32) -> [u8; 4] {
    let ix = (((x / page_w) * width as f32).floor() as i64).clamp(0, i64::from(width) - 1) as usize;
    let iy = (((y / page_h) * height as f32).floor() as i64).clamp(0, i64::from(height) - 1) as usize;
    let i = (iy * width as usize + ix) * 4;
    [data[i], data[i + 1], data[i + 2], data[i + 3]]
}

fn max_channel_diff(a: &[u8], b: &[u8]) -> Option<u8> {
    if a.len() != b.len() {
        return None;
    }
    Some(a.iter().zip(b).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0))
}

fn max_contrast_in(data: &[u8], width: u32, height: u32, page_w: f32, page_h: f32, x0: f32, y0: f32, x1: f32, y1: f32, paper: [u8; 3]) -> f32 {
    let px0 = (((x0 / page_w) * width as f32).floor() as i64).clamp(0, i64::from(width) - 1) as usize;
    let py0 = (((y0 / page_h) * height as f32).floor() as i64).clamp(0, i64::from(height) - 1) as usize;
    let px1 = (((x1 / page_w) * width as f32).ceil() as i64).clamp(px0 as i64 + 1, i64::from(width)) as usize;
    let py1 = (((y1 / page_h) * height as f32).ceil() as i64).clamp(py0 as i64 + 1, i64::from(height)) as usize;
    let mut most = 0.0_f32;
    for y in py0..py1 {
        for x in px0..px1 {
            let i = (y * width as usize + x) * 4;
            let c = contrast_ratio(paper, [data[i], data[i + 1], data[i + 2]]);
            if c > most {
                most = c;
            }
        }
    }
    most
}

fn appearance(bitmap: &Bitmap, theme: PageTheme) -> Result<(), String> {
    if bitmap.truncated || bitmap.data.is_empty() {
        return Err(format!("{theme:?}: truncated or empty appearance bitmap"));
    }
    appearance_data(&bitmap.data, bitmap.width, bitmap.height, theme)
}

fn appearance_data(data: &[u8], width: u32, height: u32, theme: PageTheme) -> Result<(), String> {
    if width == 0 || height == 0 || data.len() != 4 * width as usize * height as usize {
        return Err(format!("{theme:?}: wrong appearance bitmap size {width}x{height}, {} bytes", data.len()));
    }
    if let Some(i) = data.chunks_exact(4).position(|p| p[3] != 255) {
        return Err(format!("{theme:?}: alpha collapsed at pixel {i} to {}", data[4 * i + 3]));
    }
    let at = |x: f32, y: f32| sample_at(data, width, height, APPEARANCE_W, APPEARANCE_H, x, y);
    let paper = theme.paper();
    let paper3 = [paper[0], paper[1], paper[2]];
    let ink = theme.ink_color();
    let ink3 = [ink[0], ink[1], ink[2]];
    for (name, x, y) in [("top", 184., 8.), ("bottom", 180., 106.)] {
        let got = rgb3(at(x, y));
        if max_diff(got, paper3) > 2 {
            return Err(format!("{theme:?}: {name} paper is {got:?}, expected {paper3:?}"));
        }
    }
    let photo = [
        ("red", 11., [255, 0, 0]),
        ("green", 17., [0, 220, 0]),
        ("blue", 23., [0, 0, 255]),
        ("cream", 29., [240, 220, 150]),
        ("dark", 35., [20, 10, 30]),
        ("dark red", 41., [150, 20, 20]),
        ("dark green", 47., [20, 90, 20]),
        ("yellow", 53., [255, 240, 120]),
    ];
    if theme.keep_images() {
        for (name, x, want) in photo {
            let got = rgb3(at(x, 88.));
            if max_diff(got, want) > 5 {
                return Err(format!("{theme:?}: photo {name} at ({x}, 88) is {got:?}, expected {want:?}"));
            }
        }
    } else {
        // Dark themes that invert raster images: bright cells darken, dark cells lighten, hue
        // survives, and every pixel stays opaque (checked above).
        let bright = luma(rgb3(at(29., 88.)));
        let dark = luma(rgb3(at(35., 88.)));
        let was_bright = luma([240, 220, 150]);
        let was_dark = luma([20, 10, 30]);
        if bright > was_bright - 50. {
            return Err(format!("{theme:?}: bright photo cell did not darken: luma {bright:.1} from {was_bright:.1}"));
        }
        if dark < was_dark + 50. {
            return Err(format!("{theme:?}: dark photo cell did not lighten: luma {dark:.1} from {was_dark:.1}"));
        }
        let red = rgb3(at(11., 88.));
        let green = rgb3(at(17., 88.));
        let blue = rgb3(at(23., 88.));
        if !(red[0] > red[1] + 15 && red[0] > red[2] + 15) {
            return Err(format!("{theme:?}: inverted photo red lost hue: {red:?}"));
        }
        if !(green[1] > green[0] + 15 && green[1] > green[2] + 15) {
            return Err(format!("{theme:?}: inverted photo green lost hue: {green:?}"));
        }
        if !(blue[2] > blue[0] + 15 && blue[2] > blue[1] + 15) {
            return Err(format!("{theme:?}: inverted photo blue lost hue: {blue:?}"));
        }
    }
    let contrast = theme_contrast(theme);
    if contrast < 2.0 {
        return Ok(());
    }
    let most = max_contrast_in(data, width, height, APPEARANCE_W, APPEARANCE_H, 6., 8., 34., 42., paper3);
    let want = (contrast * 0.8).min(4.5);
    if most < want {
        return Err(format!("{theme:?}: vector text contrast {most:.2} below {want:.2}"));
    }
    let black = rgb3(at(118., 31.));
    if max_diff(black, ink3) > 5 {
        return Err(format!("{theme:?}: black rect is {black:?}, expected ink {ink3:?}"));
    }
    let stencil = rgb3(at(72., 86.));
    if max_diff(stencil, ink3) > 5 {
        return Err(format!("{theme:?}: 1-bit stencil painted pixel is {stencil:?}, expected ink {ink3:?}"));
    }
    let clear = rgb3(at(88., 86.));
    if max_diff(clear, paper3) > 5 {
        return Err(format!("{theme:?}: 1-bit stencil clear pixel is {clear:?}, expected paper {paper3:?}"));
    }
    let callout = rgb3(at(94., 12.));
    let bar = rgb3(at(57., 22.));
    let (callout_l, bar_l) = (luma(callout), luma(bar));
    if theme.is_dark() {
        if callout_l > 110. {
            return Err(format!("{theme:?}: off-white callout stayed bright on dark paper: {callout:?}"));
        }
        if bar_l < callout_l + 20. {
            return Err(format!("{theme:?}: dark ink inside callout is not lighter: {bar:?} on {callout:?}"));
        }
    } else if bar_l > callout_l - 20. {
        return Err(format!("{theme:?}: dark ink inside callout is not darker: {bar:?} on {callout:?}"));
    }
    let ratio = contrast_ratio(callout, bar);
    if ratio < 4.5 {
        return Err(format!("{theme:?}: callout ink contrast {ratio:.2} on {callout:?} with {bar:?}"));
    }
    if !theme.is_original() && max_diff(callout, [242, 240, 232]) < 3 {
        return Err(format!("{theme:?}: off-white callout was not tinted: {callout:?}"));
    }
    let m_most = max_contrast_in(data, width, height, APPEARANCE_W, APPEARANCE_H, 76., 14., 96., 34., callout);
    if m_most < want {
        return Err(format!("{theme:?}: callout M text contrast {m_most:.2} below {want:.2}"));
    }
    let highlight = rgb3(at(74., 54.));
    if max_diff(highlight, paper3) < 8 {
        return Err(format!("{theme:?}: Multiply highlight vanished into paper: {highlight:?} on {paper3:?}"));
    }
    if max_diff(highlight, ink3) < 12 {
        return Err(format!("{theme:?}: Multiply highlight indistinguishable from ink: {highlight:?} vs {ink3:?}"));
    }
    if highlight.iter().copied().max().unwrap_or(0) < 20 {
        return Err(format!("{theme:?}: Multiply highlight turned black: {highlight:?}"));
    }
    let under = rgb3(at(30., 54.));
    if max_diff(under, highlight) < 12 || (luma(under) - luma(highlight)).abs() < 10. {
        return Err(format!("{theme:?}: Multiply highlight washed out the dark bar: {under:?} vs highlighted paper {highlight:?}"));
    }
    if under.iter().copied().max().unwrap_or(0) < 12 {
        return Err(format!("{theme:?}: dark bar under the Multiply highlight turned black: {under:?}"));
    }
    for (name, x, dominant, other1, other2) in [
        ("blue", 118., 2, 0, 1),
        ("green", 142., 1, 0, 2),
        ("red", 166., 0, 1, 2),
    ] {
        let p = rgb3(at(x, 14.));
        if p[dominant] <= p[other1] + 8 || p[dominant] <= p[other2] + 8 {
            return Err(format!("{theme:?}: {name} shape hue shifted: {p:?}"));
        }
        let chroma = p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2]);
        if chroma < 20 {
            return Err(format!("{theme:?}: {name} shape lost chroma: {p:?}"));
        }
        if max_diff(p, paper3) < 15 {
            return Err(format!("{theme:?}: {name} shape indistinguishable from paper: {p:?} on {paper3:?}"));
        }
    }
    let white = rgb3(at(154., 31.));
    if max_diff(white, paper3) > 5 {
        return Err(format!("{theme:?}: white rect is {white:?}, expected paper {paper3:?}"));
    }
    let backdrop = rgb3(at(138., 31.));
    if max_diff(backdrop, paper3) < 15 {
        return Err(format!("{theme:?}: blue backdrop behind white rect vanished: {backdrop:?} vs {paper3:?}"));
    }
    if backdrop[2] <= backdrop[0] + 5 {
        return Err(format!("{theme:?}: blue backdrop lost blue hue: {backdrop:?}"));
    }
    Ok(())
}

fn page0_pixels(bitmap: &Bitmap, theme: PageTheme) -> Result<(), String> {
    if bitmap.truncated || bitmap.data.is_empty() {
        return Err(format!("{theme:?}: truncated or empty page 1 bitmap"));
    }
    page0_data(&bitmap.data, bitmap.width, bitmap.height, theme)
}

fn page0_data(data: &[u8], width: u32, height: u32, theme: PageTheme) -> Result<(), String> {
    if width == 0 || height == 0 || data.len() != 4 * width as usize * height as usize {
        return Err(format!("{theme:?}: wrong page 1 bitmap size {width}x{height}, {} bytes", data.len()));
    }
    if let Some(i) = data.chunks_exact(4).position(|p| p[3] != 255) {
        return Err(format!("{theme:?}: alpha collapsed at pixel {i} to {}", data[4 * i + 3]));
    }
    let at = |x: f32, y: f32| sample_at(data, width, height, 128., 64., x, y);
    let paper = theme.paper();
    let paper3 = [paper[0], paper[1], paper[2]];
    let ink = theme.ink_color();
    let ink3 = [ink[0], ink[1], ink[2]];
    for (name, x, y) in [("left", 2., 32.), ("top", 2., 2.), ("bottom", 2., 62.)] {
        let got = rgb3(at(x, y));
        if max_diff(got, paper3) > 2 {
            return Err(format!("{theme:?}: {name} paper is {got:?}, expected {paper3:?}"));
        }
    }
    let photo_red = rgb3(at(80., 32.));
    let photo_blue = rgb3(at(112., 32.));
    if theme.keep_images() {
        if max_diff(photo_red, [204, 64, 32]) > 5 {
            return Err(format!("{theme:?}: photo red is {photo_red:?}, expected [204, 64, 32]"));
        }
        if max_diff(photo_blue, [32, 96, 208]) > 5 {
            return Err(format!("{theme:?}: photo blue is {photo_blue:?}, expected [32, 96, 208]"));
        }
    } else {
        if max_diff(photo_red, [204, 64, 32]) < 6 && max_diff(photo_blue, [32, 96, 208]) < 6 {
            return Err(format!("{theme:?}: inverted photo unchanged: red {photo_red:?}, blue {photo_blue:?}"));
        }
        if !(photo_red[0] > photo_red[1] + 10 && photo_red[0] > photo_red[2] + 10) {
            return Err(format!("{theme:?}: inverted photo red lost hue: {photo_red:?}"));
        }
        if !(photo_blue[2] > photo_blue[0] + 10 && photo_blue[2] > photo_blue[1] + 10) {
            return Err(format!("{theme:?}: inverted photo blue lost hue: {photo_blue:?}"));
        }
    }
    let contrast = theme_contrast(theme);
    if contrast < 2.0 {
        return Ok(());
    }
    let ink_px = rgb3(at(42., 32.));
    if max_diff(ink_px, ink3) > 5 {
        return Err(format!("{theme:?}: page 1 ink bar is {ink_px:?}, expected {ink3:?}"));
    }
    let white_px = rgb3(at(56., 32.));
    if max_diff(white_px, paper3) > 5 {
        return Err(format!("{theme:?}: page 1 white fill is {white_px:?}, expected paper {paper3:?}"));
    }
    let most = max_contrast_in(data, width, height, 128., 64., 4., 14., 30., 48., paper3);
    let want = (contrast * 0.8).min(4.5);
    if most < want {
        return Err(format!("{theme:?}: page 1 text contrast {most:.2} below {want:.2}"));
    }
    Ok(())
}

fn contrast(b: &Bitmap, theme: PageTheme, ink: u32, paper: u32) -> Result<(), String> {
    if theme_contrast(theme) < 2.0 {
        return Ok(());
    }
    let data = &b.data;
    let sample = |x: u32| {
        let offset = ((32 * b.height / 64 * b.width + x * b.width / 128) * 4) as usize;
        [data[offset], data[offset + 1], data[offset + 2]]
    };
    let (a, c) = (sample(ink), sample(paper));
    let (light, dark) = if theme.is_dark() { (a, c) } else { (c, a) };
    if light.iter().any(|&v| v < 190) || dark.iter().any(|&v| v > 60) {
        return Err(format!("{theme:?}: ink {a:?}, paper {c:?}"));
    }
    if contrast_ratio(light, dark) < 4.0 {
        return Err(format!("{theme:?}: scan contrast too low: light {light:?}, dark {dark:?}"));
    }
    Ok(())
}

fn boxes_in(page_w: f32, page_h: f32, width: u32, height: u32, x0: f32, y0: f32, x1: f32, y1: f32) -> (u32, u32, u32, u32) {
    let px0 = (((x0 / page_w) * width as f32).ceil() as i64).clamp(0, i64::from(width) - 1) as u32;
    let py0 = (((y0 / page_h) * height as f32).ceil() as i64).clamp(0, i64::from(height) - 1) as u32;
    let px1 = (((x1 / page_w) * width as f32).floor() as i64).clamp(i64::from(px0) + 1, i64::from(width)) as u32;
    let py1 = (((y1 / page_h) * height as f32).floor() as i64).clamp(i64::from(py0) + 1, i64::from(height)) as u32;
    (px0, py0, px1, py1)
}

fn parity_regions(
    a: &[u8],
    b: &[u8],
    width: u32,
    height: u32,
    page_w: f32,
    page_h: f32,
    regions: &[(&str, f32, f32, f32, f32)],
    glyph_boxes: &[(&str, f32, f32, f32, f32)],
    overall: bool,
) -> Result<(), String> {
    for (name, x0, y0, x1, y1) in regions {
        let (px0, py0, px1, py1) = boxes_in(page_w, page_h, width, height, *x0, *y0, *x1, *y1);
        for y in py0..py1 {
            for x in px0..px1 {
                let i = (y as usize * width as usize + x as usize) * 4;
                for ch in 0..4 {
                    if a[i + ch].abs_diff(b[i + ch]) > 2 {
                        return Err(format!(
                            "{name} at ({x},{y}) channel {ch}: CPU {:?}, GPU {:?}",
                            [a[i], a[i + 1], a[i + 2], a[i + 3]],
                            [b[i], b[i + 1], b[i + 2], b[i + 3]]
                        ));
                    }
                }
            }
        }
    }
    if !overall {
        return Ok(());
    }
    let mut sum = 0u64;
    let mut count = 0u64;
    let mut max = 0u8;
    let mut max_at = (0u32, 0u32, 0usize);
    for y in 0..height {
        for x in 0..width {
            let xp = (x as f32 + 0.5) / width as f32 * page_w;
            let yp = (y as f32 + 0.5) / height as f32 * page_h;
            if glyph_boxes.iter().any(|&(_, x0, y0, x1, y1)| xp >= x0 && xp <= x1 && yp >= y0 && yp <= y1) {
                continue;
            }
            let i = (y as usize * width as usize + x as usize) * 4;
            for ch in 0..4 {
                let d = a[i + ch].abs_diff(b[i + ch]);
                sum += u64::from(d);
                count += 1;
                if d > max {
                    max = d;
                    max_at = (x, y, ch);
                }
            }
        }
    }
    if count > 0 {
        let mean = sum as f64 / count as f64;
        if mean > 1.5 || max > 24 {
            return Err(format!("overall CPU/GPU diff mean {mean:.3}, max {max} at ({},{}) channel {}", max_at.0, max_at.1, max_at.2));
        }
    }
    Ok(())
}

fn appearance_parity_regions() -> Vec<(&'static str, f32, f32, f32, f32)> {
    let mut r = vec![
        ("paper", 180., 2., 190., 10.),
        ("paper bottom", 180., 100., 190., 110.),
        ("black fill", 112., 28., 124., 34.),
        ("white fill", 148., 29., 160., 33.),
        ("blue rect", 111., 11., 125., 17.),
        ("green rect", 135., 11., 149., 17.),
        ("red rect", 159., 11., 173., 17.),
        ("blue backdrop", 134., 29., 141., 33.),
        ("callout", 89., 10., 98., 14.),
        ("callout ink", 45., 18., 68., 26.),
        ("highlight", 62., 48., 88., 60.),
        ("highlight dark bar", 12., 48., 52., 60.),
        ("stencil painted", 68., 78., 76., 94.),
        ("stencil clear", 84., 78., 92., 94.),
    ];
    let names = ["red", "green", "blue", "cream", "dark", "dark red", "dark green", "yellow"];
    for (i, name) in names.into_iter().enumerate() {
        let x0 = 8. + 6. * i as f32 + 1.;
        r.push((name, x0, 80., x0 + 4., 96.));
    }
    r
}

fn parity_appearance(cpu: &Bitmap, gpu: &[u8], gpu_w: u32, gpu_h: u32, theme: PageTheme) -> Result<(), String> {
    if (cpu.width, cpu.height) != (gpu_w, gpu_h) {
        return Err(format!("{theme:?}: CPU {}x{} vs GPU {gpu_w}x{gpu_h}", cpu.width, cpu.height));
    }
    let regions = appearance_parity_regions();
    parity_regions(
        &cpu.data,
        gpu,
        cpu.width,
        cpu.height,
        APPEARANCE_W,
        APPEARANCE_H,
        &regions,
        &[("text H", 6., 10., 32., 44.), ("text M", 77., 14., 96., 34.)],
        true,
    )
    .map_err(|e| format!("{theme:?}: {e}"))?;
    appearance_data(gpu, gpu_w, gpu_h, theme).map_err(|e| format!("{theme:?}: GPU {e}"))
}

fn parity_active_appearance(cpu: &Bitmap, gpu: &[u8], gpu_w: u32, gpu_h: u32, theme: PageTheme) -> Result<(), String> {
    if (cpu.width, cpu.height) != (gpu_w, gpu_h) {
        return Err(format!("{theme:?}: CPU {}x{} vs GPU {gpu_w}x{gpu_h}", cpu.width, cpu.height));
    }
    let regions = appearance_parity_regions();
    parity_regions(
        &cpu.data,
        gpu,
        cpu.width,
        cpu.height,
        APPEARANCE_W,
        APPEARANCE_H,
        &regions,
        &[],
        false,
    )
    .map_err(|e| format!("{theme:?}: {e}"))?;
    appearance_data(gpu, gpu_w, gpu_h, theme).map_err(|e| format!("{theme:?}: GPU {e}"))
}

fn parity_page0(cpu: &Bitmap, gpu: &[u8], gpu_w: u32, gpu_h: u32, theme: PageTheme) -> Result<(), String> {
    if (cpu.width, cpu.height) != (gpu_w, gpu_h) {
        return Err(format!("{theme:?}: CPU {}x{} vs GPU {gpu_w}x{gpu_h}", cpu.width, cpu.height));
    }
    parity_regions(
        &cpu.data,
        gpu,
        cpu.width,
        cpu.height,
        128.,
        64.,
        &[
            ("paper", 1., 2., 4., 60.),
            ("white fill", 50., 2., 62., 60.),
            ("black fill", 38., 20., 46., 44.),
            ("photo red", 72., 4., 92., 60.),
            ("photo blue", 100., 4., 120., 60.),
        ],
        &[("text H", 4., 14., 30., 46.)],
        true,
    )
    .map_err(|e| format!("{theme:?}: {e}"))?;
    page0_data(gpu, gpu_w, gpu_h, theme).map_err(|e| format!("{theme:?}: GPU {e}"))
}

fn decode_png_rgba(png_bytes: &[u8]) -> Result<(Vec<u8>, u32, u32), String> {
    let decoder = png::Decoder::new(std::io::Cursor::new(png_bytes));
    let mut reader = decoder.read_info().map_err(|e| e.to_string())?;
    let mut buf = vec![0; reader.output_buffer_size().ok_or("PNG output size")?];
    let info = reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        return Err(format!("export PNG is {:?} {:?}", info.color_type, info.bit_depth));
    }
    buf.truncate(info.buffer_size());
    Ok((buf, info.width, info.height))
}

fn export_is_original(doc: &Document, bytes: &[u8], active_theme: PageTheme, bug: Bug) -> Result<(), String> {
    let cancel = CancelToken::new();
    let exported = if bug == Bug::ExportThemed {
        // Planted fault: the export path renders with the active page theme instead of Original.
        let bmp = doc
            .render(&RenderRequest { theme: active_theme, ..RenderRequest::page(APPEARANCE_PAGE, 1.) }, &cancel)
            .map_err(|e| e.to_string())?;
        encode_rgba(bmp.width, bmp.height, &bmp.data, PageImageFormat::Png, 90).map_err(|e| e.to_string())?
    } else {
        render_page_image(doc, APPEARANCE_PAGE, 72., None, PageImageFormat::Png, 90, &cancel)
            .map_err(|e| e.to_string())?
            .0
    };
    let (pixels, width, height) = decode_png_rgba(&exported)?;
    appearance_data(&pixels, width, height, PageTheme::Original)
        .map_err(|e| format!("image export while {active_theme:?} is active: {e}"))?;

    // The default render request is Original, too.
    let plain = doc.render(&RenderRequest::page(APPEARANCE_PAGE, 1.), &cancel).map_err(|e| e.to_string())?;
    appearance(&plain, PageTheme::Original).map_err(|e| format!("default render while {active_theme:?} is active: {e}"))?;

    // Print as image uses the same Original-only renderer.
    let edit = reader_ops::edit::open(std::sync::Arc::new(reader_ops::Bytes::Owned(bytes.to_vec())), None, None)
        .map_err(|e| e.to_string())?;
    let options = PrintOptions { pages: vec![APPEARANCE_PAGE], as_image: Some(72.), ..PrintOptions::all(APPEARANCE_PAGE + 1) };
    let mut spool = Vec::new();
    print_to(&edit, &options, &mut spool).map_err(|e| e.to_string())?;
    let job = Document::from_bytes(spool, None).map_err(|e| e.to_string())?;
    let printed = job.render(&RenderRequest::page(0, 1.), &cancel).map_err(|e| e.to_string())?;
    appearance(&printed, PageTheme::Original)
        .map_err(|e| format!("print while {active_theme:?} is active: {e}"))?;
    Ok(())
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(Suite)]
}
