//! Editing a document's own content through the edit session (the desktop's operations, each one
//! undo step, journaled): a page's text runs edited in place, the images it draws moved, resized,
//! removed or added, its pages turned, removed, reordered or extracted to a new file, blank pages
//! inserted, and text stamped on pages (the desktop's Stamp).
//!
//! Text is edited within PDF's limits (reader-ops' edit/text.rs): one run (a text showing
//! operator) at a time, no reflow; what the run's font lacks is set in the standard font matching
//! it (Times, Helvetica, Courier), which a check and the edit report; a character in neither (most
//! scripts but Latin, unless the run's own embedded font has it) is refused, nothing changed.

use super::*;
use reader_ops::edit::page_images::{self, PageImage};
use reader_ops::edit::picture::ImageData;
use reader_ops::edit::text;
use reader_ops::edit::{Anchor, StampFont, StampSpec, stamp_labels};
use reader_core::{CancelToken, Query, SearchOptions};
use reader_export::replace;
use std::ptr;

/// A run of a page's text: one text showing operator.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ReaderTextRun {
    /// What reader_edit_set_text takes.
    pub index: u32,
    /// Page space.
    pub rect: ReaderRect,
    /// Its font size, in points.
    pub size: f32,
    /// 1 when it can be edited; else `blocked` says why.
    pub editable: u32,
    /// Its text, its font's name (without a subset's tag), and why it can't be edited: offsets and
    /// lengths into reader_runs_strings.
    pub text_offset: u32,
    pub text_len: u32,
    pub font_offset: u32,
    pub font_len: u32,
    pub blocked_offset: u32,
    pub blocked_len: u32,
}

/// Text runs (reader_edit_text_runs). Opaque.
pub struct ReaderRuns {
    items: Vec<ReaderTextRun>,
    strings: Vec<u8>,
}

/// How a run would be (or was) set to a text.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ReaderTextSetting {
    /// The font that sets the characters the run's font lacks (`Liberation Sans`: one drawn to
    /// its widths, or of its kind, or the system's for their script), NUL-terminated; empty when
    /// the run's face has them all (the system's copy of it counts as its own).
    pub substitute: [c_char; 32],
    /// The distinct characters set in another font: say so, as the desktop does.
    pub substituted: u32,
    /// The distinct characters no font has: reader_edit_set_text refuses such a text
    /// (READER_STATUS_UNSUPPORTED).
    pub refused: u32,
}

/// An image a page draws.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ReaderPageImage {
    /// Its place among the images the page draws, in drawing order (what the calls take).
    pub index: u32,
    /// Page space: its bounding box.
    pub rect: ReaderRect,
    /// Page space: where it can go without a clip around it cutting it off.
    pub room: ReaderRect,
    /// 1 when it can be moved and resized; 0: only removed (drawn by a pattern, a form, skewed).
    pub movable: u32,
    /// 1 when it was added by an editor (this one or the desktop).
    pub added: u32,
}

fn rect(r: [f64; 4]) -> ReaderRect {
    ReaderRect { x0: r[0] as f32, y0: r[1] as f32, x1: r[2] as f32, y1: r[3] as f32 }
}

fn rect_arg(r: ReaderRect) -> Result<[f64; 4], Fail> {
    finite(&[r.x0, r.y0, r.x1, r.y1])?;
    Ok([r.x0.min(r.x1) as f64, r.y0.min(r.y1) as f64, r.x0.max(r.x1) as f64, r.y0.max(r.y1) as f64])
}

/// Page indices the caller passes (at most MAX_PAGES), each a page of the session's document.
unsafe fn pages_arg(s: &Session, pages: *const u32, count: usize) -> Result<Vec<usize>, Fail> {
    if pages.is_null() || count == 0 || count > MAX_PAGE_LIST {
        return Err(bad("no pages (or too many)"));
    }
    // SAFETY: `count` indices at `pages`, the caller's.
    unsafe { std::slice::from_raw_parts(pages, count) }.iter().map(|&p| s.page(p)).collect()
}

/// A page list's most entries (a document's pages, duplicated a few times over).
const MAX_PAGE_LIST: usize = 1 << 20;

/// The page's text runs that touch `area` (page space; a point is an area of no size), topmost
/// (drawn last) first, blank ones left out (free them with reader_runs_free).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_text_runs(edit: *const ReaderEdit, page: u32, area: ReaderRect, runs: *mut *mut ReaderRuns) -> ReaderStatus {
    call(|| unsafe {
        let a = rect_arg(area)?;
        let list = session(edit, ptr::null_mut(), |s| {
            let p = s.page(page)?;
            Ok(text::runs(&s.doc, p)?)
        })?;
        let mut r = ReaderRuns { items: Vec::new(), strings: Vec::new() };
        let put = |t: &str, strings: &mut Vec<u8>| {
            let at = strings.len() as u32;
            strings.extend_from_slice(t.as_bytes());
            (at, t.len() as u32)
        };
        // Within a point of it: a tap's slack.
        for run in list.iter().rev().filter(|x| !x.text.trim().is_empty() && x.rect[0] - 1.0 <= a[2] && a[0] <= x.rect[2] + 1.0 && x.rect[1] - 1.0 <= a[3] && a[1] <= x.rect[3] + 1.0) {
            let (text_offset, text_len) = put(&run.text, &mut r.strings);
            let (font_offset, font_len) = put(&run.font, &mut r.strings);
            let (blocked_offset, blocked_len) = put(run.blocked.as_deref().unwrap_or(""), &mut r.strings);
            r.items.push(ReaderTextRun { index: run.index as u32, rect: rect(run.rect), size: run.size as f32, editable: run.blocked.is_none() as u32, text_offset, text_len, font_offset, font_len, blocked_offset, blocked_len });
        }
        out(runs, Box::into_raw(Box::new(r)))
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_runs_items(runs: *const ReaderRuns, count: *mut usize) -> *const ReaderTextRun {
    // SAFETY: from reader_edit_text_runs, not yet freed.
    get(ptr::null(), || unsafe { runs.as_ref() }.map_or(ptr::null(), |r| unsafe { slice_out(&r.items, count) }))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_runs_strings(runs: *const ReaderRuns, len: *mut usize) -> *const u8 {
    // SAFETY: from reader_edit_text_runs, not yet freed.
    get(ptr::null(), || unsafe { runs.as_ref() }.map_or(ptr::null(), |r| unsafe { slice_out(&r.strings, len) }))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_runs_free(runs: *mut ReaderRuns) {
    if !runs.is_null() {
        // SAFETY: from reader_edit_text_runs, freed once.
        drop(unsafe { Box::from_raw(runs) });
    }
}

/// How run `index` of page `p` would be set to `t`.
fn check(s: &Session, p: usize, index: u32, t: &str) -> Result<ReaderTextSetting, Fail> {
    let cov = text::coverage_for(&s.doc, p, index as usize, t, text::Search::Full)?;
    let substituted = cov.fallbacks.iter().map(|f| f.chars.len()).sum::<usize>();
    let mut out = ReaderTextSetting { substituted: substituted as u32, refused: cov.refused.len() as u32, ..Default::default() };
    if let Some(f) = cov.fallbacks.first() {
        // Whole characters only, within the field (its last byte the terminator).
        let mut end = f.font.len().min(31);
        while !f.font.is_char_boundary(end) {
            end -= 1;
        }
        for (o, b) in out.substitute.iter_mut().zip(f.font[..end].bytes()) {
            *o = b as c_char;
        }
    }
    Ok(out)
}

/// What setting run `index` of page `page` to `text` (UTF-8) would do, changing nothing: as the
/// person types, to say a standard font stands in, or that a character can't be set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_check_text(edit: *const ReaderEdit, page: u32, index: u32, text: *const c_char, setting: *mut ReaderTextSetting) -> ReaderStatus {
    call(|| unsafe {
        let t = self::text_of(text)?;
        let r = session(edit, ptr::null_mut(), |s| check(s, s.page(page)?, index, &t))?;
        out(setting, r)
    })
}

unsafe fn text_of(t: *const c_char) -> Result<String, Fail> {
    let t = unsafe { super::text(t) }?.ok_or_else(|| bad("no text"))?;
    if t.len() > 64 << 10 {
        return Err(bad("the text is too long"));
    }
    Ok(t)
}

/// Set run `index` of page `page` to `text` (UTF-8), one undo step: the glyphs kept as they were,
/// the changed part in the run's font, what it lacks in a standard font (`setting`, may be null,
/// says which). READER_STATUS_UNSUPPORTED, nothing changed, when a character is in neither.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_set_text(edit: *mut ReaderEdit, page: u32, index: u32, text: *const c_char, setting: *mut ReaderTextSetting, state: *mut ReaderEditState) -> ReaderStatus {
    call(|| unsafe {
        let t = self::text_of(text)?;
        let r = session(edit, state, |s| {
            let p = s.page(page)?;
            let c = check(s, p, index, &t)?;
            if c.refused > 0 {
                return Err(Fail(ReaderStatus::Unsupported, "the text has characters no font the editor has can set".into()));
            }
            s.apply(vec![Op::EditText { page: p, index: index as usize, text: t, font: None, size: None, color: None }])?;
            Ok(c)
        })?;
        if !setting.is_null() {
            out(setting, r)?;
        }
        Ok(())
    })
}

/// A match reader_edit_replace didn't replace: its page, its caret range there (as reader_search
/// gives a hit's) and why, in kind (READER_REFUSED_*).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ReaderRefusal {
    pub page: u32,
    pub start: u32,
    pub end: u32,
    pub kind: u32,
}

/// Why a match wasn't replaced, in kind (ReaderRefusal::kind).
pub const READER_REFUSED_OTHER: u32 = 0;
/// Its line would change: a run continues its words, or the new text would reach one.
pub const READER_REFUSED_LAYOUT: u32 = 1;
/// It runs over more than one line.
pub const READER_REFUSED_LINES: u32 = 2;
/// It runs over several runs (styles, fonts).
pub const READER_REFUSED_STYLES: u32 = 3;
/// Its text can't be edited yet (turned, right to left, an unusual font).
pub const READER_REFUSED_TEXT: u32 = 4;

/// Replace `query`'s matches (UTF-8, with READER_SEARCH_* `flags`) with `with` (UTF-8), as the
/// desktop's find bar and agents do (reader-export's replace: a paragraph set anew, else the
/// match's run; refused, with its kind, what can't be edited cleanly): every match in the
/// document, or with `page` 0 or more only the match at caret range `start`..`end` of that page
/// (a hit as reader_search gives it). One undo step. `replaced` (may be null) is how many were;
/// the matches refused, up to `capacity` of them, go into `refused` (may be null), and how many
/// there were into `refused_count` (may be null). READER_STATUS_INVALID_ARGUMENT, nothing changed:
/// no match, or more than 2,000.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn reader_edit_replace(
    edit: *mut ReaderEdit,
    query: *const c_char,
    flags: u32,
    page: i32,
    start: u32,
    end: u32,
    with: *const c_char,
    replaced: *mut u32,
    refused: *mut ReaderRefusal,
    capacity: usize,
    refused_count: *mut usize,
    state: *mut ReaderEditState,
) -> ReaderStatus {
    call(|| unsafe {
        let q = text_arg(query, "the query")?.ok_or_else(|| bad("no query"))?.to_string();
        let with = super::text(with)?.unwrap_or_default();
        if with.len() > 64 << 10 {
            return Err(bad("the text is too long"));
        }
        let opts = SearchOptions { case_sensitive: flags & READER_SEARCH_CASE_SENSITIVE != 0, whole_word: flags & READER_SEARCH_WHOLE_WORD != 0, ignore_diacritics: flags & READER_SEARCH_IGNORE_DIACRITICS != 0, regex: flags & READER_SEARCH_REGEX != 0 };
        Query::new(&q, opts).map_err(|e| bad(&format!("the query: {e}")))?;
        let (n, list) = session(edit, state, |s| {
            let view = s.preview()?;
            let rect64 = |r: &reader_core::Rect| [r.x0 as f64, r.y0 as f64, r.x1 as f64, r.y1 as f64];
            let mut hits = Vec::new();
            if page >= 0 {
                let p = s.page(page as u32)?;
                let tp = view.text_page(p)?;
                let (a, b) = (start as usize, (end as usize).min(tp.chars.len()));
                if a < b {
                    hits.push(replace::Match { page: p, start: a, end: b, rects: tp.range_rects(a..b).iter().map(rect64).collect() });
                }
            } else {
                view.search(&q, opts, 0..view.page_count(), &CancelToken::new(), |p, found| {
                    hits.extend(found.into_iter().map(|h| replace::Match { page: p, start: h.start, end: h.end, rects: h.rects.iter().map(rect64).collect() }));
                    hits.len() <= replace::MOST
                })?;
            }
            if hits.is_empty() || hits.len() > replace::MOST {
                return Err(bad(&format!("replace needs a match that's found: 1 to {}", replace::MOST)));
            }
            s.writable()?;
            let before = s.doc.history().len();
            let done = match replace::replace(&mut s.doc, &view, &hits, &with, &CancelToken::new()) {
                Ok(d) => d,
                Err(e) => {
                    // All or nothing: what it applied goes again.
                    let added = s.doc.history().len() - before;
                    if added > 0 {
                        let _ = s.doc.undo_many(added);
                        s.doc.forget_redo();
                    }
                    return Err(e.into());
                }
            };
            s.adopt(before);
            let kind = |k: replace::Refused| match k {
                replace::Refused::Layout => READER_REFUSED_LAYOUT,
                replace::Refused::Lines => READER_REFUSED_LINES,
                replace::Refused::Styles => READER_REFUSED_STYLES,
                replace::Refused::Text => READER_REFUSED_TEXT,
                replace::Refused::Other => READER_REFUSED_OTHER,
            };
            let list: Vec<ReaderRefusal> = done.refused.iter().map(|r| {
                let h = &hits[r.index];
                ReaderRefusal { page: h.page as u32, start: h.start as u32, end: h.end as u32, kind: kind(r.kind) }
            }).collect();
            Ok((done.replaced, list))
        })?;
        if let Some(o) = replaced.as_mut() {
            *o = n as u32;
        }
        if let Some(o) = refused_count.as_mut() {
            *o = list.len();
        }
        if !refused.is_null() {
            // SAFETY: `capacity` records writable at `refused`, the caller's.
            ptr::copy_nonoverlapping(list.as_ptr(), refused, list.len().min(capacity));
        }
        Ok(())
    })
}

fn image_of(i: &PageImage) -> ReaderPageImage {
    ReaderPageImage { index: i.index as u32, rect: rect(i.rect), room: rect(i.room), movable: i.fixed.is_none() as u32, added: i.added.is_some() as u32 }
}

/// The images page `page` draws, in drawing order (the topmost last): up to `capacity` copied into
/// `out` (may be null to ask how many); returns how many there are (0 on a failure).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_page_images(edit: *const ReaderEdit, page: u32, out: *mut ReaderPageImage, capacity: usize) -> usize {
    let mut n = 0;
    let _ = call(|| unsafe {
        session(edit, ptr::null_mut(), |s| {
            let list: Vec<ReaderPageImage> = page_images::list(&s.doc, s.page(page)?)?.iter().map(image_of).collect();
            n = list.len();
            copy_out(&list, out, capacity);
            Ok(())
        })
    });
    n
}

/// The topmost image page `page` draws under `x`, `y` (page space) in `index`, or -1.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_image_at(edit: *const ReaderEdit, page: u32, x: f32, y: f32, index: *mut i32) -> ReaderStatus {
    call(|| unsafe {
        finite(&[x, y])?;
        let (x, y) = (x as f64, y as f64);
        let i = session(edit, ptr::null_mut(), |s| {
            let list = page_images::list(&s.doc, s.page(page)?)?;
            Ok(list.iter().rev().find(|i| x >= i.rect[0] && x <= i.rect[2] && y >= i.rect[1] && y <= i.rect[3]).map_or(-1, |i| i.index as i32))
        })?;
        out(index, i)
    })
}

/// Image `index` of page `page` (and its op's target: the added image's id, or its index).
fn image(s: &Session, page: u32, index: u32) -> Result<(usize, PageImage), Fail> {
    let p = s.page(page)?;
    let i = page_images::list(&s.doc, p)?.into_iter().find(|i| i.index == index as usize).ok_or_else(|| bad("there's no such image on the page"))?;
    Ok((p, i))
}

/// Move or resize image `index` of page `page` to fill `rect` (page space), one undo step.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_move_image(edit: *mut ReaderEdit, page: u32, index: u32, rect: ReaderRect, state: *mut ReaderEditState) -> ReaderStatus {
    call(|| unsafe {
        let r = rect_arg(rect)?;
        if r[2] - r[0] < 1.0 || r[3] - r[1] < 1.0 {
            return Err(bad("an image needs a size"));
        }
        session(edit, state, |s| {
            let (p, i) = image(s, page, index)?;
            if let Some(why) = &i.fixed {
                return Err(Fail(ReaderStatus::Unsupported, why.clone()));
            }
            let op = match i.added {
                Some(id) => Op::MoveImage { page: p, id, rect: r },
                None => Op::MovePageImage { page: p, index: i.index, rect: r },
            };
            s.apply(vec![op])
        })
    })
}

/// Remove image `index` of page `page`, one undo step.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_delete_image(edit: *mut ReaderEdit, page: u32, index: u32, state: *mut ReaderEditState) -> ReaderStatus {
    call(|| unsafe {
        session(edit, state, |s| {
            let (p, i) = image(s, page, index)?;
            let op = match i.added {
                Some(id) => Op::RemoveImage { page: p, id },
                None => Op::RemovePageImage { page: p, index: i.index },
            };
            s.apply(vec![op])
        })
    })
}

/// The most an added image's file may be.
const MAX_IMAGE: usize = 64 << 20;

/// Add an image (`len` bytes of a PNG or JPEG file at `data`) to page `page`, filling `rect`
/// (page space; keep the image's aspect, the caller's), one undo step.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_add_image(edit: *mut ReaderEdit, page: u32, rect: ReaderRect, data: *const u8, len: usize, state: *mut ReaderEditState) -> ReaderStatus {
    call(|| unsafe {
        let r = rect_arg(rect)?;
        if data.is_null() || len == 0 || len > MAX_IMAGE {
            return Err(bad("the image is missing or too large"));
        }
        // SAFETY: `len` bytes at `data`, the caller's.
        let bytes = std::slice::from_raw_parts(data, len).to_vec();
        let name = if bytes.starts_with(&[0xff, 0xd8]) {
            "image.jpg"
        } else if bytes.starts_with(b"\x89PNG") {
            "image.png"
        } else {
            return Err(bad("the image isn't a PNG or a JPEG"));
        };
        if r[2] - r[0] < 1.0 || r[3] - r[1] < 1.0 {
            return Err(bad("an image needs a size"));
        }
        let image = ImageData { name: name.into(), bytes: std::sync::Arc::new(bytes) };
        session(edit, state, |s| {
            let p = s.page(page)?;
            let (id, _) = annots::stamp();
            s.apply(vec![Op::AddImage { page: p, rect: r, image, id, opts: Default::default() }])
        })
    })
}

/// Turn pages `pages` (`count` indices) by `degrees` clockwise (a multiple of 90), one undo step.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_rotate_pages(edit: *mut ReaderEdit, pages: *const u32, count: usize, degrees: i32, state: *mut ReaderEditState) -> ReaderStatus {
    call(|| unsafe {
        if degrees % 90 != 0 {
            return Err(bad("pages turn by a multiple of 90 degrees"));
        }
        session(edit, state, |s| {
            let mut ps = pages_arg(s, pages, count)?;
            ps.sort_unstable();
            ps.dedup();
            s.apply(vec![Op::Rotate { pages: ps, degrees: degrees.rem_euclid(360), absolute: false }])
        })
    })
}

/// The document's pages as they'll be: `count` indices of its pages now, in their new order (a
/// page left out is removed; one given twice is duplicated), one undo step. reader_edit_page_map
/// then says where each page came from.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_set_pages(edit: *mut ReaderEdit, order: *const u32, count: usize, state: *mut ReaderEditState) -> ReaderStatus {
    call(|| unsafe {
        session(edit, state, |s| {
            let ps = pages_arg(s, order, count)?;
            let all = s.doc.picks();
            let picks = ps.iter().map(|&p| all[p]).collect();
            s.apply(vec![Op::SetPages { picks, options: Default::default() }])
        })
    })
}

/// Stamp positions (reader_edit_add_stamp), the desktop's Stamp: at an edge or a corner of the
/// page, 28 points in, or across its middle at 45 degrees as a watermark.
pub const READER_STAMP_TOP_LEFT: u32 = 0;
pub const READER_STAMP_TOP: u32 = 1;
pub const READER_STAMP_TOP_RIGHT: u32 = 2;
pub const READER_STAMP_LEFT: u32 = 3;
pub const READER_STAMP_CENTER: u32 = 4;
pub const READER_STAMP_RIGHT: u32 = 5;
pub const READER_STAMP_BOTTOM_LEFT: u32 = 6;
pub const READER_STAMP_BOTTOM: u32 = 7;
pub const READER_STAMP_BOTTOM_RIGHT: u32 = 8;
pub const READER_STAMP_WATERMARK: u32 = 9;

/// Stamp `text` on pages `pages` (`count` indices) at `place` (READER_STAMP_*), as the desktop's
/// Stamp does: bold Helvetica in `style`'s colour and opacity, its width the size in points (the
/// desktop's: 36 at opacity 0.6 at an edge, 72 at 0.25 as a watermark), drawn into the pages'
/// content, not an annotation. `{page}` (its number), `{pages}` (the count) and `{file}` (the
/// file's name, opened from a path; else nothing) are filled in on each page. One undo step.
/// READER_STATUS_INVALID_ARGUMENT for a character the standard fonts can't show (they have
/// Western European text only), nothing changed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_add_stamp(edit: *mut ReaderEdit, pages: *const u32, count: usize, text: *const c_char, place: u32, style: *const ReaderMarkupStyle, state: *mut ReaderEditState) -> ReaderStatus {
    call(|| unsafe {
        const EDGES: [Anchor; 9] = [Anchor::TopLeft, Anchor::Top, Anchor::TopRight, Anchor::Left, Anchor::Center, Anchor::Right, Anchor::BottomLeft, Anchor::Bottom, Anchor::BottomRight];
        // The desktop's: its Stamp at an edge, or as a watermark (stamps.rs `spec`).
        let (anchor, rotate) = match place {
            READER_STAMP_WATERMARK => (Anchor::Center, 45.0),
            p => (*EDGES.get(p as usize).ok_or_else(|| bad("no such stamp place"))?, 0.0),
        };
        let st = style.as_ref().copied().ok_or_else(|| bad("no style"))?;
        finite(&[st.color[0], st.color[1], st.color[2], st.opacity, st.width])?;
        if !(st.width > 0.0 && st.width < 2000.0) {
            return Err(bad("a stamp's size is in points, above 0 and under 2000"));
        }
        let t = text_arg(text, "the stamp's text")?.map(str::trim).filter(|t| !t.is_empty()).ok_or_else(|| bad("a stamp needs its text"))?;
        if t.len() > MAX_STAMP_TEXT {
            return Err(bad("a stamp's text is too long"));
        }
        session(edit, state, |s| {
            let mut ps = pages_arg(s, pages, count)?;
            ps.sort_unstable();
            ps.dedup();
            let items = stamp_labels(t, &ps, s.doc.page_count(), &s.file_stem());
            let spec = StampSpec { font: StampFont::HelveticaBold, size: st.width as f64, color: st.color.map(|c| c.clamp(0.0, 1.0) as f64), opacity: st.opacity.clamp(0.0, 1.0) as f64, rotate, anchor, margin: 28.0, offset: (0.0, 0.0), under: false, face: None, origin: None, invisible: false, letter_spacing: 0.0, ocg: None, artifact_subtype: None };
            s.apply(vec![Op::Stamp { items, spec }])
        })
    })
}

/// A stamp's text's most bytes (a line of a few words, on every page).
const MAX_STAMP_TEXT: usize = 4096;

/// A page's largest side, in points: PDF's limit (ISO 32000-2, annex C).
const MAX_PAGE_SIDE: f32 = 14_400.0;

/// A blank page after page `after` (-1: before the first), `width` by `height` points; both 0:
/// the size of page `after` as shown (the first page's for -1), as the desktop's Insert blank page.
/// One undo step; reader_edit_page_map then has -1 for it (new).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_insert_blank_page(edit: *mut ReaderEdit, after: i32, width: f32, height: f32, state: *mut ReaderEditState) -> ReaderStatus {
    call(|| unsafe {
        finite(&[width, height])?;
        let ok = |v: f32| v > 0.0 && v <= MAX_PAGE_SIDE;
        let size = match (width, height) {
            (0.0, 0.0) => None,
            (w, h) if ok(w) && ok(h) => Some([w as f64, h as f64]),
            _ => return Err(bad("a page's width and height are points, above 0 and at most 14 400 (or both 0: its neighbour's)")),
        };
        session(edit, state, |s| {
            let n = s.doc.page_count();
            if after < -1 || after >= n as i32 {
                return Err(Fail(ReaderStatus::PageOutOfRange, format!("page {after} is out of range (the document has {n} pages; -1 inserts before the first)")));
            }
            let [w, h] = match size {
                Some(sz) => sz,
                None => s.page_size(after.max(0) as usize)?,
            };
            let source = s.add_source(reader_ops::edit::blank_pdf(w, h))?;
            let mut picks = s.doc.picks();
            picks.insert((after + 1) as usize, Pick { source, page: 0, rotate: 0 });
            s.apply(vec![Op::SetPages { picks, options: Default::default() }])
        })
    })
}

/// Every page of a PDF file before page `at` (0: before the first; the page count: after the last),
/// as the desktop's Insert pages from a file: `path` (UTF-8), or with `path` null `fd` (open for
/// reading, read whole now; the caller closes its own), with `password` (`password_len` UTF-8
/// bytes; null: none) for one that's encrypted. One undo step; reader_edit_page_map then has -1 for
/// each page it added. The file is kept with the edits as its bytes (a recovery doesn't need it
/// again); an encrypted one turns the journal off, as any encrypted document does.
/// READER_STATUS_PASSWORD_NEEDED or _WRONG for an encrypted file without its password, nothing
/// changed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_insert_file(edit: *mut ReaderEdit, path: *const c_char, fd: c_int, password: *const u8, password_len: usize, at: u32, state: *mut ReaderEditState) -> ReaderStatus {
    call(|| unsafe {
        let password = password_arg(password, password_len)?;
        let bytes = match text_arg(path, "the path")? {
            Some(p) => std::fs::read(p).map_err(|e| Fail(ReaderStatus::Io, format!("{p}: {e}")))?,
            None => read_fd(fd)?,
        };
        session(edit, state, |s| {
            let n = s.doc.page_count();
            if at as usize > n {
                return Err(Fail(ReaderStatus::PageOutOfRange, format!("page {at} is out of range (the document has {n} pages; {n} inserts after the last)")));
            }
            let (source, pages) = s.add_file(bytes, password)?;
            let mut picks = s.doc.picks();
            picks.splice(at as usize..at as usize, (0..pages).map(|page| Pick { source, page, rotate: 0 }));
            s.apply(vec![Op::SetPages { picks, options: Default::default() }])
        })
    })
}

/// The whole of the caller's open descriptor `fd`, from its start (duplicated, read, closed here).
fn read_fd(fd: c_int) -> Result<Vec<u8>, Fail> {
    use std::io::{Read, Seek, SeekFrom};
    let io = |e: std::io::Error| Fail(ReaderStatus::Io, format!("file descriptor {fd}: {e}"));
    let mut file = dup(fd)?;
    file.seek(SeekFrom::Start(0)).map_err(io)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(io)?;
    Ok(bytes)
}

/// A new document of pages `pages` (`count` indices, in this order) as edited now: `path`
/// (UTF-8), or with `path` null `fd` (open for writing, emptied first). The session's own document
/// doesn't change.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_extract_pages(edit: *const ReaderEdit, pages: *const u32, count: usize, path: *const c_char, fd: c_int) -> ReaderStatus {
    call(|| unsafe {
        let path = text_arg(path, "the path")?.map(std::path::PathBuf::from);
        let bytes = session(edit, ptr::null_mut(), |s| {
            let ps = pages_arg(s, pages, count)?;
            let all = s.doc.picks();
            let mut doc = s.doc.clone();
            doc.apply(Op::SetPages { picks: ps.iter().map(|&p| all[p]).collect(), options: Default::default() })?;
            Ok(doc.to_bytes(&SaveOptions::default())?)
        })?;
        match path {
            Some(p) => crate::scan::durable(&p, &bytes),
            None => crate::scan::write_fd(fd, &bytes),
        }
    })
}
