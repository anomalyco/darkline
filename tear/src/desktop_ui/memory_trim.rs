//! Memory discipline for a resting desktop window: idle trim keeps every visible tile and
//! display list while dropping off-screen caches and clean editors, dirty and redoable editors
//! survive, clean armed editors stay, and GPU page scenes account for untinted embedded image
//! pixmaps. Scrolling, tab switches, real edits, undo, markup tools and idle rests are taken as a
//! seeded sequence; every step checks the glyph budget and the page-scene byte accounting, and
//! every idle rest checks visible pixels, editors, off-screen trimming and render convergence.
//!
//! --plant-bug plants `memory-trim-skip-idle` (idle rest and tight trim are skipped). By
//! --bug-name: `memory-trim-drop-dirty-editor` clears dirty/redoable editors on rest;
//! `memory-trim-keep-clean-editor` reopens a released clean editor; `memory-trim-blank-visible`
//! removes a visible tile on rest; `memory-trim-unbounded-glyphs` sets the glyph budget to
//! usize::MAX; `memory-trim-omit-image-bytes` subtracts the untinted image pixmap bytes from the
//! observed page-scene size.
use super::{Desktop, Pdf, settle, snap};
use crate::common;
use reader_core::display::ListOptions;
use reader_core::{CancelToken, Document, PixelRect, RenderRequest, TileKey};
use reader_desktop::app::{App, GLYPH_BUDGET};
use reader_desktop::edit::markup::{Tool, set_tool};
use reader_desktop::tiles;
use serde::{Deserialize, Serialize};
use std::ops::Range;
use std::path::PathBuf;
use std::time::Duration;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "desktop-memory-trim";
const BUG: &str = "memory-trim-skip-idle";
const BUG_DROP_DIRTY: &str = "memory-trim-drop-dirty-editor";
const BUG_KEEP_CLEAN: &str = "memory-trim-keep-clean-editor";
const BUG_BLANK_VISIBLE: &str = "memory-trim-blank-visible";
const BUG_UNBOUNDED_GLYPHS: &str = "memory-trim-unbounded-glyphs";
const BUG_OMIT_IMAGE_BYTES: &str = "memory-trim-omit-image-bytes";
const BUGS: [&str; 5] = [
    BUG_DROP_DIRTY,
    BUG_KEEP_CLEAN,
    BUG_BLANK_VISIBLE,
    BUG_UNBOUNDED_GLYPHS,
    BUG_OMIT_IMAGE_BYTES,
];

const VIEWPORT: (f32, f32) = (480.0, 360.0);
const DOC_NAME: &str = "striped-image.pdf";
const SECOND_NAME: &str = "striped-second.pdf";
const PAGE_COUNT: usize = 24;
const SECOND_PAGE_COUNT: usize = 6;
const PAGE_W: u32 = 480;
const PAGE_H: u32 = 160;
const SECOND_W: u32 = 360;
const SECOND_H: u32 = 180;
const IMAGE_W: u32 = 128;
const IMAGE_H: u32 = 80;

pub(super) struct MemoryTrim;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(super) enum Action {
    ScrollStep,
    JumpEnd,
    JumpTop,
    OpenSecondTab,
    SwitchTab,
    CloseSecondTab,
    OpenCleanEditor,
    MakeDirtyEdit,
    UndoEdit,
    ArmMarkupTool,
    DisarmMarkupTool,
    IdleRest,
    CheckSceneBytes,
}

pub(super) struct MemoryTrimApp {
    desktop: Desktop,
    image_doc: Document,
    second_path: PathBuf,
}

impl Drop for MemoryTrimApp {
    fn drop(&mut self) {
        reader_core::set_glyph_budget(GLYPH_BUDGET);
    }
}

struct RestoreGlyph;

impl Drop for RestoreGlyph {
    fn drop(&mut self) {
        reader_core::set_glyph_budget(GLYPH_BUDGET);
    }
}

fn normalize_bug(ctx: &HostCtx) -> Option<String> {
    ctx.bug.as_deref().filter(|b| *b == BUG || BUGS.contains(b)).map(str::to_string)
}

// ---- Fixtures ----------------------------------------------------------------------------------

fn bands(w: u32, h: u32) -> String {
    let mut body = String::new();
    let bands = 8usize;
    for i in 0..bands {
        let y = h as f64 * i as f64 / bands as f64;
        let bh = h as f64 / bands as f64;
        let (r, g, b) = match i % 4 {
            0 => (0.16, 0.32, 0.62),
            1 => (0.82, 0.86, 0.94),
            2 => (0.68, 0.22, 0.18),
            _ => (0.20, 0.56, 0.34),
        };
        body.push_str(&format!("{r} {g} {b} rg 0 {y:.2} {w} {bh:.2} re f\n"));
    }
    // Thin contrasting vertical rules guarantee no tile or preview is a single flat colour.
    for x in (0..w).step_by(24) {
        body.push_str(&format!("0.08 0.08 0.08 rg {x} 0 2 {h} re f\n"));
    }
    body
}

fn image_stream() -> String {
    let mut hex = String::with_capacity((IMAGE_W * IMAGE_H * 3 * 2) as usize);
    for y in 0..IMAGE_H {
        for x in 0..IMAGE_W {
            let r = (x * 255 / (IMAGE_W - 1)) as u8;
            let g = (y * 255 / (IMAGE_H - 1)) as u8;
            let b = if (x + y) % 2 == 0 { 40 } else { 210 };
            hex.push_str(&format!("{r:02X}{g:02X}{b:02X}"));
        }
    }
    let data = format!("{hex}>");
    format!(
        "<< /Type /XObject /Subtype /Image /Width {IMAGE_W} /Height {IMAGE_H} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /ASCIIHexDecode /Length {} >>\nstream\n{data}\nendstream",
        data.len()
    )
}

fn banded_pdf(pages: usize, w: u32, h: u32, with_image: bool) -> Vec<u8> {
    let mut pdf = Pdf::new();
    let body = bands(w, h);
    let page_start = if with_image { 6 } else { 4 };
    let kids: Vec<String> = (0..pages).map(|p| format!("{} 0 R", page_start + p)).collect();
    pdf.str(1, "<< /Type /Catalog /Pages 2 0 R >>");
    pdf.str(2, format!("<< /Type /Pages /Count {pages} /Kids [{}] >>", kids.join(" ")));
    pdf.str(3, format!("<< /Length {} >>\nstream\n{body}\nendstream", body.len()));
    if with_image {
        pdf.str(4, image_stream());
        let draw = format!("q {IMAGE_W} 0 0 {IMAGE_H} 64 48 cm /Im Do Q");
        pdf.str(5, format!("<< /Length {} >>\nstream\n{draw}\nendstream", draw.len()));
    }
    for p in 0..pages {
        let (extra_res, contents) = if with_image && p == 0 {
            (" /Resources << /XObject << /Im 4 0 R >> >>", "[3 0 R 5 0 R]")
        } else {
            ("", "3 0 R")
        };
        pdf.str(
            page_start + p,
            format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}]{extra_res} /Contents {contents} >>"),
        );
    }
    pdf.finish()
}

fn main_pdf() -> Vec<u8> {
    banded_pdf(PAGE_COUNT, PAGE_W, PAGE_H, true)
}

fn second_pdf() -> Vec<u8> {
    banded_pdf(SECOND_PAGE_COUNT, SECOND_W, SECOND_H, false)
}

// ---- Checks ------------------------------------------------------------------------------------

fn check_scene_bytes(image_doc: &Document, bug: Option<&str>) -> Result<(), String> {
    let list = image_doc
        .display_list(0, 1.0, ListOptions::default())
        .ok_or_else(|| "image fixture page has no display list".to_string())?;
    let size = image_doc.page_size(0).map_err(|e| e.to_string())?;
    let scene = reader_render_gpu::PageScene::from_list(&list, 0, (size.w, size.h));
    image_doc.forget_lists(0..1, true);
    image_doc.forget_lists(0..1, false);
    let pixmap_bytes = IMAGE_W as usize * IMAGE_H as usize * 4;
    let observed = if bug == Some(BUG_OMIT_IMAGE_BYTES) {
        scene.bytes().saturating_sub(pixmap_bytes)
    } else {
        scene.bytes()
    };
    if observed < pixmap_bytes {
        return Err(format!(
            "PageScene::bytes() reported {observed} (scene {}), below the untinted embedded image pixmap's {pixmap_bytes} bytes",
            scene.bytes()
        ));
    }
    Ok(())
}

fn check_general(s: &App, bug: Option<&str>, image_doc: &Document) -> Result<(), String> {
    let glyphs = reader_core::glyph_budget();
    if glyphs >= usize::MAX || glyphs != GLYPH_BUDGET {
        return Err(format!("glyph budget {glyphs} is unbounded or not the desktop bound {GLYPH_BUDGET}"));
    }
    let _ = s;
    check_scene_bytes(image_doc, bug)
}

fn keep_visible_pages(s: &App) -> Result<Vec<(u64, Range<usize>)>, String> {
    let tab = s.tab().ok_or("no active tab")?;
    let doc = tab.doc.as_ref().ok_or("active tab has no document")?;
    let vh = s.viewport[1].max(1.0);
    let range = tab.view.layout.range(tab.view.scroll[1], tab.view.scroll[1] + vh);
    Ok(vec![(doc.id(), range)])
}

#[derive(Clone)]
struct TileSnap {
    key: TileKey,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    provisional: bool,
    solid: [u32; 4],
    px: Option<(u32, u32, u64)>,
}

fn fnv(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn tile_snapshot(key: TileKey, sh: &reader_desktop::tiles::Shown) -> TileSnap {
    let px = sh.px.as_ref().and_then(|p| p.with_rgba(|w, h, data| (w, h, fnv(data))));
    TileSnap {
        key,
        x: sh.x,
        y: sh.y,
        w: sh.w,
        h: sh.h,
        provisional: sh.provisional,
        solid: [sh.solid.r.to_bits(), sh.solid.g.to_bits(), sh.solid.b.to_bits(), sh.solid.a.to_bits()],
        px,
    }
}

fn visible_snaps(s: &App) -> Result<Vec<TileSnap>, String> {
    let tab = s.tab().ok_or("no active tab")?;
    let doc = tab.doc.as_ref().ok_or("active tab has no document")?;
    let id = doc.id();
    let vh = s.viewport[1].max(1.0);
    let range = tab.view.layout.range(tab.view.scroll[1], tab.view.scroll[1] + vh);
    let mut out: Vec<TileSnap> = s
        .tiles
        .iter()
        .filter(|(k, _)| k.doc == id && range.contains(&(k.page as usize)))
        .map(|(k, sh)| tile_snapshot(*k, sh))
        .collect();
    out.sort_by_key(|t| format!("{:?}", t.key));
    Ok(out)
}

fn visible_region_pixels(s: &App) -> Result<Vec<(usize, Vec<u8>)>, String> {
    let tab = s.tab().ok_or("no active tab")?;
    let doc = tab.doc.as_ref().ok_or("active tab has no document")?;
    let vh = s.viewport[1].max(1.0);
    let range = tab.view.layout.range(tab.view.scroll[1], tab.view.scroll[1] + vh);
    let rs = tab.view.layout.zoom * s.scale;
    let mut out = Vec::new();
    for p in range {
        let mut req = RenderRequest::page(p, rs);
        req.theme = tab.view.page_theme;
        req.no_zoom = false;
        req.region = Some(PixelRect::new(64, 48, 64, 48));
        let bmp = doc.render(&req, &CancelToken::new()).map_err(|e| e.to_string())?;
        out.push((p, bmp.data));
    }
    Ok(out)
}

fn find_offscreen_cached(s: &App, keep: &[(u64, Range<usize>)]) -> Option<TileKey> {
    let vh = s.viewport[1].max(1.0);
    for (i, tab) in s.tabs.iter().enumerate() {
        let Some(doc) = tab.doc.as_ref() else { continue };
        let id = doc.id();
        let n = doc.page_count();
        if n == 0 || tab.view.layout.len() == 0 {
            continue;
        }
        let (vis, near, ahead) = if i == s.active {
            let v = &tab.view;
            (
                Some(v.layout.range(v.scroll[1], v.scroll[1] + vh)),
                Some(v.layout.range(v.scroll[1] - vh, v.scroll[1] + 2.0 * vh)),
                Some(v.layout.range(v.scroll[1] - vh * 0.5, v.scroll[1] + 1.5 * vh)),
            )
        } else {
            (None, None, None)
        };
        let layers = doc.layer_generation();
        for p in 0..n {
            if keep.iter().any(|(d, r)| *d == id && r.contains(&p)) {
                continue;
            }
            if i == s.active {
                if p == 0 || p + 1 == n {
                    continue;
                }
                if vis.as_ref().is_some_and(|r| r.contains(&p))
                    || near.as_ref().is_some_and(|r| r.contains(&p))
                    || ahead.as_ref().is_some_and(|r| r.contains(&p))
                {
                    continue;
                }
            }
            let k = tiles::preview_key(&tab.view.layout, id, p, layers).with_theme(tab.view.page_theme);
            if !s.renderer.has(&k) {
                continue;
            }
            if let Some(t) = s.renderer.get(&k)
                && t.solid.is_none()
                && !t.bitmap.data.is_empty()
            {
                return Some(k);
            }
        }
    }
    None
}

fn editor_facts(s: &App) -> Vec<(u64, bool, bool)> {
    s.tabs
        .iter()
        .filter_map(|t| {
            let e = t.edit.editor.as_ref()?;
            let dirty = t.edit.dirty();
            let redo = e.doc.can_redo();
            (dirty || redo).then_some((t.id, dirty, redo))
        })
        .collect()
}

fn check_editors_preserved(s: &App, facts: &[(u64, bool, bool)]) -> Result<(), String> {
    for &(id, dirty, redo) in facts {
        let tab = s.tabs.iter().find(|t| t.id == id).ok_or_else(|| format!("tab {id} vanished"))?;
        let Some(ed) = tab.edit.editor.as_ref() else {
            return Err(format!("editor on tab {id} (dirty={dirty}, redo={redo}) was dropped"));
        };
        if tab.edit.dirty() != dirty || ed.doc.can_redo() != redo {
            return Err(format!("editor state on tab {id} changed (dirty={dirty}, redo={redo})"));
        }
    }
    Ok(())
}

fn check_clean_released(s: &App, id: u64) -> Result<(), String> {
    if let Some(tab) = s.tabs.iter().find(|t| t.id == id)
        && tab.edit.editor.is_some()
    {
        return Err(format!("clean untouched editor on tab {id} was not released"));
    }
    Ok(())
}

fn render_visible(s: &mut App) -> Result<(), String> {
    s.settle = true;
    for _ in 0..12 {
        tiles::sync(s);
        if !s.renderer.wait_idle(Duration::from_secs(10)) {
            return Err("renderer never went idle".into());
        }
        tiles::sync(s);
        if !s.renderer.wait_idle(Duration::from_secs(10)) {
            return Err("renderer never went idle after show".into());
        }
        let tab = s.tab().ok_or("no active tab")?;
        let doc = tab.doc.as_ref().ok_or("active tab has no document")?;
        let v = &tab.view;
        let view = reader_core::Rect::from_xywh(v.scroll[0], v.scroll[1], s.viewport[0], s.viewport[1]);
        let plan = tiles::plan_themed(doc, &v.layout, v.scroll, s.viewport, s.scale, v.page_theme, &|_| false);
        let visible: Vec<&TileKey> = plan
            .tiles
            .iter()
            .filter(|k| tiles::meets(k, v.layout.page_rect(k.page as usize), &view, s.scale))
            .collect();
        if visible.is_empty() {
            return Err("no visible sharp tiles planned".into());
        }
        if visible
            .iter()
            .all(|k| s.tiles.get(k).is_some_and(|sh| !sh.provisional))
        {
            return Ok(());
        }
    }
    Err("visible sharp tiles did not land in s.tiles".into())
}

fn scroll_to_page(s: &mut App, page: usize) -> Result<(), String> {
    let tab = s.tab().ok_or("no active tab")?;
    let top = tab.view.layout.tops.get(page).copied().ok_or_else(|| format!("page {page} missing"))?;
    let target = (top - 8.0).max(0.0);
    let dy = target - tab.view.scroll[1];
    s.scroll_by(0.0, dy);
    Ok(())
}

fn idle_rest(s: &mut App, bug: Option<&str>, _image_doc: &Document) -> Result<(), String> {
    let before_visible = visible_snaps(s)?;
    if before_visible.is_empty() {
        return Err("IdleRest saw no visible tiles in s.tiles".into());
    }
    let before_pixels = visible_region_pixels(s)?;
    let before_budget = s.renderer.stats().budget;
    let keep_before = keep_visible_pages(s)?;
    let candidate = find_offscreen_cached(s, &keep_before);
    if let Some(k) = candidate {
        // Make sure an off-screen display list for the candidate page is resident so the
        // display-list trim is exercised even on a small fixture.
        if let Some(doc) = s.tabs.iter().filter_map(|t| t.doc.as_ref()).find(|d| d.id() == k.doc) {
            let mut opts = ListOptions::default();
            opts.theme = k.theme;
            opts.annotations = true;
            opts.no_zoom = false;
            opts.vector_glyphs = false;
            let _ = doc.display_list(k.page as usize, k.scale(), opts);
        }
    }
    let clean_expected: Vec<u64> = (0..s.tabs.len())
        .filter(|&i| {
            let tab = &s.tabs[i];
            let Some(ed) = tab.edit.editor.as_ref() else { return false };
            !tab.edit.dirty()
                && !ed.doc.can_undo()
                && !ed.doc.can_redo()
                && ed.doc.revision() == 0
                && (i != s.active || s.edit.mk.tool == Tool::Select)
        })
        .map(|i| s.tabs[i].id)
        .collect();
    let preserve = editor_facts(s);
    let armed_clean_active: Option<u64> = s.tab().and_then(|t| {
        let e = t.edit.editor.as_ref()?;
        (s.edit.mk.tool != Tool::Select && !t.edit.dirty() && !e.doc.can_redo()).then_some(t.id)
    });

    let lists_before = reader_core::display_list_usage().0;
    let skip = bug == Some(BUG);
    if !skip {
        reader_desktop::rest::trim_idle(s);
    }
    if bug == Some(BUG_BLANK_VISIBLE)
        && let Some(snap) = before_visible.first()
    {
        s.tiles.remove(&snap.key);
    }
    if bug == Some(BUG_KEEP_CLEAN) {
        let active_id = s.tab().map(|t| t.id);
        if let Some(id) = active_id
            && clean_expected.contains(&id)
            && s.tab().is_some_and(|t| t.edit.editor.is_none())
        {
            set_tool(s, Tool::Highlight);
            set_tool(s, Tool::Select);
        }
    }
    if bug == Some(BUG_DROP_DIRTY) {
        for tab in &mut s.tabs {
            let clear = tab.edit.editor.as_ref().is_some_and(|e| tab.edit.dirty() || e.doc.can_redo());
            if clear {
                tab.edit.editor = None;
            }
        }
    }

    // 0-flicker: every visible tile that was shown before resting is unchanged.
    for snap in &before_visible {
        let Some(sh) = s.tiles.get(&snap.key) else {
            return Err(format!("IdleRest dropped visible tile {:?}", snap.key));
        };
        let now = tile_snapshot(snap.key, sh);
        if now.x != snap.x
            || now.y != snap.y
            || now.w != snap.w
            || now.h != snap.h
            || now.provisional != snap.provisional
            || now.solid != snap.solid
            || now.px != snap.px
        {
            return Err(format!("IdleRest changed visible tile {:?}", snap.key));
        }
    }
    let after_budget = s.renderer.stats().budget;
    if after_budget != before_budget {
        return Err(format!("IdleRest changed the active render budget {before_budget} -> {after_budget}"));
    }

    let (freed_lists, freed_tiles) = if !skip {
        let keep_ids = keep_visible_pages(s)?;
        let keep_docs: Vec<(&Document, Range<usize>)> = keep_ids
            .iter()
            .filter_map(|(id, r)| {
                let doc = s.tabs.iter().filter_map(|t| t.doc.as_ref()).find(|d| d.id() == *id)?;
                Some((doc, r.clone()))
            })
            .collect();
        let freed_lists = reader_core::trim_display_lists_keeping(&keep_docs, 0);
        let freed_tiles = s.renderer.trim_to(0, &keep_ids);
        (freed_lists, freed_tiles)
    } else {
        (0, 0)
    };
    let lists_after = reader_core::display_list_usage().0;
    let freed_lists_total = lists_before.saturating_sub(lists_after);
    if let Some(k) = candidate {
        if s.renderer.has(&k) {
            return Err(format!(
                "off-screen tile {k:?} was not trimmed (freed tiles {freed_tiles}, lists {freed_lists})"
            ));
        }
        if lists_after >= lists_before || freed_lists_total == 0 {
            return Err(format!(
                "off-screen display lists were not trimmed (freed tiles {freed_tiles}, lists {freed_lists}, usage {lists_before} -> {lists_after})"
            ));
        }
    }
    if reader_core::display_list_usage().0 == 0 {
        return Err("trim removed the visible pages' display lists".into());
    }
    // The visible tiles stay exactly as shown after the tight trim too.
    for snap in &before_visible {
        let Some(sh) = s.tiles.get(&snap.key) else {
            return Err(format!("trim dropped visible tile {:?}", snap.key));
        };
        let now = tile_snapshot(snap.key, sh);
        if now.x != snap.x || now.y != snap.y || now.w != snap.w || now.h != snap.h || now.px != snap.px {
            return Err(format!("trim changed visible tile {:?}", snap.key));
        }
    }
    for id in &clean_expected {
        check_clean_released(s, *id)?;
    }
    check_editors_preserved(s, &preserve)?;
    if let Some(id) = armed_clean_active {
        let tab = s.tabs.iter().find(|t| t.id == id).ok_or_else(|| format!("tab {id} vanished"))?;
        if tab.edit.editor.is_none() {
            return Err(format!("IdleRest dropped clean editor on active tab {id} with a markup tool armed"));
        }
    }
    let after_pixels = visible_region_pixels(s)?;
    if after_pixels != before_pixels {
        return Err("re-rendering the visible view after IdleRest changed pixels".into());
    }

    // Repeating tiles::sync after the rest must not start a render storm.
    let rendered_before = s.renderer.stats().rendered;
    s.settle = true;
    for _ in 0..3 {
        tiles::sync(s);
        if !s.renderer.wait_idle(Duration::from_secs(10)) {
            return Err("renderer did not settle on repeated sync after IdleRest".into());
        }
    }
    let rendered_after = s.renderer.stats().rendered;
    if rendered_after != rendered_before {
        return Err(format!(
            "repeated tiles::sync after IdleRest rendered {} extra tiles",
            rendered_after - rendered_before
        ));
    }
    Ok(())
}

impl Host for MemoryTrim {
    type App = MemoryTrimApp;
    type Action = Action;
    type Reply = ();
    type Snap = ();

    fn open(&self, ctx: &HostCtx) -> Result<MemoryTrimApp, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        let main_bytes = main_pdf();
        let main_file = dir.join(DOC_NAME);
        let second_file = dir.join(SECOND_NAME);
        std::fs::write(&main_file, &main_bytes).map_err(|e| Failure::assert(HOST, e.to_string()))?;
        std::fs::write(&second_file, second_pdf()).map_err(|e| Failure::assert(HOST, e.to_string()))?;
        let main_path = std::fs::canonicalize(&main_file).unwrap_or(main_file);
        let second_path = std::fs::canonicalize(&second_file).unwrap_or(second_file);
        let image_doc = Document::from_bytes(main_bytes, None).map_err(|e| Failure::assert(HOST, e.to_string()))?;
        let bug = normalize_bug(ctx);
        let desktop = Desktop::start(dir)?;
        let bug_open = bug.clone();
        let image_open = image_doc.clone();
        let main_open = main_path.clone();
        let second_open = second_path.clone();
        desktop
            .run(move |rt| {
                let _restore = RestoreGlyph;
                rt.set_viewport(VIEWPORT, 1.0);
                rt.state.settle = true;
                rt.state.open_path(main_open);
                settle(rt);
                render_visible(&mut rt.state)?;
                for p in [5usize, 12, 18] {
                    scroll_to_page(&mut rt.state, p)?;
                    settle(rt);
                    render_visible(&mut rt.state)?;
                }
                rt.state.scroll_by(0.0, -50_000.0);
                settle(rt);
                render_visible(&mut rt.state)?;
                // A clean untouched editor on the active tab.
                set_tool(&mut rt.state, Tool::Highlight);
                set_tool(&mut rt.state, Tool::Select);
                settle(rt);
                // A second tab with a clean editor that can redo (undo back to clean).
                rt.state.open_path(second_open);
                settle(rt);
                render_visible(&mut rt.state)?;
                reader_desktop::edit::rotate(&mut rt.state, 90);
                settle(rt);
                render_visible(&mut rt.state)?;
                reader_desktop::edit::undo(&mut rt.state);
                settle(rt);
                if rt.state.tab().is_some_and(|t| t.edit.dirty()) {
                    return Err("second tab stayed dirty after undo".into());
                }
                if !reader_desktop::edit::can_redo(&rt.state) {
                    return Err("second tab has no redo after undo".into());
                }
                rt.state.activate(0);
                settle(rt);
                render_visible(&mut rt.state)?;
                if rt.state.tabs.first().and_then(|t| t.edit.editor.as_ref()).is_none() {
                    return Err("setup lost the clean editor on the first tab".into());
                }
                if bug_open.as_deref() == Some(BUG_UNBOUNDED_GLYPHS) {
                    reader_core::set_glyph_budget(usize::MAX);
                }
                check_general(&rt.state, bug_open.as_deref(), &image_open)?;
                Ok(snap(rt))
            })
            .map_err(|e| Failure::assert(HOST, e))?;
        Ok(MemoryTrimApp { desktop, image_doc, second_path })
    }

    fn act(&self, app: &mut MemoryTrimApp, action: Action, ctx: &HostCtx) -> Result<(), Failure> {
        let bug = normalize_bug(ctx);
        let image_doc = app.image_doc.clone();
        let second_path = app.second_path.clone();
        let bug_job = bug;
        app.desktop
            .run(move |rt| {
                let _restore = RestoreGlyph;
                if bug_job.as_deref() == Some(BUG_UNBOUNDED_GLYPHS) {
                    reader_core::set_glyph_budget(usize::MAX);
                }
                let mut needs_render = false;
                match action {
                    Action::ScrollStep => {
                        rt.state.scroll_by(0.0, 280.0);
                        settle(rt);
                        needs_render = true;
                    }
                    Action::JumpEnd => {
                        rt.state.scroll_by(0.0, 50_000.0);
                        settle(rt);
                        needs_render = true;
                    }
                    Action::JumpTop => {
                        rt.state.scroll_by(0.0, -50_000.0);
                        settle(rt);
                        needs_render = true;
                    }
                    Action::OpenSecondTab => {
                        if let Some(i) = rt.state.tabs.iter().position(|t| t.path == second_path) {
                            rt.state.activate(i);
                        } else {
                            rt.state.open_path(second_path);
                        }
                        settle(rt);
                        needs_render = true;
                    }
                    Action::SwitchTab => {
                        let len = rt.state.tabs.len();
                        if len > 1 {
                            let old = rt.state.active;
                            let old_id = rt.state.tabs[old].id;
                            let old_clean = reader_desktop::edit::can_release_clean_editor(&rt.state, old).then_some(old_id);
                            let preserve = editor_facts(&rt.state);
                            let next = (old + 1) % len;
                            rt.state.activate(next);
                            settle(rt);
                            if let Some(id) = old_clean {
                                check_clean_released(&rt.state, id)?;
                            }
                            check_editors_preserved(&rt.state, &preserve)?;
                            needs_render = true;
                        }
                    }
                    Action::CloseSecondTab => {
                        if rt.state.tabs.iter().any(|t| t.path == second_path) {
                            if let Some(i) = rt.state.tabs.iter().position(|t| t.path == second_path)
                                && rt.state.tabs[i].edit.dirty()
                            {
                                rt.state.activate(i);
                                settle(rt);
                                for _ in 0..16 {
                                    if rt.state.tab().is_none_or(|t| !t.edit.dirty()) {
                                        break;
                                    }
                                    if !reader_desktop::edit::can_undo(&rt.state) {
                                        break;
                                    }
                                    reader_desktop::edit::undo(&mut rt.state);
                                }
                                settle(rt);
                            }
                            let idx = rt.state.tabs.iter().position(|t| t.path == second_path).ok_or("second tab vanished")?;
                            let doc_id = rt.state.tabs[idx].doc.as_ref().map(|d| d.id());
                            rt.state.close_tab(idx);
                            settle(rt);
                            if rt.state.tabs.iter().any(|t| t.path == second_path) {
                                return Err("second tab did not close".into());
                            }
                            if let Some(id) = doc_id {
                                if rt.state.edit.thumbs.keys().any(|k| k.doc == id) {
                                    return Err(format!("closed document {id} left thumbnails in s.edit.thumbs"));
                                }
                                if rt.state.staged.keys().any(|k| k.doc == id) {
                                    return Err(format!("closed document {id} left staged tiles in s.staged"));
                                }
                            }
                            needs_render = true;
                        }
                    }
                    Action::OpenCleanEditor => {
                        set_tool(&mut rt.state, Tool::Highlight);
                        set_tool(&mut rt.state, Tool::Select);
                        settle(rt);
                    }
                    Action::MakeDirtyEdit => {
                        reader_desktop::edit::rotate(&mut rt.state, 90);
                        settle(rt);
                        needs_render = true;
                    }
                    Action::UndoEdit => {
                        reader_desktop::edit::undo(&mut rt.state);
                        settle(rt);
                        needs_render = true;
                    }
                    Action::ArmMarkupTool => {
                        set_tool(&mut rt.state, Tool::Highlight);
                        settle(rt);
                    }
                    Action::DisarmMarkupTool => {
                        set_tool(&mut rt.state, Tool::Select);
                        settle(rt);
                    }
                    Action::IdleRest => {
                        idle_rest(&mut rt.state, bug_job.as_deref(), &image_doc)?;
                    }
                    Action::CheckSceneBytes => {
                        check_scene_bytes(&image_doc, bug_job.as_deref())?;
                    }
                }
                if needs_render {
                    render_visible(&mut rt.state)?;
                }
                check_general(&rt.state, bug_job.as_deref(), &image_doc)?;
                Ok(snap(rt))
            })
            .map(drop)
            .map_err(|e| Failure::assert(HOST, e))
    }

    fn close(&self, app: MemoryTrimApp, _ctx: &HostCtx) {
        drop(app);
        reader_core::set_glyph_budget(GLYPH_BUDGET);
    }
}

impl Test for MemoryTrim {
    type State = usize;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo { id: HOST.into(), max_steps: Some(16), bug: Some(BUG.into()), ..Default::default() }
    }
    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, MemoryTrim)
    }
    fn state(&self) -> usize {
        0
    }
    fn choices(&self, _: &World<'_, usize>) -> Vec<Choice<Action>> {
        use Action::*;
        [
            ScrollStep,
            JumpEnd,
            JumpTop,
            OpenSecondTab,
            SwitchTab,
            CloseSecondTab,
            OpenCleanEditor,
            MakeDirtyEdit,
            UndoEdit,
            ArmMarkupTool,
            DisarmMarkupTool,
            IdleRest,
            CheckSceneBytes,
        ]
        .into_iter()
        .map(Choice::exact)
        .collect()
    }
    fn act(&self, w: &mut World<'_, usize>, action: Action) -> Result<(), Failure> {
        *w.state += 1;
        w.send(HOST, action);
        Ok(())
    }
}
