//! Signing (fill and sign): a signature drawn on a pad, typed in a script face, or imported from
//! an image, kept on this computer for reuse (the app's data folder, nowhere else), and placed on
//! a page as a stamp annotation every reader shows and prints. A placed signature (any stamp) is
//! moved by dragging it and resized by its corners, keeping its shape; ⌫ removes it. Each is one
//! edit, undone like the others. Sign is in the toolbar, with its ▾ listing the signatures.

use reader_i18n::{Msg, msg, t};
use reader_ink::{Material, Style};
use super::markup::Tool;
use crate::app::App;
use reader_ops::edit::annots;
use reader_ops::edit::sign::{self as engine, Signature};
use reader_ops::edit::{Op, OpResult};
use reader_ops::pdf::Ref;
use rune::shape::Shape as Drawn;
use rune::{Color, Cursor, Drag, El, FileDialogOptions, LineCap, Phase, Pixels, TextEdit, Tx, canvas, col, el, row, text};
use rune_kit::{Button, ButtonVariant, Dialog, IconButton, IconButtonVariant, Kit, Placement, Popover, SegmentedControl, Select, SelectOption, TextInput};
use rune_theme_opencode::icons as ic;

pub(crate) mod ink;
pub(crate) use ink::{MARK_INK, prepare_ink, finish_ink, ink_cached};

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
    if !FONT_READY.swap(false, std::sync::atomic::Ordering::AcqRel) {
        return false;
    }
    if s.edit.sg.create.as_ref().is_some_and(|c| c.mode == 1 && c.material.is_none() && c.preview.is_none())
        && !s.edit.sg.text.text.trim().is_empty()
    {
        refresh(s);
        return true;
    }
    false
}

#[cfg(not(target_arch = "wasm32"))]
pub fn sync_font(_s: &mut App) -> bool {
    false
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

/// Pixels and their size in points.
type Thumb = (Pixels, f32, f32);

pub struct Saved {
    id: String,
    sig: Signature,
    thumb: Option<Thumb>,
}

/// The New Signature dialog.
#[derive(Default)]
pub struct Create {
    /// 0 draw, 1 type, 2 image.
    pub mode: usize,
    pub strokes: Vec<Vec<[f32; 2]>>,
    image: Option<Signature>,
    pub ink: usize,
    /// None is the ordinary vector signature.
    pub material: Option<Material>,
    pub style: Style,
    anim: ink::Animation,
    preview: Option<Thumb>,
    error: Option<String>,
    material_open: bool,
    style_open: bool,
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
    /// The saved signatures, read on first use.
    library: Option<Vec<Saved>>,
    /// Store generation when `library` was last loaded (refreshes when browser IndexedDB arrives).
    loaded_gen: u64,
    pub menu_open: bool,
    /// The signature the next click on a page puts down.
    pub placing: Option<usize>,
    pub create: Option<Create>,
    /// The typed signature's text.
    pub text: TextEdit,
    grab: Option<Grab>,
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

/// Refreshes the loaded library when asynchronous browser storage finishes preloading.
pub fn sync_store(s: &mut App) {
    let rev = crate::store::blobs_generation();
    if s.edit.sg.library.is_some() && s.edit.sg.loaded_gen != rev {
        s.edit.sg.library = None;
        if s.edit.sg.menu_open {
            library(s);
        }
    }
}

fn library(s: &mut App) -> &mut Vec<Saved> {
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

/// Keep the dialog's signature: its description and (for an image) its pixels, in the app's
/// signature store (a private folder on desktop, IndexedDB in the browser).
fn save(s: &mut App) {
    // Nothing to save yet: say what's missing, under the pad, rather than grey the button.
    if let Some(c) = s.edit.sg.create.as_ref()
        && !ready(c, &s.edit.sg.text)
    {
        let why = match c.mode {
            1 => t::sign_need_name(),
            2 => t::sign_need_image(),
            _ => t::sign_need_drawing(),
        };
        set_error(s, why.into());
        return;
    }
    if ink::save(s) {
        return;
    }
    let Some(sig) = s.edit.sg.create.as_ref().and_then(|c| current(c, &s.edit.sg.text)) else { return };
    store(s, sig);
}

/// Keep the finished signature in the person's library and start placing it.
fn store(s: &mut App, sig: Signature) {
    if s.dirs.is_none() && cfg!(feature = "fs") {
        set_error(s, t::sign_no_folder().into());
        return;
    }
    let id = format!("{:016x}", rune::time::system_now().duration_since(rune::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64));
    if let Err(e) = crate::store::signature_save(s.dirs.as_ref(), &id, &sig) {
        set_error(s, t::sign_cant_keep(e));
        return;
    }
    let scale = s.scale.max(1.0);
    let lib = library(s);
    if let Some(pos) = lib.iter().position(|sv| sv.id == id) {
        lib[pos] = Saved { thumb: thumb(&sig, 36.0, scale), id, sig };
        s.edit.sg.create = None;
        start_placing(s, pos);
    } else {
        lib.push(Saved { thumb: thumb(&sig, 36.0, scale), id, sig });
        let n = lib.len() - 1;
        s.edit.sg.create = None;
        start_placing(s, n);
    }
}

fn remove(s: &mut App, i: usize) {
    let dirs = s.dirs.clone();
    let lib = library(s);
    if i >= lib.len() {
        return;
    }
    let gone = lib.remove(i);
    crate::store::signature_remove(dirs.as_ref(), &gone.id);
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

/// The typed or imported signature, drawn as it will look.
fn refresh(s: &mut App) {
    refresh_ink(s, false);
}

/// Refresh after an edit; live ink replays from the nib when `replay` is set.
fn refresh_ink(s: &mut App, replay: bool) {
    ink::refresh(s, replay);
    let Some(c) = s.edit.sg.create.as_ref() else { return };
    // Live ink owns the pad (`ink::layer`); the vector preview and font paths never run for it.
    if c.material.is_some() && c.mode != 2 {
        if let Some(c) = s.edit.sg.create.as_mut() {
            c.preview = None;
        }
        return;
    }
    let scale = s.scale.max(1.0);
    let preview = if c.mode == 0 { None } else { current(c, &s.edit.sg.text).and_then(|sig| thumb(&sig, 96.0, scale)) };
    if let Some(c) = s.edit.sg.create.as_mut() {
        c.preview = preview;
    }
}

fn open_create(s: &mut App) {
    #[cfg(target_arch = "wasm32")]
    load_font();
    s.edit.sg.menu_open = false;
    s.edit.sg.placing = None;
    s.edit.sg.create = Some(Create::default());
    s.edit.sg.text = TextEdit::new("");
    refresh(s);
}

fn draw(s: &mut App, d: &Drag) {
    if let Some(c) = s.edit.sg.create.as_mut() {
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
    refresh(s);
}

fn choose_image(_s: &mut App, tx: &mut Tx) {
    let options = FileDialogOptions { title: t::sign_choose_image_title().into(), ..Default::default() }.filter(t::images_filter(), &["png", "jpg", "jpeg"]);
    crate::files::ask_open(tx, options, |s: &mut App, paths, _tx| {
        let Some(path) = paths.first() else { return };
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let bytes = crate::files::read(path);
        crate::files::release(path);
        let read = bytes.map_err(|e| e.to_string()).and_then(|b| engine::image(&name, &b).map_err(|e| e.to_string()));
        if let Some(c) = s.edit.sg.create.as_mut() {
            match read {
                Ok(sig) => {
                    c.image = Some(sig);
                    c.error = None;
                }
                Err(e) => c.error = Some(t::sign_cant_use(name, e)),
            }
        }
        refresh(s);
    });
}

// ---- Placing, moving, resizing ----

fn start_placing(s: &mut App, i: usize) {
    s.edit.sg.menu_open = false;
    s.edit.sg.placing = Some(i);
    s.edit.mk.picked = None;
}

/// Put the signature being placed on page `page`, centred on `pt`, and pick it.
fn place(s: &mut App, page: usize, pt: [f64; 2]) {
    let Some(i) = s.edit.sg.placing.take() else { return };
    let Some(sig) = s.edit.sg.library.as_ref().and_then(|l| l.get(i)).map(|x| x.sig.clone()) else { return };
    let Some(size) = s.tab().and_then(|t| t.view.layout.sizes.get(page).copied()) else { return };
    let aspect = sig.size[0] as f64 / sig.size[1].max(1e-3) as f64;
    let (mut w, mut h) = (HEIGHT * aspect, HEIGHT);
    if w > MAX_W {
        (w, h) = (MAX_W, MAX_W / aspect);
    }
    let x = (pt[0] - w / 2.0).clamp(0.0, (size.w as f64 - w).max(0.0));
    let y = (pt[1] - h / 2.0).clamp(0.0, (size.h as f64 - h).max(0.0));
    let (id, date) = annots::stamp();
    if let Some(OpResult::Annot(r)) = super::apply(s, Op::AddSignature { page, rect: [x, y, x + w, y + h], sig, id, date }) {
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
            let nw = (pt[0] - anchor[0]).abs().max((pt[1] - anchor[1]).abs() * aspect).clamp(12.0, room_w.min(room_h * aspect).max(12.0));
            let nh = nw / aspect;
            let x0 = if left { anchor[0] - nw } else { anchor[0] };
            let y0 = if top { anchor[1] - nh } else { anchor[1] };
            [x0, y0, x0 + nw, y0 + nh]
        }
    }
}

/// The corner of page-space `r` that `pt` is on (within a handle's reach at zoom `z`), if any.
pub(super) fn corner_at(r: &[f64; 4], pt: [f64; 2], z: f32) -> Option<usize> {
    let reach = ((HANDLE + 4.0) / z) as f64;
    corners(r).iter().position(|c| (c[0] - pt[0]).abs() <= reach && (c[1] - pt[1]).abs() <= reach)
}

/// A picked object's frame and corner handles, for page-space `r` at zoom `z`.
pub(super) fn frame(mut e: El, r: [f64; 4], z: f32, k: &Kit) -> El {
    let [x0, y0, x1, y1] = r.map(|v| v as f32 * z);
    e = e.child(el().key("sign-frame").absolute(x0 - 1.5, y0 - 1.5).size(x1 - x0 + 3.0, y1 - y0 + 3.0).radius(2.0).border(1.5, k.c.border_focus));
    let paper = crate::chrome::kit(false);
    for (n, c) in corners(&[x0 as f64, y0 as f64, x1 as f64, y1 as f64]).iter().enumerate() {
        let h = HANDLE;
        e = e.child(el().key(format!("sign-handle-{n}")).absolute(c[0] as f32 - h / 2.0, c[1] as f32 - h / 2.0).size(h, h).radius(2.0).fill(paper.c.bg_base).border(1.5, k.c.border_focus));
    }
    e
}

/// The pointer on the pages: placing a signature, or a stamp grabbed to move or
/// (by a corner of the picked one) resize. False leaves it to markup.
pub fn on_drag(s: &mut App, page: usize, pt: [f64; 2], d: &Drag) -> bool {
    match d.phase {
        Phase::Down => {
            if s.edit.sg.placing.is_some() {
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
pub fn overlay(s: &App, i: usize, z: f32, k: &Kit, e: El) -> El {
    let rect = match s.edit.sg.grab {
        Some(g) if g.page == i => Some(g.rect),
        Some(_) => None,
        None => s.edit.mk.picked.filter(|p| p.0 == i).and_then(|(_, r)| stamps(s, i).into_iter().find(|a| a.0 == r)).map(|a| a.1),
    };
    match rect {
        Some(r) => frame(e, r, z, k),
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

pub fn cursor(s: &App) -> Option<Cursor> {
    s.edit.sg.placing.map(|_| Cursor::Crosshair)
}

/// The signatures' menu is open (its Esc is the menu's).
pub fn menu_open(s: &App) -> bool {
    s.edit.sg.menu_open
}

/// A signature waits to be placed (Esc lets go of it: `reset`).
pub fn placing(s: &App) -> bool {
    s.edit.sg.placing.is_some()
}

/// Another tool armed: nothing waits to be placed.
pub fn reset(s: &mut App) {
    let sg = &mut s.edit.sg;
    (sg.placing, sg.menu_open, sg.grab) = (None, false, None);
}

// ---- Sign's ▾, its menu and the dialog ----

/// Sign (the toolbar, Edit ▸ Sign…): the newest signature kept, to put down with a click (again:
/// put away), or New Signature with none kept yet. Sign's ▾ lists them all.
pub fn start(s: &mut App) {
    if s.edit.sg.placing.take().is_some() {
        return;
    }
    super::markup::set_tool(s, Tool::Select);
    if super::editor(s).is_none() {
        return;
    }
    match library(s).len() {
        0 => open_create(s),
        n => start_placing(s, n - 1),
    }
}

fn open_menu(s: &mut App) {
    if s.edit.sg.menu_open {
        s.edit.sg.menu_open = false;
    } else if library(s).is_empty() {
        open_create(s);
    } else {
        s.edit.sg.menu_open = true;
    }
}

fn popover(s: &App, k: &Kit, joined: bool) -> Popover {
    let sg = &s.edit.sg;
    let trigger = crate::tools::arrow_button(k, "sign-arrow", t::sign_help(), sg.menu_open, joined, open_menu);
    Popover::new("sign-menu").label(t::sign_signatures()).trigger(trigger).open(sg.menu_open).placement(Placement::BottomStart).on_close(|s: &mut App| s.edit.sg.menu_open = false)
}

/// Sign's ▾ in the toolbar: the signatures kept, to place one, delete one, or make a new one.
pub fn arrow(s: &App, k: &Kit, joined: bool) -> El {
    popover(s, k, joined).build(k, &mut Vec::new())
}

/// What a click on the page does now, while a signature waits to be placed (the pill over the
/// pages).
pub fn hint(s: &App) -> Option<String> {
    s.edit.sg.placing?;
    Some(t::sign_click_where().to_string())
}

fn paper_box(key: &str, k: &Kit) -> El {
    let paper = crate::chrome::kit(false);
    el().key(key.to_string()).radius(k.radius.md).fill(paper.c.bg_base).border(1.0, k.c.border_base)
}

fn menu(s: &App, k: &Kit, layer: &mut Vec<El>) {
    let lib = s.edit.sg.library.as_deref().unwrap_or(&[]);
    let mut list = col().gap(4.0).w(240.0);
    for (i, sv) in lib.iter().enumerate() {
        let mut pick = paper_box(&format!("sign-{i}"), k).role("button").label(t::sign_signature_n(i + 1)).help(t::sign_place()).focusable(true).press_on_return().grow(1.0).h(48.0).center().cursor(Cursor::Pointer).on_press(move |s: &mut App| start_placing(s, i));
        if let Some(t) = &sv.thumb {
            let [w, h] = fit(t, [184.0, 40.0]);
            pick = pick.child(el().size(w, h).pixels(&t.0));
        }
        let delete = IconButton::new(&ic::TRASH).variant(IconButtonVariant::GhostMuted).help(t::sign_delete()).on_press(move |s: &mut App| remove(s, i)).build(k).key(format!("sign-delete-{i}"));
        list = list.child(row().w_full().gap(4.0).center_y().child(pick).child(delete));
    }
    list = list.child(el().h(2.0)).child(Button::new(t::sign_create()).variant(ButtonVariant::Ghost).on_press(open_create).build(k).key("sign-new"));
    let _ = popover(s, k, crate::tools::joined_pill(s, k, "sign")).padding(8.0).child(list).build(k, layer);
}

fn pad(c: &Create, typed: &TextEdit, k: &Kit) -> El {
    let paper = crate::chrome::kit(false);
    let mut p = paper_box("sign-pad", k).size(PAD[0], PAD[1]);
    if c.mode == 2 {
        return match &c.preview {
            Some(t) => {
                let [w, h] = fit(t, [PAD[0] - 32.0, PAD[1] - 24.0]);
                p.center().child(el().key("sign-preview").size(w, h).pixels(&t.0).label(t::stamp_preview()))
            }
            None => p.center().child(text(t::sign_image_empty()).font(k.ty.small).color(paper.c.text_faint)),
        };
    }
    if c.mode == 0 {
        p = p.child(el().absolute(24.0, BASELINE).size(PAD[0] - 48.0, 1.0).fill(paper.c.border_base));
        if c.material.is_some() {
            if c.strokes.is_empty() {
                p = p.child(text(t::sign_here()).font(k.ty.small).color(paper.c.text_faint).absolute(24.0, BASELINE + 6.0));
            }
            p = p.child(ink::layer(c));
            return p.label(t::sign_pad()).cursor(Cursor::Crosshair).on_drag(|s: &mut App, d: &mut Drag, _tx: &mut Tx| draw(s, d));
        }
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
    if c.material.is_some() {
        if typed.text.trim().is_empty() {
            p = p.center().child(text(t::sign_typed_empty()).font(k.ty.small).color(paper.c.text_faint));
        }
        return p.child(ink::layer(c)).label(t::sign_pad());
    }
    match &c.preview {
        Some(t) => {
            let [w, h] = fit(t, [PAD[0] - 32.0, PAD[1] - 24.0]);
            p.center().child(el().key("sign-preview").size(w, h).pixels(&t.0).label(t::stamp_preview()))
        }
        None => p.center().child(text(t::sign_typed_empty()).font(k.ty.small).color(paper.c.text_faint)),
    }
}

fn inks(c: &Create, k: &Kit) -> El {
    row().gap(6.0).role("radiogroup").label(t::sign_ink()).focus_group().children((0..INKS.len()).map(|i| {
        let on = i == c.ink;
        let ring = if on { k.c.border_focus } else { Color { a: 0.0, ..k.c.border_focus } };
        el().key(format!("sign-ink-{i}"))
            .role("radio")
            .label(INKS[i].0.text())
            .help(INKS[i].0.text())
            .checked(on)
            .focusable(true)
            .press_on_return()
            .focus_selected(on)
            .cursor(Cursor::Pointer)
            .padding(2.0)
            .radius(12.0)
            .border(2.0, ring)
            .child(super::markup::swatch(ink_color(i), 16.0, k))
            .on_press(move |s: &mut App| {
                if let Some(c) = s.edit.sg.create.as_mut() {
                    c.ink = i;
                }
                refresh_ink(s, true);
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
        Style::Slash => crate::brand::MAKER,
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
    let material_options: Vec<SelectOption> = std::iter::once(None).chain(Material::ALL.into_iter().map(Some)).map(|m| SelectOption::new(material_key(m), material_label(m))).collect();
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
            refresh_ink(s, true);
        })
        .build(k, layer);
    let mut r = row().w_full().gap(12.0).center_y().child(labelled_select(t::sign_material(), material, k));
    if c.mode == 1 && c.material.is_some() {
        let style_options: Vec<SelectOption> = Style::ALL.into_iter().map(|st| SelectOption::new(style_key(st), style_label(st))).collect();
        let style = Select::options("sign-style", style_options)
            .current(Some(style_key(c.style)))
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
                    c.style = Style::ALL.into_iter().find(|st| style_key(*st) == v).unwrap_or_default();
                    c.style_open = false;
                }
                refresh_ink(s, true);
            })
            .build(k, layer);
        r = r.child(labelled_select(t::sign_handwriting(), style, k));
    }
    r
}

fn clear(s: &mut App) {
    if let Some(c) = s.edit.sg.create.as_mut() {
        c.strokes.clear();
    }
    refresh(s);
}

fn actions(c: &Create, k: &Kit) -> El {
    let mut r = row().w_full().gap(6.0).center_y().child(inks(c, k)).child(el().grow(1.0));
    if c.material.is_some() {
        r = r.child(
            IconButton::new(&ic::REFRESH)
                .variant(IconButtonVariant::GhostMuted)
                .label(t::sign_replay())
                .help(t::sign_replay())
                .on_press(|s: &mut App| refresh_ink(s, true))
                .build(k)
                .key("sign-replay"),
        );
    }
    if c.mode == 0 && !c.strokes.is_empty() {
        r = r.child(Button::new(t::clear()).variant(ButtonVariant::Ghost).on_press(clear).build(k).key("sign-clear"));
    }
    r
}

fn create_dialog(s: &App, k: &Kit, layer: &mut Vec<El>) {
    let Some(c) = &s.edit.sg.create else { return };
    let modes = SegmentedControl::new(&[t::sign_draw(), t::sign_type(), t::sign_image()], Some(c.mode)).width(Some(PAD[0])).label(t::sign_from()).on_pick(|s: &mut App, i, tx: &mut Tx| {
        if let Some(c) = s.edit.sg.create.as_mut() {
            (c.mode, c.error) = (i, None);
        }
        refresh(s);
        if i == 1 {
            tx.focus_when_shown("sign-text", false);
        }
    });
    let mut body = col().w_full().px(16.0).gap(10.0).child(modes.build(k).key("sign-mode"));
    if c.mode == 1 {
        let input = TextInput::new(&s.edit.sg.text).label(t::sign_name()).placeholder(t::sign_your_name()).width(None).on_edit(|s: &mut App| &mut s.edit.sg.text).on_change(|s: &mut App, _tx: &mut Tx| refresh(s)).on_submit(|s: &mut App, _tx: &mut Tx| save(s));
        body = body.child(input.build(k).key("sign-text"));
    }
    body = body.child(pad(c, &s.edit.sg.text, k));
    let tools = if c.mode == 2 {
        row()
            .w_full()
            .center_y()
            .justify_between()
            .child(text(t::sign_image_note()).font(k.ty.small).color(k.c.text_muted))
            .child(Button::new(t::sign_choose_image()).variant(ButtonVariant::Outline).on_press(choose_image).build(k).key("sign-image"))
    } else {
        col().w_full().gap(8.0).child(selectors(c, k, layer)).child(actions(c, k))
    };
    body = body.child(tools);
    if let Some(e) = &c.error {
        body = body.child(crate::chrome::inline_error("sign-error", e.clone(), k).w_full());
    }
    let foot = row()
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(8.0)
        .center_y()
        .child(text(t::sign_kept_here()).font(k.ty.small).color(k.c.text_muted).wrap().grow(1.0).min_w(0.0))
        .child(Button::new(t::cancel()).variant(ButtonVariant::Ghost).on_press(|s: &mut App| s.edit.sg.create = None).build(k).key("sign-cancel"))
        .child(Button::new(t::sign_save()).variant(ButtonVariant::Submit).on_press(save).build(k).key("sign-save"));
    Dialog::new("signature", t::sign_new_title()).close_button(false)
        .description(t::sign_new_about())
        .width(PAD[0] + 32.0)
        .fit()
        .body_scrollable(true)
        .open(true)
        .on_close(|s: &mut App| s.edit.sg.create = None)
        .child(body)
        .child(foot)
        .build(k, layer);
}

/// The signatures' menu and the New Signature dialog, in the window's layer.
pub fn layers(s: &App, k: &Kit, layer: &mut Vec<El>) {
    if s.edit.sg.menu_open {
        menu(s, k, layer);
    }
    create_dialog(s, k, layer);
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
}
