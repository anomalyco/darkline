//! What the app gives back while its window rests (Rune's `on_rest`: when the window goes idle,
//! hidden, minimised or covered), and on Windows while it's minimised.

use crate::app::App;
use reader_core::{Document, PageTheme};
use rune::Tx;
use std::collections::HashMap;
use std::ops::Range;

/// This thread's render caches, then the allocator's free memory back to the system
/// (`ocr::trim_heap`, which ran only when a tab closed or a page was recognised). Nothing shown
/// changes.
pub fn on_rest(s: &mut App, _: &mut Tx) -> bool {
    trim_idle(s);
    false
}

/// Let go of caches and idle editors the resting window cannot show, keeping every visible page
/// (and the pages beside it) resident so nothing redraws and no pixel changes.
pub fn trim_idle(s: &mut App) {
    let _ = trim_idle_to(s, crate::app::REST_RENDER_BUDGET, crate::app::REST_DISPLAY_LIST_BUDGET);
}

fn add_pane(
    keep_pages: &mut Vec<(u64, Range<usize>)>,
    keep_scenes: &mut Vec<(u64, Range<usize>, PageTheme)>,
    keep_docs: &mut Vec<(Document, Range<usize>)>,
    known_visible: &mut bool,
    doc: &Document,
    v: &crate::tab::View,
    fallback_vh: f32,
) {
    let vh = if v.viewport[1] > 0.0 { v.viewport[1] } else { fallback_vh };
    if vh <= 0.0 || v.layout.is_empty() {
        *known_visible = false;
        return;
    }
    let range = v.layout.range(v.scroll[1], v.scroll[1] + vh);
    if !v.layout.arrange.grid() {
        keep_scenes.push((doc.id(), range.clone(), v.page_theme));
    }
    keep_pages.push((doc.id(), range.clone()));
    keep_docs.push((doc.clone(), range));
}

/// Trim idle caches to the given target bytes and return the bytes freed from scenes, display
/// lists and renderer tiles, plus the number of editors dropped.
fn trim_idle_to(s: &mut App, render_target: usize, list_target: usize) -> (usize, usize, usize, usize) {
    let mut keep_pages: Vec<(u64, Range<usize>)> = Vec::new();
    let mut keep_scenes: Vec<(u64, Range<usize>, PageTheme)> = Vec::new();
    let mut keep_docs_owned: Vec<(Document, Range<usize>)> = Vec::new();
    let mut known_visible = true;
    // A resting window keeps every live window's visible pages, scenes and tiles: another
    // window on screen must never lose its caches.
    crate::windows::for_each_window(s, |s| {
        if let Some(tab) = s.tab()
            && let Some(doc) = &tab.doc
        {
            add_pane(&mut keep_pages, &mut keep_scenes, &mut keep_docs_owned, &mut known_visible, doc, &tab.view, s.viewport[1]);
        }
        if crate::split::two(s)
            && let Some((tab, v)) = crate::split::other_view(s)
            && let Some(doc) = &tab.doc
        {
            add_pane(&mut keep_pages, &mut keep_scenes, &mut keep_docs_owned, &mut known_visible, doc, v, s.viewport[1]);
        }
    });
    let keep_list_docs: Vec<(&Document, Range<usize>)> = keep_docs_owned.iter().map(|(d, r)| (d, r.clone())).collect();
    let keep_doc_refs: Vec<&Document> = keep_docs_owned.iter().map(|(d, _)| d).collect();
    let (freed_scenes, freed_lists, freed_tiles) = if known_visible {
        let freed_scenes = s.gpu.as_ref().map_or(0, |g| g.trim_keeping(&keep_scenes));
        let freed_lists = reader_core::trim_display_lists_keeping(&keep_list_docs, list_target);
        let freed_tiles = s.renderer.trim_to(render_target, &keep_pages);
        // Keep a page either side of each visible range hot for selection and next-page reads.
        let mut keep_by_doc: HashMap<u64, Range<usize>> = HashMap::new();
        for (id, r) in &keep_pages {
            keep_by_doc
                .entry(*id)
                .and_modify(|u| {
                    u.start = u.start.min(r.start);
                    u.end = u.end.max(r.end);
                })
                .or_insert_with(|| r.clone());
        }
        for tab in s.all_tabs() {
            let Some(doc) = &tab.doc else { continue };
            let keep = match keep_by_doc.get(&doc.id()) {
                Some(r) => {
                    let n = doc.page_count();
                    let lo = r.start.saturating_sub(1).min(n);
                    let hi = r.end.saturating_add(1).min(n);
                    lo..hi.max(lo)
                }
                None => 0..0,
            };
            doc.trim_page_caches(keep);
        }
        (freed_scenes, freed_lists, freed_tiles)
    } else {
        (0, 0, 0)
    };
    crate::link_preview::trim_cache(s);
    #[cfg(feature = "fs")]
    crate::signatures::trim_cache();
    let mut freed_editors = 0;
    crate::windows::for_each_window(s, |s| {
        if !s.edit.pi.is_busy() {
            s.edit.pi.clear_caches();
        }
        freed_editors += crate::edit::release_clean_editors(s);
    });
    let _ = s.ocr.release_idle_engine(s.all_tabs_empty());
    reader_core::trim_thread_caches();
    if known_visible {
        reader_core::trim_idle_render_caches(&keep_doc_refs);
    }
    crate::ocr::trim_heap();
    if s.trace {
        eprintln!(
            "trace: {:>7.1} ms rest: trimmed scenes {:.1} MB, lists {:.1} MB, tiles {:.1} MB, editors {}",
            crate::app::process_ms(),
            freed_scenes as f64 / 1048576.0,
            freed_lists as f64 / 1048576.0,
            freed_tiles as f64 / 1048576.0,
            freed_editors
        );
        if reader_core::memtag::installed() {
            eprintln!("trace: {:>7.1} ms {}", crate::app::process_ms(), reader_core::memtag::report());
        }
    }
    (freed_scenes, freed_lists, freed_tiles, freed_editors)
}

/// Windows, minimised: the working set goes back to the system (Task Manager's Memory: the paper
/// 128 MB to 1); restoring faults back in only what the view draws. The memory stays committed.
/// Only minimised: a window that's just covered can come back at the next click, and pages
/// trimmed from it would fault back in then (Chromium stopped trimming visible windows for that).
/// Covered, it still draws what changed (Rune's deferred frame), which with every CPU busy can wait
/// 0.1-1.7 s: Windows gives a background process no foreground boost. Unseen while covered: as intended.
#[cfg(windows)]
pub fn on_visibility(_: &mut App, visible: bool, _: &mut Tx) {
    if visible || !minimised() {
        return;
    }
    // SAFETY: empties this process's working set (both sizes -1); takes no pointers.
    #[allow(unsafe_code)]
    unsafe {
        use windows_sys::Win32::System::Memory::SetProcessWorkingSetSizeEx;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        SetProcessWorkingSetSizeEx(GetCurrentProcess(), usize::MAX, usize::MAX, 0);
    }
}

/// Every visible window of this thread (on the UI thread: the app's) is minimised. Invisible
/// helper windows don't count, and one visible normal window keeps the working set.
#[cfg(windows)]
#[allow(unsafe_code)]
fn minimised() -> bool {
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{EnumThreadWindows, IsIconic, IsWindowVisible};
    use windows::core::BOOL;
    unsafe extern "system" fn check(hwnd: HWND, found: LPARAM) -> BOOL {
        // SAFETY: a window this enumeration handed over; `found` is the caller's
        // (any_iconic, any_visible_normal), alive until the enumeration returns.
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() {
                return true.into();
            }
            let state = &mut *(found.0 as *mut (bool, bool));
            if IsIconic(hwnd).as_bool() {
                state.0 = true;
            } else {
                state.1 = true;
                return false.into();
            }
        }
        true.into()
    }
    let mut state = (false, false);
    // SAFETY: enumerates this thread's windows with `check`; `state` outlives the call.
    unsafe {
        let _ = EnumThreadWindows(windows_sys::Win32::System::Threading::GetCurrentThreadId(), Some(check), LPARAM(&mut state as *mut (bool, bool) as isize));
    }
    state.0 && !state.1
}

#[cfg(test)]
mod tests {
    use super::*;
    use reader_core::{Document, TileJob, TileKey};
    use reader_ops::edit::Op;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    fn pdf(n: usize) -> Vec<u8> {
        let content = "0 0 0 rg 10 10 40 40 re f";
        let mut objs = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            format!("<< /Type /Pages /Kids [{}] /Count {n} >>", (0..n).map(|i| format!("{} 0 R", i + 3)).collect::<Vec<_>>().join(" ")),
        ];
        objs.extend((0..n).map(|_| format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] /Contents {} 0 R >>", n + 3)));
        objs.push(format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()));
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut at = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            at.push(out.len());
            out.extend_from_slice(format!("{} 0 obj {o} endobj\n", i + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", at.len() + 1).as_bytes());
        for off in at {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(format!("trailer << /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
        out
    }

    fn app_with_pages(n: usize) -> App {
        let doc = Document::from_bytes(pdf(n), None).expect("open pdf");
        let sizes = Arc::new(doc.page_sizes_quick(&[]).0);
        let mut s = crate::app::init_headless();
        s.tabs.clear();
        s.split = None;
        s.edit = Default::default();
        s.viewport = [400.0, 320.0];
        s.canvas = [400.0, 320.0];
        s.scale = 1.0;
        let mut tab = crate::tab::Tab::new(1, PathBuf::from("rest.pdf"));
        tab.doc = Some(doc);
        tab.view.layout = crate::layout::Layout::new(sizes, 1.0, [400.0, 320.0], 1.0);
        (tab.view.placed, tab.view.viewport) = (true, [400.0, 320.0]);
        tab.view.apply_scroll([400.0, 320.0], 1.0);
        s.tabs = vec![tab];
        s.active = 0;
        s
    }

    #[test]
    fn configure_budgets_bounds_core_caches() {
        let _app = crate::app::init_headless();
        assert_eq!(reader_core::glyph_budget(), crate::app::GLYPH_BUDGET);
        assert!(reader_core::glyph_budget() < usize::MAX);
    }

    #[test]
    fn clean_editor_released_only_when_idle() {
        let mut s = app_with_pages(1);
        crate::edit::editor_at(&mut s, 0).expect("editor");
        let rev = s.tabs[0].edit.rev();
        assert!(crate::edit::can_release_clean_editor(&s, 0));
        assert!(crate::edit::release_clean_editor(&mut s, 0));
        assert!(s.tabs[0].edit.editor.is_none());
        assert_eq!(s.tabs[0].edit.rev(), rev);

        let mut s = app_with_pages(1);
        crate::edit::editor_at(&mut s, 0).expect("editor");
        s.tabs[0].edit.editor.as_mut().unwrap().doc.apply(Op::Rotate { pages: vec![0], degrees: 90, absolute: false }).unwrap();
        assert!(s.tabs[0].edit.dirty());
        assert!(!crate::edit::release_clean_editor(&mut s, 0));
        assert!(s.tabs[0].edit.editor.is_some());

        let mut s = app_with_pages(1);
        crate::edit::editor_at(&mut s, 0).expect("editor");
        {
            let ed = s.tabs[0].edit.editor.as_mut().unwrap();
            ed.doc.apply(Op::Rotate { pages: vec![0], degrees: 90, absolute: false }).unwrap();
            ed.doc.undo().unwrap();
        }
        assert!(!s.tabs[0].edit.dirty());
        assert!(s.tabs[0].edit.editor.as_ref().unwrap().doc.can_redo());
        assert!(!crate::edit::release_clean_editor(&mut s, 0));

        let mut s = app_with_pages(1);
        crate::edit::editor_at(&mut s, 0).expect("editor");
        s.edit.mk.tool = crate::edit::markup::Tool::Highlight;
        assert!(!crate::edit::release_clean_editor(&mut s, 0));

        let mut s = app_with_pages(1);
        crate::edit::editor_at(&mut s, 0).expect("editor");
        s.edit.cr.size_open = true;
        assert!(!crate::edit::release_clean_editor(&mut s, 0));
    }

    #[test]
    fn trim_idle_keeps_visible_pages_and_shown_tiles() {
        let mut s = app_with_pages(8);
        // Keep the background GPU scene worker from dropping recorded lists mid-test.
        s.gpu = None;
        crate::tiles::sync(&mut s);
        let doc = s.tabs[0].doc.clone().unwrap();
        let id = doc.id();
        let (keep, theme, layout) = {
            let tab = &s.tabs[0];
            let v = &tab.view;
            (v.layout.range(v.scroll[1], v.scroll[1] + v.viewport[1]), v.page_theme, v.layout.clone())
        };
        assert!(!keep.is_empty() && keep.end < 8);
        let pages: Vec<TileJob> = (0..8)
            .map(|p| TileJob { doc: doc.clone(), key: crate::tiles::preview_key(&layout, id, p, doc.layer_generation()).with_theme(theme) })
            .collect();
        s.renderer.want(pages);
        assert!(s.renderer.wait_idle(Duration::from_secs(5)));
        s.renderer.want(Vec::new());
        // Whole-page previews draw directly without recording lists; populate one visible and one
        // off-screen display list explicitly so the test does not rely on other tests' entries.
        let opts = reader_core::display::ListOptions::default();
        assert!(doc.display_list(keep.start, 1.0, opts).is_some(), "visible page records a list");
        assert!(doc.display_list(7, 1.0, opts).is_some(), "off-screen page records a list");
        let before_bytes = s.renderer.stats().bytes;
        assert!(before_bytes > 0);
        let before_tiles: Vec<(TileKey, u32, u32, u32, u32, bool)> =
            s.tiles.iter().map(|(k, sh)| (*k, sh.x, sh.y, sh.w, sh.h, sh.provisional)).collect();
        assert!(!before_tiles.is_empty(), "visible tiles are shown before resting");

        trim_idle(&mut s);
        assert_eq!(s.tiles.len(), before_tiles.len());
        for (k, x, y, w, h, provisional) in &before_tiles {
            let sh = s.tiles.get(k).expect("trim_idle keeps shown tiles");
            assert_eq!((sh.x, sh.y, sh.w, sh.h, sh.provisional), (*x, *y, *w, *h, *provisional));
        }

        let (_, freed_lists, freed_tiles, _) = trim_idle_to(&mut s, 0, 0);
        assert!(freed_tiles > 0, "off-screen renderer tiles are trimmed");
        assert_eq!(s.renderer.stats().bytes + freed_tiles, before_bytes);
        assert!(freed_lists > 0, "off-screen display lists are trimmed");
        assert!(reader_core::display_list_usage().0 > 0, "visible display lists stay resident");
        assert_eq!(s.tiles.len(), before_tiles.len());
        for (k, x, y, w, h, provisional) in &before_tiles {
            let sh = s.tiles.get(k).expect("trimmed tiles keep shown tiles");
            assert_eq!((sh.x, sh.y, sh.w, sh.h, sh.provisional), (*x, *y, *w, *h, *provisional));
        }
    }
}
