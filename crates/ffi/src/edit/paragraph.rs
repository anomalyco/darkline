//! Paragraphs of a page's text edited as the desktop edits them (reader-ops' edit/text/block.rs):
//! the page's blocks told (reading mode's, each checked as a paragraph's edit, those that aren't
//! saying why), a paragraph opened for typing with each keystroke's text set anew a line at a time
//! as the edit will set it (its carets, where each line's baseline is, and its glyphs drawn into
//! the app's pixels), then set as one undo step: the text below pushed down where it grows, or,
//! where that doesn't fit, set smaller or over what's below; one made a line or more shorter
//! offering to close up the space it left.

use super::*;
use reader_ops::edit::text::{self, Grow};
use std::ptr;

/// A block of a page's text.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ReaderTextBlock {
    /// Page space: the box its lines make.
    pub rect: ReaderRect,
    /// Its lines' boxes (page space, top to bottom): reader_text_blocks_lines from `lines_offset`.
    pub lines_offset: u32,
    pub lines_count: u32,
    /// Its type's size (page points), and its font's name (offset and length into
    /// reader_text_blocks_strings).
    pub size: f32,
    pub font_offset: u32,
    pub font_len: u32,
    /// 1 when it's edited as a paragraph (reader_paragraph_open); else `why` says why it's edited a
    /// line at a time (offset and length into reader_text_blocks_strings).
    pub editable: u32,
    pub why_offset: u32,
    pub why_len: u32,
}

/// A block split or joined by hand (reader_edit_text_blocks): READER_BLOCK_SPLIT before its line
/// whose top-left is `x, y` (page space), or READER_BLOCK_JOIN with the block above, where its first
/// line's top-left is.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ReaderBlockManual {
    pub kind: u32,
    pub x: f32,
    pub y: f32,
}

pub const READER_BLOCK_SPLIT: u32 = 0;
pub const READER_BLOCK_JOIN: u32 = 1;

/// A page's blocks (reader_edit_text_blocks). Opaque.
pub struct ReaderTextBlocks {
    items: Vec<ReaderTextBlock>,
    lines: Vec<ReaderRect>,
    strings: Vec<u8>,
}

/// A paragraph being edited (reader_paragraph_open), worked out once: each keystroke's preview
/// sets only its text. Opaque; one thread at a time.
pub struct ReaderParagraph {
    editing: text::Editing,
    /// The last preview, and its carets by UTF-16 code unit.
    preview: Option<text::Preview>,
    carets: Vec<ReaderParagraphCaret>,
}

/// Where the caret goes at a code unit boundary of the text previewed: x and its line's baseline
/// (page space).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ReaderParagraphCaret {
    pub x: f32,
    pub baseline: f32,
}

/// What a paragraph's text as typed would do (reader_paragraph_preview).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ReaderParagraphInfo {
    /// Page space: the area reader_paragraph_draw draws in (the lines set anew, and the text below
    /// pushed down); empty when nothing changes.
    pub rect: ReaderRect,
    /// 1 when it's too long for the room it can make below it: drawn over what's there, and
    /// reader_edit_set_paragraph refuses it with READER_GROW_PUSH (reader_paragraph_fit says what
    /// setting it smaller takes).
    pub overflow: u32,
    /// The font that sets characters its fonts lack (NUL-terminated; empty: none), and how many.
    pub substitute: [c_char; 32],
    pub substituted: u32,
}

/// What a paragraph's edit does where it grows past the room it can make below it.
pub const READER_GROW_PUSH: u32 = 0;
pub const READER_GROW_OVERLAP: u32 = 1;
pub const READER_GROW_FIT: u32 = 2;

/// What an edit that left a paragraph a line or more shorter offers (reader_edit_close_up): 1 in
/// `offered`, and how far up the text below it would come (page points).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ReaderCloseUp {
    pub offered: u32,
    pub by: f32,
}

/// Lines' boxes the caller passes (page space).
unsafe fn lines_arg(lines: *const ReaderRect, count: usize) -> Result<Vec<[f64; 4]>, Fail> {
    if lines.is_null() || count == 0 || count > 10_000 {
        return Err(bad("no lines (or too many)"));
    }
    // SAFETY: `count` rectangles at `lines`, the caller's.
    unsafe { std::slice::from_raw_parts(lines, count) }.iter().map(|r| {
        finite(&[r.x0, r.y0, r.x1, r.y1])?;
        Ok([r.x0.min(r.x1) as f64, r.y0.min(r.y1) as f64, r.x0.max(r.x1) as f64, r.y0.max(r.y1) as f64])
    }).collect()
}

fn rect(r: [f64; 4]) -> ReaderRect {
    ReaderRect { x0: r[0] as f32, y0: r[1] as f32, x1: r[2] as f32, y1: r[3] as f32 }
}

/// Page `page`'s blocks of running text, as reading mode tells them, with `manual`'s splits and
/// joins (may be null with `count` 0) made in turn, each checked as a paragraph's edit is (free them
/// with reader_text_blocks_free). `cancel` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_text_blocks(edit: *const ReaderEdit, page: u32, manual: *const ReaderBlockManual, count: usize, cancel: *const ReaderCancel, blocks: *mut *mut ReaderTextBlocks) -> ReaderStatus {
    call(|| unsafe {
        let manual: Vec<text::Manual> = if manual.is_null() || count == 0 {
            Vec::new()
        } else {
            // SAFETY: `count` records at `manual`, the caller's.
            std::slice::from_raw_parts(manual, count.min(10_000))
                .iter()
                .map(|m| match m.kind {
                    READER_BLOCK_SPLIT => Ok(text::Manual::Split([m.x as f64, m.y as f64])),
                    READER_BLOCK_JOIN => Ok(text::Manual::Join([m.x as f64, m.y as f64])),
                    _ => Err(bad("a split or join of no kind")),
                })
                .collect::<Result<_, _>>()?
        };
        let cancel = token(cancel);
        let found = session(edit, ptr::null_mut(), |s| {
            let p = s.page(page)?;
            let doc = s.preview()?;
            let pass = match &s.pass {
                Some(p) => p.clone(),
                None => {
                    let p = Arc::new(reader_export::Pass::sample(&doc, &cancel)?);
                    s.pass = Some(p.clone());
                    p
                }
            };
            let found = reader_export::text_blocks(&doc, p, &pass, &cancel)?;
            let found = found.iter().map(|b| (b.lines.iter().map(|l| [l.rect.x0 as f64, l.rect.y0 as f64, l.rect.x1 as f64, l.rect.y1 as f64]).collect(), b.line_only().map(str::to_owned))).collect();
            Ok(text::page_blocks(&s.doc, p, found, &manual)?)
        })?;
        let mut r = ReaderTextBlocks { items: Vec::new(), lines: Vec::new(), strings: Vec::new() };
        for b in found {
            let (lines_offset, lines_count) = (r.lines.len() as u32, b.lines.len() as u32);
            r.lines.extend(b.lines.iter().map(|l| rect(*l)));
            let mut put = |t: &str| {
                let at = r.strings.len() as u32;
                r.strings.extend_from_slice(t.as_bytes());
                (at, t.len() as u32)
            };
            let (why_offset, why_len) = put(b.why.as_deref().unwrap_or(""));
            let (font_offset, font_len) = put(&b.font);
            r.items.push(ReaderTextBlock { rect: rect(b.rect), lines_offset, lines_count, size: b.size as f32, font_offset, font_len, editable: b.why.is_none() as u32, why_offset, why_len });
        }
        out(blocks, Box::into_raw(Box::new(r)))
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_text_blocks_items(blocks: *const ReaderTextBlocks, count: *mut usize) -> *const ReaderTextBlock {
    // SAFETY: from reader_edit_text_blocks, not yet freed.
    get(ptr::null(), || unsafe { blocks.as_ref() }.map_or(ptr::null(), |r| unsafe { slice_out(&r.items, count) }))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_text_blocks_lines(blocks: *const ReaderTextBlocks, count: *mut usize) -> *const ReaderRect {
    // SAFETY: from reader_edit_text_blocks, not yet freed.
    get(ptr::null(), || unsafe { blocks.as_ref() }.map_or(ptr::null(), |r| unsafe { slice_out(&r.lines, count) }))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_text_blocks_strings(blocks: *const ReaderTextBlocks, len: *mut usize) -> *const u8 {
    // SAFETY: from reader_edit_text_blocks, not yet freed.
    get(ptr::null(), || unsafe { blocks.as_ref() }.map_or(ptr::null(), |r| unsafe { slice_out(&r.strings, len) }))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_text_blocks_free(blocks: *mut ReaderTextBlocks) {
    if !blocks.is_null() {
        // SAFETY: from reader_edit_text_blocks, freed once.
        drop(unsafe { Box::from_raw(blocks) });
    }
}

/// Open run `run` of page `page` (a line, reader_edit_text_runs' index) for typing in place as a
/// paragraph is (reader_paragraph_preview, _carets, _draw: drawn on paper throughout), set with
/// reader_edit_set_text; as reader_paragraph_open, what its previews take first done here.
/// READER_STATUS_INVALID_ARGUMENT when it can't be edited (reader_last_error says why).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_paragraph_open_run(edit: *const ReaderEdit, page: u32, run: u32, scale: f32, paragraph: *mut *mut ReaderParagraph) -> ReaderStatus {
    call(|| unsafe {
        finite(&[scale])?;
        let mut editing = session(edit, ptr::null_mut(), |s| Ok(text::Editing::run(&s.doc, s.page(page)?, run as usize, scale.max(0.0) as f64)?))?;
        editing.warm_up()?;
        out(paragraph, Box::into_raw(Box::new(ReaderParagraph { editing, preview: None, carets: Vec::new() })))
    })
}

/// Open the paragraph of page `page` whose lines' boxes are `lines` (`count` of them, a block's from
/// reader_edit_text_blocks), its previews' glyphs hinted for a screen at `scale` pixels per point
/// (0: unhinted). The session's document as it is now; free it with reader_paragraph_free. What its
/// previews take first is done here (its glyphs placed and hinted, the layout's work), so the first
/// keys typed are as quick as the rest: call it off the thread that draws.
/// READER_STATUS_INVALID_ARGUMENT when it can't be edited as a paragraph.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_paragraph_open(edit: *const ReaderEdit, page: u32, lines: *const ReaderRect, count: usize, scale: f32, paragraph: *mut *mut ReaderParagraph) -> ReaderStatus {
    call(|| unsafe {
        let lines = lines_arg(lines, count)?;
        finite(&[scale])?;
        let mut editing = session(edit, ptr::null_mut(), |s| Ok(text::Editing::block(&s.doc, s.page(page)?, &lines, scale.max(0.0) as f64)?))?;
        // Its previews' first work done here, off the thread that draws: the first keys as quick as the rest.
        editing.warm_up()?;
        out(paragraph, Box::into_raw(Box::new(ReaderParagraph { editing, preview: None, carets: Vec::new() })))
    })
}

/// The paragraph's text as editing starts (UTF-8): up to `capacity` bytes copied into `buf` (may be
/// null to ask); returns its length.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_paragraph_text(paragraph: *const ReaderParagraph, buf: *mut u8, capacity: usize) -> usize {
    // SAFETY: from reader_paragraph_open, not yet freed; `capacity` bytes at `buf`.
    get(0, || {
        let Some(p) = (unsafe { paragraph.as_ref() }) else { return 0 };
        let t = p.editing.text();
        if !buf.is_null() {
            // SAFETY: `capacity` writable bytes at `buf`, the caller's.
            unsafe { std::ptr::copy_nonoverlapping(t.as_ptr(), buf, t.len().min(capacity)) };
        }
        t.len()
    })
}

/// The paragraph as an edit to `text` (UTF-8) would set it: `info` says what that does, and
/// reader_paragraph_carets and reader_paragraph_draw give its carets and glyphs, until the next
/// preview. READER_STATUS_INVALID_ARGUMENT when it can't be set (reader_last_error says why: a
/// character no font has, which it names).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_paragraph_preview(paragraph: *mut ReaderParagraph, text: *const c_char, info: *mut ReaderParagraphInfo) -> ReaderStatus {
    call(|| unsafe {
        let p = paragraph.as_mut().ok_or_else(|| bad("no paragraph"))?;
        let t = super::text(text)?.unwrap_or_default();
        if t.len() > 64 << 10 {
            return Err(bad("the text is too long"));
        }
        let v = p.editing.preview(&t, text::Search::Indexed)?;
        previewed(p, &t, v, info)
    })
}

/// The paragraph as an edit setting `text` (UTF-8) at `fit` of its size would set it (READER_GROW_FIT,
/// `fit` as reader_paragraph_fit gave), as reader_paragraph_preview: what an app keeps drawn while
/// the edit's new page is drawn. READER_STATUS_INVALID_ARGUMENT for a line, or a `fit` out of range.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_paragraph_preview_fit(paragraph: *mut ReaderParagraph, text: *const c_char, fit: f32, info: *mut ReaderParagraphInfo) -> ReaderStatus {
    call(|| unsafe {
        let p = paragraph.as_mut().ok_or_else(|| bad("no paragraph"))?;
        let t = super::text(text)?.unwrap_or_default();
        finite(&[fit])?;
        if t.len() > 64 << 10 || !(0.899..=1.0).contains(&fit) {
            return Err(bad("the text is too long, or the fit out of range"));
        }
        let v = p.editing.preview_fit(&t, fit as f64, text::Search::Indexed)?;
        previewed(p, &t, v, info)
    })
}

/// A preview of `t` kept, its carets by UTF-16 code unit, and what it does into `info` (may be null).
unsafe fn previewed(p: &mut ReaderParagraph, t: &str, v: text::Preview, info: *mut ReaderParagraphInfo) -> Result<(), Fail> {
    // Each code unit boundary's caret (inside a surrogate pair, its start's).
    p.carets.clear();
    for (i, ch) in t.chars().enumerate() {
        let c = ReaderParagraphCaret { x: v.carets.get(i).copied().unwrap_or(0.0) as f32, baseline: v.baselines.get(i).copied().unwrap_or(0.0) as f32 };
        p.carets.extend(std::iter::repeat_n(c, ch.len_utf16()));
    }
    let n = t.chars().count();
    p.carets.push(ReaderParagraphCaret { x: v.carets.get(n).copied().unwrap_or(0.0) as f32, baseline: v.baselines.get(n).copied().unwrap_or(0.0) as f32 });
    let mut o = ReaderParagraphInfo { rect: if v.rect[2] > v.rect[0] { rect(v.rect) } else { ReaderRect::default() }, overflow: v.overflow as u32, ..Default::default() };
    if let Some(f) = v.setting.fallbacks.first() {
        o.substituted = v.setting.fallbacks.iter().map(|f| f.chars.len()).sum::<usize>() as u32;
        let mut end = f.font.len().min(31);
        while !f.font.is_char_boundary(end) {
            end -= 1;
        }
        for (d, b) in o.substitute.iter_mut().zip(f.font[..end].bytes()) {
            *d = b as c_char;
        }
    }
    p.preview = Some(v);
    if !info.is_null() {
        // SAFETY: the caller's, writable.
        unsafe { out(info, o)? };
    }
    Ok(())
}

/// The last preview's carets, one at each UTF-16 code unit boundary of its text (its length + 1).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_paragraph_carets(paragraph: *const ReaderParagraph, count: *mut usize) -> *const ReaderParagraphCaret {
    // SAFETY: from reader_paragraph_open, not yet freed.
    get(ptr::null(), || unsafe { paragraph.as_ref() }.map_or(ptr::null(), |p| unsafe { slice_out(&p.carets, count) }))
}

/// Draw the last preview by the rasteriser the page's tiles use, at `scale` pixels per point, into
/// `pixels` (`width` x `height`, RGBA premultiplied, rows `stride` bytes apart, `capacity` bytes in all,
/// as reader_render's) whose top-left is page point `x, y`: the lines set anew over paper (white unless `flags` includes READER_RENDER_DARK_PAGES),
/// each word in its colour, the text below pushed down in its place; transparent elsewhere (the
/// lines it keeps are the page's own).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_paragraph_draw(paragraph: *const ReaderParagraph, scale: f32, x: f32, y: f32, width: u32, height: u32, pixels: *mut u8, stride: usize, capacity: usize, flags: u32) -> ReaderStatus {
    let theme = reader_core::PageTheme::from_dark(flags & crate::READER_RENDER_DARK_PAGES != 0);
    unsafe { paragraph_draw_theme(paragraph, scale, x, y, width, height, pixels, stride, capacity, theme) }
}

/// Draw the last preview as reader_paragraph_draw does, with the page appearance given as
/// READER_PAGE_THEME_* bits: PageTheme::from_bits(theme) is the single source of truth, so
/// READER_RENDER_DARK_PAGES in `flags` is ignored.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_paragraph_draw_themed(paragraph: *const ReaderParagraph, scale: f32, x: f32, y: f32, width: u32, height: u32, pixels: *mut u8, stride: usize, capacity: usize, flags: u32, theme: u64) -> ReaderStatus {
    let _ = flags;
    unsafe { paragraph_draw_theme(paragraph, scale, x, y, width, height, pixels, stride, capacity, reader_core::PageTheme::from_bits(theme)) }
}

#[allow(clippy::too_many_arguments)]
unsafe fn paragraph_draw_theme(paragraph: *const ReaderParagraph, scale: f32, x: f32, y: f32, width: u32, height: u32, pixels: *mut u8, stride: usize, capacity: usize, theme: reader_core::PageTheme) -> ReaderStatus {
    call(|| unsafe {
        let p = paragraph.as_ref().ok_or_else(|| bad("no paragraph"))?;
        let v = p.preview.as_ref().ok_or_else(|| bad("nothing previewed yet"))?;
        finite(&[scale, x, y])?;
        if width > 1 << 14 || height > 1 << 14 {
            return Err(bad("too big to draw"));
        }
        let px = buffer(pixels, stride, capacity, width, height)?;
        let to_px = kurbo::Affine::scale(scale as f64) * kurbo::Affine::translate((-x as f64, -y as f64));
        let rgba = |c: [f32; 3]| {
            let c = c.map(|v| (v * 255.0).round() as u8);
            theme.ink([c[0], c[1], c[2], 255], true)
        };
        let paper = (v.rect[2] > v.rect[0]).then(|| (to_px * kurbo::Shape::to_path(&kurbo::Rect::new(v.rect[0] - 1.0, v.rect[1] - 1.0, v.rect[2] + 1.0, v.rect[3] + 1.0), 0.1), theme.paper()));
        let glyphs = v.glyphs.iter().enumerate().map(|(i, g)| (to_px * g.clone(), rgba(v.colors.get(i).copied().unwrap_or(v.color))));
        let each: Vec<(kurbo::BezPath, [u8; 4])> = paper.into_iter().chain(glyphs).collect();
        // A line is drawn on paper throughout (what it said before hidden), as the desktop draws it.
        let ground = if p.editing.is_line() { theme.paper() } else { [0; 4] };
        let drawn = reader_core::fill_paths_each(&each, ground, width as u16, height as u16);
        let row = width as usize * 4;
        for (k, line) in drawn.chunks_exact(row).enumerate() {
            px[k * stride..][..row].copy_from_slice(line);
        }
        Ok(())
    })
}

/// How much of its size the paragraph needs to be set at to fit `text` (UTF-8) in the room it can
/// make below it (half a point smaller at a time, a tenth at most), into `fit`, and the type's size so
/// (page points) into `size`: 1 where it fits as it is; 0 where a tenth isn't enough.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_paragraph_fit(paragraph: *mut ReaderParagraph, text: *const c_char, fit: *mut f32, size: *mut f32) -> ReaderStatus {
    call(|| unsafe {
        let p = paragraph.as_mut().ok_or_else(|| bad("no paragraph"))?;
        let t = super::text(text)?.unwrap_or_default();
        let (f, s) = p.editing.fit(&t, text::Search::Full)?.unwrap_or((0.0, 0.0));
        out(fit, f as f32)?;
        if !size.is_null() {
            out(size, s as f32)?;
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_paragraph_free(paragraph: *mut ReaderParagraph) {
    if !paragraph.is_null() {
        // SAFETY: from reader_paragraph_open, freed once.
        drop(unsafe { Box::from_raw(paragraph) });
    }
}

/// Set the paragraph of page `page` whose lines' boxes are `lines` to `text` (UTF-8), one undo step,
/// as reader_paragraph_preview drew it. Where it grows past the room it can make below it,
/// `grow` says what it does: READER_GROW_PUSH refuses (READER_STATUS_INVALID_ARGUMENT), _OVERLAP
/// sets it over what's below (never off the page), _FIT sets it at `fit` of its size (as
/// reader_paragraph_fit gave). `close_up` (may be null) says whether it offers to close up the
/// space it left (reader_edit_close_up).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_set_paragraph(edit: *mut ReaderEdit, page: u32, lines: *const ReaderRect, count: usize, text: *const c_char, grow: u32, fit: f32, close_up: *mut ReaderCloseUp, state: *mut ReaderEditState) -> ReaderStatus {
    call(|| unsafe {
        let lines = lines_arg(lines, count)?;
        let t = super::text(text)?.ok_or_else(|| bad("no text"))?;
        let grow = match grow {
            READER_GROW_PUSH => Grow::Push,
            READER_GROW_OVERLAP => Grow::Overlap,
            READER_GROW_FIT => {
                finite(&[fit])?;
                Grow::Fit(fit as f64)
            }
            _ => return Err(bad("no such way to grow")),
        };
        let offer = session(edit, state, |s| {
            let p = s.page(page)?;
            let results = s.applied(vec![Op::EditBlock { page: p, lines, text: t, grow }])?;
            let close = results.into_iter().find_map(|r| match r {
                reader_ops::edit::OpResult::Text(set) => set.close_up,
                _ => None,
            });
            let by = close.as_ref().map_or(0.0, |c| c.by);
            s.close_up = close.map(|c| (p, s.rev, c));
            Ok(by)
        })?;
        if !close_up.is_null() {
            out(close_up, ReaderCloseUp { offered: (offer > 0.0) as u32, by: offer as f32 })?;
        }
        Ok(())
    })
}

/// Close up the space the last reader_edit_set_paragraph left, as it offered, one undo step: the
/// text below pulled up by exactly that much. READER_STATUS_INVALID_ARGUMENT when it offered
/// none, or the document has changed since.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_close_up(edit: *mut ReaderEdit, state: *mut ReaderEditState) -> ReaderStatus {
    call(|| unsafe {
        session(edit, state, |s| {
            let Some((page, rev, c)) = s.close_up.take().filter(|o| o.1 == s.rev) else { return Err(bad("there's no space to close up")) };
            let _ = rev;
            s.apply(vec![Op::CloseUp { page, lines: c.lines, by: c.by, leading: c.leading }])?;
            Ok(())
        })
    })
}
