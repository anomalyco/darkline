//! Signing (fill and sign): a signature drawn on a pad, typed in a script face, or imported from
//! an image, kept on this computer for reuse (the app's data folder, nowhere else), and placed on
//! a page as a stamp annotation every reader shows and prints. A placed signature (any stamp) is
//! moved by dragging it and resized by its corners, keeping its shape; ⌫ removes it. Each is one
//! edit, undone like the others. Sign is in the toolbar, with its ▾ listing the signatures.

pub(crate) mod graph;
#[cfg(feature = "fs")]
pub(crate) mod certificate;
use reader_ink::{Material,Style};

use reader_i18n::{Msg, msg, t};
use reader_plugins::Capability;
use super::markup::Tool;
use crate::app::App;
use reader_ops::edit::annots;
use reader_ops::edit::certificate::SignerDetails;
use reader_ops::edit::sign::{self as engine, Signature};
use reader_ops::edit::{Op, OpResult};
use reader_ops::pdf::Ref;
use rune::shape::Shape as Drawn;
use rune::{Color, Cursor, Drag, El, FileDialogOptions, LineCap, Phase, Pixels, TextEdit, Tx, canvas, col, el, row, text};
use rune_kit::{Button, ButtonVariant, Dialog, IconButton, IconButtonVariant, Kit, Placement, Popover, SegmentedControl, Select, SelectOption, TextInput};
use rune_theme_opencode::icons as ic;
use std::path::Path;

/// Dancing Script (SIL Open Font License 1.1, assets/DancingScript-OFL.txt): typed signatures'
/// outlines. Only the outlines go into a document, never the font. The browser fetches it beside
/// the page (`load_font`) rather than carry 134 KB in app_bg.wasm.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) static FONT: &[u8] = include_bytes!("../../assets/DancingScript.ttf");

/// The browser: the script face once its fetch lands; nothing until then, and until then a typed
/// signature draws no preview rather than fail.
#[cfg(target_arch = "wasm32")]
static FONT: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
#[cfg(target_arch = "wasm32")]
static FONT_READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The face's bytes when this build has them.
#[cfg(not(target_arch = "wasm32"))]
fn font() -> Option<&'static [u8]> {
    Some(FONT)
}

#[cfg(target_arch = "wasm32")]
fn font() -> Option<&'static [u8]> {
    FONT.get().map(Vec::as_slice)
}

/// The browser: fetch the script face once, the first time a signature dialog opens.
#[cfg(target_arch = "wasm32")]
fn load_font() {
    static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if FONT.get().is_some() || STARTED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    wasm_bindgen_futures::spawn_local(async {
        if let Some(bytes) = crate::web_assets::fetch_bytes("assets/DancingScript.ttf").await {
            if FONT.set(bytes).is_ok() {
                FONT_READY.store(true, std::sync::atomic::Ordering::Release);
            }
            crate::boot::wake();
        }
    });
}

/// The browser: the face arrived after the dialog opened; draw the typed preview now.
#[cfg(target_arch = "wasm32")]
pub fn sync_font(s: &mut App) -> bool {
    let mut changed = sync_plugins(s) | graph::receive(s);
    if FONT_READY.swap(false, std::sync::atomic::Ordering::AcqRel)
        && s.edit.sg.create.as_ref().is_some_and(|c| c.mode == 1 && c.preview.is_none())
        && !s.edit.sg.text.text.trim().is_empty()
    {
        refresh(s);
        changed = true;
    }
    changed
}

#[cfg(not(target_arch = "wasm32"))]
pub fn sync_font(s: &mut App) -> bool {
    sync_plugins(s) | graph::receive(s)
}
pub use reader_view_core::icons::SIGN;

/// The six inks, as straight sRGB 0..1 (signatures sit on paper). Black and blue keep the
/// values of the theme's light scales (#1e2121, #0069db); crimson is exact, the blood default,
/// with its swatch matching the pigment the shaders preserve.
const INKS: [(Msg, [f32; 3]); 6] = [
    (msg::COLOUR_BLACK, [30.0 / 255.0, 33.0 / 255.0, 33.0 / 255.0]),
    (msg::COLOUR_BLUE, [0.0, 105.0 / 255.0, 219.0 / 255.0]),
    (msg::COLOUR_RED, [0.78, 0.008, 0.093]),
    (msg::COLOUR_GREEN, [117.0 / 255.0, 1.0, 16.0 / 255.0]),
    (msg::COLOUR_PURPLE, [127.0 / 255.0, 19.0 / 255.0, 228.0 / 255.0]),
    (msg::COLOUR_YELLOW, [235.0 / 255.0, 175.0 / 255.0, 17.0 / 255.0]),
];
const CRIMSON: usize = 2;
/// The drawing pad, in points, and where its line is.
const PAD: [f32; 2] = [448.0, 160.0];
const BASELINE: f32 = 124.0;
const STROKE: f32 = 2.5;
/// A placed signature's height (narrower than `MAX_W`), in points.
const HEIGHT: f64 = 36.0;
const MAX_W: f64 = 220.0;
/// Corner handles, in view points.
const HANDLE: f32 = 8.0;
/// Machine-local state key (`store::state_at`): the id of the signature last picked or created.
/// Kept out of `settings.toml` because saved signatures themselves live only on this device.
const LAST_USED: &str = "last_signature";

/// Pixels and their size in points.
type Thumb = (Pixels, f32, f32);

pub struct Saved {
    id: String,
    sig: Signature,
    thumb: Option<Thumb>,
}

enum Paste {
    Waiting(f64),
    Spinning,
}

/// The New Signature dialog.
#[derive(Default)]
pub struct Create {
    /// 0 draw, 1 type, 2 image.
    pub mode: usize,
    pub strokes: Vec<Vec<[f32; 2]>>,
    pub image: Option<Signature>,
    paste: Option<Paste>,
    pub ink: usize,
    anim: graph::Animation,
    pub hand: Style,
    pub material: Option<Material>,
    style_open: bool,
    material_open: bool,
    /// The selected package, or none for the standard pad.
    pub style: Option<String>,
    preview: Option<Thumb>,
    error: Option<String>,
}

#[derive(Clone, Copy)]
struct Grab {
    page: usize,
    annot: Ref,
    from: [f64; 2],
    start: [f64; 4],
    rect: [f64; 4],
    /// The corner held (top left, top right, bottom left, bottom right), or none: moving.
    corner: Option<usize>,
    /// The pointer has gone a drag's distance ([`DRAG`]): it's a drag, not a click.
    going: bool,
}

#[derive(Default)]
pub struct State {
    #[cfg(feature = "fs")]
    cert: certificate::State,
    /// The saved signatures, read on first use.
    library: Option<Vec<Saved>>,
    /// Store generation when `library` was last loaded (refreshes when browser IndexedDB arrives).
    loaded_gen: u64,
    /// The last-used signature's id, cached from machine state (`None` until first read).
    last_used: Option<Option<String>>,
    pub menu_open: bool,
    /// The signature the next click on a page puts down.
    pub placing: Option<usize>,
    plugin_placement: Option<(u64, u64)>,
    pub create: Option<Create>,
    /// A slow clipboard or file read must not replace a later choice, even in a new dialog.
    image_request: u64,
    /// The typed signature's text.
    pub text: TextEdit,
    grab: Option<Grab>,
}

impl State {
    /// A signature or certificate field holds an input method's composition.
    pub(super) fn composing(&self) -> bool {
        self.text.is_composing()
            || {
                #[cfg(feature = "fs")]
                {
                    self.cert.composing()
                }
                #[cfg(not(feature = "fs"))]
                {
                    false
                }
            }
    }
}

pub fn ink_color(i: usize) -> Color {
    let [r, g, b] = INKS[i % INKS.len()].1;
    Color { r: rune::color::srgb_decode(r), g: rune::color::srgb_decode(g), b: rune::color::srgb_decode(b), a: 1.0 }
}

/// Ink `i` as straight sRGB 0..1 for PDF DeviceRGB (`RG` / `rg`) and the live shaders.
pub fn ink_rgb(i: usize) -> [f32; 3] {
    INKS[i % INKS.len()].1
}

fn thumb(sig: &Signature, height: f32, scale: f32) -> Option<Thumb> {
    let (w, h, data) = engine::render(sig, (height * scale).round() as u32).ok()?;
    let px = Pixels::new();
    px.set(w, h, data);
    Some((px, w as f32 / scale, h as f32 / scale))
}

/// `t`'s size scaled down (never up) to fit `max`.
fn fit(t: &Thumb, max: [f32; 2]) -> [f32; 2] {
    let k = (max[0] / t.1).min(max[1] / t.2).min(1.0);
    [t.1 * k, t.2 * k]
}

// ---- The library ----

/// The person's saved signatures, by id (an agent's `sign` with one of them).
#[cfg(feature = "agents")]
pub(crate) fn saved(s: &App) -> Vec<(String, Signature)> {
    crate::store::signatures_load(s.dirs.as_ref())
}

/// Which saved signature Sign arms by default: the last one used when it is still in `lib`,
/// otherwise the newest (`lib.len() - 1`), or `None` when `lib` is empty.
fn default_index(lib: &[Saved], last_used: Option<&str>) -> Option<usize> {
    if lib.is_empty() {
        return None;
    }
    last_used.and_then(|id| lib.iter().position(|sv| sv.id == id)).or(Some(lib.len() - 1))
}

fn set_last_used(s: &mut App, id: Option<String>) {
    if s.edit.sg.last_used.as_ref() == Some(&id) {
        return;
    }
    let mut st = crate::store::state_at(s.dirs.as_ref());
    let res = match id.as_deref() {
        Some(id) => st.set(LAST_USED, id),
        None => st.remove(LAST_USED),
    };
    if let Err(e) = res {
        tracing::warn!("can't save last-used signature: {e}");
    }
    s.edit.sg.last_used = Some(id);
}

/// Refreshes the loaded library when asynchronous browser storage finishes preloading.
pub fn sync_store(s: &mut App) {
    let rev = crate::store::blobs_generation();
    if s.edit.sg.library.is_some() && s.edit.sg.loaded_gen != rev {
        let placing_id = s.edit.sg.placing.and_then(|i| s.edit.sg.library.as_ref()?.get(i)).map(|sv| sv.id.clone());
        s.edit.sg.library = None;
        if s.edit.sg.menu_open || placing_id.is_some() {
            let lib = library(s);
            if let Some(id) = placing_id {
                s.edit.sg.placing = lib.iter().position(|sv| sv.id == id);
            }
        }
    }
}

fn library(s: &mut App) -> &mut Vec<Saved> {
    if s.edit.sg.last_used.is_none() {
        // Keep an unmatched id untouched here: in the browser, IndexedDB may still be preloading.
        s.edit.sg.last_used = Some(crate::store::state_at(s.dirs.as_ref()).get(LAST_USED));
    }
    let rev = crate::store::blobs_generation();
    if s.edit.sg.library.is_none() || s.edit.sg.loaded_gen != rev {
        let scale = s.scale.max(1.0);
        let t0 = rune::time::now();
        let list: Vec<Saved> = crate::store::signatures_load(s.dirs.as_ref())
            .into_iter()
            .map(|(id, sig)| Saved { thumb: thumb(&sig, 36.0, scale), id, sig })
            .collect();
        if s.trace {
            eprintln!("trace: {} saved signatures read in {:.1} ms", list.len(), t0.elapsed().as_secs_f32() * 1000.0);
        }
        s.edit.sg.loaded_gen = rev;
        s.edit.sg.library = Some(list);
    }
    s.edit.sg.library.get_or_insert_with(Vec::new)
}

/// Keep a finished signature in the app's store, add it to the library with its ready thumbnail,
/// close the dialog and get it ready to place.
fn keep(s: &mut App, sig: Signature, ready: Option<Thumb>) {
    let id = format!("{:016x}", rune::time::system_now().duration_since(rune::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64));
    if let Err(e) = crate::store::signature_save(s.dirs.as_ref(), &id, &sig) {
        set_error(s, t::sign_cant_keep(e));
        return;
    }
    let lib = library(s);
    let saved = Saved { id: id.clone(), sig, thumb: ready };
    let pos = if let Some(pos) = lib.iter().position(|sv| sv.id == id) {
        lib[pos] = saved;
        pos
    } else {
        lib.push(saved);
        lib.len() - 1
    };
    let from_plugin = s.edit.sg.create.as_ref().and_then(|c| active_style(s,c)).is_some();
    close_create(s);
    start_placing(s, pos);
    if from_plugin && s.edit.sg.placing.is_some() {
        s.edit.sg.plugin_placement = s.tab().and_then(|t| Some((t.doc.as_ref()?.id(), t.edit.rev())));
    }
}

/// Keep the dialog's signature: its description and (for an image) its pixels, in the app's
/// signature store (a private folder on desktop, IndexedDB in the browser).
fn save(s: &mut App) {
    let Some((mode, style)) = s.edit.sg.create.as_ref().map(|c| (c.mode, c.style.clone())) else { return };
    if s.edit.sg.create.as_ref().and_then(|c| active_style(s,c)).is_some()
        && s.tab().and_then(|t|t.doc.as_ref()).is_none_or(|doc|reader_ops::edit::plugin::reject_protected(doc).is_err())
    {
        set_error(s,t::plugins_failed().into());
        return;
    }
    if mode != 2 && s.edit.sg.create.as_ref().and_then(|c| active_style(s,c)).is_some_and(|(_,e)| e.package.manifest.shader.is_some()) {
        graph::save(s);
        return;
    }
    if mode == 0 && let Some(id) = style {
        if style_index(s, &id).is_some() {
            save_plugin(s, &id);
            return;
        }
        let fault = plugin_index(s, &id).is_some_and(|i| s.plugins.entries[i].fault.is_some());
        if let Some(c) = s.edit.sg.create.as_mut() {
            c.style = None;
        }
        clear_plugin(s, &id);
        if fault {
            set_error(s, t::plugins_fault().into());
            return;
        }
    }
    let Some(c) = s.edit.sg.create.as_ref() else { return };
    // A click can arrive before the spinner appears. Don't save the old preview.
    if c.paste.is_some() {
        return;
    }
    // Nothing to save yet: say what's missing, under the pad, rather than grey the button.
    if !ready(c, &s.edit.sg.text) {
        let why = match c.mode {
            1 => t::sign_need_name(),
            2 => t::sign_need_image(),
            _ => t::sign_need_drawing(),
        };
        set_error(s, why.into());
        return;
    }
    let Some(sig) = current(c, &s.edit.sg.text) else { return };
    if s.dirs.is_none() && cfg!(feature = "fs") {
        set_error(s, t::sign_no_folder().into());
        return;
    }
    let scale = s.scale.max(1.0);
    let ready = thumb(&sig, 36.0, scale);
    keep(s, sig, ready);
}

/// Explicit Save for a plugin style: the plugin's own finished signature only, with its ready
/// preview pixels as the library thumbnail (no PNG decode or re-render on the UI thread).
fn save_plugin(s: &mut App, id: &str) {
    let Some(i) = style_index(s, id) else {
        let fault = plugin_index(s, id).is_some_and(|i| s.plugins.entries[i].fault.is_some());
        if let Some(c) = s.edit.sg.create.as_mut() {
            c.style = None;
        }
        clear_plugin(s, id);
        set_error(s, if fault { t::plugins_fault() } else { t::sign_need_drawing() }.into());
        return;
    };
    if s.plugins.entries[i].strokes.is_empty() {
        set_error(s, t::sign_need_drawing().into());
        return;
    }
    if s.plugins.entries[i].busy() {
        set_error(s, t::plugins_busy().into());
        return;
    }
    let Some(sig) = crate::plugins::signature(s, i) else {
        set_error(s, t::plugins_fault().into());
        return;
    };
    if s.dirs.is_none() && cfg!(feature = "fs") {
        set_error(s, t::sign_no_folder().into());
        return;
    }
    let ready = plugin_thumb(&s.plugins.entries[i]);
    keep(s, sig, ready);
}

// Match the worker's crop exactly. Reusing the full pad here would squash tall signatures
// into the cropped stamp's aspect ratio. No PNG decode or bounds scan on the UI thread.
fn plugin_thumb(entry: &crate::plugins::Entry) -> Option<Thumb> {
    let texture = entry.frame.as_ref()?.texture.as_ref()?;
    let [x, y, w, h] = texture.ink_rect()?;
    entry.pixels.as_ref()?.with_rgba(|width, height, bytes| {
        if (width, height) != (texture.width, texture.height) { return None; }
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for row in y..y + h {
            let offset = ((row * width + x) * 4) as usize;
            rgba.extend_from_slice(bytes.get(offset..offset + w as usize * 4)?);
        }
        Some((Pixels::from_rgba(w, h, rgba), w as f32 / 2., h as f32 / 2.))
    })?
}

fn remove(s: &mut App, i: usize) {
    let dirs = s.dirs.clone();
    let lib = library(s);
    if i >= lib.len() {
        return;
    }
    let gone = lib.remove(i);
    crate::store::signature_remove(dirs.as_ref(), &gone.id);
    if s.edit.sg.last_used.as_ref().and_then(Option::as_deref) == Some(gone.id.as_str()) {
        set_last_used(s, None);
    }
    s.edit.sg.placing = None;
    if library(s).is_empty() {
        s.edit.sg.menu_open = false;
    }
}

// ---- Making one ----

fn current(c: &Create, typed: &TextEdit) -> Option<Signature> {
    let ink = ink_rgb(c.ink);
    match c.mode {
        0 => engine::drawn(&c.strokes, STROKE, ink).ok(),
        1 => engine::typed(&typed.text, font()?, ink).ok(),
        _ => c.image.clone(),
    }
}

fn ready(c: &Create, typed: &TextEdit) -> bool {
    match c.mode {
        0 => !c.strokes.is_empty(),
        1 => !typed.text.trim().is_empty(),
        _ => c.image.is_some(),
    }
}

fn set_error(s: &mut App, e: String) {
    if let Some(c) = s.edit.sg.create.as_mut() {
        c.error = Some(e);
    }
}

/// Enabled, healthy plugins whose declared style can actually return a signature.
fn style_ready(entry: &crate::plugins::Entry) -> bool {
    let manifest = &entry.package.manifest;
    entry.enabled
        && entry.fault.is_none()
        && !manifest.contributes.signature_styles.is_empty()
        && manifest.has(Capability::DocumentEdit)
        && manifest.has(Capability::CanvasShader)
}

fn supports(entry: &crate::plugins::Entry, mode: usize) -> bool {
    if mode > 1 { return false; }
    match &entry.package.manifest.shader {
        None => mode == 0,
        Some(graph) => graph.tabs.iter().any(|t| t == if mode == 0 { "draw" } else { "type" }) && graph::program(entry).is_some(),
    }
}

fn style_entries(s: &App, mode: usize) -> Vec<(usize, String, String)> {
    s.plugins
        .entries
        .iter()
        .enumerate()
        .filter(|(_, e)| style_ready(e) && supports(e,mode))
        .map(|(i, e)| (i, e.package.manifest.id.clone(), e.package.manifest.name.clone()))
        .collect()
}

fn style_index(s: &App, id: &str) -> Option<usize> {
    s.plugins.entries.iter().position(|e| e.package.manifest.id == id && style_ready(e))
}

fn plugin_index(s: &App, id: &str) -> Option<usize> {
    s.plugins.entries.iter().position(|e| e.package.manifest.id == id)
}

fn active_style<'a>(s: &'a App, c: &Create) -> Option<(usize, &'a crate::plugins::Entry)> {
    let i = style_index(s, c.style.as_deref()?)?;
    let entry = s.plugins.entries.get(i)?;
    supports(entry,c.mode).then_some((i,entry))
}

fn clear_plugin(s: &mut App, id: &str) {
    if let Some(i) = plugin_index(s, id) {
        crate::plugins::clear(s, i);
    }
}

fn select_style(s: &mut App, next: Option<String>) {
    let Some(c) = s.edit.sg.create.as_ref() else { return };
    if c.style == next {
        return;
    }
    let old = c.style.clone();
    if let Some(c) = s.edit.sg.create.as_mut() {
        c.style = None;
        c.material = None;
        c.anim = graph::Animation::default();
        c.error = None;
    }
    if let Some(id) = old {
        clear_plugin(s, &id);
    }
    let Some(id) = next else { return };
    if style_index(s, &id).is_some() {
        clear_plugin(s, &id);
        if style_index(s, &id).is_some() {
            if let Some(c) = s.edit.sg.create.as_mut() {
                c.style = Some(id);
                if c.mode < 2 && s.plugins.entries.iter().any(|e| Some(&e.package.manifest.id)==c.style.as_ref() && graph::handwriting(e)) {
                    c.material=Some(Material::Fountain);
                }
            }
            refresh(s);
            return;
        }
    }
    if plugin_index(s, &id).is_some_and(|i| s.plugins.entries[i].fault.is_some()) {
        set_error(s, t::plugins_fault().into());
    }
}

/// Drop a dialog's plugin style when its plugin is disabled, removed or faults while it is open.
fn sync_plugins(s: &mut App) -> bool {
    let Some(id) = s.edit.sg.create.as_ref().and_then(|c| c.style.clone()) else { return false };
    if style_index(s, &id).is_some() {
        return false;
    }
    let fault = plugin_index(s, &id).is_some_and(|i| s.plugins.entries[i].fault.is_some());
    if let Some(c) = s.edit.sg.create.as_mut() {
        c.style = None;
        c.material = None;
        c.anim = graph::Animation::default();
        if fault && c.mode == 0 {
            c.error = Some(t::plugins_fault().into());
        }
    }
    clear_plugin(s, &id);
    true
}

fn close_create(s: &mut App) {
    next_image_request(s);
    let id = s.edit.sg.create.take().and_then(|c| c.style);
    if let Some(id) = id {
        clear_plugin(s, &id);
    }
}

/// The typed or imported signature, drawn as it will look.
fn refresh(s: &mut App) {
    graph::refresh(s, false);
    if s.edit.sg.create.as_ref().and_then(|c|active_style(s,c)).is_some_and(|(_,e)| e.package.manifest.shader.is_some()) { return; }
    let scale = s.scale.max(1.0);
    let Some(c) = s.edit.sg.create.as_ref() else { return };
    let preview = if c.mode == 0 { None } else { current(c, &s.edit.sg.text).and_then(|sig| thumb(&sig, 96.0, scale)) };
    if let Some(c) = s.edit.sg.create.as_mut() {
        c.preview = preview;
    }
}

fn open_create(s: &mut App) {
    #[cfg(target_arch = "wasm32")]
    load_font();
    next_image_request(s);
    if let Some(old) = s.edit.sg.create.take()
        && let Some(id) = old.style
    {
        clear_plugin(s, &id);
    }
    s.edit.sg.menu_open = false;
    s.edit.sg.placing = None;
    s.edit.sg.create = Some(Create::default());
    s.edit.sg.text = TextEdit::new("");
}

fn draw(s: &mut App, d: &Drag) {
    let Some(c) = s.edit.sg.create.as_mut() else { return };
    let p = [d.x.clamp(1.0, PAD[0] - 1.0), d.y.clamp(1.0, PAD[1] - 1.0)];
    match d.phase {
        Phase::Down => c.strokes.push(vec![p]),
        Phase::Move => {
            if let Some(st) = c.strokes.last_mut()
                && st.last().is_none_or(|q| (q[0] - p[0]).hypot(q[1] - p[1]) > 1.5)
            {
                st.push(p);
            }
        }
        Phase::Up => {}
    }
}

fn draw_plugin(s: &mut App, id: &str, d: &Drag) {
    let Some(i) = style_index(s, id) else { return };
    let p = [d.x.clamp(0.0, PAD[0]) / PAD[0], d.y.clamp(0.0, PAD[1]) / PAD[1]];
    match d.phase {
        Phase::Down => crate::plugins::draw(s, i, p, true),
        Phase::Move => crate::plugins::draw(s, i, p, false),
        Phase::Up => {}
    }
}

pub(crate) fn image_mode(s: &App) -> bool {
    s.edit.sg.create.as_ref().is_some_and(|c| c.mode == 2)
}

/// Matches Rune's clipboard image cap (32 MiB) so a copied or chosen file can't exhaust memory
/// before decoding; `engine::image` downscales to at most 1200 x 600.
const MAX_IMAGE_FILE_BYTES: u64 = rune::clipboard::MAX_IMAGE_BYTES as u64;

fn next_image_request(s: &mut App) -> u64 {
    s.edit.sg.image_request = s.edit.sg.image_request.wrapping_add(1);
    s.edit.sg.image_request
}

fn current_image_request(s: &App, request: u64) -> bool {
    request == s.edit.sg.image_request && image_mode(s)
}

fn read_image_file(path: &Path) -> std::io::Result<Vec<u8>> {
    let too_large = || std::io::Error::new(std::io::ErrorKind::FileTooLarge, "image too large");
    #[cfg(feature = "fs")]
    {
        use std::io::Read as _;
        let file = std::fs::File::open(path)?;
        if file.metadata()?.len() > MAX_IMAGE_FILE_BYTES {
            return Err(too_large());
        }
        let mut bytes = Vec::new();
        file.take(MAX_IMAGE_FILE_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_IMAGE_FILE_BYTES {
            return Err(too_large());
        }
        Ok(bytes)
    }
    #[cfg(not(feature = "fs"))]
    {
        let bytes = crate::files::read(path)?;
        if bytes.len() as u64 > MAX_IMAGE_FILE_BYTES {
            return Err(too_large());
        }
        Ok(bytes)
    }
}

fn use_image(s: &mut App, name: &str, bytes: &[u8]) {
    let Some(c) = s.edit.sg.create.as_mut() else { return };

    match engine::image(name, bytes) {
        Ok(sig) => {
            c.image = Some(sig);
            c.error = None;
            refresh(s);
        }
        Err(e) => c.error = Some(t::sign_cant_use(name, e)),
    }
}

fn use_image_file(s: &mut App, path: &Path, bytes: std::io::Result<Vec<u8>>) {
    let name = path.file_name().unwrap_or_default().to_string_lossy();

    match bytes {
        Ok(bytes) => use_image(s, &name, &bytes),
        Err(e) => set_error(s, t::sign_cant_use(name, e)),
    }
}

fn choose_image(s: &mut App, tx: &mut Tx) {
    let Some(c) = s.edit.sg.create.as_mut() else { return };
    c.paste = None;
    let request = next_image_request(s);
    let options = FileDialogOptions { title: t::sign_choose_image_title().into(), ..Default::default() }.filter(t::images_filter(), &super::picture::KINDS);
    crate::files::ask_open(tx, options, move |s: &mut App, paths, _tx| {
        let Some(path) = paths.first() else { return };
        let bytes = current_image_request(s, request).then(|| read_image_file(path));
        crate::files::release(path);

        if let Some(bytes) = bytes {
            use_image_file(s, path, bytes);
        }
    });
}

fn apply_clipboard(s: &mut App, content: &rune::ClipboardContent) {
    // When files are copied, the clipboard image can be a file icon.
    if let Some(path) = content.files().iter().find(|p| super::image_pages::is_image(p)) {
        use_image_file(s, path, read_image_file(path));
    } else if content.files().is_empty()
        && let Some(image) = content.image()
    {
        use_image(s, "clipboard.png", image.png());
    } else if let Some((png, _)) = s.edit.pi.clip.clone().filter(|c| c.1 || content.is_empty()) {
        // Fall back to an image copied in-app when the system or browser clipboard refused the
        // write or returned nothing, matching `edit::picture::paste`.
        use_image(s, "clipboard.png", &png);
    } else {
        set_error(s, t::stamps_no_image().into());
    }
}

fn start_paste(s: &mut App, tx: &mut Tx) {
    if !image_mode(s) {
        return;
    }

    let request = next_image_request(s);
    let Some(c) = s.edit.sg.create.as_mut() else { return };
    // Keep the spinner off for quick reads, and steady if another paste takes over.
    if c.paste.is_none() {
        let at = tx.clock() + 0.15;
        c.paste = Some(Paste::Waiting(at));
        tx.wake_at(at);
    }

    tx.read_clipboard(move |s: &mut App, content, _tx| {
        if !current_image_request(s, request) {
            return;
        }

        let Some(c) = s.edit.sg.create.as_mut() else { return };
        c.paste = None;
        apply_clipboard(s, content);
    });
}

pub(crate) fn paste_image(s: &mut App, tx: &mut Tx) {
    if !tx.focus_within("signature-dialog") {
        return;
    }
    start_paste(s, tx);
}

/// Modal paste delivered directly by Rune (macOS Edit ▸ Paste, browser DOM paste events).
fn on_paste(s: &mut App, content: &rune::ClipboardContent, _tx: &mut Tx) {
    if !image_mode(s) {
        return;
    }
    next_image_request(s);
    if let Some(c) = s.edit.sg.create.as_mut() {
        c.paste = None;
    }
    apply_clipboard(s, content);
}

pub(crate) fn tick(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let Some(c) = s.edit.sg.create.as_mut() else { return false };
    if let Some(Paste::Waiting(at)) = c.paste {
        if now >= at {
            c.paste = Some(Paste::Spinning);
            return true;
        }
        // Re-arm in case an earlier wake ran before the 150 ms deadline.
        tx.wake_at(at);
    }
    false
}

// ---- Placing, moving, resizing ----

fn start_placing(s: &mut App, i: usize) {
    #[cfg(feature = "fs")]
    if s.edit.sg.cert.active() {
        s.edit.sg.cert.artwork = i + 1;
        s.edit.sg.cert.placed = None;
        return;
    }
    let Some(id) = s.edit.sg.library.as_ref().and_then(|lib| lib.get(i)).map(|sv| sv.id.clone()) else {
        return;
    };
    if !super::elements::commit(s) {
        s.edit.sg.menu_open = false;
        return;
    }
    set_last_used(s, Some(id));
    super::measure::close(s);
    super::markup::set_tool(s, Tool::Select);
    s.edit.sg.placing = Some(i);
}

#[cfg(test)]
pub(super) fn arm_for_test(s: &mut App, sig: Signature) {
    s.edit.sg.library = Some(vec![Saved { id: "test-sig".into(), sig, thumb: None }]);
    start_placing(s, 0);
}

#[cfg(all(test, feature = "fs"))]
pub(super) fn arm_details_for_test(s: &mut App, details: SignerDetails) {
    s.edit.sg.placing = None;
    s.edit.sg.cert.preview_details = Some(details);
    s.edit.sg.cert.placing = true;
    s.edit.placement.invalidate();
}

fn natural_size(artwork: Option<&Signature>, details: Option<&SignerDetails>) -> [f32; 2] {
    if details.is_some() {
        [if artwork.is_some() { 264.0 } else { 160.0 }, 60.0]
    } else {
        artwork.map_or([1.0; 2], |sig| sig.size)
    }
}

pub(super) fn dimensions([w, h]: [f32; 2], size: reader_core::Size, details: Option<&SignerDetails>) -> [f64; 2] {
    if details.is_some() {
        let [w, h] = [w, h].map(f64::from);
        let scale = (size.w as f64 / w).min(size.h as f64 / h).min(1.0);
        return [w * scale, h * scale];
    }
    let aspect = w.max(1e-3) as f64 / h.max(1e-3) as f64;
    let h = HEIGHT.min(size.h as f64).min(MAX_W.min(size.w as f64) / aspect);
    [h * aspect, h]
}

pub(super) fn artwork(sg: &State) -> Option<&Signature> {
    Some(&sg.library.as_ref()?.get(sg.placing?)?.sig)
}

pub(super) fn details(_sg: &State) -> Option<&SignerDetails> {
    #[cfg(feature = "fs")]
    return _sg.cert.preview_details.as_ref().filter(|_| _sg.cert.placing);
    #[cfg(not(feature = "fs"))]
    None
}

pub(super) fn preview(
    artwork: Option<&Signature>, details: Option<&SignerDetails>, theme: reader_core::PageTheme, height: impl FnOnce([f32; 2]) -> u32,
) -> Option<(Pixels, [f32; 2])> {
    let size = natural_size(artwork, details);
    let pixels = if let Some(details) = details {
        let b = details.render(artwork, size, height(size), theme).ok()?;
        Pixels::from_rgba(b.width, b.height, b.data)
    } else {
        let (w, h, data) = engine::render_on(artwork?, height(size), [0; 4], theme).ok()?;
        Pixels::from_rgba(w, h, data)
    };
    Some((pixels, size))
}

/// Put the signature being placed on page `page`, centred on `pt`, and pick it.
fn place(s: &mut App, page: usize, pt: [f64; 2]) {
    let Some(size) = s.tab().and_then(|t| t.view.layout.sizes.get(page).copied()) else { return };
    let placing = s.edit.sg.placing.take();
    if let Some(key) = s.edit.sg.plugin_placement.take()
        && s.tab().is_none_or(|t|t.doc.as_ref().is_none_or(|d|
            (d.id(), t.edit.rev()) != key || reader_ops::edit::plugin::reject_protected(d).is_err()))
    {
        s.plugins.error = Some(t::plugins_stale().into());
        return;
    }
    let artwork = placing.and_then(|i| s.edit.sg.library.as_ref()?.get(i)).map(|x| x.sig.clone());
    let details = details(&s.edit.sg);
    let dims = dimensions(natural_size(artwork.as_ref(), details), size, details);
    let rect = super::placement::bounds(size, pt, dims);
    #[cfg(feature = "fs")]
    if s.edit.sg.cert.placing {
        certificate::placed(s, page, rect);
        return;
    }
    let Some(sig) = artwork else { return };
    let (id, date) = annots::stamp();
    if let Some(OpResult::Annot(r)) = super::apply(s, Op::AddSignature { page, rect, sig, id, date }) {
        s.edit.mk.tool = Tool::Select;
        s.edit.mk.picked = Some((page, r));
    }
}

/// The page's stamps (signatures among them): object and page-space rectangle.
fn stamps(s: &App, page: usize) -> Vec<(Ref, [f64; 4])> {
    let Some(ed) = s.tab().and_then(|t| t.edit.editor.as_ref()) else { return vec![] };
    annots::list(&ed.doc, page).map(|l| l.into_iter().filter(|a| a.subtype == "Stamp").map(|a| (a.annot, a.rect)).collect()).unwrap_or_default()
}

/// How far (view points) the pointer goes before a press on an object drags it: less is a click
/// with the hand's (or the input's) jitter, which moves nothing and records no edit.
pub(super) const DRAG: f64 = 3.0;

/// Whether the pointer at `pt` is a drag's distance from where it went down, `from` (page space,
/// zoom `z`).
pub(super) fn beyond(from: [f64; 2], pt: [f64; 2], z: f32) -> bool {
    (pt[0] - from[0]).hypot(pt[1] - from[1]) * z as f64 >= DRAG
}

/// Whether a dragged rectangle ended somewhere else (by a view point at zoom `z`): one dragged
/// back where it started records no edit.
pub(super) fn moved(a: [f64; 4], b: [f64; 4], z: f32) -> bool {
    a.iter().zip(b).any(|(x, y)| ((x - y) * z as f64).abs() >= 1.0)
}

/// Top left, top right, bottom left, bottom right.
pub(super) fn corners(r: &[f64; 4]) -> [[f64; 2]; 4] {
    [[r[0], r[1]], [r[2], r[1]], [r[0], r[3]], [r[2], r[3]]]
}

/// Rectangle `r` (page space) dragged from `from` to `pt`: moved, kept in `area` (the page, or
/// less), or by `corner` resized with the opposite corner staying and the shape kept.
pub(super) fn dragged(r: [f64; 4], corner: Option<usize>, from: [f64; 2], pt: [f64; 2], area: [f64; 4]) -> [f64; 4] {
    let (w, h) = (r[2] - r[0], r[3] - r[1]);
    match corner {
        None => {
            let x = (r[0] + pt[0] - from[0]).clamp(area[0], (area[2] - w).max(area[0]));
            let y = (r[1] + pt[1] - from[1]).clamp(area[1], (area[3] - h).max(area[1]));
            [x, y, x + w, y + h]
        }
        Some(c) => {
            let anchor = corners(&r)[3 - c];
            let (left, top) = (c % 2 == 0, c < 2);
            let room_w = if left { anchor[0] - area[0] } else { area[2] - anchor[0] };
            let room_h = if top { anchor[1] - area[1] } else { area[3] - anchor[1] };
            let aspect = w / h.max(1e-3);
            let nw = (pt[0] - anchor[0]).abs().max((pt[1] - anchor[1]).abs() * aspect).clamp(LEAST.min(w), room_w.min(room_h * aspect).max(LEAST.min(w)));
            let nh = nw / aspect;
            let x0 = if left { anchor[0] - nw } else { anchor[0] };
            let y0 = if top { anchor[1] - nh } else { anchor[1] };
            [x0, y0, x0 + nw, y0 + nh]
        }
    }
}

/// An image's handles: `corners`' four, then the middles of its top, right, bottom and left.
fn grip_points(r: &[f64; 4]) -> [[f64; 2]; 8] {
    let [a, b, c, d] = corners(r);
    let (x, y) = ((r[0] + r[2]) / 2.0, (r[1] + r[3]) / 2.0);
    [a, b, c, d, [x, r[1]], [r[2], y], [x, r[3]], [r[0], y]]
}

/// Which of an image's handles show at zoom `z`: none where they'd cover it (it can still be
/// moved), and a side's only where there's room beside the corners' and the image is `square` to
/// the page (scaled along one axis, a slanted one would shear).
pub(super) fn grips(r: &[f64; 4], z: f32, square: bool) -> Vec<usize> {
    let (w, h) = ((r[2] - r[0]) as f32 * z, (r[3] - r[1]) as f32 * z);
    if w.min(h) < 16.0 {
        return Vec::new();
    }
    (0..8).filter(|n| *n < 4 || square && if n % 2 == 0 { w >= 32.0 } else { h >= 32.0 }).collect()
}

/// The handle of image `r` that `pt` is on, if any (`grips`).
pub(super) fn grip_on(r: &[f64; 4], pt: [f64; 2], z: f32, square: bool) -> Option<usize> {
    let reach = ((HANDLE + 4.0) / z) as f64;
    let at = grip_points(r);
    grips(r, z, square).into_iter().find(|n| (at[*n][0] - pt[0]).abs() <= reach && (at[*n][1] - pt[1]).abs() <= reach)
}

/// The shortest side something is resized to, unless it's shorter already.
const LEAST: f64 = 12.0;

/// Rectangle `r` with handle `grip` (`grip_points`) dragged by `by`, kept in `area`: a corner keeps
/// its shape, or with `free` goes where the pointer does; a side goes alone.
pub(super) fn resized(r: [f64; 4], grip: usize, by: [f64; 2], area: [f64; 4], free: bool) -> [f64; 4] {
    let (w, h) = ((r[2] - r[0]).max(1e-3), (r[3] - r[1]).max(1e-3));
    let (left, right) = (matches!(grip, 0 | 2 | 7), matches!(grip, 1 | 3 | 5));
    let (top, bottom) = (matches!(grip, 0 | 1 | 4), matches!(grip, 2 | 3 | 6));
    let grow = |near: bool, far: bool, by: f64| if near { -by } else if far { by } else { 0.0 };
    let (dx, dy) = (grow(left, right, by[0]), grow(top, bottom, by[1]));
    let room_w = if left { r[2] - area[0] } else { area[2] - r[0] };
    let room_h = if top { r[3] - area[1] } else { area[3] - r[1] };
    let (nw, nh) = if grip < 4 && !free {
        // The pointer's place along the corner's own diagonal.
        let least = (LEAST / w.max(h)).min(1.0);
        let k = (1.0 + (dx * w + dy * h) / (w * w + h * h)).clamp(least, (room_w / w).min(room_h / h).max(least));
        (w * k, h * k)
    } else {
        let side = |len: f64, by: f64, room: f64| if by == 0.0 { len } else { (len + by).clamp(LEAST.min(len), room.max(LEAST.min(len))) };
        (side(w, dx, room_w), side(h, dy, room_h))
    };
    let x0 = if left { r[2] - nw } else { r[0] };
    let y0 = if top { r[3] - nh } else { r[1] };
    [x0, y0, x0 + nw, y0 + nh]
}

/// A picked object's frame and the handles `shown` (`grip_points`; a stamp's are its corners'),
/// for page-space `r` at zoom `z`, in `ink`.
pub(super) fn frame(mut e: El, r: [f64; 4], z: f32, ink: Color, shown: &[usize], theme: reader_core::PageTheme) -> El {
    let r = r.map(|v| v * z as f64);
    let [x0, y0, x1, y1] = r.map(|v| v as f32);
    e = e.child(el().key("sign-frame").absolute(x0 - 1.5, y0 - 1.5).size(x1 - x0 + 3.0, y1 - y0 + 3.0).radius(2.0).border(1.5, ink));
    let paper = crate::tiles::solid_color(Some(theme.paper()));
    let at = grip_points(&r);
    for n in shown {
        let h = HANDLE;
        e = e.child(el().key(format!("sign-handle-{n}")).absolute(at[*n][0] as f32 - h / 2.0, at[*n][1] as f32 - h / 2.0).size(h, h).radius(2.0).fill(paper).border(1.5, ink));
    }
    e
}
/// The pointer on the pages: placing a signature, or a stamp grabbed to move or
/// (by a corner of the picked one) resize. False leaves it to markup.
pub fn on_drag(s: &mut App, page: usize, pt: [f64; 2], d: &Drag) -> bool {
    match d.phase {
        Phase::Down => {
            if placing(s) {
                place(s, page, pt);
                return true;
            }
            if s.edit.mk.tool != Tool::Select {
                return false;
            }
            let reach = ((HANDLE + 4.0) / s.tab().map_or(1.0, |t| t.view.layout.zoom)) as f64;
            let list = stamps(s, page);
            let picked = s.edit.mk.picked.filter(|p| p.0 == page).and_then(|(_, r)| list.iter().find(|a| a.0 == r).copied());
            let corner = picked.and_then(|(r, rect)| corners(&rect).iter().position(|c| (c[0] - pt[0]).abs() <= reach && (c[1] - pt[1]).abs() <= reach).map(|i| (r, rect, Some(i))));
            let body = || list.iter().rev().find(|(_, r)| pt[0] >= r[0] && pt[0] <= r[2] && pt[1] >= r[1] && pt[1] <= r[3]).map(|&(a, r)| (a, r, None));
            let Some((annot, rect, corner)) = corner.or_else(body) else { return false };
            s.edit.pi.picked = None;
            s.edit.mk.picked = Some((page, annot));
            s.edit.sg.grab = Some(Grab { page, annot, from: pt, start: rect, rect, corner, going: false });
            true
        }
        Phase::Move => {
            let Some(size) = s.edit.sg.grab.and_then(|g| s.tab().and_then(|t| t.view.layout.sizes.get(g.page).copied())) else { return false };
            let z = s.tab().map_or(1.0, |t| t.view.layout.zoom);
            let Some(g) = s.edit.sg.grab.as_mut() else { return false };
            g.going |= beyond(g.from, pt, z);
            if g.going {
                g.rect = dragged(g.start, g.corner, g.from, pt, [0.0, 0.0, size.w as f64, size.h as f64]);
            }
            true
        }
        Phase::Up => {
            let z = s.tab().map_or(1.0, |t| t.view.layout.zoom);
            let Some(g) = s.edit.sg.grab.take() else { return false };
            if g.going && moved(g.rect, g.start, z) {
                super::apply(s, Op::SetAnnotRect { page: g.page, annot: g.annot, rect: g.rect, date: annots::stamp().1 });
            }
            true
        }
    }
}

/// The picked stamp on page `i` (as dragged, while it is): its frame and corner handles.
pub fn overlay(s: &App, i: usize, z: f32, e: El) -> El {
    let rect = match s.edit.sg.grab {
        Some(g) if g.page == i => Some(g.rect),
        Some(_) => None,
        None => s.edit.mk.picked.filter(|p| p.0 == i).and_then(|(_, r)| stamps(s, i).into_iter().find(|a| a.0 == r)).map(|a| a.1),
    };
    match rect {
        Some(r) => frame(e, r, z, super::elements::accent(s), &[0, 1, 2, 3], s.tab().map(|t| t.view.page_theme).unwrap_or_default()),
        None => e,
    }
}

/// A stamp is held, being moved or resized.
pub fn grabbing(s: &App) -> bool {
    s.edit.sg.grab.is_some()
}

/// Whether markup's own frame for the picked annotation gives way to the one above.
pub fn frames(subtype: &str) -> bool {
    subtype == "Stamp"
}

/// The signatures' menu is open (its Esc is the menu's).
pub fn menu_open(s: &App) -> bool {
    s.edit.sg.menu_open
}

/// A signature waits to be placed (Esc lets go of it: `reset`).
pub fn placing(s: &App) -> bool {
    #[cfg(feature = "fs")]
    if s.edit.sg.cert.placing { return true; }
    s.edit.sg.placing.is_some()
}

pub(super) fn saving(_s: &App) -> bool {
    #[cfg(feature = "fs")]
    return _s.edit.sg.cert.saving();
    #[cfg(not(feature = "fs"))]
    false
}

pub fn place_middle(s: &mut App) {
    if !placing(s) {
        return super::stamping::place_middle(s);
    }
    let Some(tab) = s.tab() else { return };
    let v = &tab.view;
    if tab.doc.is_none() || v.layout.is_empty() {
        return;
    }
    let (page, p) = v.layout.to_page(reader_core::Point::new(v.scroll[0] + s.viewport[0] / 2.0, v.scroll[1] + s.viewport[1] / 2.0));
    place(s, page, [p.x as f64, p.y as f64]);
}

/// Another tool armed: nothing waits to be placed.
pub fn reset(s: &mut App) {
    let was_placing = placing(s);
    #[cfg(feature = "fs")]
    if s.edit.sg.cert.placing { certificate::close(s); }
    let sg = &mut s.edit.sg;
    (sg.placing, sg.menu_open, sg.grab) = (None, false, None);
    sg.plugin_placement = None;
    if was_placing {
        s.edit.placement.invalidate();
    }
}

// ---- Sign's ▾, its menu and the dialog ----

/// Sign (the toolbar, Edit ▸ Sign…): the last-used signature (or the newest kept), to put down
/// with a click (again: put away), or New Signature with none kept yet. Sign's ▾ lists them all.
pub fn start(s: &mut App) {
    if placing(s) {
        reset(s);
        return;
    }
    super::markup::set_tool(s, Tool::Select);
    if super::editor(s).is_none() {
        return;
    }
    library(s);
    let lib = s.edit.sg.library.as_deref().unwrap_or(&[]);
    let last = s.edit.sg.last_used.as_ref().and_then(Option::as_deref);
    match default_index(lib, last) {
        None => open_create(s),
        Some(i) => start_placing(s, i),
    }
}

fn open_menu(s: &mut App) {
    if s.edit.sg.menu_open {
        s.edit.sg.menu_open = false;
    } else {
        reset(s);
        library(s);
        s.edit.sg.menu_open = true;
    }
}

fn popover(s: &App, k: &Kit) -> Popover {
    let sg = &s.edit.sg;
    let trigger = crate::tools::arrow_button(k, "sign-arrow", t::sign_help(), sg.menu_open, open_menu);
    Popover::new("sign-menu").label(t::sign_signatures()).trigger(trigger).open(sg.menu_open).placement(Placement::BottomStart).on_close(|s: &mut App| s.edit.sg.menu_open = false)
}

/// Sign's ▾ in the toolbar: the signatures kept, to place one, delete one, or make a new one.
pub fn arrow(s: &App, k: &Kit) -> El {
    popover(s, k).build(k, &mut Vec::new())
}

/// What a click on the page does now, while a signature waits to be placed (the pill over the
/// pages).
pub fn hint(s: &App) -> Option<String> {
    placing(s).then(|| t::sign_click_where().to_string())
}

fn paper_box(key: &str, k: &Kit) -> El {
    let paper = crate::chrome::kit(false);
    el().key(key.to_string()).radius(k.radius.md).fill(paper.c.bg_base).border(1.0, k.c.border_base)
}

fn menu(s: &App, k: &Kit, layer: &mut Vec<El>) {
    let lib = s.edit.sg.library.as_deref().unwrap_or(&[]);
    let active = default_index(lib, s.edit.sg.last_used.as_ref().and_then(Option::as_deref));
    let mut list = col().gap(4.0).w(260.0);
    for (i, sv) in lib.iter().enumerate() {
        let on = active == Some(i);
        let mark = if on {
            row().w(16.0).center().child(rune::icon(&ic::CHECK, 12.0).color(k.c.icon_accent).a11y_hidden())
        } else {
            el().w(16.0)
        };
        let mut pick = paper_box(&format!("sign-{i}"), k).role("button").label(t::sign_signature_n(i + 1)).help(t::sign_place()).checked(on).focusable(true).press_on_return().grow(1.0).h(48.0).center().cursor(Cursor::Pointer).on_press(move |s: &mut App| start_placing(s, i));
        if let Some(t) = &sv.thumb {
            let [w, h] = fit(t, [184.0, 40.0]);
            pick = pick.child(el().size(w, h).pixels(&t.0));
        }
        let delete = IconButton::new(&ic::TRASH).variant(IconButtonVariant::GhostMuted).help(t::sign_delete()).on_press(move |s: &mut App| remove(s, i)).build(k).key(format!("sign-delete-{i}"));
        list = list.child(row().w_full().gap(4.0).center_y().child(mark).child(pick).child(delete));
    }
    list = list.child(el().h(2.0)).child(Button::new(t::sign_create()).variant(ButtonVariant::Ghost).on_press(open_create).build(k).key("sign-new"));
    #[cfg(feature = "fs")]
    {
        list = list.child(Button::new(t::cert_command()).variant(ButtonVariant::Ghost).on_press(certificate::open).build(k).key("sign-certificate"));
    }
    #[cfg(not(feature = "fs"))]
    {
        list = list.child(Button::new(t::cert_command()).variant(ButtonVariant::Ghost).on_press(crate::signatures::sign).build(k).key("sign-certificate"));
        list = list.child(Button::new(t::web_sign_verify()).variant(ButtonVariant::Ghost).on_press(crate::signatures::open).build(k).key("sign-verify"));
    }
    let _ = popover(s, k).padding(8.0).child(list).build(k, layer);
}

fn pad(s: &App, c: &Create, k: &Kit) -> El {
    let paper = crate::chrome::kit(false);
    let mut p = paper_box("sign-pad", k).size(PAD[0], PAD[1]);
    if active_style(s, c).is_some_and(|(_,e)|e.package.manifest.shader.is_some()) {
        p = p.child(graph::layer(c)).label(t::sign_pad());
        return if c.mode == 0 {
            p.cursor(Cursor::Crosshair).on_drag(|s:&mut App,d:&mut Drag,_tx:&mut Tx| {
                draw(s,d);
                graph::refresh(s,false);
                if let Some(id)=s.edit.sg.create.as_ref().filter(|c|graph::worker_strokes(c)).and_then(|c|c.style.clone()) {
                    draw_plugin(s,&id,d);
                }
            })
        } else { p };
    }
    if c.mode == 0 {
        if let Some((_, entry)) = active_style(s, c) {
            p = if let Some(px) = &entry.pixels {
                p.child(el().key("sign-plugin-preview").absolute(0.0, 0.0).size(PAD[0], PAD[1]).pixels(px))
            } else if !entry.strokes.is_empty() {
                // While the plugin's frame is still rendering, the normalized strokes in hand show
                // at the pad's 448 x 160 measure instead of leaving the pad blank.
                let color = ink_color(0);
                let mut shape = Drawn::new();
                for st in &entry.strokes {
                    let pts: Vec<[f32; 2]> = st.iter().map(|q| [q[0] * PAD[0], q[1] * PAD[1]]).collect();
                    shape = match pts.as_slice() {
                        [] => shape,
                        [only] => shape.line(*only, *only, STROKE, LineCap::Round, color),
                        _ => shape.stroke(pts, STROKE, color),
                    };
                }
                p.child(canvas(shape).absolute(0.0, 0.0).size(PAD[0], PAD[1]))
            } else {
                p.child(el().absolute(0.0, 0.0).size(PAD[0], PAD[1]).center().child(text(t::sign_here()).font(k.ty.small).color(paper.c.text_faint)))
            };
            let id = entry.package.manifest.id.clone();
            return p.label(t::sign_pad()).cursor(Cursor::Crosshair).on_drag(move |s: &mut App, d: &mut Drag, _tx: &mut Tx| draw_plugin(s, &id, d));
        }
        p = p.child(el().absolute(24.0, BASELINE).size(PAD[0] - 48.0, 1.0).fill(paper.c.border_base));
        let color = ink_color(c.ink);
        let mut shape = Drawn::new();
        for st in &c.strokes {
            shape = if st.len() == 1 { shape.line(st[0], st[0], STROKE, LineCap::Round, color) } else { shape.stroke(st.clone(), STROKE, color) };
        }
        p = p.child(canvas(shape).absolute(0.0, 0.0).size(PAD[0], PAD[1]));
        if c.strokes.is_empty() {
            p = p.child(text(t::sign_here()).font(k.ty.small).color(paper.c.text_faint).absolute(24.0, BASELINE + 6.0));
        }
        return p.label(t::sign_pad()).cursor(Cursor::Crosshair).on_drag(|s: &mut App, d: &mut Drag, _tx: &mut Tx| draw(s, d));
    }
    match &c.preview {
        Some(t) => {
            let [w, h] = fit(t, [PAD[0] - 32.0, PAD[1] - 24.0]);
            p.center().child(el().key("sign-preview").size(w, h).pixels(&t.0).label(t::stamp_preview()))
        }
        None => {
            let empty = if c.mode == 1 { t::sign_typed_empty() } else { t::sign_image_empty() };
            p.center().child(text(empty).font(k.ty.small).color(paper.c.text_faint))
        }
    }
}

fn inks(c: &Create, k: &Kit) -> El {
    row().gap(6.0).role("radiogroup").label(t::sign_ink()).children((0..INKS.len()).map(|i| {
        let on = i == c.ink;
        let ring = if on { k.c.border_focus } else { Color { a: 0.0, ..k.c.border_focus } };
        el().key(format!("sign-ink-{i}"))
            .role("radio")
            .label(INKS[i].0.text())
            .help(INKS[i].0.text())
            .checked(on)
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .padding(2.0)
            .radius(12.0)
            .border(2.0, ring)
            .child(super::markup::swatch(ink_color(i), 16.0, k).border(1.0, if i==0 {k.c.text_faint} else {k.c.border_base}))
            .on_press(move |s: &mut App| {
                if let Some(c) = s.edit.sg.create.as_mut() {
                    c.ink = i;
                }
                refresh(s);
            })
    }))
}

fn material_key(m: Option<Material>) -> &'static str {
    match m {
        None => "plain",
        Some(Material::Blood) => "blood",
        Some(Material::Watercolor) => "watercolor",
        Some(Material::Fountain) => "fountain",
        Some(Material::Ballpoint) => "ballpoint",
    }
}

fn material_label(m: Option<Material>) -> &'static str {
    match m {
        None => t::sign_plain(),
        Some(Material::Blood) => t::sign_blood(),
        Some(Material::Watercolor) => t::sign_watercolor(),
        Some(Material::Fountain) => t::sign_fountain(),
        Some(Material::Ballpoint) => t::sign_ballpoint(),
    }
}

fn style_key(style: Style) -> &'static str {
    match style {
        Style::Slash => "slash",
        Style::Cursive => "cursive",
        Style::Print => "print",
        Style::Loose => "loose",
        Style::Vintage => "vintage",
    }
}

fn style_label(style: Style) -> &'static str {
    match style {
        Style::Slash => t::sign_slash(),
        Style::Cursive => t::sign_cursive(),
        Style::Print => t::sign_print(),
        Style::Loose => t::sign_loose(),
        Style::Vintage => t::sign_vintage(),
    }
}

fn labelled_select(label: &str, select: El, k: &Kit) -> El {
    row().shrink().min_w(0.0).gap(4.0).center_y().child(text(label).font(k.ty.small).color(k.c.text_muted).shrink().a11y_hidden()).child(select.shrink().min_w(0.0))
}

fn selectors(c: &Create, k: &Kit, layer: &mut Vec<El>) -> El {
    let material_options: Vec<SelectOption> = Material::ALL.into_iter().map(Some).map(|m| SelectOption::new(material_key(m), material_label(m))).collect();
    let material = Select::options("sign-material", material_options)
        .current(Some(material_key(c.material)))
        .label(t::sign_material())
        .help(t::sign_material())
        .open(c.material_open)
        .on_toggle(|s: &mut App| {
            if let Some(c) = s.edit.sg.create.as_mut() {
                c.material_open = !c.material_open;
            }
        })
        .on_close(|s: &mut App| {
            if let Some(c) = s.edit.sg.create.as_mut() {
                c.material_open = false;
            }
        })
        .on_choose(|s: &mut App, v: &str, _tx: &mut Tx| {
            let next = match v {
                "blood" => Some(Material::Blood),
                "watercolor" => Some(Material::Watercolor),
                "fountain" => Some(Material::Fountain),
                "ballpoint" => Some(Material::Ballpoint),
                _ => None,
            };
            if let Some(c) = s.edit.sg.create.as_mut() {
                let first_blood = next == Some(Material::Blood) && c.material != Some(Material::Blood);
                c.material = next;
                if first_blood {
                    c.ink = CRIMSON;
                }
                c.material_open = false;
            }
            graph::refresh(s, true);
        })
        .build(k, layer);
    let mut r = row().w_full().gap(12.0).center_y().child(labelled_select(t::sign_material(), material, k));
    if c.mode == 1 && c.material.is_some() {
        let style_options: Vec<SelectOption> = Style::ALL.into_iter().map(|st| SelectOption::new(style_key(st), style_label(st))).collect();
        let style = Select::options("sign-hand", style_options)
            .current(Some(style_key(c.hand)))
            .label(t::sign_handwriting())
            .help(t::sign_handwriting())
            .open(c.style_open)
            .on_toggle(|s: &mut App| {
                if let Some(c) = s.edit.sg.create.as_mut() {
                    c.style_open = !c.style_open;
                }
            })
            .on_close(|s: &mut App| {
                if let Some(c) = s.edit.sg.create.as_mut() {
                    c.style_open = false;
                }
            })
            .on_choose(|s: &mut App, v: &str, _tx: &mut Tx| {
                if let Some(c) = s.edit.sg.create.as_mut() {
                    c.hand = Style::ALL.into_iter().find(|st| style_key(*st) == v).unwrap_or_default();
                    c.style_open = false;
                }
                graph::refresh(s, true);
            })
            .build(k, layer);
        r = r.child(labelled_select(t::sign_handwriting(), style, k));
    }
    r
}

fn paste_button(c: &Create, k: &Kit) -> El {
    let spinning = matches!(c.paste, Some(Paste::Spinning));

    crate::chrome::busy_button(t::paste(), spinning, ButtonVariant::Ghost, k)
        // Override Loading so Paste keeps focus and a second paste can replace the first.
        .variant(ButtonVariant::Ghost)
        .shortcut(crate::keymap::label("paste-signature-image"))
        .on_press(start_paste)
        .build(k)
        .key("sign-paste")
}

fn create_dialog(s: &App, k: &Kit, layer: &mut Vec<El>) {
    let Some(c) = &s.edit.sg.create else { return };
    let modes = SegmentedControl::new(&[t::sign_draw(), t::sign_type(), t::sign_image()], Some(c.mode)).width(Some(PAD[0])).label(t::sign_from()).on_pick(|s: &mut App, i, tx: &mut Tx| {
        if let Some(c) = s.edit.sg.create.as_mut()
            && c.mode != i
        {
            (c.mode, c.error) = (i, None);
            c.paste = None;
            // Ignore an outstanding read even if the user switches straight back to Image.
            next_image_request(s);
            refresh(s);
        }
        if i == 1 {
            tx.focus_when_shown("sign-text", false);
        }
    });

    let mut body = col().w_full().px(16.0).gap(12.0).child(modes.build(k).key("sign-mode"));
    if c.mode < 2 {
        let styles = style_entries(s,c.mode);
        if !styles.is_empty() {
            let active = active_style(s, c).and_then(|(i, _)| styles.iter().position(|(j, _, _)| *j == i)).map_or(0, |n| n + 1);
            let mut labels = vec![t::plugins_standard().to_string()];
            labels.extend(styles.iter().map(|(_, _, name)| name.clone()));
            let ids: Vec<String> = styles.iter().map(|(_, id, _)| id.clone()).collect();
            let picker = SegmentedControl::new(&labels, Some(active)).width(Some(PAD[0])).label(t::plugins_style()).on_pick(move |s: &mut App, option: usize, _tx: &mut Tx| {
                if option == 0 {
                    select_style(s, None);
                    refresh(s);
                } else if let Some(id) = ids.get(option - 1) {
                    select_style(s, Some(id.clone()));
                }
            });
            body = body.child(col().w_full().gap(4.0).child(text(t::plugins_style()).font(k.ty.small).color(k.c.text_muted)).child(picker.build(k).key("sign-style")));
        }
    }
    if c.mode == 1 {
        let input = TextInput::new(&s.edit.sg.text).label(t::sign_name()).placeholder(t::sign_your_name()).width(None).on_edit(|s: &mut App| &mut s.edit.sg.text).on_change(|s: &mut App, _tx: &mut Tx| refresh(s)).on_submit(|s: &mut App, _tx: &mut Tx| save(s));
        body = body.child(input.build(k).key("sign-text"));
    }
    if c.mode < 2 && c.material.is_some() && active_style(s,c).is_some_and(|(_,entry)|graph::handwriting(entry)) {
        body=body.child(selectors(c,k,layer));
    }
    body = body.child(pad(s, c, k));
    let plugin = active_style(s,c);
    if let Some((idx, entry)) = plugin
        && entry.frame.as_ref().is_some_and(|f| !f.controls.is_empty())
    {
        body = body.child(crate::plugins::controls(s, idx, k));
    }
    if c.mode == 2 {
        let tools = row()
            .w_full()
            .center_y()
            .justify_between()
            .gap(8.0)
            .child(text(t::sign_image_note()).font(k.ty.small).color(k.c.text_muted).wrap().grow(1.0).min_w(0.0))
            .child(Button::new(t::sign_choose_image()).variant(ButtonVariant::Outline).on_press(choose_image).build(k).key("sign-image"))
            .child(paste_button(c, k));
        body = body.child(tools);
    } else if plugin.is_some_and(|(_,e)| e.package.manifest.shader.is_some()) {
        let mut tools=row().w_full().center_y().justify_between().child(inks(c,k));
        tools=tools.child(Button::new(t::plugins_replay()).variant(ButtonVariant::Ghost).on_press(|s:&mut App|graph::refresh(s,true)).build(k).key("sign-replay"));
        if c.mode==0 && !c.strokes.is_empty() {
            tools=tools.child(Button::new(t::clear()).variant(ButtonVariant::Ghost).on_press(|s:&mut App|{
                if let Some(c)=s.edit.sg.create.as_mut(){
                    c.strokes.clear();
                    if let Some(id)=c.style.clone(){clear_plugin(s,&id);}
                }
                graph::refresh(s,false);
            }).build(k).key("sign-clear"));
        }
        body=body.child(tools);
    } else if let Some((_, entry)) = plugin {
        if !entry.strokes.is_empty() || entry.pixels.is_some() {
            let id = entry.package.manifest.id.clone();
            let clear = Button::new(t::clear()).variant(ButtonVariant::Ghost).on_press(move |s: &mut App| {
                if let Some(i) = style_index(s, &id) {
                    crate::plugins::clear(s, i);
                }
                if let Some(c) = s.edit.sg.create.as_mut() {
                    c.error = None;
                }
            }).build(k).key("sign-clear");
            body = body.child(row().w_full().center_y().justify_end().child(clear));
        }
    } else {
        let mut tools = row().w_full().center_y().justify_between().child(inks(c, k));
        if !c.strokes.is_empty() {
            tools = tools.child(Button::new(t::clear()).variant(ButtonVariant::Ghost).on_press(|s: &mut App| {
                if let Some(c) = s.edit.sg.create.as_mut() {
                    c.strokes.clear();
                }
            }).build(k).key("sign-clear"));
        }
        body = body.child(tools);
    }
    if let Some(e) = &c.error {
        body = body.child(crate::chrome::inline_error("sign-error", e.clone(), k).w_full());
    }
    let foot = row()
        .w_full()
        .padding(16.0)
        .gap(8.0)
        .center_y()
        .child(text(t::sign_kept_here()).font(k.ty.small).color(k.c.text_muted).wrap().grow(1.0).min_w(0.0))
        .child(Button::new(t::cancel()).variant(ButtonVariant::Ghost).on_press(|s: &mut App| close_create(s)).build(k).key("sign-cancel"))
        .child(Button::new(t::sign_save()).variant(ButtonVariant::Submit).on_press(save).build(k).key("sign-save"));
    Dialog::new("signature", t::sign_new_title()).close_button(false)
        .description(t::sign_new_about())
        .width(PAD[0] + 32.0)
        .fit()
        // At 480 × 360 the note beside the image buttons can wrap past the window's bottom.
        .body_scrollable(c.mode == 2)
        .open(true)
        .on_close(|s: &mut App| close_create(s))
        .child(body)
        .child(foot)
        .build(k, layer);
    // Rune routes app-level paste (macOS Edit ▸ Paste, DOM paste) to the active modal root
    // (`signature-dialog`), which `Dialog::build` wraps as the container's first child.
    if c.mode == 2
        && let Some(container) = layer.last_mut()
        && let Some(panel) = container.children.first_mut()
    {
        let p = std::mem::replace(panel, el());
        *panel = p.on_paste_content(on_paste);
    }
}

pub(super) fn dialog_open(s: &App) -> bool {
    #[cfg(feature = "fs")]
    if s.edit.sg.cert.visible(s) { return true; }
    s.edit.sg.create.is_some()
}

#[cfg(feature = "fs")]
pub(crate) fn cert_busy(s: &App, tab_id: u64) -> bool {
    s.edit.sg.cert.is_for(tab_id)
}

#[cfg(feature = "fs")]
pub(super) fn clear_grab(s: &mut App) {
    s.edit.sg.grab = None;
}

#[derive(PartialEq)]
pub(super) enum Poll {
    Idle,
    #[cfg(feature = "fs")]
    Changed,
    SaveFailed,
}

pub(super) fn poll(_s: &mut App) -> Poll {
    #[cfg(feature = "fs")]
    return certificate::poll(_s);
    #[cfg(not(feature = "fs"))]
    Poll::Idle
}

/// The signatures' menu and the New Signature dialog, in the window's layer.
pub fn layers(s: &App, k: &Kit, layer: &mut Vec<El>) {
    if s.edit.sg.menu_open {
        menu(s, k, layer);
    }
    create_dialog(s, k, layer);
    #[cfg(feature = "fs")]
    certificate::dialog(s, k, layer);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn darkest_and_bluest(rgba: &[u8]) -> ([u8; 3], [u8; 3]) {
        let mut darkest = [255u8; 3];
        let mut bluest = [0u8; 3];
        let mut best_luma = u32::MAX;
        let mut best_blue = i32::MIN;
        for px in rgba.as_chunks::<4>().0 {
            if px[0] > 235 && px[1] > 235 && px[2] > 235 {
                continue;
            }
            let luma = u32::from(px[0]) + u32::from(px[1]) + u32::from(px[2]);
            if luma < best_luma {
                best_luma = luma;
                darkest = [px[0], px[1], px[2]];
            }
            let delta = i32::from(px[2]) - i32::from(px[0]);
            if delta > best_blue {
                best_blue = delta;
                bluest = [px[0], px[1], px[2]];
            }
        }
        (darkest, bluest)
    }

    #[test]
    fn signature_draw_and_type_preserve_selected_srgb_ink_color() {
        let black = ink_rgb(0);
        let blue = ink_rgb(1);
        // Black is #1e2121; blue is #0069db (unmistakably blue, never near-black or linear-darkened).
        assert!((black[0] - 0x1e as f32 / 255.0).abs() < 0.02, "black={black:?}");
        assert!((black[2] - 0x21 as f32 / 255.0).abs() < 0.02, "black={black:?}");
        assert!(blue[0] < 0.05 && (blue[1] - 0x69 as f32 / 255.0).abs() < 0.02 && (blue[2] - 0xdb as f32 / 255.0).abs() < 0.02, "blue={blue:?}");

        let strokes = vec![vec![[20.0, 40.0], [120.0, 20.0], [220.0, 60.0]]];
        let typed = TextEdit::new("Ada");

        // Drawn blue signature: sRGB colour propagates into PDF appearance and rendered pixels.
        let draw_blue = Create { mode: 0, strokes: strokes.clone(), ink: 1, ..Default::default() };
        let sig_draw_blue = current(&draw_blue, &typed).expect("drawn blue signature");
        assert_eq!(sig_draw_blue.color, blue);
        let (_, _, rgba) = engine::render(&sig_draw_blue, 72).expect("render drawn blue");
        let (_, bluest) = darkest_and_bluest(&rgba);
        assert!(bluest[2] >= 180 && bluest[0] <= 40 && i32::from(bluest[2]) - i32::from(bluest[0]) >= 150, "expected blue rendered pixels, got {bluest:?}");

        // Drawn black signature stays neutral dark.
        let draw_black = Create { mode: 0, strokes, ink: 0, ..Default::default() };
        let sig_draw_black = current(&draw_black, &typed).expect("drawn black signature");
        assert_eq!(sig_draw_black.color, black);
        let (_, _, rgba_k) = engine::render(&sig_draw_black, 72).expect("render drawn black");
        let (darkest, _) = darkest_and_bluest(&rgba_k);
        assert!(darkest[0] <= 60 && (i32::from(darkest[2]) - i32::from(darkest[0])).abs() <= 15, "expected neutral black rendered pixels, got {darkest:?}");

        // Typed blue signature also renders blue when font is available.
        let type_blue = Create { mode: 1, ink: 1, ..Default::default() };
        if let Some(sig_type_blue) = current(&type_blue, &typed) {
            assert_eq!(sig_type_blue.color, blue);
            let (_, _, rgba_t) = engine::render(&sig_type_blue, 72).expect("render typed blue");
            let (_, bluest_t) = darkest_and_bluest(&rgba_t);
            assert!(bluest_t[2] >= 180 && bluest_t[0] <= 40, "expected blue typed pixels, got {bluest_t:?}");
        }
    }

    struct TempRoot(std::path::PathBuf);

    impl TempRoot {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("reader-sign-{}-{tag}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create temp root");
            Self(dir)
        }

        fn dirs(&self) -> rune::dirs::AppDirs {
            rune::dirs::AppDirs::rooted(self.0.clone(), crate::brand::BUNDLE_ID)
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn sample_sig(y: f32) -> Signature {
        engine::drawn(&[vec![[10.0, y], [120.0, y + 20.0]]], STROKE, ink_rgb(0)).expect("sample signature")
    }

    fn app_at(root: &TempRoot) -> App {
        let mut s = crate::app::init_headless();
        let mut tab = crate::tab::Tab::new(1, "sign.pdf".into());
        tab.doc = Some(reader_core::Document::from_bytes(reader_ops::edit::blank_pdf(300.0, 400.0), None).unwrap());
        s.tabs = vec![tab];
        s.active = 0;
        s.viewport = [600.0, 800.0];
        s.canvas = [1600.0, 800.0];
        s.scale = 1.0;
        s.dirs = Some(root.dirs());
        crate::edit::editor(&mut s).unwrap();
        crate::edit::show(&mut s, 0);
        s
    }

    fn toolbar_view(s: &App, _: &mut rune::Cx<App>) -> El {
        let k = crate::chrome::kit(false);
        let mut layer = Vec::new();
        super::super::markup::layers(s, k, &mut layer);
        rune_kit::root(col().w_full().h_full().child(crate::chrome::toolbar(s, k).w(s.canvas[0])), layer)
    }

    fn a11y_node<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
        if v.get("key").and_then(|k| k.as_str()) == Some(key) {
            return Some(v);
        }
        v.get("children")?.as_array()?.iter().find_map(|c| a11y_node(c, key))
    }

    fn a11y_checked(rt: &rune::Runtime<App>, key: &str) -> Option<bool> {
        let tree = rt.accessibility_json();
        let node = a11y_node(&tree, key)?;
        let states = node.get("states")?.as_array()?;
        Some(states.iter().any(|s| s.as_str() == Some("checked")))
    }

    #[test]
    fn remembers_last_used_signature_across_pick_create_delete_and_reload() {
        crate::config::with_test("", || {
            let root = TempRoot::new("last-used");
            let dirs = root.dirs();
            let id0 = "0000000000000001";
            let id1 = "0000000000000002";
            crate::store::signature_save(Some(&dirs), id0, &sample_sig(20.0)).unwrap();
            crate::store::signature_save(Some(&dirs), id1, &sample_sig(60.0)).unwrap();

            // With no prior choice, Sign arms the newest signature (#1).
            let mut rt = rune::Runtime::new(app_at(&root), toolbar_view, (1600.0, 800.0), rune::Env::new(false, 1.0));
            rt.frame(0.0);
            rt.update(|s, _| start(s));
            assert_eq!(rt.state.edit.sg.placing, Some(1));
            rt.update(|s, _| reset(s));
            assert_eq!(rt.state.edit.sg.placing, None);

            // Open the dropdown, pick #0, cancel, then click Sign again: arms #0 (not #1).
            let (ax, ay) = rt.find("sign-arrow").expect("sign-arrow");
            rt.pointer_down(ax, ay);
            rt.pointer_up(ax, ay);
            rt.frame(1.0 / 60.0);
            assert!(rt.state.edit.sg.menu_open);
            assert_eq!(a11y_checked(&rt, "sign-0"), Some(false));
            assert_eq!(a11y_checked(&rt, "sign-1"), Some(true));

            let (sx, sy) = rt.find("sign-0").expect("sign-0");
            rt.pointer_down(sx, sy);
            rt.pointer_up(sx, sy);
            rt.frame(1.0 / 60.0);
            assert_eq!(rt.state.edit.sg.placing, Some(0));
            assert!(!rt.state.edit.sg.menu_open);

            rt.update(|s, _| reset(s));
            rt.update(|s, _| start(s));
            assert_eq!(rt.state.edit.sg.placing, Some(0));

            // Reopening the dropdown marks #0 as the active default.
            rt.update(|s, _| open_menu(s));
            rt.frame(1.0 / 60.0);
            assert_eq!(a11y_checked(&rt, "sign-0"), Some(true));
            assert_eq!(a11y_checked(&rt, "sign-1"), Some(false));
            drop(rt);

            // Persists across a fresh App / state.json round-trip.
            assert_eq!(crate::store::state_at(Some(&dirs)).get::<String>(LAST_USED).as_deref(), Some(id0));
            let mut s = app_at(&root);
            start(&mut s);
            assert_eq!(s.edit.sg.placing, Some(0));
            reset(&mut s);

            // Creating a new signature (#2) arms #2 and remembers it.
            keep(&mut s, sample_sig(100.0), None);
            assert_eq!(s.edit.sg.placing, Some(2));
            let id2 = s.edit.sg.library.as_ref().unwrap()[2].id.clone();
            assert_eq!(crate::store::state_at(Some(&dirs)).get::<String>(LAST_USED).as_deref(), Some(id2.as_str()));
            reset(&mut s);
            start(&mut s);
            assert_eq!(s.edit.sg.placing, Some(2));
            reset(&mut s);

            // Deleting an earlier non-active signature (#0) keeps #1 selected by id (now index 0).
            start_placing(&mut s, 1);
            reset(&mut s);
            remove(&mut s, 0);
            assert_eq!(s.edit.sg.library.as_ref().unwrap().len(), 2);
            assert_eq!(crate::store::state_at(Some(&dirs)).get::<String>(LAST_USED).as_deref(), Some(id1));
            start(&mut s);
            assert_eq!(s.edit.sg.placing, Some(0));
            assert_eq!(s.edit.sg.library.as_ref().unwrap()[0].id, id1);
            reset(&mut s);

            // Deleting the active signature (#0) clears the saved id and falls back to newest.
            remove(&mut s, 0);
            assert_eq!(crate::store::state_at(Some(&dirs)).get::<String>(LAST_USED), None);
            start(&mut s);
            assert_eq!(s.edit.sg.placing, Some(0));
            assert_eq!(s.edit.sg.library.as_ref().unwrap()[0].id, id2);
            reset(&mut s);

            // Deleting the last remaining signature closes the menu and opens Create on Sign.
            s.edit.sg.menu_open = true;
            remove(&mut s, 0);
            assert!(!s.edit.sg.menu_open);
            assert_eq!(crate::store::state_at(Some(&dirs)).get::<String>(LAST_USED), None);
            start(&mut s);
            assert_eq!(s.edit.sg.placing, None);
            assert!(s.edit.sg.create.is_some());
        });
    }

    #[test]
    fn stale_or_deleted_active_signature_falls_back_to_newest() {
        crate::config::with_test("", || {
            let root = TempRoot::new("fallback");
            let dirs = root.dirs();
            crate::store::signature_save(Some(&dirs), "0000000000000001", &sample_sig(20.0)).unwrap();
            crate::store::signature_save(Some(&dirs), "0000000000000002", &sample_sig(50.0)).unwrap();
            crate::store::signature_save(Some(&dirs), "0000000000000003", &sample_sig(80.0)).unwrap();
            crate::store::state_at(Some(&dirs)).set(LAST_USED, "missing-id").unwrap();

            // Stale persisted id falls back to newest (#2) without panicking.
            let mut s = app_at(&root);
            start(&mut s);
            assert_eq!(s.edit.sg.placing, Some(2));
            reset(&mut s);

            // Pick #0 of 3, delete #0 -> falls back to newest remaining (#1, id ...0003), not #0.
            start_placing(&mut s, 0);
            remove(&mut s, 0);
            assert_eq!(s.edit.sg.placing, None);
            assert_eq!(crate::store::state_at(Some(&dirs)).get::<String>(LAST_USED), None);

            let mut reloaded = app_at(&root);
            start(&mut reloaded);
            assert_eq!(reloaded.edit.sg.placing, Some(1));
            assert_eq!(reloaded.edit.sg.library.as_ref().unwrap()[1].id, "0000000000000003");
        });
    }

    fn stroke_png(w: u32, h: u32, stroke_y: Option<u32>) -> Vec<u8> {
        let mut rgba = vec![255u8; (w * h * 4) as usize];
        if let Some(sy) = stroke_y {
            for y in sy.saturating_sub(2)..=(sy + 2).min(h - 1) {
                for x in 8..w.saturating_sub(8) {
                    let i = ((y * w + x) * 4) as usize;
                    rgba[i..i + 4].copy_from_slice(&[20, 24, 30, 255]);
                }
            }
        }
        let mut out = Vec::new();
        let mut enc = ::png::Encoder::new(&mut out, w, h);
        enc.set_color(::png::ColorType::Rgba);
        enc.set_depth(::png::BitDepth::Eight);
        enc.write_header().unwrap().write_image_data(&rgba).unwrap();
        out
    }

    fn primary_mod() -> rune::Mods {
        if cfg!(target_os = "macos") {
            rune::Mods { cmd: true, ..rune::Mods::default() }
        } else {
            rune::Mods { ctrl: true, ..rune::Mods::default() }
        }
    }

    fn sig_png(sig: &Signature) -> &[u8] {
        match &sig.ink {
            engine::Ink::Image { png } => png.as_slice(),
            _ => panic!("expected image signature"),
        }
    }

    fn press_mod_v(rt: &mut rune::Runtime<App>) {
        rt.key(rune::KeyEvent { key: rune::Key::Text("v".into()), mods: primary_mod() });
        rt.frame(1.0 / 60.0);
    }

    fn open_image_dialog(rt: &mut rune::Runtime<App>) {
        rt.update(|s, _| {
            open_create(s);
            s.edit.sg.create.as_mut().unwrap().mode = 2;
        });
        rt.frame(1.0 / 60.0);
        rt.update(|_, tx| tx.focus("sign-paste", false));
        rt.frame(1.0 / 60.0);
    }

    #[test]
    fn signature_image_paste_handles_valid_invalid_files_and_stale_replies() {
        crate::init_headless_process();
        let mut rt = crate::build_headless_app((1180.0, 860.0)).headless_runtime((1180.0, 860.0), rune::Env::new(true, 1.0));
        open_image_dialog(&mut rt);

        let png_a = stroke_png(120, 64, Some(30));
        let png_b = stroke_png(160, 64, Some(20));
        let expected_a = engine::image("clipboard.png", &png_a).unwrap();
        let expected_b = engine::image("clipboard.png", &png_b).unwrap();
        assert_ne!(sig_png(&expected_a), sig_png(&expected_b));

        // 1. Clicking the Paste button queues a clipboard read, shows spinner only after 150 ms,
        //    and blocks Save while pending.
        let (x, y) = rt.find("sign-paste").expect("sign-paste button shown");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        let reqs = rt.take_clipboard_read_requests();
        assert_eq!(reqs.len(), 1, "Paste button should queue one clipboard read");
        assert!(matches!(rt.state.edit.sg.create.as_ref().unwrap().paste, Some(Paste::Waiting(_))));
        rt.update(|s, tx| {
            let now = tx.clock();
            assert!(!tick(s, now + 0.05, tx));
            assert!(tick(s, now + 0.20, tx));
            save(s);
        });
        assert!(matches!(rt.state.edit.sg.create.as_ref().unwrap().paste, Some(Paste::Spinning)));
        assert!(rt.state.edit.sg.create.as_ref().unwrap().error.is_none(), "Save must wait while paste is pending");

        let img_a = rune::ClipboardImage::from_png(png_a.clone()).unwrap();
        assert!(rt.complete_clipboard_read(reqs[0].id, rune::ClipboardContent::default().with_image(img_a.clone())));
        rt.frame(1.0 / 60.0);
        {
            let c = rt.state.edit.sg.create.as_ref().unwrap();
            assert!(c.paste.is_none());
            assert!(c.error.is_none(), "unexpected error: {:?}", c.error);
            assert_eq!(sig_png(c.image.as_ref().unwrap()), sig_png(&expected_a));
            assert!(c.preview.is_some());
        }

        // 2. Mod+V with plain text, empty clipboard, corrupt PNG, and blank PNG all show inline
        //    feedback and keep the last valid preview.
        let corrupt_png = [&b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"[..], &[0, 0, 0, 16, 0, 0, 0, 16], b"bad"].concat();
        let blank_png = stroke_png(64, 64, None);
        let cases = [
            (rune::ClipboardContent::new("plain text"), Some(t::stamps_no_image())),
            (rune::ClipboardContent::default(), Some(t::stamps_no_image())),
            (rune::ClipboardContent::default().with_image(rune::ClipboardImage::from_png(corrupt_png).unwrap()), None),
            (rune::ClipboardContent::default().with_image(rune::ClipboardImage::from_png(blank_png).unwrap()), None),
        ];
        for (content, exact_err) in cases {
            press_mod_v(&mut rt);
            assert!(rt.take_paste_requests().is_empty(), "Mod+V in Image mode uses read_clipboard");
            let reqs = rt.take_clipboard_read_requests();
            assert_eq!(reqs.len(), 1);
            assert!(rt.complete_clipboard_read(reqs[0].id, content));
            rt.frame(1.0 / 60.0);
            let c = rt.state.edit.sg.create.as_ref().unwrap();
            assert!(c.paste.is_none());
            match exact_err {
                Some(msg) => assert_eq!(c.error.as_deref(), Some(msg)),
                None => assert!(c.error.is_some(), "expected inline error for invalid/blank image"),
            }
            assert_eq!(sig_png(c.image.as_ref().unwrap()), sig_png(&expected_a), "last valid preview preserved");
        }

        // 3. In-app copied image fallback applies when the clipboard returns empty, not when
        //    another app placed plain text on an accepting clipboard.
        rt.state.edit.pi.clip = Some((std::sync::Arc::new(png_b.clone()), false));
        press_mod_v(&mut rt);
        let req = rt.take_clipboard_read_requests().pop().unwrap();
        assert!(rt.complete_clipboard_read(req.id, rune::ClipboardContent::new("other words")));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.edit.sg.create.as_ref().unwrap().error.as_deref(), Some(t::stamps_no_image()));
        assert_eq!(sig_png(rt.state.edit.sg.create.as_ref().unwrap().image.as_ref().unwrap()), sig_png(&expected_a));

        press_mod_v(&mut rt);
        let req = rt.take_clipboard_read_requests().pop().unwrap();
        assert!(rt.complete_clipboard_read(req.id, rune::ClipboardContent::default()));
        rt.frame(1.0 / 60.0);
        assert!(rt.state.edit.sg.create.as_ref().unwrap().error.is_none());
        assert_eq!(sig_png(rt.state.edit.sg.create.as_ref().unwrap().image.as_ref().unwrap()), sig_png(&expected_b));
        rt.state.edit.pi.clip = None;

        // 4. Direct modal paste (macOS Edit ▸ Paste / DOM paste) reaches the dialog panel.
        rt.paste_content(rune::ClipboardContent::default().with_image(img_a.clone()));
        rt.frame(1.0 / 60.0);
        assert_eq!(sig_png(rt.state.edit.sg.create.as_ref().unwrap().image.as_ref().unwrap()), sig_png(&expected_a));

        // 5. Copied files: image file beats file icon; non-image file ignores icon; oversized file
        //    is rejected without replacing the valid preview.
        #[cfg(feature = "fs")]
        {
            let dir = std::env::temp_dir().join(format!("reader-sign-paste-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let img_file = dir.join("sig.png");
            std::fs::write(&img_file, &png_b).unwrap();
            let txt_file = dir.join("note.txt");
            std::fs::write(&txt_file, b"hello").unwrap();
            let huge_file = dir.join("huge.png");
            std::fs::File::create(&huge_file).unwrap().set_len(MAX_IMAGE_FILE_BYTES + 1).unwrap();

            press_mod_v(&mut rt);
            let req = rt.take_clipboard_read_requests().pop().unwrap();
            assert!(rt.complete_clipboard_read(req.id, rune::ClipboardContent::default().with_files([img_file]).with_image(img_a.clone())));
            rt.frame(1.0 / 60.0);
            assert_eq!(sig_png(rt.state.edit.sg.create.as_ref().unwrap().image.as_ref().unwrap()), sig_png(&expected_b));

            press_mod_v(&mut rt);
            let req = rt.take_clipboard_read_requests().pop().unwrap();
            assert!(rt.complete_clipboard_read(req.id, rune::ClipboardContent::default().with_files([txt_file]).with_image(img_a.clone())));
            rt.frame(1.0 / 60.0);
            assert_eq!(rt.state.edit.sg.create.as_ref().unwrap().error.as_deref(), Some(t::stamps_no_image()));
            assert_eq!(sig_png(rt.state.edit.sg.create.as_ref().unwrap().image.as_ref().unwrap()), sig_png(&expected_b));

            press_mod_v(&mut rt);
            let req = rt.take_clipboard_read_requests().pop().unwrap();
            assert!(rt.complete_clipboard_read(req.id, rune::ClipboardContent::default().with_files([huge_file])));
            rt.frame(1.0 / 60.0);
            assert!(rt.state.edit.sg.create.as_ref().unwrap().error.is_some(), "oversized file must report an error");
            assert_eq!(sig_png(rt.state.edit.sg.create.as_ref().unwrap().image.as_ref().unwrap()), sig_png(&expected_b));

            let _ = std::fs::remove_dir_all(&dir);
        }

        // 6. Late reply from before closing and reopening the dialog is ignored.
        press_mod_v(&mut rt);
        let stale = rt.take_clipboard_read_requests().pop().unwrap();
        rt.update(|s, _| close_create(s));
        rt.frame(1.0 / 60.0);
        open_image_dialog(&mut rt);
        assert!(rt.complete_clipboard_read(stale.id, rune::ClipboardContent::default().with_image(img_a)));
        rt.frame(1.0 / 60.0);
        assert!(rt.state.edit.sg.create.as_ref().unwrap().image.is_none(), "stale reply must not populate a new dialog");
    }

    #[test]
    fn signature_type_tab_mod_v_pastes_text_without_hijacking() {
        crate::init_headless_process();
        let mut rt = crate::build_headless_app((1180.0, 860.0)).headless_runtime((1180.0, 860.0), rune::Env::new(true, 1.0));
        let cmd = crate::commands::by_id("paste-signature-image").expect("paste-signature-image command");

        rt.update(|s, _| open_create(s));
        rt.frame(1.0 / 60.0);
        assert!(!cmd.is_enabled(&rt.state), "disabled in Draw mode");

        rt.update(|s, _| s.edit.sg.create.as_mut().unwrap().mode = 1);
        rt.frame(1.0 / 60.0);
        assert!(!cmd.is_enabled(&rt.state), "disabled in Type mode");
        rt.update(|_, tx| tx.focus("sign-text", false));
        rt.frame(1.0 / 60.0);

        press_mod_v(&mut rt);
        assert!(rt.take_clipboard_read_requests().is_empty(), "Type mode must not trigger signature image paste");
        let pastes = rt.take_paste_requests();
        assert_eq!(pastes.len(), 1, "Mod+V should queue a text-field paste");
        assert!(pastes[0].target.is_some(), "paste must target the focused sign-text field");
        assert!(rt.complete_paste(pastes[0].id, Some(rune::ClipboardContent::new("Ada Lovelace"))));
        rt.frame(1.0 / 60.0);

        assert_eq!(rt.state.edit.sg.text.text, "Ada Lovelace");
        let c = rt.state.edit.sg.create.as_ref().unwrap();
        assert!(c.error.is_none());
        assert!(c.image.is_none());

        rt.update(|s, _| s.edit.sg.create.as_mut().unwrap().mode = 2);
        assert!(cmd.is_enabled(&rt.state), "enabled in Image mode");
    }

    #[cfg(feature = "fs")]
    #[test]
    fn placed_signature_does_not_create_a_note_in_desktop() {
        crate::init_headless_process();
        let dir = std::env::temp_dir().join(format!("reader-sig-note-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("sig-note-check.pdf");
        std::fs::write(&path, reader_ops::edit::blank_pdf(400.0, 300.0)).unwrap();

        let mut rt = crate::build_headless_app((1180.0, 860.0)).headless_runtime((1180.0, 860.0), rune::Env::new(true, 1.0));
        rt.update(|s, _| s.open_path(path.clone()));
        rt.frame(1.0 / 60.0);
        assert_eq!(crate::edit::notes::count(&rt.state), 0);

        let sig = engine::drawn(&[vec![[0.0, 10.0], [80.0, 10.0]]], 3.0, [0.0, 0.0, 0.0]).unwrap();
        let (id, date) = annots::stamp();
        let mut applied = false;
        rt.update(|s, _| {
            applied = crate::edit::apply(s, Op::AddSignature { page: 0, rect: [40.0, 80.0, 200.0, 120.0], sig, id, date }).is_some();
        });
        assert!(applied, "AddSignature must apply to the document");
        rt.frame(1.0 / 60.0);
        let doc = rt.state.tab().unwrap().doc.as_ref().unwrap();
        assert!(doc.annots(0).iter().any(|a| a.subtype == "Stamp"), "placed signature Stamp must be present on page 0");
        assert_eq!(crate::edit::notes::count(&rt.state), 0, "visual signature must not be counted as a note");
        assert!(crate::edit::notes::placed(doc, 0, 1.0, 100.0).is_empty(), "visual signature must not place a comment marker");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
