//! Tables: ruled (lattice) from the page's ruling lines, horizontal rules only (booktabs:
//! hybrid), and borderless (stream) from text alignment.

use crate::model::{CellSpan, TableMethod};
use crate::Tables;
use reader_core::{CancelToken, Error, Rect, Result, TextPage};
use std::ops::Range;

/// Maximum cells a single lattice table component may allocate (T14-001 regression guard).
/// Matches the scale of `MAX_RULES`: real tables stay orders of magnitude smaller, while a
/// 10k x 10k crossing mesh would otherwise allocate ~4 GB before word checks.
const MAX_LATTICE_CELLS: usize = 100_000;
/// Maximum cells a stream table may allocate across anchor restoration and gutter splitting.
const MAX_STREAM_CELLS: usize = MAX_LATTICE_CELLS;
/// Maximum pair/cell operations per lattice pass before skipping oversized rule meshes (T14-001).
const MAX_LATTICE_OPS: usize = 2_000_000;
/// Maximum coverage-bitmap bins in hybrid `columns()` (T14-002 regression guard): 100k bins at
/// 0.5 pt covers 50,000 pt while keeping `cover` + `mark` under ~900 KiB.
const MAX_COLUMN_BINS: usize = 100_000;
/// Maximum hybrid coverage work units across all rows before aborting that candidate (T14-002).
const MAX_COLUMN_WORK: usize = 2_000_000;
/// Maximum rule-pair checks in `checkboxes()` so a dense mesh of short rules stays bounded.
const MAX_CHECKBOX_OPS: usize = 500_000;
/// Maximum word and rule work in trailing-column joins on one page.
const MAX_JOIN_OPS: usize = 2_000_000;
/// Maximum cells a span sanitisation pass allocates its covered-cell grid for.
const MAX_SPAN_CELLS: usize = 1_000_000;

fn finite_rect(r: &Rect) -> bool {
    r.x0.is_finite() && r.y0.is_finite() && r.x1.is_finite() && r.y1.is_finite()
}

fn check_cancel_work(cancel: &CancelToken, ops: &mut usize, work: usize) -> Result<()> {
    let prev = *ops;
    *ops = ops.saturating_add(work.max(1));
    if (prev == 0 || (*ops >> 10) != (prev >> 10)) && cancel.is_cancelled() {
        return Err(Error::cancelled());
    }
    Ok(())
}

fn check_cancel(cancel: &CancelToken, ops: &mut usize) -> Result<()> {
    check_cancel_work(cancel, ops, 1)
}

/// Edges `[lo, cuts..., hi]` for a table axis, strictly increasing. Degenerate cuts fall
/// back to even spacing across the box so geometry stays valid.
fn axis_edges(lo: f32, hi: f32, cuts: &[f32]) -> Vec<f32> {
    if !lo.is_finite() || !hi.is_finite() || hi <= lo {
        return Vec::new();
    }
    let valid = cuts.iter().all(|c| c.is_finite() && *c > lo && *c < hi)
        && cuts.windows(2).all(|w| w[0] < w[1]);
    let mut out = Vec::with_capacity(cuts.len() + 2);
    out.push(lo);
    if valid {
        out.extend_from_slice(cuts);
    } else {
        let n = (cuts.len() + 1) as f32;
        for i in 1..=cuts.len() {
            out.push(lo + (hi - lo) * i as f32 / n);
        }
    }
    out.push(hi);
    out
}

/// Column edges from column ranges over `bbox`: the box's sides and the midpoint of each gutter
/// between adjacent columns (or the left column's start when they overlap).
fn x_edges(bbox: Rect, cols: &[(f32, f32)]) -> Vec<f32> {
    let cuts: Vec<f32> = cols
        .windows(2)
        .map(|w| {
            let (left, right) = (w[0].1, w[1].0);
            if left < right { (left + right) / 2.0 } else { w[0].0 }
        })
        .collect();
    axis_edges(bbox.x0, bbox.x1, &cuts)
}

/// A row's top and bottom from its words.
fn band_of<'a>(words: impl Iterator<Item = &'a Word>) -> Option<(f32, f32)> {
    let mut band: Option<(f32, f32)> = None;
    for w in words {
        if !finite_rect(&w.bbox) {
            continue;
        }
        band = Some(match band {
            Some((a, b)) => (a.min(w.bbox.y0), b.max(w.bbox.y1)),
            None => (w.bbox.y0, w.bbox.y1),
        });
    }
    band
}

/// Row edges from row bands over `bbox`: the box's sides and the midpoint of each gap between
/// consecutive rows.
fn y_edges(bbox: Rect, bands: &[(f32, f32)]) -> Vec<f32> {
    let cuts: Vec<f32> = bands.windows(2).map(|w| (w[0].1 + w[1].0) / 2.0).collect();
    axis_edges(bbox.y0, bbox.y1, &cuts)
}

/// Grid edges for the kept rows or columns: an outer edge stays the grid's outer rule, and an
/// empty dropped row or column is absorbed by its kept neighbour.
fn kept_axis_edges(grid: &[f32], kept: &[usize]) -> Vec<f32> {
    if grid.len() < 2 || kept.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(kept.len() + 1);
    out.push(grid[0]);
    for &k in kept.iter().skip(1) {
        if let Some(&e) = grid.get(k) {
            out.push(e);
        }
    }
    out.push(grid[grid.len() - 1]);
    out
}

/// Per-pass cancellation and work budget for a lattice scan.
struct Budget<'a> {
    cancel: &'a CancelToken,
    scan_ops: &'a mut usize,
}

/// A table found on a page.
pub(crate) struct Found {
    pub bbox: Rect,
    pub rows: Vec<Vec<String>>,
    pub header_rows: usize,
    pub method: TableMethod,
    /// The stream order of its first line, when it was read from lines.
    pub order: Option<usize>,
    /// A ruled table's columns (between its vertical rules), when it may lead a body below.
    cols: Vec<(f32, f32)>,
    /// Its cells over several rows or columns, and its columns' shares of its width.
    pub spans: Vec<CellSpan>,
    pub widths: Vec<f32>,
    /// Column edge x-coordinates, strictly increasing (`cols + 1`).
    pub(crate) xs: Vec<f32>,
    /// Row edge y-coordinates, strictly increasing (`rows + 1`).
    pub(crate) ys: Vec<f32>,
    /// The characters of the words its cells hold: its sources, and what leaves the flow.
    pub chars: Vec<Range<usize>>,
}

/// A word of the page: its box, text, line, characters and index in `words`.
struct Word {
    idx: usize,
    bbox: Rect,
    text: String,
    line: usize,
    chars: Range<usize>,
}

fn words(tp: &TextPage) -> Vec<Word> {
    let mut out = Vec::with_capacity(tp.words.len());
    for (li, l) in tp.lines.iter().enumerate() {
        // Text set at an angle (a margin stamp, a diagonal watermark) is in no table: its words'
        // boxes, tall across the lines, chained a statement's rows into one.
        if tp.chars.get(l.chars.start).is_some_and(|c| c.quad.direction().y.abs() > 0.2) {
            continue;
        }
        // Raised and smaller than the line: a superscript (an exponent, a footnote mark), as
        // page::read_line tells them; lowered, a subscript.
        let line = &tp.chars[l.chars.clone()];
        let real: Vec<&reader_core::TextChar> = line.iter().filter(|c| !c.synthetic && !c.c.is_whitespace()).collect();
        let size = median(real.iter().map(|c| c.size).collect());
        let base = median(real.iter().filter(|c| c.size >= 0.9 * size).map(|c| c.quad.points[3].y).collect());
        let shift = |c: &reader_core::TextChar| match c.size < 0.8 * size {
            true if c.quad.points[3].y < base - 0.15 * size => 1,
            true if c.quad.points[3].y > base + 0.05 * size => -1,
            _ => 0,
        };
        for w in &tp.words[l.words.clone()] {
            let cs: Vec<&reader_core::TextChar> = tp.chars[w.chars.clone()].iter().filter(|c| !c.synthetic).collect();
            let mut text = String::new();
            let mut k = 0;
            while k < cs.len() {
                let s = shift(cs[k]);
                let n = cs[k..].iter().take_while(|c| shift(c) == s).count();
                let run: String = cs[k..k + n].iter().map(|c| c.c).collect();
                text.push_str(&scripted(&run, s).unwrap_or(run));
                k += n;
            }
            if !text.trim().is_empty() {
                let idx = out.len();
                out.push(Word { idx, bbox: w.bbox, text, line: li, chars: w.chars.clone() });
            }
        }
    }
    out
}

/// `s` raised (`shift` 1) or lowered (-1) in Unicode's superscript or subscript letters, when
/// each of its characters has one: "O(n²·d)" in a cell as on the page, not "O(n2 · d)".
fn scripted(s: &str, shift: i32) -> Option<String> {
    const SUP: [(&str, &str); 2] = [("0123456789+-−=()niabcdefghjklmoprstuvwxyzABDEGHIJKLMNOPRTUVW", "⁰¹²³⁴⁵⁶⁷⁸⁹⁺⁻⁻⁼⁽⁾ⁿⁱᵃᵇᶜᵈᵉᶠᵍʰʲᵏˡᵐᵒᵖʳˢᵗᵘᵛʷˣʸᶻᴬᴮᴰᴱᴳᴴᴵᴶᴷᴸᴹᴺᴼᴾᴿᵀᵁⱽᵂ"), ("0123456789+-−=()aeoxhklmnpstijruv", "₀₁₂₃₄₅₆₇₈₉₊₋₋₌₍₎ₐₑₒₓₕₖₗₘₙₚₛₜᵢⱼᵣᵤᵥ")];
    let (from, to) = match shift {
        1 => SUP[0],
        -1 => SUP[1],
        _ => return None,
    };
    s.chars().map(|c| from.chars().position(|f| f == c).and_then(|i| to.chars().nth(i))).collect()
}

fn median(mut v: Vec<f32>) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(f32::total_cmp);
    v[v.len() / 2]
}

/// After a hyphen at a line's end inside a cell, before a lower-case word: the document's
/// vocabulary decides whether the hyphen is the word's own (doc.rs, as for paragraphs).
pub(crate) const BREAK: char = '\u{E000}';

/// Words in reading order (rows by baseline, then left to right) as one string; a word broken
/// by a hyphen at a line's end is joined (marked `BREAK` before a lower-case word; the hyphen
/// kept before a capital or a digit: "Lempel-Ziv-Welch"), each row's words in reading order.
fn cell_text(ws: &mut [&Word]) -> String {
    let ws: Vec<&Word> = crate::page::rows(ws.to_vec(), |w| w.bbox).into_iter().flat_map(reading_order).collect();
    let mut s = String::new();
    let mut prev: Option<&Word> = None;
    for w in ws {
        if let Some(p) = prev {
            let new_line = w.line != p.line && w.bbox.y0 > p.bbox.y0 + 0.5 * p.bbox.height();
            let hyphen = s.ends_with('-') && s.chars().rev().nth(1).is_some_and(|c| c.is_alphabetic());
            let first = w.text.chars().next();
            if new_line && hyphen && first.is_some_and(|c| c.is_lowercase()) {
                s.push(BREAK);
            } else if !(new_line && hyphen && first.is_some_and(|c| c.is_uppercase() || c.is_ascii_digit())) {
                s.push(' ');
            }
        }
        s.push_str(&w.text);
        prev = Some(w);
    }
    s
}

/// Whether cells read right to left: their first strong letter is Arabic or Hebrew, as each
/// reading view decides a block's direction from its text.
pub(crate) fn first_strong_rtl<'a>(cells: impl Iterator<Item = &'a String>) -> bool {
    cells.flat_map(|c| c.chars()).find(|&c| crate::page::is_rtl(c) || c.is_alphabetic()).is_some_and(crate::page::is_rtl)
}

/// Spans clipped to the table's grid, with trivial and overlapping ones dropped: no cell is
/// covered twice, so exporters can merge every span they're given.
pub(crate) fn sanitize_spans(rows: usize, cols: usize, spans: Vec<CellSpan>) -> Vec<CellSpan> {
    let Some(cells) = rows.checked_mul(cols) else { return Vec::new() };
    if cells == 0 || cells > MAX_SPAN_CELLS {
        return Vec::new();
    }
    let mut occupied = vec![false; cells];
    let mut out = Vec::with_capacity(spans.len());
    for mut s in spans {
        if s.rows == 0 || s.cols == 0 || s.row >= rows || s.col >= cols {
            continue;
        }
        s.rows = s.rows.min(rows - s.row);
        s.cols = s.cols.min(cols - s.col);
        if s.rows * s.cols <= 1 {
            continue;
        }
        if (s.row..s.row + s.rows).any(|r| (s.col..s.col + s.cols).any(|c| occupied[r * cols + c])) {
            continue;
        }
        for r in s.row..s.row + s.rows {
            for c in s.col..s.col + s.cols {
                occupied[r * cols + c] = true;
            }
        }
        out.push(s);
    }
    out
}

/// A right-to-left table's columns in reading order, the page's rightmost first; a merged cell's
/// text moves to its new first column.
pub(crate) fn mirror(rows: &mut [Vec<String>], spans: &mut [crate::model::CellSpan], widths: &mut [f32]) {
    let n = rows.iter().map(Vec::len).chain(spans.iter().map(|s| s.col + s.cols)).max().unwrap_or(0);
    for row in rows.iter_mut() {
        row.resize(n, String::new());
        row.reverse();
    }
    for s in spans.iter_mut() {
        let (from, to) = (n - 1 - s.col, n - s.col - s.cols);
        if let Some(row) = rows.get_mut(s.row).filter(|_| from != to) {
            row[to] = std::mem::take(&mut row[from]);
        }
        s.col = to;
    }
    widths.reverse();
}

/// A row's words (left to right) in reading order: in a row with right-to-left words its lines go
/// right to left, and a right-to-left line's words keep its characters' order (logical, as the line
/// reads): "شارع المعز", not "المعز شارع"; "القاهرة 225 499", "499" a line of its own.
fn reading_order(row: Vec<&Word>) -> Vec<&Word> {
    let rtl = |w: &&Word| w.text.chars().any(crate::page::is_rtl);
    let mut runs: Vec<Vec<&Word>> = Vec::new();
    for w in row {
        match runs.last_mut() {
            Some(run) if run[0].line == w.line => run.push(w),
            _ => runs.push(vec![w]),
        }
    }
    if runs.iter().flatten().any(rtl) {
        runs.reverse();
        for run in runs.iter_mut().filter(|run| run.iter().any(rtl)) {
            run.sort_by_key(|w| w.chars.start);
        }
    }
    runs.into_iter().flatten().collect()
}

/// A horizontal (`y`, `a`..`b` along x) or vertical (`x`, `a`..`b` along y) rule.
#[derive(Clone, Copy, Debug)]
struct Seg {
    at: f32,
    a: f32,
    b: f32,
}

/// Rules along one axis merged: the same line drawn in pieces (or twice) becomes one.
fn merge(mut segs: Vec<Seg>) -> Vec<Seg> {
    segs.sort_by(|p, q| p.at.total_cmp(&q.at).then(p.a.total_cmp(&q.a)));
    let mut out: Vec<Seg> = Vec::new();
    for mut s in segs {
        let start = out.len().saturating_sub(8);
        let mut i = out.len();
        while i > start {
            i -= 1;
            let m = out[i];
            if (m.at - s.at).abs() <= 2.0 && s.a <= m.b + 3.0 && s.b >= m.a - 3.0 {
                if m.b - m.a > s.b - s.a {
                    s.at = m.at;
                }
                s.a = s.a.min(m.a);
                s.b = s.b.max(m.b);
                out.remove(i);
            }
        }
        out.push(s);
    }
    out.sort_by(|p, q| p.at.total_cmp(&q.at).then(p.a.total_cmp(&q.a)));
    out
}

/// Values within `tol` of each other as one, sorted.
pub(crate) fn cluster(mut v: Vec<f32>, tol: f32) -> Vec<f32> {
    v.sort_by(f32::total_cmp);
    let mut out: Vec<(f32, usize)> = Vec::new();
    for x in v {
        match out.last_mut() {
            Some((c, n)) if x - *c / *n as f32 <= tol => {
                *c += x;
                *n += 1;
            }
            _ => out.push((x, 1)),
        }
    }
    out.into_iter().map(|(c, n)| c / n as f32).collect()
}

fn find_root(p: &mut [usize], i: usize) -> usize {
    let mut i = i;
    while p[i] != i {
        p[i] = p[p[i]];
        i = p[i];
    }
    i
}

/// Ruled tables: cells are the grid of the rules' positions, merged where an inner rule is
/// missing.
fn lattice(hs: &[Seg], vs: &[Seg], words: &[Word], used: &mut [bool], out: &mut Vec<Found>, budget: &mut Budget<'_>, keep_empty: bool) -> Result<Vec<bool>> {
    let mut h_used = vec![false; hs.len()];
    if hs.is_empty() || vs.is_empty() {
        return Ok(h_used);
    }
    let n = hs.len() + vs.len();
    let mut parent: Vec<usize> = (0..n).collect();
    // Regression guard (T14-001): sort verticals by x (`at`) so each horizontal rule visits only
    // verticals inside `[h.a - 3, h.b + 3]`, and enforce a per-page work/cancel budget so a dense
    // 10k x 10k crossing mesh cannot spend 1e8+ uncancellable iterations in union-find.
    let mut v_by_x: Vec<usize> = (0..vs.len()).collect();
    v_by_x.sort_by(|&a, &b| vs[a].at.total_cmp(&vs[b].at));
    let mut ops = 0usize;
    for (i, h) in hs.iter().enumerate() {
        let lo = v_by_x.partition_point(|&j| vs[j].at < h.a - 3.0);
        for &j in &v_by_x[lo..] {
            let v = &vs[j];
            if v.at > h.b + 3.0 {
                break;
            }
            check_cancel(budget.cancel, &mut ops)?;
            if ops > MAX_LATTICE_OPS {
                *budget.scan_ops = budget.scan_ops.saturating_add(ops);
                return Ok(h_used);
            }
            if h.at >= v.a - 3.0 && h.at <= v.b + 3.0 {
                let (a, b) = (find_root(&mut parent, i), find_root(&mut parent, hs.len() + j));
                parent[a] = b;
            }
        }
    }
    let mut comps: std::collections::HashMap<usize, (Vec<usize>, Vec<usize>)> = Default::default();
    for i in 0..n {
        let r = find_root(&mut parent, i);
        let e = comps.entry(r).or_default();
        if i < hs.len() { e.0.push(i) } else { e.1.push(i - hs.len()) }
    }
    // In a fixed order: which table takes a word must not depend on a hash.
    let mut comps: Vec<(Vec<usize>, Vec<usize>)> = comps.into_values().collect();
    comps.sort_by_key(|(h, v)| (h.first().copied().unwrap_or(usize::MAX), v.first().copied().unwrap_or(usize::MAX)));
    for (hi, vi) in comps {
        if hi.len() < 2 || vi.len() < 2 {
            continue;
        }
        let mut ys = cluster(hi.iter().map(|&i| hs[i].at).collect(), 3.0);
        let mut xs = cluster(vi.iter().map(|&i| vs[i].at).collect(), 3.0);
        if ys.len() < 2 || xs.len() < 3 {
            continue;
        }
        // Regression guard (T14-001): reject oversized crossing-rule grids before scanning bands
        // or allocating `anchor`/`cells`.
        if (ys.len() - 1).checked_mul(xs.len() - 1).is_none_or(|cells| cells > MAX_LATTICE_CELLS) {
            continue;
        }
        // The grid ends where its rules do: a form rules its rows across the page but its columns
        // only inside (the W-4's "Step 1" down the left), and its columns up past the top row. Not
        // where a word beyond them has the grid's edge through its middle: no rule is drawn there
        // (the 1040's "Third Party / Designee" beside its last row).
        let (left, right) = hi.iter().fold((f32::MAX, f32::MIN), |(a, b), &i| (a.min(hs[i].a), b.max(hs[i].b)));
        let (top, bottom) = vi.iter().fold((f32::MAX, f32::MIN), |(a, b), &i| (a.min(vs[i].a), b.max(vs[i].b)));
        let through = |a: f32, b: f32, at: f32| (at - (a + b) / 2.0).abs() < (b - a) / 4.0;
        let open = |strip: (f32, f32), ends: (f32, f32), rows: bool| {
            words.iter().enumerate().any(|(k, w)| {
                let (along, a, b) = if rows { (w.bbox.center().x, w.bbox.y0, w.bbox.y1) } else { (w.bbox.center().y, w.bbox.x0, w.bbox.x1) };
                !used[k] && along > strip.0 && along < strip.1 && (through(a, b, ends.0) || through(a, b, ends.1))
            })
        };
        let (x0, x1, y0, y1) = (xs[0], xs[xs.len() - 1], ys[0], ys[ys.len() - 1]);
        let (top, bottom) = (if top < y0 - 3.0 { top } else { y0 }, if bottom > y1 + 3.0 { bottom } else { y1 });
        let left = if left < x0 - 3.0 && !open((left, x0), (top, bottom), true) { left } else { x0 };
        let right = if right > x1 + 3.0 && !open((x1, right), (top, bottom), true) { right } else { x1 };
        let top = if top < y0 && !open((top, y0), (left, right), false) { top } else { y0 };
        let bottom = if bottom > y1 && !open((y1, bottom), (left, right), false) { bottom } else { y1 };
        for (edges, lo, hi) in [(&mut xs, left, right), (&mut ys, top, bottom)] {
            if lo < edges[0] {
                edges.insert(0, lo);
            }
            if hi > edges[edges.len() - 1] {
                edges.push(hi);
            }
        }
        let bbox = Rect::new(xs[0], ys[0], *xs.last().unwrap(), *ys.last().unwrap());
        let comp_words: Vec<&Word> = words.iter().enumerate().filter(|(k, w)| !used[*k] && bbox.contains(w.bbox.center())).map(|(_, w)| w).collect();
        let height = median(comp_words.iter().map(|w| w.bbox.height()).collect());
        if !(height > 0.0 && height.is_finite()) {
            continue;
        }
        let base_ys = ys.clone();
        // Index component rules by position (`at`) so rule lookups visit only local rules.
        let mut vi_sorted = vi.clone();
        vi_sorted.sort_by(|&a, &b| vs[a].at.total_cmp(&vs[b].at));
        let mut hi_sorted = hi.clone();
        hi_sorted.sort_by(|&a, &b| hs[a].at.total_cmp(&hs[b].at));
        let base_v_drawn = |c: usize, bi: usize| {
            let (y0, y1) = (base_ys[bi], base_ys[bi + 1]);
            let x = xs[c];
            let lo = vi_sorted.partition_point(|&i| vs[i].at < x - 3.0);
            vi_sorted[lo..].iter().take_while(|&&i| vs[i].at <= x + 3.0).any(|&i| vs[i].b.min(y1) - vs[i].a.max(y0) >= 0.5 * (y1 - y0))
        };
        // Unruled metric sub-columns inside a coarse ruled column: their cells leave a consistent
        // zero-coverage vertical gutter across the body lines.
        let mut col_words: Vec<Vec<(&Word, usize)>> = vec![Vec::new(); xs.len() - 1];
        for &w in &comp_words {
            check_cancel(budget.cancel, &mut ops)?;
            ops = ops.saturating_add(1);
            if ops > MAX_LATTICE_OPS {
                *budget.scan_ops = budget.scan_ops.saturating_add(ops);
                return Ok(h_used);
            }
            let c = w.bbox.center();
            let ci = xs.partition_point(|&x| x <= c.x).saturating_sub(1);
            if ci >= xs.len() - 1 {
                continue;
            }
            let (cx0, cx1) = (xs[ci], xs[ci + 1]);
            if !(c.x > cx0 && c.x < cx1) || w.bbox.x0 < cx0 - 1.0 || w.bbox.x1 > cx1 + 1.0 {
                continue;
            }
            let bi = base_ys.partition_point(|&y| y <= c.y).saturating_sub(1);
            if bi >= base_ys.len() - 1 || !(c.y >= base_ys[bi] && c.y < base_ys[bi + 1]) {
                continue;
            }
            if (ci > 0 && !base_v_drawn(ci, bi)) || (ci + 1 < xs.len() - 1 && !base_v_drawn(ci + 1, bi)) {
                continue;
            }
            col_words[ci].push((w, bi));
        }
        let mut unruled_cuts: Vec<(usize, f32)> = Vec::new();
        for ci in 0..xs.len() - 1 {
            check_cancel(budget.cancel, &mut ops)?;
            if ops > MAX_LATTICE_OPS {
                *budget.scan_ops = budget.scan_ops.saturating_add(ops);
                return Ok(h_used);
            }
            let (cx0, cx1) = (xs[ci], xs[ci + 1]);
            if cx1 - cx0 < 2.0 * height {
                continue;
            }
            let mut cw = col_words[ci].clone();
            cw.sort_by(|a, b| a.0.bbox.center().y.total_cmp(&b.0.bbox.center().y).then(a.0.bbox.x0.total_cmp(&b.0.bbox.x0)));
            let mut all_lines: Vec<(usize, Vec<&Word>)> = Vec::new();
            for (w, bi) in cw {
                match all_lines.last_mut() {
                    Some((_, l)) if (w.bbox.center().y - l[0].bbox.center().y).abs() < 0.5 * height => l.push(w),
                    _ => all_lines.push((bi, vec![w])),
                }
            }
            if all_lines.len() < 2 {
                continue;
            }
            for (_, l) in &mut all_lines {
                l.sort_by(|a, b| a.bbox.x0.total_cmp(&b.bbox.x0));
            }
            let body_idx: Vec<usize> = if base_ys.len() >= 3 {
                let idx: Vec<usize> = (0..all_lines.len()).filter(|&i| all_lines[i].0 > 0).collect();
                if idx.len() >= 2 { idx } else { (0..all_lines.len()).collect() }
            } else {
                (0..all_lines.len()).collect()
            };
            let tokens = |ws: &[&Word]| -> Vec<(f32, f32, bool, bool)> {
                let mut out = Vec::new();
                let mut k = 0;
                while k < ws.len() {
                    let w = ws[k];
                    if is_currency_sign(&w.text)
                        && k + 1 < ws.len()
                        && is_amount(&ws[k + 1].text)
                        && ws[k + 1].bbox.x0 - w.bbox.x1 < 1.2 * height
                    {
                        let amount = ws[k + 1];
                        out.push((w.bbox.x0, amount.bbox.x1, true, amount.text.chars().any(|c| c.is_ascii_digit())));
                        k += 2;
                        continue;
                    }
                    out.push((w.bbox.x0, w.bbox.x1, is_numeric_cell(&w.text), w.text.chars().any(|c| c.is_ascii_digit())));
                    k += 1;
                }
                out
            };
            let all_toks: Vec<Vec<(f32, f32, bool, bool)>> = all_lines.iter().map(|(_, l)| tokens(l)).collect();
            let tok_prefix_max_x1: Vec<Vec<f32>> = all_toks
                .iter()
                .map(|ts| {
                    let mut out = Vec::with_capacity(ts.len());
                    let mut acc = f32::NEG_INFINITY;
                    for t in ts {
                        acc = acc.max(t.1);
                        out.push(acc);
                    }
                    out
                })
                .collect();
            let tok_prefix_min_x1: Vec<Vec<f32>> = all_toks
                .iter()
                .map(|ts| {
                    let mut out = Vec::with_capacity(ts.len());
                    let mut acc = f32::INFINITY;
                    for t in ts {
                        acc = acc.min(t.1);
                        out.push(acc);
                    }
                    out
                })
                .collect();
            let mut intervals: Vec<(f32, f32)> = body_idx.iter().flat_map(|&i| all_toks[i].iter().map(|t| (t.0, t.1))).collect();
            if intervals.is_empty() {
                continue;
            }
            intervals.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut merged: Vec<(f32, f32)> = Vec::new();
            for (a, b) in intervals {
                match merged.last_mut() {
                    Some(last) if a <= last.1 + 1e-4 => last.1 = last.1.max(b),
                    _ => merged.push((a, b)),
                }
            }
            let body_lines = body_idx.len();
            let mut body_pos = vec![0usize; all_toks.len()];
            let mut all_pos = vec![0usize; all_toks.len()];
            let mut col_cuts: Vec<f32> = Vec::new();
            for pair in merged.windows(2) {
                check_cancel(budget.cancel, &mut ops)?;
                ops = ops.saturating_add(body_idx.len() + all_toks.len());
                if ops > MAX_LATTICE_OPS {
                    *budget.scan_ops = budget.scan_ops.saturating_add(ops);
                    return Ok(h_used);
                }
                let (g0, g1) = (pair[0].1, pair[1].0);
                let gw = g1 - g0;
                if gw < 0.45 * height {
                    continue;
                }
                let mut both_body = 0usize;
                let mut all_numeric_body = true;
                let mut left_digit = false;
                let mut right_digit = false;
                for &i in &body_idx {
                    let ts = &all_toks[i];
                    let pos = &mut body_pos[i];
                    while *pos < ts.len() && ts[*pos].0 < g1 - 1e-4 {
                        *pos += 1;
                    }
                    let left = pos.checked_sub(1).and_then(|p| ts.get(p)).filter(|t| t.1 <= g0 + 1e-4);
                    let right = ts.get(*pos).filter(|t| t.0 >= g1 - 1e-4);
                    if let (Some(l), Some(r)) = (left, right) {
                        both_body += 1;
                        if !(l.2 && r.2) {
                            all_numeric_body = false;
                        }
                        left_digit |= l.3;
                        right_digit |= r.3;
                    }
                }
                let mut both_all = 0usize;
                for (li, ts) in all_toks.iter().enumerate() {
                    let pos = &mut all_pos[li];
                    while *pos < ts.len() && ts[*pos].0 < g1 - 1e-4 {
                        *pos += 1;
                    }
                    let strad = *pos > 0 && tok_prefix_max_x1[li][*pos - 1] > g0 + 1e-4;
                    let has_left = *pos > 0 && tok_prefix_min_x1[li][*pos - 1] <= g0 + 1e-4;
                    let has_right = ts.get(*pos).is_some_and(|t| t.0 >= g1 - 1e-4);
                    if !strad && has_left && has_right {
                        both_all += 1;
                    }
                }
                let numeric_gutter = all_numeric_body
                    && left_digit
                    && right_digit
                    && (both_body >= 3 || (both_body >= 2 && (both_all >= 3 || gw >= 0.55 * height)));
                let wide_gutter = gw >= 1.0 * height && both_body >= 3 && both_body * 2 >= body_lines;
                if !(numeric_gutter || wide_gutter) {
                    continue;
                }
                let x_cut = (g0 + g1) / 2.0;
                if !(x_cut > cx0 + 1.0 && x_cut < cx1 - 1.0)
                    || !col_cuts.last().is_none_or(|&prev| x_cut - prev >= 1.0)
                {
                    continue;
                }
                col_cuts.push(x_cut);
                unruled_cuts.push((ci, x_cut));
            }
        }
        let mut final_xs: Vec<f32> = Vec::with_capacity(xs.len() + unruled_cuts.len());
        let mut unruled_x_meta: Vec<Option<(usize, usize)>> = vec![None; xs.len() + unruled_cuts.len()];
        let mut cut_idx = 0usize;
        for i in 0..xs.len() {
            let lo_idx = final_xs.len();
            final_xs.push(xs[i]);
            if i + 1 < xs.len() {
                let cuts_start = final_xs.len();
                while cut_idx < unruled_cuts.len() && unruled_cuts[cut_idx].0 == i {
                    final_xs.push(unruled_cuts[cut_idx].1);
                    cut_idx += 1;
                }
                let hi_idx = final_xs.len();
                for slot in &mut unruled_x_meta[cuts_start..hi_idx] {
                    *slot = Some((lo_idx, hi_idx));
                }
            }
        }
        let xs = final_xs;
        if (base_ys.len() - 1).checked_mul(xs.len() - 1).is_none_or(|cells| cells > MAX_LATTICE_CELLS) {
            continue;
        }
        let base_h_drawn = |bi: usize, c: usize| {
            let (x0, x1) = (xs[c], xs[c + 1]);
            let y = base_ys[bi];
            let lo = hi_sorted.partition_point(|&i| hs[i].at < y - 3.0);
            hi_sorted[lo..].iter().take_while(|&&i| hs[i].at <= y + 3.0).any(|&i| hs[i].b.min(x1) - hs[i].a.max(x0) >= 0.5 * (x1 - x0))
        };
        let cell_is_numeric = |ws: &[&Word]| -> Option<bool> {
            if ws.len() == 1 && is_numeric_cell(&ws[0].text) {
                return Some(ws[0].text.chars().any(|c| c.is_ascii_digit()));
            }
            if ws.len() == 2 && is_currency_sign(&ws[0].text) && is_amount(&ws[1].text) {
                return Some(ws[1].text.chars().any(|c| c.is_ascii_digit()));
            }
            None
        };
        fn col_cell<'a>(line: &[&'a Word], lo: f32, hi: f32) -> Vec<&'a Word> {
            let mut ws: Vec<&'a Word> = line
                .iter()
                .copied()
                .filter(|w| {
                    let x = w.bbox.center().x;
                    x > lo && x < hi
                })
                .collect();
            ws.sort_by(|a, b| a.bbox.x0.total_cmp(&b.bbox.x0));
            ws
        }
        // Rows ruled only round the header (census Table A-1: its body one row of every line):
        // where a band's lines line up across most columns, a row a line, between rules not drawn.
        let mut band_unruled: Vec<Vec<(f32, Vec<bool>)>> = vec![Vec::new(); base_ys.len() - 1];
        for (bi, band) in base_ys.windows(2).enumerate() {
            let mut ws: Vec<&Word> = comp_words.iter().copied().filter(|w| {
                let c = w.bbox.center();
                c.y >= band[0] && c.y < band[1]
            }).collect();
            ws.sort_by(|a, b| a.bbox.center().y.total_cmp(&b.bbox.center().y));
            let mut lines: Vec<Vec<&Word>> = Vec::new();
            for w in ws {
                match lines.last_mut() {
                    Some(l) if (w.bbox.center().y - l[0].bbox.center().y).abs() < 0.5 * height => l.push(w),
                    _ => lines.push(vec![w]),
                }
            }
            // A paragraph across merged cells (its words over the column rules) is one cell; a
            // drawing's letters ("a a a" in the PDF Reference's blend figures) are no rows.
            let straddles = lines.iter().flatten().any(|w| xs[1..xs.len() - 1].iter().any(|&x| w.bbox.x0 < x - 1.0 && w.bbox.x1 > x + 1.0));
            let letters = lines.iter().flatten().filter(|w| w.text.chars().count() == 1 && w.text.chars().all(char::is_alphabetic)).count() * 2 > lines.iter().map(|l| l.len()).sum::<usize>();
            let full_cols: Vec<usize> = (0..xs.len() - 1)
                .filter(|&c| lines.iter().filter(|l| l.iter().any(|w| {
                    let x = w.bbox.center().x;
                    x > xs[c] && x < xs[c + 1]
                })).count() * 5 >= lines.len() * 4)
                .collect();
            let full = full_cols.len();
            if straddles || letters || lines.len() < 2 || full < 3 || full * 2 < xs.len() - 1 {
                continue;
            }
            let two_numeric = bi > 0 && lines.len() == 2 && {
                let low = lines[0].iter().map(|w| w.bbox.y1).fold(f32::MIN, f32::max);
                let high = lines[1].iter().map(|w| w.bbox.y0).fold(f32::MAX, f32::min);
                let numeric_cols = (0..xs.len() - 1)
                    .filter(|&c| {
                        let a = cell_is_numeric(&col_cell(&lines[0], xs[c], xs[c + 1]));
                        let b = cell_is_numeric(&col_cell(&lines[1], xs[c], xs[c + 1]));
                        matches!((a, b), (Some(da), Some(db)) if da || db)
                    })
                    .count();
                let c0_a = col_cell(&lines[0], xs[0], xs[1]);
                let c0_b = col_cell(&lines[1], xs[0], xs[1]);
                let label_wrap = !c0_a.is_empty()
                    && !c0_b.is_empty()
                    && c0_a.len() >= 2
                    && !c0_a.last().unwrap().text.trim_end().ends_with(['.', '!', '?'])
                    && c0_b.first().unwrap().text.chars().next().is_some_and(|ch| ch.is_lowercase());
                high >= low - 0.15 * height && numeric_cols >= 2 && !label_wrap
            };
            if !(lines.len() >= 3 || two_numeric) {
                continue;
            }
            if lines.len() >= 3 {
                let numeric_cols = (0..xs.len() - 1)
                    .filter(|&c| {
                        let mut numeric_lines = 0usize;
                        let mut any_digit = false;
                        for l in &lines {
                            if let Some(d) = cell_is_numeric(&col_cell(l, xs[c], xs[c + 1])) {
                                numeric_lines += 1;
                                any_digit |= d;
                            }
                        }
                        numeric_lines * 5 >= lines.len() * 4 && any_digit
                    })
                    .count();
                if numeric_cols == 0 {
                    let prose_col = |c: usize| {
                        let mut total = 0usize;
                        let mut lower_after_nonterminal = false;
                        let mut has_lowercase = false;
                        let mut nonterminal_end = false;
                        let mut prev: Option<&str> = None;
                        for l in &lines {
                            let ws = col_cell(l, xs[c], xs[c + 1]);
                            total += ws.len();
                            if let (Some(first), Some(last)) = (ws.first(), ws.last()) {
                                if first.text.chars().next().is_some_and(|ch| ch.is_lowercase())
                                    && prev.is_some_and(|p| !p.trim_end().ends_with(['.', '!', '?']))
                                {
                                    lower_after_nonterminal = true;
                                }
                                if ws.iter().any(|w| w.text.chars().any(|ch| ch.is_lowercase())) {
                                    has_lowercase = true;
                                }
                                if !last.text.trim_end().ends_with(['.', '!', '?']) {
                                    nonterminal_end = true;
                                }
                                prev = Some(last.text.as_str());
                            }
                        }
                        let avg = total as f32 / lines.len() as f32;
                        (avg >= 3.0 && lower_after_nonterminal)
                            || (avg >= 4.0 && has_lowercase && nonterminal_end)
                    };
                    if full_cols.iter().any(|&c| prose_col(c)) {
                        continue;
                    }
                }
            }
            let mut flags: Vec<bool> = Vec::with_capacity(xs.len() - 1);
            for c in 0..xs.len() - 1 {
                let populated: Vec<usize> = (0..lines.len())
                    .filter(|&li| lines[li].iter().any(|w| {
                        let x = w.bbox.center().x;
                        x > xs[c] && x < xs[c + 1]
                    }))
                    .collect();
                let flag = populated.len() >= 2
                    || populated.iter().any(|&line| line > 0)
                    || (populated.is_empty() && base_h_drawn(bi, c));
                flags.push(flag);
            }
            let mut prev_y: Option<f32> = None;
            for pair in lines.windows(2) {
                let low = pair[0].iter().map(|w| w.bbox.y1).fold(f32::MIN, f32::max);
                let high = pair[1].iter().map(|w| w.bbox.y0).fold(f32::MAX, f32::min);
                let y = (low + high) / 2.0;
                if y.is_finite()
                    && y > band[0] + 1.0
                    && y < band[1] - 1.0
                    && prev_y.is_none_or(|py| y > py + 0.5)
                {
                    prev_y = Some(y);
                    band_unruled[bi].push((y, flags.clone()));
                }
            }
        }
        let mut final_ys: Vec<f32> = Vec::with_capacity(base_ys.len());
        let mut unruled_flags: Vec<Option<Vec<bool>>> = Vec::with_capacity(base_ys.len());
        for (bi, &y_rule) in base_ys.iter().enumerate() {
            final_ys.push(y_rule);
            unruled_flags.push(None);
            if bi < band_unruled.len() {
                for (y, flags) in &band_unruled[bi] {
                    final_ys.push(*y);
                    unruled_flags.push(Some(flags.clone()));
                }
            }
        }
        let ys = final_ys;
        let (nr, nc) = (ys.len() - 1, xs.len() - 1);
        // Regression guard (T14-001): re-check after adding unruled rows and bail before
        // allocating `anchor`/`cells` when the component holds fewer than two unused words.
        if nr.checked_mul(nc).is_none_or(|cells| cells > MAX_LATTICE_CELLS) {
            continue;
        }
        if comp_words.len() < 2 {
            continue;
        }
        // Is the boundary at column `c` (rows) / row `r` (columns) drawn for this cell?
        let ruled = |c: usize, r: usize| {
            let (y0, y1) = (ys[r], ys[r + 1]);
            let x = xs[c];
            let lo = vi_sorted.partition_point(|&i| vs[i].at < x - 3.0);
            vi_sorted[lo..].iter().take_while(|&&i| vs[i].at <= x + 3.0).any(|&i| vs[i].b.min(y1) - vs[i].a.max(y0) >= 0.5 * (y1 - y0))
        };
        // A row the drawing left its rules out of (ISO 32000's Table D.2: row 149, its glyph and
        // rules missing) still has its columns where they're drawn above and below it, when it's
        // one line with words in three columns or more and none running across: a row of cells,
        // not a label over the table's width or a form's block of text (the 1040's).
        let mut row_words: Vec<Vec<&Word>> = vec![Vec::new(); nr];
        for (k, w) in words.iter().enumerate() {
            let c = w.bbox.center();
            if used[k] || !bbox.contains(c) {
                continue;
            }
            let r = ys.partition_point(|&y| y <= c.y).saturating_sub(1);
            if r < nr && c.y >= ys[r] && c.y < ys[r + 1] {
                row_words[r].push(w);
            }
        }
        for ws in &mut row_words {
            ws.sort_by(|a, b| a.bbox.x0.total_cmp(&b.bbox.x0));
        }
        let mut row_lines: Vec<Vec<Vec<&Word>>> = Vec::with_capacity(nr);
        let mut row_line_max_x1: Vec<Vec<Vec<f32>>> = Vec::with_capacity(nr);
        for ws in &row_words {
            let mut by_y: Vec<&Word> = ws.clone();
            by_y.sort_by(|a, b| a.bbox.center().y.total_cmp(&b.bbox.center().y));
            let mut lines: Vec<Vec<&Word>> = Vec::new();
            for w in by_y {
                match lines.last_mut() {
                    Some(l) if (w.bbox.center().y - l[0].bbox.center().y).abs() < 0.5 * height => l.push(w),
                    _ => lines.push(vec![w]),
                }
            }
            let mut maxes: Vec<Vec<f32>> = Vec::with_capacity(lines.len());
            for l in &mut lines {
                l.sort_by(|a, b| a.bbox.x0.total_cmp(&b.bbox.x0));
                let mut prefix = Vec::with_capacity(l.len());
                let mut acc = f32::NEG_INFINITY;
                for w in l.iter() {
                    acc = acc.max(w.bbox.x1);
                    prefix.push(acc);
                }
                maxes.push(prefix);
            }
            row_lines.push(lines);
            row_line_max_x1.push(maxes);
        }
        let cells_row = |r: usize| {
            let ws = &row_words[r];
            let line = ws.iter().map(|w| w.bbox.height()).fold(0.0, f32::max);
            let (lo, hi) = ws.iter().fold((f32::MAX, f32::MIN), |(a, b), w| (a.min(w.bbox.center().y), b.max(w.bbox.center().y)));
            hi - lo < 0.6 * line && xs.windows(2).filter(|col| ws.iter().any(|w| w.bbox.center().x > col[0] && w.bbox.center().x < col[1])).count() >= 3
        };
        let v_drawn = |c: usize, r: usize| {
            if let Some((lo, hi)) = unruled_x_meta[c] {
                if (lo > 0 && !ruled(lo, r)) || (hi < nc && !ruled(hi, r)) {
                    return false;
                }
                let x = xs[c];
                for (line, maxes) in row_lines[r].iter().zip(&row_line_max_x1[r]) {
                    let pos = line.partition_point(|w| w.bbox.x0 < x - 1.0);
                    if pos > 0 && maxes[pos - 1] > x + 1.0 {
                        return false;
                    }
                    if pos > 0 && pos < line.len() {
                        let left_x1 = maxes[pos - 1];
                        let right_x0 = line[pos].bbox.x0;
                        if left_x1 <= x + 1.0
                            && right_x0 >= x - 1.0
                            && right_x0 - left_x1 < 0.45 * height
                        {
                            return false;
                        }
                    }
                    if pos < line.len() && line[pos].bbox.x1 <= x + 1.0 && pos + 1 < line.len() {
                        let left_x1 = line[pos].bbox.x1;
                        let right_x0 = line[pos + 1].bbox.x0;
                        if right_x0 >= x - 1.0 && right_x0 - left_x1 < 0.45 * height {
                            return false;
                        }
                    }
                }
                return true;
            }
            ruled(c, r) || (r > 0 && r + 1 < nr && ruled(c, r - 1) && ruled(c, r + 1) && cells_row(r) && !row_words[r].iter().any(|w| w.bbox.x0 < xs[c] - 1.0 && w.bbox.x1 > xs[c] + 1.0))
        };
        let h_drawn = |r: usize, c: usize| {
            if let Some(flags) = &unruled_flags[r] {
                return flags[c];
            }
            let (x0, x1) = (xs[c], xs[c + 1]);
            let y = ys[r];
            let lo = hi_sorted.partition_point(|&i| hs[i].at < y - 3.0);
            hi_sorted[lo..].iter().take_while(|&&i| hs[i].at <= y + 3.0).any(|&i| hs[i].b.min(x1) - hs[i].a.max(x0) >= 0.5 * (x1 - x0))
        };
        // Each grid cell's anchor: itself, or the cell it is merged into (left, then up).
        let mut anchor: Vec<Vec<(usize, usize)>> = vec![vec![(0, 0); nc]; nr];
        let mut aborted = false;
        'anchor: for r in 0..nr {
            for c in 0..nc {
                check_cancel(budget.cancel, &mut ops)?;
                if ops > MAX_LATTICE_OPS {
                    aborted = true;
                    break 'anchor;
                }
                anchor[r][c] = if c > 0 && !v_drawn(c, r) {
                    anchor[r][c - 1]
                } else if r > 0 && !h_drawn(r, c) {
                    anchor[r - 1][c]
                } else {
                    (r, c)
                };
            }
        }
        if aborted {
            *budget.scan_ops = budget.scan_ops.saturating_add(ops);
            return Ok(h_used);
        }
        let mut cells: Vec<Vec<Vec<&Word>>> = vec![vec![Vec::new(); nc]; nr];
        let mut any = 0;
        for (wi, w) in words.iter().enumerate() {
            let c = w.bbox.center();
            if used[wi] || !bbox.contains(c) {
                continue;
            }
            let (Some(r), Some(k)) = (ys.windows(2).position(|p| c.y >= p[0] && c.y < p[1]), xs.windows(2).position(|p| c.x >= p[0] && c.x < p[1])) else { continue };
            let (ar, ac) = anchor[r][k];
            cells[ar][ac].push(w);
            used[wi] = true;
            any += 1;
        }
        if any < 2 {
            continue;
        }
        let grid: Vec<Vec<String>> = cells.into_iter().map(|row| row.into_iter().map(|mut ws| cell_text(&mut ws)).collect()).collect();
        // Rows and columns with nothing in them were drawn for spacing; export drops them, while
        // the editing geometry keeps drawn blank rows and columns as part of the grid.
        let kept: Vec<usize> = if keep_empty {
            (0..nr).collect()
        } else {
            (0..nr).filter(|&r| grid[r].iter().any(|c| !c.is_empty())).collect()
        };
        let keep: Vec<usize> = if keep_empty {
            (0..nc).collect()
        } else {
            (0..nc).filter(|&c| kept.iter().any(|&r| !grid[r][c].is_empty())).collect()
        };
        let rows: Vec<Vec<String>> = kept.iter().map(|&r| keep.iter().map(|&c| grid[r][c].clone()).collect()).collect();
        if rows.len() < 2 || keep.len() < 2 {
            continue;
        }
        for &i in &hi {
            h_used[i] = true;
        }
        // A cell merged over others (the rules between them not drawn) spans the rows and columns
        // kept of them: the rectangle from its text rightward along its row, then down as far as
        // whole rows of it are merged into it (the rest of an L-shaped merge holds no text).
        let mut spans = Vec::new();
        for (r, &gr) in kept.iter().enumerate() {
            for (c, &gc) in keep.iter().enumerate() {
                if anchor[gr][gc] != (gr, gc) {
                    continue;
                }
                let c1 = (gc..nc).take_while(|&x| anchor[gr][x] == (gr, gc)).last().unwrap_or(gc);
                let r1 = (gr..nr).take_while(|&y| (gc..=c1).all(|x| anchor[y][x] == (gr, gc))).last().unwrap_or(gr);
                let (rows_over, cols_over) = (kept.iter().filter(|&&y| y >= gr && y <= r1).count(), keep.iter().filter(|&&x| x >= gc && x <= c1).count());
                if rows_over * cols_over > 1 {
                    spans.push(CellSpan { row: r, col: c, rows: rows_over, cols: cols_over });
                }
            }
        }
        // Each column as wide as the grid up to the next kept one (an empty column it absorbed).
        let ends: Vec<f32> = keep.iter().skip(1).map(|&c| xs[c]).chain([xs[nc]]).collect();
        let widths = keep.iter().zip(&ends).map(|(&c, e)| (e - xs[c]) / (xs[nc] - xs[0]).max(1.0)).collect();
        let cols = keep.iter().map(|&c| (xs[c], xs[c + 1])).collect();
        let xs = kept_axis_edges(&xs, &keep);
        let ys = kept_axis_edges(&ys, &kept);
        let header_rows = usize::from(!row_looks_like_data(&rows[0], &rows[1..]));
        out.push(Found { bbox, rows, header_rows, method: TableMethod::Lattice, order: None, cols, spans, widths, xs, ys, chars: Vec::new() });
    }
    *budget.scan_ops = budget.scan_ops.saturating_add(ops);
    Ok(h_used)
}

/// Columns of the words in `rows` (each a row's words): the gutters no row's words cover
/// (but for a few spanning cells, as in a header).
fn columns(rows: &[Vec<&Word>], size: f32, page_w: f32, cancel: &CancelToken, scan_ops: &mut usize) -> Result<Vec<(f32, f32)>> {
    let mut x0 = f32::INFINITY;
    let mut x1 = f32::NEG_INFINITY;
    for w in rows.iter().flatten() {
        // Regression guard (T14-002): reject non-finite word coordinates before sizing bitmaps.
        if !finite_rect(&w.bbox) {
            return Ok(Vec::new());
        }
        x0 = x0.min(w.bbox.x0);
        x1 = x1.max(w.bbox.x1);
    }
    let span = x1 - x0;
    if !x0.is_finite() || !x1.is_finite() || !span.is_finite() || span <= 0.0 || !size.is_finite() {
        return Ok(Vec::new());
    }
    // Regression guard (T14-002): bound accepted horizontal span relative to page width and enforce
    // a hard cap on bin count `n` before allocating `cover`/`mark` so hostile 1e9 coordinates
    // cannot trigger multi-gigabyte allocations.
    let step = 0.5f32;
    let base_w = if page_w.is_finite() { page_w } else { 0.0 };
    let max_span = (base_w.max(1000.0) * 4.0).min((MAX_COLUMN_BINS - 1) as f32 * step);
    if span > max_span {
        return Ok(Vec::new());
    }
    let bins = (span / step).ceil();
    if !bins.is_finite() || bins < 0.0 || bins as usize >= MAX_COLUMN_BINS {
        return Ok(Vec::new());
    }
    let n = bins as usize + 1;
    if rows.len().checked_mul(n).is_none_or(|work| work > MAX_COLUMN_WORK) {
        return Ok(Vec::new());
    }
    let mut cover = vec![0usize; n];
    let mut mark = vec![false; n];
    let mut ops = 0usize;
    for row in rows {
        check_cancel(cancel, &mut ops)?;
        mark.fill(false);
        for w in row {
            let a = (((w.bbox.x0 - x0) / step).max(0.0) as usize).min(n - 1);
            let b = (((w.bbox.x1 - x0) / step).max(0.0) as usize).min(n - 1);
            if a <= b {
                mark[a..=b].fill(true);
            }
        }
        for (c, &m) in cover.iter_mut().zip(&mark) {
            *c += m as usize;
        }
        ops = ops.saturating_add(n);
        if cancel.is_cancelled() {
            return Err(Error::cancelled());
        }
    }
    let allowed = rows.len() / 5;
    let min_gap = (0.6 * size / step) as usize;
    // `size` is word bbox height (~1.12-1.15 em for standard fonts) and `mark[a..=b]` is
    // inclusive of both boundary bins, so 0.60 em numeric gutters fall in 0.45..0.60 * size.
    // Keep 0.6 * size for general text (a fixed-pitch Courier space is 0.60 em and must not split
    // a command column like "git add"), and allow 0.45..0.60 * size only between numeric columns.
    let min_num_gap = (0.45 * size / step) as usize;
    let mut cols = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < n {
        if cover[i] <= allowed {
            let s = i;
            while i < n && cover[i] <= allowed {
                i += 1;
            }
            let width = i - s;
            let mut accept = width >= min_gap.max(2);
            if !accept && width >= min_num_gap.max(2) && s > 0 && i < n {
                let gx0 = x0 + s as f32 * step;
                let gx1 = x0 + i as f32 * step;
                let mut both = 0usize;
                let mut all_numeric = true;
                let mut left_digit = false;
                let mut right_digit = false;
                for row in rows {
                    check_cancel(cancel, &mut ops)?;
                    let mut left: Option<&Word> = None;
                    let mut right: Option<&Word> = None;
                    for &w in row {
                        if w.bbox.x1 <= gx0 + step && left.is_none_or(|p| w.bbox.x1 > p.bbox.x1) {
                            left = Some(w);
                        } else if w.bbox.x0 >= gx1 - step && right.is_none_or(|p| w.bbox.x0 < p.bbox.x0) {
                            right = Some(w);
                        }
                    }
                    if let (Some(l), Some(r)) = (left, right) {
                        let r_ok = is_numeric_cell(&r.text) || is_currency_sign(&r.text);
                        if !is_numeric_cell(&l.text) || !r_ok {
                            all_numeric = false;
                            break;
                        }
                        both += 1;
                        left_digit |= l.text.chars().any(|c| c.is_ascii_digit());
                        right_digit |= r.text.chars().any(|c| c.is_ascii_digit()) || is_currency_sign(&r.text);
                    }
                }
                accept = all_numeric && both >= 2 && left_digit && right_digit;
            }
            if accept && s > 0 && i < n {
                cols.push((x0 + start as f32 * step, x0 + s as f32 * step));
                start = i;
            }
        } else {
            i += 1;
        }
    }
    *scan_ops = scan_ops.saturating_add(ops);
    cols.push((x0 + start as f32 * step, x1));
    Ok(cols)
}

/// Words into rows by their lines' vertical overlap, top to bottom.
fn rows_of(ws: Vec<&Word>) -> Vec<Vec<&Word>> {
    rows_by(ws, true)
}

/// Words into rows by their vertical overlap with each row's box, grown by each word (`grow`),
/// or its first word's alone (a label centred on several rows, "(A)" beside four, would chain a
/// growing box's rows into one).
fn rows_by(ws: Vec<&Word>, grow: bool) -> Vec<Vec<&Word>> {
    let mut ws = ws;
    ws.sort_by(|a, b| a.bbox.y0.total_cmp(&b.bbox.y0));
    let mut rows: Vec<(Rect, Vec<&Word>)> = Vec::new();
    for w in ws {
        if let Some((r, m)) = rows.last_mut()
            && w.bbox.y1.min(r.y1) - w.bbox.y0.max(r.y0) > 0.4 * w.bbox.height().min(r.height())
        {
            if grow {
                *r = r.union(&w.bbox);
            }
            m.push(w);
            continue;
        }
        rows.push((w.bbox, vec![w]));
    }
    rows.into_iter().map(|(_, m)| m).collect()
}

/// A grid from rows of words and columns; a header row's phrase spanning several columns goes
/// in each (so "BLEU" heads both of its columns).
fn grid(rows: &[Vec<&Word>], cols: &[(f32, f32)], header_rows: usize) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    for (ri, row) in rows.iter().enumerate() {
        let mut cells: Vec<Vec<&Word>> = vec![Vec::new(); cols.len()];
        if ri < header_rows {
            // Phrases: words closer than a space and a half.
            let mut sorted = row.clone();
            sorted.sort_by(|a, b| a.bbox.x0.total_cmp(&b.bbox.x0));
            let mut phrases: Vec<Vec<&Word>> = Vec::new();
            for w in sorted {
                match phrases.last_mut() {
                    Some(p) if w.bbox.x0 - p.last().unwrap().bbox.x1 < 0.5 * w.bbox.height() => p.push(w),
                    _ => phrases.push(vec![w]),
                }
            }
            for p in phrases {
                let (a, b) = (p[0].bbox.x0, p.last().unwrap().bbox.x1);
                let hit: Vec<usize> = (0..cols.len()).filter(|&c| b.min(cols[c].1) - a.max(cols[c].0) > 0.0).collect();
                let hit = if hit.is_empty() { vec![col_of(cols, (a + b) / 2.0)] } else { hit };
                for c in hit {
                    cells[c].extend(p.iter().copied());
                }
            }
        } else {
            for w in row {
                cells[col_of(cols, w.bbox.center().x)].push(w);
            }
        }
        out.push(cells.into_iter().map(|mut ws| cell_text(&mut ws)).collect());
    }
    out
}

/// A row's phrases (words closer than half their height), as x ranges.
fn phrases(row: &[&Word]) -> Vec<(f32, f32)> {
    let mut ws = row.to_vec();
    ws.sort_by(|a, b| a.bbox.x0.total_cmp(&b.bbox.x0));
    let mut out: Vec<(f32, f32)> = Vec::new();
    for w in ws {
        match out.last_mut() {
            Some(p) if w.bbox.x0 - p.1 < 0.5 * w.bbox.height() => p.1 = p.1.max(w.bbox.x1),
            _ => out.push((w.bbox.x0, w.bbox.x1)),
        }
    }
    out
}

/// Whether `row` has the word-level shape of a footnote line (a mark followed by a single phrase
/// containing letters), returning its words sorted left to right.
fn note_shape<'a>(row: &[&'a Word]) -> Option<Vec<&'a Word>> {
    if row.len() < 3 {
        return None;
    }
    let mut ws = row.to_vec();
    ws.sort_by(|a, b| a.bbox.x0.total_cmp(&b.bbox.x0));
    let mark = ws[0].text.trim_end_matches([')', '.']);
    let marked = matches!(mark, "*" | "**" | "†" | "‡")
        || (1..=2).contains(&mark.chars().count()) && mark.chars().all(|c| c.is_ascii_digit() || "⁰¹²³⁴⁵⁶⁷⁸⁹".contains(c));
    if marked && phrases(&ws[1..]).len() == 1 && ws[1..].iter().any(|w| w.text.chars().any(char::is_alphabetic)) {
        Some(ws)
    } else {
        None
    }
}

/// Cheap pre-filter for `notes_below`: checks word-level note/single-phrase structure before
/// scanning the table above for its median word height.
fn notes_below_shape(rows: &[Vec<&Word>]) -> bool {
    rows.first().is_some_and(|r| note_shape(r).is_some())
        && rows[1..].iter().all(|r| phrases(r).len() == 1 || note_shape(r).is_some())
}

/// Whether the rows under a table's rule are its footnotes, and at most a title after them: lines
/// of text, the first a note's (a mark, then words) in type smaller than the table's (`table_h`).
fn notes_below(rows: &[Vec<&Word>], table_h: f32) -> bool {
    if !table_h.is_finite() || table_h <= 0.0 {
        return false;
    }
    let note = |row: &[&Word]| {
        let Some(ws) = note_shape(row) else {
            return false;
        };
        ws[1].bbox.x0 - ws[0].bbox.x1 < 1.5 * table_h && ws.iter().all(|w| w.bbox.height() < 0.9 * table_h)
    };
    rows.first().is_some_and(|r| note(r)) && rows[1..].iter().all(|r| phrases(r).len() == 1 || note(r))
}

/// How many columns a group has when the labels under the headings repeat once a group ("2024 2023
/// 2024 2023"), the first column's aside. A label's note in brackets may differ from group to group
/// ("2023 (adjusted)" beside "2023").
fn group_size(labels: &[String]) -> Option<usize> {
    let raw = labels.get(1..)?;
    let period = |ls: &[&str]| {
        let n = ls.iter().skip(1).position(|l| *l == ls[0])? + 1;
        let repeat = ls.len().is_multiple_of(n) && ls.chunks(n).all(|g| g == &ls[..n]);
        let distinct = (0..n).all(|i| !ls[i].is_empty() && !ls[..i].contains(&ls[i]));
        (n >= 2 && repeat && distinct).then_some(n)
    };
    let exact: Vec<&str> = raw.iter().map(|s| s.trim()).collect();
    if let Some(n) = period(&exact) {
        return Some(n);
    }
    let stripped: Vec<&str> = exact
        .iter()
        .map(|&l| l.strip_suffix(')').and_then(|s| s.rsplit_once(" (")).map_or(l, |(b, _)| b.trim()))
        .collect();
    period(&stripped)
}

/// A row's headings over groups of columns.
struct GroupHeads {
    /// Each group's heading and its right edge, `None` where it has none.
    heads: Vec<Option<(String, f32)>>,
    /// The one text is over every group.
    same: bool,
}

/// A row's headings over groups of `n` columns. A heading set over one of its group's columns
/// ("Joint ventures", flush right over 2023) heads the others too; one reaching over several
/// groups heads them when it's centred on them.
fn group_heads(row: &[&Word], cols: &[(f32, f32)], n: usize) -> Option<GroupHeads> {
    let heads: Vec<(f32, f32)> = phrases(row).into_iter().filter(|p| col_of(cols, (p.0 + p.1) / 2.0) > 0).collect();
    // One alone may be a note on its column ("Restated").
    if heads.len() < 2 {
        return None;
    }
    let groups: Vec<(f32, f32)> = cols[1..].chunks(n).map(|g| (g[0].0, g[n - 1].1)).collect();
    let mut out: Vec<Option<(String, f32)>> = vec![None; groups.len()];
    let count = heads.len();
    let mut seen = std::collections::HashSet::new();
    for (x0, x1) in heads {
        let a = groups.iter().position(|g| x1 > g.0 && x0 < g.1)?;
        let b = groups.iter().rposition(|g| x1 > g.0 && x0 < g.1)?;
        let (left, right) = (groups[a].0, groups[b].1);
        let centred = ((x0 + x1) / 2.0 - (left + right) / 2.0).abs() <= 0.15 * (right - left);
        if x0 <= cols[0].1 || b > a && !centred || out[a..=b].iter().any(Option::is_some) {
            return None;
        }
        let mut ws: Vec<&Word> = row.iter().copied().filter(|w| w.bbox.center().x >= x0 && w.bbox.center().x <= x1).collect();
        let head = cell_text(&mut ws);
        if head.is_empty() {
            return None;
        }
        seen.insert(head.clone());
        out[a..=b].fill(Some((head, x1)));
    }
    let same = seen.len() == 1 && count == groups.len();
    (same || seen.len() == count).then_some(GroupHeads { heads: out, same })
}

/// Writes each heading above a row of repeated labels into all the columns it heads, over any
/// number of levels ("Lifetime expected credit loss", "Credit impaired", "(Stage 3)", then years).
fn spread_group_heads(rows: &[Vec<&Word>], grid_rows: &mut [Vec<String>], cols: &[(f32, f32)], size: f32) {
    let mut top = 0;
    for r in 1..rows.len() {
        if grid_rows[r].len() != cols.len() {
            continue;
        }
        let Some(n) = group_size(&grid_rows[r]) else { continue };
        let mut levels: Vec<_> = rows[top..r].iter().map(|row| group_heads(row, cols, n)).collect();
        // The same text over each group is a label's own first line ("Interest rate" over "risk"),
        // unless the groups' own headings come between ("31 December" over "2024" and "2023").
        let last = levels.iter().rposition(|l| l.as_ref().is_some_and(|l| !l.same)).unwrap_or(0);
        if let Some((Some(first), below)) = levels.split_first_mut()
            && !first.same
        {
            let first = &mut first.heads;
            // Which groups have words of their own under the first level.
            let under: Vec<bool> = (0..first.len())
                .map(|g| {
                    grid_rows[top + 1..r].iter().zip(below.iter()).any(|(row, level)| {
                        !level.as_ref().is_some_and(|l| l.same) && row[1 + g * n..1 + (g + 1) * n].iter().any(|c| !c.is_empty())
                    })
                })
                .collect();
            // Headings set from the top line down (one, "Total", has nothing under it) and flush
            // right: a group headed only lower down is under the next heading to its right, when
            // that has subheadings too. Set from the bottom line up, the first line is only the
            // start of a longer heading ("Financial" over "investments", beside "Loans").
            let from_top = first.iter().zip(&under).any(|(h, u)| h.is_some() && !u);
            let flush = first.iter().enumerate().all(|(g, h)| h.as_ref().is_none_or(|h| (h.1 - cols[(g + 1) * n].1).abs() < 0.5 * size));
            if from_top && flush {
                for g in (0..first.len() - 1).rev() {
                    if first[g].is_none() && under[g] && under[g + 1] {
                        first[g] = first[g + 1].clone();
                    }
                }
            }
        }
        for (k, (row, level)) in grid_rows[top..r].iter_mut().zip(levels).enumerate() {
            let Some(level) = level.filter(|l| !l.same || k < last) else { continue };
            for (cells, head) in row[1..].chunks_mut(n).zip(level.heads) {
                if let Some((head, _)) = head {
                    cells.fill(head);
                }
            }
        }
        top = r + 1;
    }
}

/// The column holding `x`, else the nearest.
fn col_of(cols: &[(f32, f32)], x: f32) -> usize {
    let dist = |c: &(f32, f32)| if x < c.0 { c.0 - x } else if x > c.1 { x - c.1 } else { 0.0 };
    (0..cols.len()).min_by(|&a, &b| dist(&cols[a]).total_cmp(&dist(&cols[b]))).unwrap_or(0)
}

/// Two columns and one cell the same lone word in nearly every row: a list of phrases set justified
/// in a narrow column, its words pushed apart and its long names wrapped (Arabic Wikipedia's Cairo:
/// "مسجد قايتباي،", "مسجد قلاوون،", ... read as "Mosque" beside each name), not a table. A word
/// the rows share within longer cells ("Arithmetic Operators", "55 vom Hundert") is a table's.
fn justified_list(rows: &[Vec<String>]) -> bool {
    let cols = rows.iter().map(|r| r.iter().filter(|c| !c.trim().is_empty()).count()).max().unwrap_or(0);
    if cols != 2 || rows.len() < 3 {
        return false;
    }
    let mut counts: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for r in rows {
        let words: std::collections::HashSet<&str> = r.iter().map(|c| c.trim()).filter(|w| w.chars().count() >= 2 && w.chars().all(char::is_alphabetic)).collect();
        for w in words {
            *counts.entry(w).or_default() += 1;
        }
    }
    counts.values().any(|&n| n * 10 >= rows.len() * 8)
}

/// Three columns or more, most of each one's cells a line of running text (five words or more):
/// columns of prose between rules (census page 9's three under its chart, a line a cell, its words
/// cut at line ends), not a table. A table's long descriptions fill a column or two (W-9's
/// accounts and whose name to give), not three.
fn running_text(rows: &[Vec<String>]) -> bool {
    let n = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    let prose = (0..n)
        .filter(|&c| {
            let cells: Vec<&str> = rows.iter().filter_map(|r| r.get(c)).map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
            cells.len() >= 3 && cells.iter().filter(|s| s.split_whitespace().count() >= 5).count() * 10 >= cells.len() * 6
        })
        .count();
    prose >= 3
}

/// Header rows written as one (GFM has one): each column's texts joined.
fn one_header(mut rows: Vec<Vec<String>>, header_rows: usize) -> Vec<Vec<String>> {
    if header_rows <= 1 || rows.len() <= header_rows {
        return rows;
    }
    let head: Vec<Vec<String>> = rows.drain(..header_rows).collect();
    let n = head[0].len();
    let joined: Vec<String> = (0..n)
        .map(|c| {
            let mut parts: Vec<&str> = Vec::new();
            for r in &head {
                let t = r[c].as_str();
                if !t.is_empty() && parts.last() != Some(&t) {
                    parts.push(t);
                }
            }
            parts.join(" ")
        })
        .collect();
    rows.insert(0, joined);
    rows
}

/// Page-level bounds passed into table scans.
struct Scan<'a> {
    auto: bool,
    page_w: f32,
    vs: &'a [Seg],
    cancel: &'a CancelToken,
    scan_ops: &'a mut usize,
}

/// A two-rule hybrid candidate held back until every other ruled table has claimed its words,
/// so the aligned-table probe runs against the final free-word set rather than a mid-loop snapshot.
struct Deferred {
    mine: Vec<usize>,
    top: f32,
    bottom: f32,
    region: Rect,
    enclosed_rows: Vec<Vec<String>>,
    /// True when the rules cover only trailing numeric columns beside unused left-hand row words.
    partial_trailing: bool,
    found: Found,
}

fn has_prose_across(strip: Vec<&Word>, left: f32, right: f32) -> bool {
    rows_of(strip).into_iter().any(|row| {
        if row.len() < 6 {
            return false;
        }
        let row_h = median(row.iter().map(|w| w.bbox.height()).collect()).max(4.0);
        let mut ws = row;
        ws.sort_by(|a, b| a.bbox.x0.total_cmp(&b.bbox.x0));
        let mut start = 0usize;
        while start < ws.len() {
            let mut end = start + 1;
            let mut x1 = ws[start].bbox.x1;
            while end < ws.len() && ws[end].bbox.x0 - x1 < 0.55 * row_h {
                x1 = x1.max(ws[end].bbox.x1);
                end += 1;
            }
            if end - start >= 6 {
                let (px0, px1) = (ws[start].bbox.x0, x1);
                if (px0 < left - 3.0 * row_h && px1 > left + 3.0 * row_h)
                    || (px0 < right - 3.0 * row_h && px1 > right + 3.0 * row_h)
                {
                    return true;
                }
            }
            start = end;
        }
        false
    })
}

/// Rules drawn a piece per column with a sliver of space between (a statement's subtotal rules: one
/// piece under the labels and the first amounts, one under each further column of amounts) as one,
/// so the later columns aren't left out of the table their rows are in. The gap is wider than
/// `merge` allows, so the words must agree: the same gap in two rules or more, only amounts right
/// of it, labels with amounts left of it in the same rows, and no vertical divider in the gap.
/// A table beside another has labels of its own, and pieces that don't start at the labels stay apart.
fn join_rule_pieces(segs: Vec<Seg>, vs: &[Seg], words: &[Word], index: &WordIndex, cancel: &CancelToken, scan_ops: &mut usize) -> Result<Vec<Seg>> {
    let mut ops = 0usize;
    check_cancel_work(cancel, &mut ops, segs.len().saturating_add(vs.len()).saturating_add(words.len()))?;
    let page_size = median(
        words
            .iter()
            .filter(|w| finite_rect(&w.bbox) && w.bbox.height() > 0.0)
            .map(|w| w.bbox.height())
            .collect(),
    );
    let max_gap = 0.7 * page_size;
    if !(max_gap > 0.0 && max_gap.is_finite()) {
        *scan_ops = scan_ops.saturating_add(ops);
        return Ok(segs);
    }
    let mut segs: Vec<Seg> = segs
        .into_iter()
        .filter(|s| s.at.is_finite() && s.a.is_finite() && s.b.is_finite() && s.b > s.a + 1.0)
        .collect();
    segs.sort_by(|p, q| p.at.total_cmp(&q.at).then(p.a.total_cmp(&q.a)));
    let mut vs_by_x: Vec<&Seg> = vs
        .iter()
        .filter(|v| v.at.is_finite() && v.a.is_finite() && v.b.is_finite() && v.b > v.a)
        .collect();
    vs_by_x.sort_by(|a, b| a.at.total_cmp(&b.at));
    // Each piece's next one on its line. Work is bounded: a mesh of pieces isn't a statement.
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    for (i, s) in segs.iter().enumerate() {
        let from = segs.partition_point(|t| t.at < s.at - 2.0);
        let mut next: Option<usize> = None;
        for (j, t) in segs.iter().enumerate().skip(from).take_while(|(_, t)| t.at <= s.at + 2.0) {
            check_cancel(cancel, &mut ops)?;
            let gap = t.a - s.b;
            if gap > 0.0 && gap <= max_gap && next.is_none_or(|n| t.a < segs[n].a) {
                next = Some(j);
            }
        }
        if ops > MAX_JOIN_OPS {
            *scan_ops = scan_ops.saturating_add(ops);
            return Ok(segs);
        }
        pairs.extend(next.map(|j| (i, j)));
    }
    pairs.sort_by(|p, q| segs[p.0].b.total_cmp(&segs[q.0].b).then(segs[p.0].at.total_cmp(&segs[q.0].at)));
    // Gaps left to right: `joined` tracks each piece's root segment.
    let mut joined: Vec<usize> = (0..segs.len()).collect();
    let mut out = segs.clone();
    while !pairs.is_empty() {
        check_cancel_work(cancel, &mut ops, pairs.len())?;
        if ops > MAX_JOIN_OPS {
            break;
        }
        let (p0_i, p0_j) = pairs[0];
        let first_root = find_root(&mut joined, p0_i);
        let first_a = out[first_root].a;
        let left_b = segs[p0_i].b;
        let right_a = segs[p0_j].a;
        let (same, rest): (Vec<_>, Vec<_>) = pairs.into_iter().partition(|&(i, j)| {
            let root = find_root(&mut joined, i);
            (out[root].a - first_a).abs() <= 6.0 && (segs[i].b - left_b).abs() <= 2.0 && (segs[j].a - right_a).abs() <= 2.0
        });
        pairs = rest;
        let ys = || same.iter().map(|&(i, _)| segs[i].at);
        let (top, bottom) = (ys().fold(f32::MAX, f32::min), ys().fold(f32::MIN, f32::max));
        if bottom - top <= 4.0 {
            continue;
        }
        // A vertical divider inside the gap separates independent side-by-side tables.
        let v_lo = vs_by_x.partition_point(|v| v.at < left_b - 1.0);
        let mut divided = false;
        for &v in &vs_by_x[v_lo..] {
            if v.at > right_a + 1.0 {
                break;
            }
            check_cancel(cancel, &mut ops)?;
            if ops > MAX_JOIN_OPS {
                divided = true;
                break;
            }
            if v.a < bottom + 3.0 && v.b > top - 3.0 {
                divided = true;
                break;
            }
        }
        if ops > MAX_JOIN_OPS {
            break;
        }
        if divided {
            continue;
        }
        let end = same.iter().map(|&(_, j)| segs[j].b).fold(f32::MIN, f32::max);
        let strip = index.y_range(words, top, bottom);
        check_cancel_work(cancel, &mut ops, strip.len())?;
        if ops > MAX_JOIN_OPS {
            break;
        }
        let ws: Vec<&Word> = strip
            .iter()
            .map(|&k| &words[k])
            .filter(|w| {
                let c = w.bbox.center();
                c.y > top && c.y < bottom && c.x > first_a - 2.0 && c.x < end + 2.0
            })
            .collect();
        let lettered = |w: &&Word| w.text.chars().any(char::is_alphabetic);
        let figure = |w: &&Word| is_data_number(&w.text);
        let (mut amounts, mut mixed, mut labelled) = (0usize, 0usize, 0usize);
        for row in rows_of(ws) {
            let (l, r): (Vec<&Word>, Vec<&Word>) = row.into_iter().partition(|w| w.bbox.center().x < right_a);
            if !r.iter().any(figure) {
                continue;
            }
            if r.iter().any(lettered) {
                mixed += 1;
                continue;
            }
            amounts += 1;
            labelled += usize::from(l.iter().any(lettered) && l.iter().any(figure));
        }
        // A dated heading ("June 28, 2024") may be over the amounts.
        if labelled < 2 || labelled * 2 < amounts || mixed * 3 > amounts {
            continue;
        }
        for (i, j) in same {
            let k = find_root(&mut joined, i);
            let rj = find_root(&mut joined, j);
            if rj != k {
                joined[rj] = k;
                out[k].a = out[k].a.min(out[rj].a);
                out[k].b = out[k].b.max(out[rj].b);
            }
        }
    }
    *scan_ops = scan_ops.saturating_add(ops);
    Ok(out
        .into_iter()
        .enumerate()
        .filter(|(k, _)| find_root(&mut joined, *k) == *k)
        .map(|(_, s)| s)
        .collect())
}

/// Columns grown over the words few rows have in the gutters, which `col_of` would give to the
/// nearer column: a currency sign set apart before its amount ("$ 331,233   $ 364,980" is in few of
/// a statement's rows) is that amount's, and the end of a long label is the label's. Signs in enough
/// rows to read as a column are their amounts' too. Because both `grid()` and `x_edges()` use
/// `cols`, cell text and editable column boundaries stay in lockstep.
fn grow_columns(cols: &mut Vec<(f32, f32)>, rows: &[Vec<&Word>], size: f32) {
    let rows: Vec<Vec<&Word>> = rows
        .iter()
        .map(|r| {
            let mut ws = r.clone();
            ws.sort_by(|a, b| a.bbox.x0.total_cmp(&b.bbox.x0));
            ws
        })
        .collect();
    let sign = |w: &Word| is_currency_sign(&w.text);
    // Signs after their amounts ("100 €  200 €" or "460 $  860 $") are left alone: a trailing sign
    // at a row's end or tightly attached after a preceding word/number is a postfix unit.
    let has_trailing_sign = rows.iter().any(|r| r.last().is_some_and(|w| sign(w)));
    let is_leading_sign = |ws: &[&Word], i: usize| {
        sign(ws[i])
            && ws.get(i + 1).is_some_and(|n| is_numeric_cell(&n.text))
            && (i == 0 || ws[i].bbox.x0 - ws[i - 1].bbox.x1 >= 0.4 * size)
    };
    if !has_trailing_sign {
        // Each column: whether it has words, and whether they're all leading signs with the next
        // column's amount after them. A section's heading over the columns has no say.
        let mut signs = vec![(false, true); cols.len()];
        for r in rows.iter().filter(|r| r.iter().any(|w| is_numeric_cell(&w.text))) {
            let at: Vec<usize> = r.iter().map(|w| col_of(cols, w.bbox.center().x)).collect();
            for (i, _w) in r.iter().enumerate() {
                let c = &mut signs[at[i]];
                c.0 = true;
                c.1 &= is_leading_sign(r, i) && r.get(i + 1).is_some_and(|_| at[i + 1] == at[i] + 1);
            }
        }
        for c in (0..cols.len().saturating_sub(1)).rev() {
            if signs[c] == (true, true) {
                cols[c + 1].0 = cols[c].0;
                cols.remove(c);
            }
        }
    }
    if cols.len() < 2 {
        return;
    }
    if !has_trailing_sign {
        for r in &rows {
            for i in 0..r.len().saturating_sub(1) {
                if !is_leading_sign(r, i) {
                    continue;
                }
                let (s_word, n_word) = (r[i], r[i + 1]);
                let c = col_of(cols, n_word.bbox.center().x);
                if c > 0 && s_word.bbox.x0 > cols[c - 1].1 {
                    cols[c].0 = cols[c].0.min(s_word.bbox.x0);
                }
            }
        }
    }
    for ws in &rows {
        if !ws.first().is_some_and(|w| w.bbox.x0 < cols[0].1) {
            continue;
        }
        let mut end = ws[0].bbox.x1;
        let mut n = 1;
        while n < ws.len() && ws[n].bbox.x0 - end < 0.4 * size {
            end = end.max(ws[n].bbox.x1);
            n += 1;
        }
        // A heading alone in its row may be over every column.
        if end < cols[1].0 && ws[n..].iter().any(|w| is_numeric_cell(&w.text)) {
            cols[0].1 = cols[0].1.max(end);
        }
    }
}

struct HybridCtx<'a> {
    hs: &'a [Seg],
    free: &'a [Seg],
    words: &'a [Word],
    used: &'a [bool],
    out: &'a [Found],
    index: &'a WordIndex,
}

/// A statement's opening rows: those between its headings' underline, drawn a piece per column of
/// amounts, and its first full rule (often a subtotal's, well into the table). Two such rows are
/// too few for a table of their own, and their amounts would be left in the text. Their words, and
/// the underline's place.
fn opening_rows(region: &Rect, size: f32, ctx: &HybridCtx<'_>, scan: &mut Scan<'_>) -> Result<Option<(Vec<usize>, f32)>> {
    if !(size > 0.0 && size.is_finite()) {
        return Ok(None);
    }
    check_cancel_work(scan.cancel, scan.scan_ops, ctx.hs.len())?;
    let amounts_x0 = region.x0 + 0.3 * region.width();
    let max_gap = 0.7 * size;
    let open = ctx
        .hs
        .iter()
        .filter(|h| h.at < region.y0 - size && h.a > amounts_x0 && (h.b - region.x1).abs() <= 6.0)
        .filter(|h| {
            // `merge` leaves the rules in order down the page.
            let from = ctx.hs.partition_point(|l| l.at < h.at - 2.0);
            ctx.hs[from..]
                .iter()
                .take_while(|l| l.at <= h.at + 2.0)
                .any(|l| l.a > amounts_x0 && l.b < h.a && h.a - l.b <= max_gap)
        })
        .map(|h| h.at)
        .max_by(f32::total_cmp);
    let Some(open) = open else {
        return Ok(None);
    };
    // Do not cross an earlier committed table or another full-width rule.
    if ctx
        .out
        .iter()
        .any(|t| t.bbox.y0 < region.y0 && t.bbox.y1 > open && t.bbox.x1 > region.x0 && t.bbox.x0 < region.x1)
    {
        return Ok(None);
    }
    let f_lo = ctx.free.partition_point(|r| r.at <= open + 2.0);
    if ctx.free[f_lo..]
        .iter()
        .take_while(|r| r.at < region.y0 - 2.0)
        .any(|r| r.a <= region.x0 + 8.0 && r.b >= region.x1 - 8.0)
    {
        return Ok(None);
    }
    let raw = ctx.index.y_range(ctx.words, open, region.y0);
    check_cancel_work(scan.cancel, scan.scan_ops, raw.len())?;
    let strip: Vec<&Word> = raw
        .iter()
        .filter_map(|&k| (!ctx.used[k]).then_some(&ctx.words[k]))
        .filter(|w| {
            let y = w.bbox.center().y;
            y > open && y < region.y0
        })
        .collect();
    if has_prose_across(strip, region.x0 + 2.0, region.x1 - 2.0) {
        return Ok(None);
    }
    let mine: Vec<usize> = raw
        .iter()
        .copied()
        .filter(|&k| {
            let c = ctx.words[k].bbox.center();
            c.y > open && c.y < region.y0 && c.x > region.x0 && c.x < region.x1
        })
        .collect();
    if mine.iter().any(|&k| ctx.used[k]) {
        return Ok(None);
    }
    let (mut last, mut amounts) = (open, 0usize);
    for row in rows_of(mine.iter().map(|&k| &ctx.words[k]).collect()) {
        let Some((top, bottom)) = band_of(row.iter().copied()) else {
            return Ok(None);
        };
        let labelled = row.iter().any(|w| w.bbox.x0 < amounts_x0 && w.text.chars().any(char::is_alphabetic));
        // A row of amounts with its label, or a section's heading (not a table caption).
        match word_row_data_numbers(&row) {
            0 if phrases(&row).len() == 1 && row.len() <= 8 && !crate::doc::caption(&cell_text(&mut row.clone())) => {}
            2.. if labelled => amounts += 1,
            _ => return Ok(None),
        }
        if top - last > 2.5 * size {
            return Ok(None);
        }
        last = bottom;
    }
    Ok((amounts > 0 && region.y0 - last <= 2.5 * size).then_some((mine, open)))
}

/// A statement's closing total: the one row under the last full rule, closed by a rule under its
/// amounts alone. Its words, and that rule's place.
fn closing_total(region: &Rect, size: f32, ctx: &HybridCtx<'_>, scan: &mut Scan<'_>) -> Result<Option<(Vec<usize>, f32)>> {
    if !(size > 0.0 && size.is_finite()) {
        return Ok(None);
    }
    let lo = ctx.hs.partition_point(|h| h.at <= region.y1 + 0.8 * size);
    let mut close: Option<f32> = None;
    for h in &ctx.hs[lo..] {
        if h.at > region.y1 + 2.6 * size {
            break;
        }
        check_cancel(scan.cancel, scan.scan_ops)?;
        if h.a > region.x0 + 0.3 * region.width() && (h.b - region.x1).abs() <= 6.0 {
            close = Some(h.at);
            break;
        }
    }
    let Some(close) = close else {
        return Ok(None);
    };
    // Do not cross another full-width rule or an already-committed table.
    let f_lo = ctx.free.partition_point(|r| r.at <= region.y1 + 2.0);
    if ctx.free[f_lo..]
        .iter()
        .take_while(|r| r.at <= close)
        .any(|r| r.a <= region.x0 + 8.0 && r.b >= region.x1 - 8.0)
    {
        return Ok(None);
    }
    if ctx
        .out
        .iter()
        .any(|t| t.bbox.y0 < close && t.bbox.y1 > region.y1 && t.bbox.x1 > region.x0 && t.bbox.x0 < region.x1)
    {
        return Ok(None);
    }
    let raw = ctx.index.y_range(ctx.words, region.y1, close);
    check_cancel_work(scan.cancel, scan.scan_ops, raw.len())?;
    let strip: Vec<&Word> = raw
        .iter()
        .filter_map(|&k| (!ctx.used[k]).then_some(&ctx.words[k]))
        .filter(|w| {
            let y = w.bbox.center().y;
            y > region.y1 && y < close
        })
        .collect();
    if has_prose_across(strip, region.x0 + 2.0, region.x1 - 2.0) {
        return Ok(None);
    }
    let mine: Vec<usize> = raw
        .iter()
        .copied()
        .filter(|&k| {
            let c = ctx.words[k].bbox.center();
            !ctx.used[k] && c.y > region.y1 && c.y < close && c.x > region.x0 && c.x < region.x1
        })
        .collect();
    let mut rows = rows_of(mine.iter().map(|&k| &ctx.words[k]).collect());
    let Some(mut row) = rows.pop().filter(|_| rows.is_empty()) else {
        return Ok(None);
    };
    if crate::doc::caption(&cell_text(&mut row.clone())) {
        return Ok(None);
    }
    row.sort_by(|a, b| a.bbox.x0.total_cmp(&b.bbox.x0));
    let label = row[0].bbox.x0 < region.x0 + 0.3 * region.width() && row[0].text.chars().any(char::is_alphabetic);
    // A closing total under the table's last rule and over its closing underline may be an
    // unformatted 4-digit amount in 1900..=2199 (e.g. "$ 2100"), unlike top-of-table year headers.
    let total = row.last().is_some_and(|w| {
        let t = strip_trailing_footnote_marks(w.text.trim());
        !t.is_empty() && !is_dash_placeholder(t) && is_numeric_cell(t) && t.chars().any(|c| c.is_ascii_digit())
    });
    Ok((label && total).then_some((mine, close)))
}

/// Tables between horizontal rules of one width (booktabs' top, middle and bottom rules).
fn hybrid(hs: &[Seg], h_used: &[bool], words: &[Word], code: &[bool], used: &mut [bool], out: &mut Vec<Found>, scan: &mut Scan<'_>) -> Result<Vec<Deferred>> {
    let mut free: Vec<Seg> = hs.iter().zip(h_used).filter(|(_, u)| !**u).map(|(s, _)| *s).collect();
    if !free.iter().any(|s| s.b - s.a >= 60.0) {
        return Ok(Vec::new());
    }
    let index = WordIndex::new(words);
    free = join_rule_pieces(free, scan.vs, words, &index, scan.cancel, scan.scan_ops)?;
    free.retain(|s| s.b - s.a >= 60.0);
    free.sort_by(|a, b| a.at.total_cmp(&b.at).then(a.a.total_cmp(&b.a)));
    let mut taken = vec![false; free.len()];
    let mut deferred = Vec::new();
    for i in 0..free.len() {
        check_cancel(scan.cancel, scan.scan_ops)?;
        if taken[i] {
            continue;
        }
        let s = free[i];
        let set: Vec<usize> = (i..free.len()).filter(|&j| !taken[j] && (free[j].a - s.a).abs() <= 6.0 && (free[j].b - s.b).abs() <= 6.0).collect();
        // Consecutive rules with words between them, not too far apart.
        let mut run = vec![set[0]];
        let mut pending_empty: Option<usize> = None;
        for (idx, &j) in set[1..].iter().enumerate() {
            check_cancel(scan.cancel, scan.scan_ops)?;
            let prev_rule = pending_empty.unwrap_or(*run.last().unwrap());
            let (top, bottom) = (free[prev_rule].at, free[j].at);
            if bottom - top > 500.0 {
                break;
            }
            let raw_strip = index.y_range(words, top, bottom);
            check_cancel_work(scan.cancel, scan.scan_ops, raw_strip.len())?;
            let strip: Vec<&Word> = raw_strip
                .iter()
                .filter_map(|&k| (!used[k]).then_some(&words[k]))
                .filter(|w| {
                    let y = w.bbox.center().y;
                    y > top && y < bottom
                })
                .collect();
            if has_prose_across(strip, s.a, s.b) {
                break;
            }
            let between_words: Vec<&Word> = raw_strip
                .iter()
                .filter_map(|&k| (!used[k]).then_some(&words[k]))
                .filter(|w| {
                    let c = w.bbox.center();
                    c.y > top && c.y < bottom && c.x > s.a - 2.0 && c.x < s.b + 2.0
                })
                .collect();
            let between = between_words.len();
            // A gap four times the rows' so far (three known) with running text in it (a line of
            // eight words or more) set larger than the rows is past the table: the page's text down
            // to a rule under it (PLOS's Table 6, continued above the paper's text).
            let gaps: Vec<f32> = run.windows(2).map(|w| free[w[1]].at - free[w[0]].at).collect();
            let inside = |y0: f32, y1: f32| words.iter().filter(move |w| w.bbox.center().y > y0 && w.bbox.center().y < y1 && w.bbox.center().x > s.a - 2.0 && w.bbox.center().x < s.b + 2.0);
            let past = gaps.len() >= 3 && bottom - top > 4.0 * median(gaps) && {
                let rows = median(inside(free[run[0]].at, top).map(|w| w.bbox.height()).collect());
                let larger: Vec<&Word> = inside(top, bottom).filter(|w| w.bbox.height() > 1.15 * rows).collect();
                larger.iter().any(|w| larger.iter().filter(|o| o.line == w.line).count() >= 8)
            };
            if past {
                break;
            }
            if between == 0 {
                // Bridge a narrow empty band (a double rule or a single blank spacer row between
                // a table's headings and its aligned data rows) while still breaking on wide blank
                // margins or a completed table's double bottom rule. Keep the rule pending until
                // the following non-empty band is also accepted so a rejected band cannot leave a
                // dangling rule in `run`.
                let mut bridge = false;
                if pending_empty.is_none()
                    && run.len() >= 2
                    && let Some(&next_j) = set.get(idx + 2)
                {
                    let next_bottom = free[next_j].at;
                    if next_bottom - bottom <= 500.0 {
                        let raw_above = index.y_range(words, free[run[0]].at, top);
                        check_cancel_work(scan.cancel, scan.scan_ops, raw_above.len())?;
                        let above_words: Vec<&Word> = raw_above
                            .iter()
                            .filter_map(|&k| (!used[k]).then_some(&words[k]))
                            .filter(|w| {
                                let c = w.bbox.center();
                                c.y > free[run[0]].at && c.y < top && c.x > s.a - 2.0 && c.x < s.b + 2.0
                            })
                            .collect();
                        if !above_words.is_empty() {
                            let row_h = median(above_words.iter().map(|w| w.bbox.height()).collect()).max(4.0);
                            if bottom - top <= 2.0 * row_h {
                                let is_double_rule = bottom - top <= 4.0;
                                let raw_next = index.y_range(words, bottom, next_bottom);
                                check_cancel_work(scan.cancel, scan.scan_ops, raw_next.len())?;
                                let next_words: Vec<&Word> = raw_next
                                    .iter()
                                    .filter_map(|&k| (!used[k]).then_some(&words[k]))
                                    .filter(|w| {
                                        let c = w.bbox.center();
                                        c.y > bottom && c.y < next_bottom && c.x > s.a - 2.0 && c.x < s.b + 2.0
                                    })
                                    .collect();
                                if !next_words.is_empty() {
                                    let next_rows = rows_of(next_words);
                                    let is_data_row = |r: &Vec<&Word>| {
                                        let nums = word_row_data_numbers(r);
                                        nums >= 2 || (phrases(r).len() == 2 && nums >= 1)
                                    };
                                    let next_first_is_data = next_rows.first().is_some_and(is_data_row);
                                    let above_header_only = rows_of(above_words).iter().all(|r| word_row_data_numbers(r) == 0);
                                    let header_to_section_data = if above_header_only
                                        && next_rows.len() == 1
                                        && phrases(&next_rows[0]).len() == 1
                                        && let Some(&after_j) = set.get(idx + 3)
                                    {
                                        let after_bottom = free[after_j].at;
                                        if after_bottom - next_bottom <= 500.0 {
                                            let raw_after = index.y_range(words, next_bottom, after_bottom);
                                            check_cancel_work(scan.cancel, scan.scan_ops, raw_after.len())?;
                                            let after_words: Vec<&Word> = raw_after
                                                .iter()
                                                .filter_map(|&k| (!used[k]).then_some(&words[k]))
                                                .filter(|w| {
                                                    let c = w.bbox.center();
                                                    c.y > next_bottom && c.y < after_bottom && c.x > s.a - 2.0 && c.x < s.b + 2.0
                                                })
                                                .collect();
                                            rows_of(after_words).first().is_some_and(is_data_row)
                                        } else {
                                            false
                                        }
                                    } else {
                                        false
                                    };
                                    bridge = if is_double_rule {
                                        above_header_only || next_first_is_data
                                    } else {
                                        above_header_only
                                            && (next_first_is_data
                                                || header_to_section_data
                                                || next_rows.iter().any(|r| phrases(r).len() >= 2))
                                    };
                                }
                            }
                        }
                    }
                }
                if !bridge {
                    break;
                }
                pending_empty = Some(j);
                continue;
            }
            // A rule run ends at a caption, an inter-table title flush above the next table's top
            // rule, or running prose between tables.
            if run.len() >= 2 {
                let between_rows = rows_of(between_words);
                let caption_break = !between_rows.iter().any(|r| phrases(r).len() >= 3)
                    && between_rows.iter().any(|row| {
                        phrases(row).len() == 1 && {
                            let mut row = row.clone();
                            crate::doc::caption(&cell_text(&mut row))
                        }
                    });
                if caption_break {
                    break;
                }
                // A table's footnotes under its bottom rule, then the next table's title (or its top
                // rule): their marks, set apart from the notes, read as figures in a column.
                if run.len() >= 3 {
                    let pitch = (free[*run.last().unwrap()].at - free[run[0]].at) / (run.len() - 1) as f32;
                    if bottom - top > 2.0 * pitch && notes_below_shape(&between_rows) {
                        let raw_table = index.y_range(words, free[run[0]].at, top);
                        check_cancel_work(scan.cancel, scan.scan_ops, raw_table.len())?;
                        let table_h = median(
                            raw_table
                                .iter()
                                .filter_map(|&k| (!used[k]).then_some(&words[k]))
                                .filter(|w| {
                                    let c = w.bbox.center();
                                    finite_rect(&w.bbox)
                                        && c.y > free[run[0]].at
                                        && c.y < top
                                        && c.x > s.a - 2.0
                                        && c.x < s.b + 2.0
                                })
                                .map(|w| w.bbox.height())
                                .filter(|h| h.is_finite())
                                .collect(),
                        );
                        if notes_below(&between_rows, table_h) {
                            break;
                        }
                    }
                }
                if run.len() >= 3
                    && !between_rows.is_empty()
                    && between_rows.iter().all(|row| phrases(row).len() == 1)
                {
                    let raw_table = index.y_range(words, free[run[0]].at, top);
                    check_cancel_work(scan.cancel, scan.scan_ops, raw_table.len())?;
                    let table_h = median(
                        raw_table
                            .iter()
                            .filter_map(|&k| (!used[k]).then_some(&words[k]))
                            .filter(|w| {
                                let c = w.bbox.center();
                                c.y > free[run[0]].at && c.y < top && c.x > s.a - 2.0 && c.x < s.b + 2.0
                            })
                            .map(|w| w.bbox.height())
                            .collect(),
                    )
                    .max(4.0);
                    // A single-phrase title sitting in a tall whitespace gap below the previous
                    // table's bottom rule and flush above the next table's top rule belongs to the
                    // next table, not as a body row of the previous one.
                    if between_rows.len() <= 3 && between_rows.iter().all(|row| word_row_data_numbers(row) == 0) {
                        let first_y0 = between_rows.iter().flatten().map(|w| w.bbox.y0).fold(f32::MAX, f32::min);
                        let last_y1 = between_rows.iter().flatten().map(|w| w.bbox.y1).fold(f32::MIN, f32::max);
                        let above_gap = first_y0 - top;
                        let below_gap = bottom - last_y1;
                        if above_gap >= 1.5 * table_h && above_gap >= 3.0 * below_gap.max(1.0) {
                            break;
                        }
                    }
                    if between_rows.len() >= 2 {
                        let prose_h = median(between_rows.iter().flatten().map(|w| w.bbox.height()).collect());
                        let prose = between_rows
                            .iter()
                            .filter(|row| {
                                if row.len() < 8 {
                                    return false;
                                }
                                let x0 = row.iter().map(|w| w.bbox.x0).fold(f32::MAX, f32::min);
                                let x1 = row.iter().map(|w| w.bbox.x1).fold(f32::MIN, f32::max);
                                x1 - x0 >= 0.7 * (s.b - s.a)
                            })
                            .count();
                        if prose >= 2 && prose_h >= 0.9 * table_h {
                            break;
                        }
                    }
                }
            }
            if let Some(empty_j) = pending_empty.take() {
                run.push(empty_j);
            }
            run.push(j);
        }
        if run.len() < 2 {
            continue;
        }
        let (top, bottom) = (free[run[0]].at, free[*run.last().unwrap()].at);
        let region = Rect::new(s.a - 2.0, top, s.b + 2.0, bottom);
        let mut mine: Vec<usize> = (0..words.len()).filter(|&k| !used[k] && region.contains(words[k].bbox.center())).collect();
        // A code panel's borders: what's between them is code.
        if mine.iter().filter(|&&k| code.get(words[k].line).copied().unwrap_or(false)).count() * 2 >= mine.len() {
            continue;
        }
        let size = median(mine.iter().map(|&k| words[k].bbox.height()).collect());
        let mut region = region;
        let ctx = HybridCtx { hs, free: &free, words, used, out, index: &index };
        if let Some((total, close)) = closing_total(&region, size, &ctx, scan)? {
            mine.extend(total);
            region.y1 = close;
        }
        let mut opened = false;
        if run.len() >= 3
            && let Some((opening, open)) = opening_rows(&region, size, &ctx, scan)?
        {
            mine.extend(opening);
            region.y0 = open;
            opened = true;
        }
        let ws: Vec<&Word> = mine.iter().map(|&k| &words[k]).collect();
        // Rows by overlap; where that chains rows into one taller than a line and a bit (a label
        // centred on several), by each row's first word.
        let mut rows = rows_by(ws.clone(), true);
        let tall = |r: &Vec<&Word>| r.iter().map(|w| w.bbox.y1).fold(f32::MIN, f32::max) - r.iter().map(|w| w.bbox.y0).fold(f32::MAX, f32::min) > 1.8 * size;
        if rows.iter().any(tall) {
            rows = rows_by(ws, false);
        }
        // A caption under the top rule ("TABLE 3.1 White-space characters"): not a row, but the
        // table's caption, left to the page's lines. Also over a header alone, the rows on the
        // next page (the PDF Reference's TABLE 3.4): the header stays a table of its own.
        let mut captioned = false;
        if rows.len() >= 2 && crate::doc::caption(&cell_text(&mut rows[0].clone())) {
            let cap = rows.remove(0);
            mine.retain(|&k| !cap.iter().any(|w| std::ptr::eq(*w, &words[k])));
            region.y0 = rows[0].iter().map(|w| w.bbox.y0).fold(f32::MAX, f32::min) - 2.0;
            captioned = true;
        }
        // Rules round a header alone (the PDF Reference's tables: their bodies are unruled): the
        // table runs on below, in the header's columns.
        if rows.len() == 1
            && let Some((body, bottom)) = run_on(&header_columns(&rows[0], region.x1), &region, None, hs, words, used, size)
            && let Some(f) = led_by_header(&rows[0], body, Rect { y1: bottom, ..region }, mine.clone(), words, used)
        {
            for &j in &run {
                taken[j] = true;
            }
            out.push(f);
            continue;
        }
        // A figure's caption under a drawing between two rules (the PDF Reference's FIGURE 6.3):
        // as with a caption under the top rule, the region ends above it.
        if rows.len() >= 2 && crate::doc::caption(&cell_text(&mut rows[rows.len() - 1].clone())) {
            let cap = rows.pop().unwrap();
            mine.retain(|&k| !cap.iter().any(|w| std::ptr::eq(*w, &words[k])));
            region.y1 = cap.iter().map(|w| w.bbox.y0).fold(f32::MAX, f32::min) - 2.0;
            captioned = true;
        }
        if rows.len() < 2 && !captioned {
            continue;
        }
        // The header: the rows above the second rule, when there are three or more. For multi-tier
        // ruled headers (e.g. group headings, year labels, and a unit/currency line above the first
        // numeric data band), extend across the intervening non-data header bands.
        let mut header_rows = if opened {
            0 // Its headings are over the underline.
        } else if run.len() >= 3 {
            let band_count = run.len() - 1;
            let mut band_rows: Vec<Vec<&Vec<&Word>>> = vec![Vec::new(); band_count];
            for row in &rows {
                let y = row[0].bbox.center().y;
                let b = run[1..band_count].partition_point(|&j| free[j].at <= y);
                band_rows[b].push(row);
            }
            let is_data_row = |r: &Vec<&Word>| {
                let nums = word_row_data_numbers(r);
                nums >= 2 || (phrases(r).len() == 2 && nums >= 1)
            };
            let above = band_rows[0].len();
            let num_above = band_rows[0].iter().filter(|r| is_data_row(r)).count();
            if above > 1 && num_above >= 2 {
                1
            } else if band_rows[0].iter().any(|r| word_row_data_numbers(r) >= 1) {
                above.max(1)
            } else if !band_rows[0].is_empty()
                && let Some(first_data_band) =
                    (1..band_count).find(|&b| band_rows[b].iter().any(|r| word_row_data_numbers(r) >= 1))
            {
                let min_x0 = |rs: &[&Vec<&Word>]| {
                    rs.iter().flat_map(|r| r.iter()).map(|w| w.bbox.x0).fold(f32::MAX, f32::min)
                };
                let data_min_x0 = min_x0(&band_rows[first_data_band]);
                let mut left_stub_empty = min_x0(&band_rows[0]) > data_min_x0 + 2.0 * size;
                let mut head_end_band = 1usize;
                for (b, band) in band_rows.iter().enumerate().take(first_data_band).skip(1) {
                    if band.is_empty() {
                        head_end_band = b + 1;
                        continue;
                    }
                    if band.iter().any(|r| word_row_has_dash_placeholder(r)) {
                        break;
                    }
                    if band.iter().any(|r| phrases(r).len() >= 2) {
                        left_stub_empty &= min_x0(band) > data_min_x0 + 2.0 * size;
                        head_end_band = b + 1;
                    } else if left_stub_empty {
                        left_stub_empty = false;
                        head_end_band = b + 1;
                    } else {
                        break;
                    }
                }
                let h: usize = band_rows[..head_end_band].iter().map(Vec::len).sum();
                h.clamp(1, rows.len().saturating_sub(1).max(1))
            } else {
                above.max(1)
            }
        } else {
            1
        };
        let body: Vec<Vec<&Word>> = rows[header_rows.min(rows.len())..].to_vec();
        let mut cols = columns(if body.len() >= 2 { &body } else { &rows }, size, scan.page_w, scan.cancel, scan.scan_ops)?;
        // A column with few values reads as a gutter (a few rows may cross one): a header phrase
        // wholly in a gutter heads a column of its own (attention's ϵls and train steps).
        if body.len() >= 2 && cols.len() >= 2 {
            for row in &rows[..header_rows.min(rows.len())] {
                for (a, b) in phrases(row) {
                    // Its column has values, in two rows or more (not a diagram's label), within it
                    // (not a long note's words passing under it).
                    let values = body.iter().filter(|r| r.iter().any(|w| w.bbox.x0 > a - 0.5 * size && w.bbox.x1 < b + 0.5 * size)).count();
                    if !cols.iter().any(|c| b > c.0 && a < c.1) && values >= 2 {
                        cols.push((a, b));
                    }
                }
            }
            cols.sort_by(|p, q| p.0.total_cmp(&q.0));
        }
        // Check headerless numeric first rows on the un-duplicated grid so a wide row-0 cell does
        // not get phrase-duplicated into a numeric column, and recompute columns over all rows
        // when row 0 is part of the body.
        grow_columns(&mut cols, &body, size);
        let mut grid_rows = if header_rows == 1 && rows.len() >= 2 {
            let probe = grid(&rows, &cols, 0);
            if row_looks_like_data(&probe[0], &probe[1..]) {
                header_rows = 0;
                cols = columns(&rows, size, scan.page_w, scan.cancel, scan.scan_ops)?;
                grow_columns(&mut cols, &rows, size);
                grid(&rows, &cols, 0)
            } else {
                grid(&rows, &cols, 1)
            }
        } else {
            grid(&rows, &cols, header_rows)
        };
        let filled = grid_rows.iter().filter(|r| r.iter().filter(|c| !c.is_empty()).count() >= 2).count();
        let short = grid_rows.iter().filter(|r| r.iter().all(|c| c.chars().count() <= 50)).count();
        // Prose cut into columns: its cells meet at word spaces, a table's at gutters.
        let (mut crossings, mut spaces) = (0, 0);
        for r in &rows {
            let mut ws = r.clone();
            ws.sort_by(|a, b| a.bbox.x0.total_cmp(&b.bbox.x0));
            for p in ws.windows(2) {
                if col_of(&cols, p[0].bbox.center().x) != col_of(&cols, p[1].bbox.center().x) {
                    crossings += 1;
                    spaces += (p[1].bbox.x0 - p[0].bbox.x1 < 0.4 * size) as usize;
                }
            }
        }
        let prose = spaces >= 3 && spaces * 4 > crossings;
        // Its rules spent and its words kept from the borderless pass: they stay in the text.
        if justified_list(&grid_rows) {
            for &j in &run {
                taken[j] = true;
            }
            for k in mine {
                used[k] = true;
            }
            continue;
        }
        if cols.len() < 2 || prose || running_text(&grid_rows) || filled * 10 < grid_rows.len() * 6 || short * 10 < grid_rows.len() * 7 {
            // A header ruled off over long cells (a key, its type and a paragraph on it): rows led
            // by their first column, every line under the header in its columns.
            let under = Rect { y1: free[run[1]].at, ..region };
            if run.len() >= 3
                && header_rows == 1
                && let Some((body, _)) = run_on(&header_columns(&rows[0], region.x1), &under, Some(region.y1), hs, words, used, size)
                && let Some(f) = led_by_header(&rows[0], body, region, mine, words, used)
            {
                for &j in &run {
                    taken[j] = true;
                }
                out.push(f);
            }
            continue;
        }
        // Two rules may enclose only the middle of a table, and partial horizontal rules (such as
        // a financial table's header underline and total over/underline) may cover only trailing
        // numeric columns while row labels sit to the left. Hold such candidates until all other
        // ruled tables have claimed their words, then compare against the aligned pass on the
        // final free-word set so no later `used` change can drop this table silently.
        let partial_trailing = if scan.auto && !captioned && filled == grid_rows.len() {
            let headerless_numeric = grid_rows.first().is_some_and(|first| {
                let mut any = false;
                first.iter().filter(|c| !c.trim().is_empty()).all(|c| {
                    any = true;
                    is_numeric_cell(c)
                }) && any
            });
            let mostly_numeric = headerless_numeric && {
                let mut non_empty = 0usize;
                let mut numeric = 0usize;
                for row in &grid_rows {
                    for cell in row {
                        if !cell.trim().is_empty() {
                            non_empty += 1;
                            numeric += usize::from(is_numeric_cell(cell));
                        }
                    }
                }
                non_empty > 0 && numeric * 5 >= non_empty * 4
            };
            if mostly_numeric {
                check_cancel(scan.cancel, scan.scan_ops)?;
                let mut left_ys: Vec<f32> = words
                    .iter()
                    .enumerate()
                    .filter_map(|(k, w)| {
                        if used[k] || w.bbox.x1 >= region.x0 {
                            return None;
                        }
                        let cy = w.bbox.center().y;
                        (cy >= top && cy <= bottom).then_some(cy)
                    })
                    .collect();
                *scan.scan_ops = scan.scan_ops.saturating_add(words.len());
                left_ys.sort_by(f32::total_cmp);
                let mut left_aligned = 0usize;
                for r in &rows {
                    check_cancel(scan.cancel, scan.scan_ops)?;
                    let y0 = r.iter().map(|w| w.bbox.y0).fold(f32::MAX, f32::min);
                    let y1 = r.iter().map(|w| w.bbox.y1).fold(f32::MIN, f32::max);
                    let pos = left_ys.partition_point(|&y| y < y0);
                    if left_ys.get(pos).is_some_and(|&y| y <= y1) {
                        left_aligned += 1;
                    }
                }
                left_aligned >= 2 && left_aligned * 2 >= rows.len()
            } else {
                false
            }
        } else {
            false
        };
        let defer_middle = scan.auto && run.len() == 2 && !captioned && filled == grid_rows.len()
            && words.len() >= mine.len() + 2 * cols.len();
        let defer_rows = (defer_middle || partial_trailing).then(|| grid_rows.clone());
        // A label centred down a band of rows between two rules (attention's "(A)" beside its four)
        // is the band's: its first row's, where its group starts.
        let band = |r: &Vec<&Word>| run.iter().filter(|&&j| free[j].at < r[0].bbox.center().y).count();
        let mut bands: Vec<(usize, usize)> = Vec::new();
        let mut i = header_rows;
        while i < rows.len() {
            let mut j = i;
            while j < rows.len() && band(&rows[j]) == band(&rows[i]) {
                j += 1;
            }
            let labelled: Vec<usize> = (i..j).filter(|&k| !grid_rows[k][0].is_empty()).collect();
            if j - i >= 2 && labelled.len() == 1 {
                let k = labelled[0];
                let (top, bottom) = (rows[i].iter().map(|w| w.bbox.y0).fold(f32::MAX, f32::min), rows[j - 1].iter().map(|w| w.bbox.y1).fold(f32::MIN, f32::max));
                let label = rows[k].iter().filter(|w| col_of(&cols, w.bbox.center().x) == 0).map(|w| w.bbox.center().y).fold(0.0, |a, y| if a == 0.0 { y } else { a });
                // In the band's first row only when centred between its rows (attention's "(B)"
                // over two), not beside the first of them.
                let slack = if k > i { 0.25 } else { 0.1 };
                if (label - (top + bottom) / 2.0).abs() < slack * (bottom - top) {
                    grid_rows[i][0] = std::mem::take(&mut grid_rows[k][0]);
                    bands.push((i, j - i));
                }
            }
            i = j;
        }
        // A phrase across columns in a row of the body, its words a word space apart (attention's
        // "(E) positional embedding instead of sinusoids"): one cell over the columns it reaches and
        // the empty ones round it, when it's centred among them.
        let mut across: Vec<(usize, usize, usize)> = Vec::new();
        for r in header_rows..rows.len() {
            let mut ws = rows[r].clone();
            ws.sort_by(|a, b| a.bbox.x0.total_cmp(&b.bbox.x0));
            // Columns already spoken for on this row: a band's label and the spans of phrases
            // before this one, whose cleared tails must not be re-entered from the left.
            let mut claimed = vec![false; cols.len()];
            if bands.iter().any(|&(i, n)| r >= i && r < i + n) && !claimed.is_empty() {
                claimed[0] = true;
            }
            let mut k = 0;
            while k < ws.len() {
                let mut e = k;
                while e + 1 < ws.len() && ws[e + 1].bbox.x0 - ws[e].bbox.x1 < 0.4 * size {
                    e += 1;
                }
                let (c0, c1) = (col_of(&cols, ws[k].bbox.center().x), col_of(&cols, ws[e].bbox.center().x));
                let text = cell_text(&mut ws[k..=e].to_vec());
                let cells: Vec<&str> = grid_rows[r][c0..=c1].iter().map(|c| c.as_str()).filter(|c| !c.is_empty()).collect();
                if c1 > c0 && !claimed[c0..=c1].iter().any(|&c| c) && cells.join(" ") == text {
                    let (mut a, mut b) = (c0, c1);
                    while a > 1 && !claimed[a - 1] && grid_rows[r][a - 1].is_empty() {
                        a -= 1;
                    }
                    while b + 1 < cols.len() && !claimed[b + 1] && grid_rows[r][b + 1].is_empty() {
                        b += 1;
                    }
                    let centre = |a: usize, b: usize| (cols[a].0 + cols[b].1) / 2.0;
                    let mid = (ws[k].bbox.x0 + ws[e].bbox.x1) / 2.0;
                    if (centre(a, b) - mid).abs() > 0.15 * (cols[b].1 - cols[a].0) {
                        (a, b) = (c0, c1);
                    }
                    for c in &mut grid_rows[r][a..=b] {
                        c.clear();
                    }
                    grid_rows[r][a] = text;
                    for c in &mut claimed[a..=b] {
                        *c = true;
                    }
                    across.push((r, a, b - a + 1));
                }
                k = e + 1;
            }
        }
        for &j in &run {
            taken[j] = true;
        }
        // Its header rows read as one; a header cell over the columns its text reaches, a band's
        // label down the band's rows.
        let flat = if header_rows > 1 && grid_rows.len() > header_rows { header_rows - 1 } else { 0 };
        let mut extent: Vec<Option<(f32, f32)>> = vec![None; cols.len()];
        for w in rows[..header_rows.min(rows.len())].iter().flatten() {
            let k = col_of(&cols, w.bbox.center().x);
            extent[k] = Some(extent[k].map_or((w.bbox.x0, w.bbox.x1), |(a, b)| (a.min(w.bbox.x0), b.max(w.bbox.x1))));
        }
        let starts: Vec<f32> = cols.iter().map(|c| c.0).collect();
        if rows.len() > header_rows {
            spread_group_heads(&rows[..header_rows], &mut grid_rows, &cols, size);
        }
        let grid_rows = one_header(grid_rows, header_rows);
        let mut spans = if header_rows > 0 {
            header_spans(&grid_rows[0], &extent, &starts, 0.5 * size)
        } else {
            Vec::new()
        };
        spans.extend(bands.iter().map(|&(i, n)| CellSpan { row: i - flat, col: 0, rows: n, cols: 1 }));
        spans.extend(across.iter().map(|&(r, c, n)| CellSpan { row: r - flat, col: c, rows: 1, cols: n }));
        // Row bands for the columns' grid: the header rows collapse into one row in grid_rows.
        let collapsed = header_rows > 1 && rows.len() > header_rows;
        let mut row_bands: Vec<(f32, f32)> = Vec::new();
        if collapsed {
            if let Some(b) = band_of(rows[..header_rows].iter().flatten().copied()) {
                row_bands.push(b);
            }
            for r in &rows[header_rows..] {
                if let Some(b) = band_of(r.iter().copied()) {
                    row_bands.push(b);
                }
            }
        } else {
            for r in &rows {
                if let Some(b) = band_of(r.iter().copied()) {
                    row_bands.push(b);
                }
            }
        }
        let xs = x_edges(region, &cols);
        let ys = y_edges(region, &row_bands);
        let out_header_rows = usize::from(header_rows > 0);
        let found = Found { bbox: region, rows: grid_rows, header_rows: out_header_rows, method: TableMethod::Hybrid, order: None, cols: Vec::new(), spans, widths: Vec::new(), xs, ys, chars: Vec::new() };
        if let Some(enclosed_rows) = defer_rows {
            deferred.push(Deferred { mine, top, bottom, region, enclosed_rows, partial_trailing, found });
        } else {
            for k in mine {
                used[k] = true;
            }
            out.push(found);
        }
    }
    Ok(deferred)
}

/// A header row's columns: one from each phrase's start (words closer than half their height
/// are a phrase) to the next's, the last to `right`.
fn header_columns(header: &[&Word], right: f32) -> Vec<(f32, f32)> {
    let mut ws = header.to_vec();
    ws.sort_by(|a, b| a.bbox.x0.total_cmp(&b.bbox.x0));
    let mut starts: Vec<f32> = Vec::new();
    let mut end = f32::MIN;
    for w in ws {
        if starts.is_empty() || w.bbox.x0 - end >= 0.5 * w.bbox.height() {
            starts.push(w.bbox.x0);
        }
        end = w.bbox.x1;
    }
    starts.iter().enumerate().map(|(i, &s)| (s, starts.get(i + 1).map_or(right, |&n| n - 1.0))).collect()
}

/// The table a header leads: its row in the header's columns, then the body's rows; its words
/// used.
fn led_by_header(header: &[&Word], body: Vec<Vec<Vec<&Word>>>, bbox: Rect, mine: Vec<usize>, words: &[Word], used: &mut [bool]) -> Option<Found> {
    let cols = header_columns(header, bbox.x1);
    let mut rows = grid(&[header.to_vec()], &cols, 1);
    let mut bands: Vec<(f32, f32)> = Vec::new();
    if let Some(b) = band_of(header.iter().copied()) {
        bands.push(b);
    }
    for r in &body {
        if let Some(b) = band_of(r.iter().flatten().copied()) {
            bands.push(b);
        }
    }
    rows.extend(body.iter().map(|r| r.iter().map(|c| cell_text(&mut c.clone())).collect::<Vec<String>>()));
    // A justified list's first line under a link's rule is no header.
    if justified_list(&rows) {
        return None;
    }
    let _ = words;
    body_rows(&body, used);
    for k in mine {
        used[k] = true;
    }
    let xs = x_edges(bbox, &cols);
    let ys = y_edges(bbox, &bands);
    let header_rows = usize::from(rows.len() < 2 || !row_looks_like_data(&rows[0], &rows[1..]));
    Some(Found { bbox, rows, header_rows, method: TableMethod::Hybrid, order: None, cols: Vec::new(), spans: Vec::new(), widths: Vec::new(), xs, ys, chars: Vec::new() })
}

/// A body's rows as text, its words used.
fn body_rows(body: &[Vec<Vec<&Word>>], used: &mut [bool]) -> Vec<Vec<String>> {
    for w in body.iter().flatten().flatten() {
        used[w.idx] = true;
    }
    body.iter().map(|r| r.iter().map(|c| cell_text(&mut c.clone())).collect()).collect()
}

/// The body under a header: the lines below `region` in the header's columns, a row from each
/// line with text in the first column (the others continue its cells: a wrapped value). Open
/// (`end` None), it runs to the next rule as wide, a gap of more than two lines, a line set in
/// another size (a heading), or a line that isn't in the columns (a paragraph); closed by a rule
/// at `end`, every line above it must fit. Each row's cells' words, and where the body ends; None
/// when no row follows (or a closed body doesn't fit).
fn run_on<'a>(cols: &[(f32, f32)], region: &Rect, end: Option<f32>, hs: &[Seg], words: &'a [Word], used: &[bool], size: f32) -> Option<(Vec<Vec<Vec<&'a Word>>>, f32)> {
    if cols.len() < 2 {
        return None;
    }
    let below: Vec<&Word> = words
        .iter()
        .enumerate()
        .filter(|(k, w)| !used[*k] && w.bbox.y0 >= region.y1 - 1.0 && end.is_none_or(|e| w.bbox.center().y < e) && w.bbox.x0 >= region.x0 - size && w.bbox.x1 <= region.x1 + size)
        .map(|(_, w)| w)
        .collect();
    let width = region.width();
    let mut rows: Vec<Vec<Vec<&Word>>> = Vec::new();
    let (mut last, mut bottom) = (region.y1, region.y1);
    for line in rows_of(below) {
        let top = line.iter().map(|w| w.bbox.y0).fold(f32::MAX, f32::min);
        let height = median(line.iter().map(|w| w.bbox.height()).collect());
        let ruled = hs.iter().any(|h| h.at > last && h.at < top && h.b - h.a >= 0.8 * width && h.a < region.x1 && h.b > region.x0);
        let off = line.iter().any(|w| w.bbox.x0 < cols[0].0 - 0.5 * size || cols.iter().skip(1).any(|c| w.bbox.x0 < c.0 - 1.0 && w.bbox.x1 > c.0 + 1.0));
        if ruled || top - last > 2.2 * size || (height - size).abs() > 0.25 * size || off {
            if end.is_some() {
                return None;
            }
            break;
        }
        let mut cells: Vec<Vec<&Word>> = vec![Vec::new(); cols.len()];
        for w in line.iter().copied() {
            cells[cols.iter().rposition(|c| w.bbox.x0 >= c.0 - 1.0).unwrap_or(0)].push(w);
        }
        for c in &mut cells {
            c.sort_by(|a, b| a.bbox.x0.total_cmp(&b.bbox.x0));
        }
        // An unlabeled numeric line (a subtotal or total) under a row with numbers in the same
        // columns is its own row, not a wrapped continuation of that row's cells.
        let subtotal = cells[0].is_empty()
            && rows.last().is_some_and(|r| {
                let values: Vec<usize> = (1..cells.len()).filter(|&c| !cells[c].is_empty()).collect();
                !values.is_empty()
                    && values.iter().all(|&c| words_are_numeric(&cells[c]))
                    && values.iter().any(|&c| cells[c].iter().any(|w| w.text.chars().any(|ch| ch.is_ascii_digit())))
                    && values.iter().any(|&c| r.get(c).is_some_and(|prev| !prev.is_empty() && words_are_numeric(prev)))
            });
        match rows.last_mut() {
            Some(r) if cells[0].is_empty() && !subtotal => {
                for (c, ws) in r.iter_mut().zip(cells) {
                    c.extend(ws);
                }
            }
            None if cells[0].is_empty() => return None,
            _ => rows.push(cells),
        }
        last = line.iter().map(|w| w.bbox.y1).fold(f32::MIN, f32::max);
        bottom = last + 2.0;
    }
    (!rows.is_empty()).then_some((rows, bottom))
}

/// A rule inside a wide gutter can divide two tables. A column rule can look the
/// same, so require different vertical extents and a divider across the overlap.
fn divider(vs: &[Seg], anchors: &[f32], words: &[&Word], gap: f32) -> Option<f32> {
    if vs.is_empty() || anchors.len() < 4 {
        return None;
    }
    // Try just the widest interior gap, leaving at least two columns on either side.
    let pair = anchors[1..anchors.len() - 1].windows(2).max_by(|a, b| (a[1] - a[0]).total_cmp(&(b[1] - b[0])))?;
    let mid = (pair[0] + pair[1]) * 0.5;
    let (mut left, mut right) = (Rect::EMPTY, Rect::EMPTY);
    for w in words {
        let side = if w.bbox.x0 < mid { &mut left } else { &mut right };
        *side = side.union(&w.bbox);
    }
    let top = left.y0.max(right.y0);
    let bottom = left.y1.min(right.y1);
    if right.x0 - left.x1 < 6.0 * gap || bottom - top < 2.0 * gap
        || ((left.y0 - right.y0).abs() < gap && (left.y1 - right.y1).abs() < gap)
    {
        return None;
    }
    let start = vs.partition_point(|v| v.at < left.x1 + gap);
    vs[start..].iter().take_while(|v| v.at <= right.x0 - gap).find(|v| v.a <= top && v.b >= bottom).map(|v| v.at)
}

/// An atomic token inside a stream cell: a word or a currency sign paired with its amount.
#[derive(Clone)]
struct CellToken<'a> {
    x0: f32,
    x1: f32,
    text: String,
    words: Vec<&'a Word>,
}

/// A stream cell: its extent, text and the range of its words in the row.
#[derive(Clone)]
struct StreamCell {
    x0: f32,
    x1: f32,
    text: String,
    words: Range<usize>,
}

/// A placed stream table: its cells, each column's cell ends, each row cell's column index,
/// and each source row's table row index.
type PlacedTable = (Vec<Vec<String>>, Vec<Vec<f32>>, Vec<Vec<usize>>, Vec<usize>);

fn is_currency_sign(s: &str) -> bool {
    matches!(s, "$" | "£" | "€" | "¥")
}

fn is_attached_currency(s: &str) -> bool {
    !is_currency_sign(s) && is_numeric_cell(s) && s.chars().any(|c| matches!(c, '$' | '£' | '€' | '¥'))
}

fn is_dash_placeholder(s: &str) -> bool {
    matches!(s.trim(), "—" | "–" | "-")
}

/// A single numeric amount: optional outer parentheses, optional sign, optional trailing
/// percent or footnote star, and a digit-dense core of digits/comma/dot. A single PDF word never
/// contains spaces, so a merged cell like "10,000 20,000" cannot look like one amount. Rejects a
/// trailing comma or period from prose punctuation.
fn is_amount(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return false;
    }
    let mut core = t;
    if let Some(inner) = core.strip_prefix('(').and_then(|r| r.strip_suffix(')')) {
        core = inner.trim();
    }
    if let Some(rest) = core.strip_prefix('-').or_else(|| core.strip_prefix('−')).or_else(|| core.strip_prefix('+')) {
        core = rest.trim_start();
    }
    if let Some(rest) = core.strip_suffix('%').or_else(|| core.strip_suffix('*')) {
        core = rest.trim_end();
    }
    if core.is_empty() || core.starts_with(',') || core.ends_with(',') || core.ends_with('.') {
        return false;
    }
    if !core.chars().all(|c| c.is_ascii_digit() || matches!(c, ',' | '.')) {
        return false;
    }
    let digits = core.chars().filter(|c| c.is_ascii_digit()).count();
    digits > 0 && digits * 2 > core.len()
}

fn strip_leading_sign(s: &str) -> &str {
    s.strip_prefix('-')
        .or_else(|| s.strip_prefix('−'))
        .or_else(|| s.strip_prefix('–'))
        .or_else(|| s.strip_prefix('+'))
        .map(str::trim_start)
        .unwrap_or(s)
}

/// A string's outer currency symbol, prefix or suffix, with the rest trimmed.
fn strip_outer_currency(s: &str) -> &str {
    for sym in ['$', '£', '€', '¥'] {
        if let Some(rest) = s.strip_prefix(sym) {
            return rest.trim_start();
        }
        if let Some(rest) = s.strip_suffix(sym) {
            return rest.trim_end();
        }
    }
    s
}

/// A numeric cell or amount, optionally parenthesized and with a sign before or after its
/// currency sign (for example "($1,234)" or "-$1,234"), or a dash placeholder.
fn is_numeric_cell(s: &str) -> bool {
    if is_dash_placeholder(s) {
        return true;
    }
    let mut t = s.trim();
    t = strip_outer_currency(t);
    let mut core = t;
    if let Some(inner) = t.strip_prefix('(').and_then(|r| r.strip_suffix(')')) {
        core = strip_outer_currency(inner.trim());
    }
    let core = strip_leading_sign(core);
    let core = strip_outer_currency(core);
    let core = strip_leading_sign(core);
    is_amount(core)
}

fn strip_trailing_footnote_marks(s: &str) -> &str {
    s.trim_end_matches(|c: char| {
        matches!(
            c,
            '*' | '†' | '‡' | '§' | '¶'
                | 'ᵃ' | 'ᵇ' | 'ᶜ' | 'ᵈ' | 'ᵉ'
                | '¹' | '²' | '³' | '⁴' | '⁵' | '⁶' | '⁷' | '⁸' | '⁹' | '⁰'
        )
    })
    .trim_end()
}

fn is_year_label(s: &str) -> bool {
    let t = strip_trailing_footnote_marks(s.trim());
    t.len() == 4
        && t.chars().all(|c| c.is_ascii_digit())
        && t.parse::<u16>().is_ok_and(|y| (1900..=2199).contains(&y))
}

/// True when `s` is a numeric data value (an amount, signed value, decimal, grouped integer,
/// or percent), not a dash placeholder and not an unadorned 4-digit calendar year like "2024".
fn is_data_number(s: &str) -> bool {
    let t = strip_trailing_footnote_marks(s.trim());
    if t.is_empty() || is_dash_placeholder(t) || is_year_label(t) {
        return false;
    }
    is_numeric_cell(t) && t.chars().any(|c| c.is_ascii_digit())
}

/// True when `cells` are sequential column-numbering labels such as `1, 2, 3` or `(1), (2), (3)`,
/// with consistent parenthesization across all cells.
fn is_column_numbering(cells: &[&str]) -> bool {
    if cells.len() < 2 {
        return false;
    }
    let parse_idx = |s: &str| -> Option<(bool, usize)> {
        let t = s.trim();
        let (paren, inner) = match t.strip_prefix('(').and_then(|r| r.strip_suffix(')')) {
            Some(i) => (true, i.trim()),
            None => (false, t),
        };
        if inner.is_empty() || !inner.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        Some((paren, inner.parse::<usize>().ok()?))
    };
    let Some((first_paren, 1)) = parse_idx(cells[0]) else {
        return false;
    };
    cells.iter().enumerate().all(|(k, s)| parse_idx(s) == Some((first_paren, k + 1)))
}

/// Number of numeric data phrases in a word row (excluding bare years, dash placeholders, and
/// sequential column-numbering headers like `(1) (2) (3)`).
fn word_row_data_numbers(row: &[&Word]) -> usize {
    if row.is_empty() {
        return 0;
    }
    let row_h = median(row.iter().map(|w| w.bbox.height()).collect()).max(4.0);
    let mut ws: Vec<&Word> = row.to_vec();
    ws.sort_by(|a, b| a.bbox.x0.total_cmp(&b.bbox.x0));
    let mut parts: Vec<Vec<&Word>> = Vec::new();
    let mut last_x1 = f32::NEG_INFINITY;
    for w in ws {
        match parts.last_mut() {
            Some(p) if w.bbox.x0 - last_x1 < 0.5 * row_h => {
                last_x1 = last_x1.max(w.bbox.x1);
                p.push(w);
            }
            _ => {
                last_x1 = w.bbox.x1;
                parts.push(vec![w]);
            }
        }
    }
    let mut numeric_texts: Vec<&str> = Vec::new();
    let mut has_currency = false;
    for p in &parts {
        if p.len() == 1 && is_data_number(&p[0].text) {
            has_currency |= p[0].text.chars().any(|c| matches!(c, '$' | '£' | '€' | '¥'));
            numeric_texts.push(p[0].text.as_str());
        } else if p.len() == 2
            && is_currency_sign(&p[0].text)
            && is_data_number(&p[1].text)
        {
            has_currency = true;
            numeric_texts.push(p[1].text.as_str());
        }
    }
    if !has_currency && is_column_numbering(&numeric_texts) {
        return 0;
    }
    numeric_texts.len()
}

/// True when a word row holds a standalone dash placeholder phrase (a zero-value data cell, not
/// a column header).
fn word_row_has_dash_placeholder(row: &[&Word]) -> bool {
    if row.is_empty() {
        return false;
    }
    let row_h = median(row.iter().map(|w| w.bbox.height()).collect()).max(4.0);
    let mut ws: Vec<&Word> = row.to_vec();
    ws.sort_by(|a, b| a.bbox.x0.total_cmp(&b.bbox.x0));
    let mut start = 0usize;
    while start < ws.len() {
        let mut end = start + 1;
        let mut x1 = ws[start].bbox.x1;
        while end < ws.len() && ws[end].bbox.x0 - x1 < 0.5 * row_h {
            x1 = x1.max(ws[end].bbox.x1);
            end += 1;
        }
        if end - start == 1 && is_dash_placeholder(&ws[start].text) {
            return true;
        }
        start = end;
    }
    false
}

/// True when `row` (a table's first row) carries numeric data values in the table's numeric body
/// columns rather than column headings, so the table has `header_rows == 0`.
/// Preserves calendar-year headers ("2024", "2023"), sequential numbered headers ("(1)", "(2)"),
/// and percent-threshold headers above non-percent bodies as headers.
fn row_looks_like_data(row: &[String], body: &[Vec<String>]) -> bool {
    if row.is_empty() || body.is_empty() {
        return false;
    }
    let ncols = body.iter().map(Vec::len).chain(std::iter::once(row.len())).max().unwrap_or(0);
    let mut num_cols = Vec::new();
    let mut body_has_percent = false;
    let mut body_all_percent = true;
    for c in 0..ncols {
        let mut non_empty = 0usize;
        let mut numeric = 0usize;
        let mut has_data_num = false;
        let mut col_has_percent = false;
        let mut col_all_percent = true;
        for br in body {
            let Some(cell) = br.get(c) else { continue };
            let t = strip_trailing_footnote_marks(cell.trim());
            if t.is_empty() {
                continue;
            }
            non_empty += 1;
            if is_numeric_cell(t) {
                numeric += 1;
                if is_data_number(t) {
                    has_data_num = true;
                    if t.contains('%') {
                        col_has_percent = true;
                    } else {
                        col_all_percent = false;
                    }
                }
            }
        }
        if non_empty > 0 && has_data_num && numeric * 2 >= non_empty {
            num_cols.push(c);
            body_has_percent |= col_has_percent;
            body_all_percent &= col_all_percent;
        }
    }
    if num_cols.is_empty() {
        return false;
    }
    let mut data_vals: Vec<&str> = Vec::new();
    for &c in &num_cols {
        let Some(cell) = row.get(c) else { continue };
        let t = strip_trailing_footnote_marks(cell.trim());
        if t.is_empty() {
            continue;
        }
        if !is_numeric_cell(t) {
            return false;
        }
        if is_data_number(t) {
            data_vals.push(t);
        }
    }
    if data_vals.is_empty() || is_column_numbering(&data_vals) {
        return false;
    }
    let row_has_percent = data_vals.iter().any(|v| v.contains('%'));
    let row_all_percent = data_vals.iter().all(|v| v.contains('%'));
    if (!body_has_percent && row_all_percent) || (body_all_percent && !row_has_percent) {
        return false;
    }
    true
}

/// A cell's words reading as one numeric value or dash placeholder: a single amount, a
/// detached currency sign or dash before its amount ("$ 1,234", "– 340"), or joined text that
/// is one numeric cell, with words taken in left-to-right order.
fn words_are_numeric(ws: &[&Word]) -> bool {
    if ws.is_empty() {
        return false;
    }
    if ws.len() == 1 {
        return is_numeric_cell(&ws[0].text);
    }
    let mut sorted = ws.to_vec();
    sorted.sort_by(|a, b| a.bbox.x0.total_cmp(&b.bbox.x0));
    if sorted.len() == 2
        && (is_currency_sign(&sorted[0].text) || is_dash_placeholder(&sorted[0].text))
        && is_amount(&sorted[1].text)
    {
        return true;
    }
    let text = sorted.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
    is_numeric_cell(&text)
}

/// Right edges (and whether each holds a digit) of numeric/dash words in `row` separated from
/// neighbouring words by at least `0.45 * row_size` (ignoring an immediately preceding detached
/// currency sign). Used so tightly packed numeric rows confirm each other's column right edges
/// even when no single row stayed below the `1.2 * size` initial cell-merge gap.
fn separated_numeric_edges(row: &[&Word], row_size: f32) -> Vec<(f32, bool)> {
    let min_sep = 0.45 * row_size;
    let mut out = Vec::new();
    for (wi, w) in row.iter().enumerate() {
        if !is_numeric_cell(&w.text) {
            continue;
        }
        let left_idx = if wi > 0 && is_currency_sign(&row[wi - 1].text) { wi - 1 } else { wi };
        let left_ok = left_idx == 0 || row[left_idx].bbox.x0 - row[left_idx - 1].bbox.x1 >= min_sep;
        let right_ok = wi + 1 == row.len() || row[wi + 1].bbox.x0 - w.bbox.x1 >= min_sep;
        if left_ok && right_ok {
            out.push((w.bbox.x1, w.text.chars().any(|c| c.is_ascii_digit())));
        }
    }
    out
}

/// Borderless tables: three rows or more that split into short cells at the same places.
fn stream<'a>(hs: &[Seg], vs: &[Seg], free: Vec<&'a Word>, used: &mut [bool], out: &mut Vec<Found>, cancel: &CancelToken, scan_ops: &mut usize) -> Result<()> {
    if free.is_empty() {
        return Ok(());
    }
    let size = median(free.iter().map(|w| w.bbox.height()).collect()).max(4.0);
    let gap = size * 1.2;
    let mut rows = rows_of(free);
    for row in &mut rows {
        row.sort_by(|a, b| a.bbox.x0.total_cmp(&b.bbox.x0));
    }
    // Cells of a row: words closer than `gap` together, each cell's in reading order.
    let cells_of = |ws: &[&'a Word]| -> Vec<StreamCell> {
        let mut out: Vec<StreamCell> = Vec::new();
        let mut start = 0;
        while start < ws.len() {
            let mut end = start + 1;
            let mut x1 = ws[start].bbox.x1;
            while end < ws.len() && ws[end].bbox.x0 - x1 < gap {
                x1 = x1.max(ws[end].bbox.x1);
                end += 1;
            }
            let x0 = ws[start].bbox.x0;
            let text = reading_order(ws[start..end].to_vec()).iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
            out.push(StreamCell { x0, x1, text, words: start..end });
            start = end;
        }
        out
    };
    let mut cells: Vec<Vec<StreamCell>> = rows.iter().map(|r| cells_of(r)).collect();
    let row_y: Vec<(f32, f32)> = rows
        .iter()
        .map(|r| (r.iter().map(|w| w.bbox.y0).fold(f32::MAX, f32::min), r.iter().map(|w| w.bbox.y1).fold(f32::MIN, f32::max)))
        .collect();
    let tabular = |c: &Vec<StreamCell>| c.len() >= 2 && c.iter().map(|x| x.text.chars().count()).sum::<usize>() / c.len() <= 28 && !c.iter().any(|x| x.text.contains("..") || x.text.contains(". ."));
    let figure = |s: &str| s.chars().filter(|c| c.is_ascii_digit()).count() * 2 > s.chars().filter(|c| !c.is_whitespace()).count().max(1);
    // Detached currency signs can bridge the gaps between amounts. Confirm each candidate
    // column against the right edges of numeric/dash cells in nearby rows (above and below)
    // before pairing signs with amounts, and leave already separated pairs alone. A snapshot
    // keeps the pass deterministic regardless of earlier row repairs.
    enum RepairItem<'a> {
        Pair(&'a Word, &'a Word),
        Plain(&'a Word),
    }
    let orig_cells = cells.clone();
    let sep_edges: Vec<Vec<(f32, bool)>> = rows
        .iter()
        .map(|row| {
            let r_size = median(row.iter().map(|w| w.bbox.height()).collect()).max(1.0);
            separated_numeric_edges(row, r_size)
        })
        .collect();
    let mut repaired: Vec<Option<Vec<f32>>> = vec![None; rows.len()];
    let mut tight_split: Vec<bool> = vec![false; rows.len()];
    let mut currency_clean = vec![false; rows.len()];
    for i in 0..rows.len() {
        check_cancel(cancel, scan_ops)?;
        let mut edges: Vec<(f32, usize, bool)> = Vec::new();
        let mut nearby: Vec<usize> = Vec::new();
        let mut prev = i;
        for _ in 0..6 {
            if prev == 0 {
                break;
            }
            let k = prev - 1;
            if row_y[prev].0 - row_y[k].1 > 1.8 * size {
                break;
            }
            prev = k;
            if orig_cells[k].len() <= 1 {
                continue;
            }
            if !nearby.contains(&k) {
                nearby.push(k);
            }
            for cell in &orig_cells[k] {
                if is_numeric_cell(&cell.text) {
                    edges.push((cell.x1, k, cell.text.chars().any(|c| c.is_ascii_digit())));
                }
            }
            for &(x1, has_digit) in &sep_edges[k] {
                edges.push((x1, k, has_digit));
            }
        }
        let mut prev = i;
        for _ in 0..6 {
            let k = prev + 1;
            if k >= rows.len() {
                break;
            }
            if row_y[k].0 - row_y[prev].1 > 1.8 * size {
                break;
            }
            prev = k;
            if orig_cells[k].len() <= 1 {
                continue;
            }
            if !nearby.contains(&k) {
                nearby.push(k);
            }
            for cell in &orig_cells[k] {
                if is_numeric_cell(&cell.text) {
                    edges.push((cell.x1, k, cell.text.chars().any(|c| c.is_ascii_digit())));
                }
            }
            for &(x1, has_digit) in &sep_edges[k] {
                edges.push((x1, k, has_digit));
            }
        }
        let prev_row = if i > 0 && row_y[i].0 - row_y[i - 1].1 <= 1.8 * size && orig_cells[i - 1].len() >= 2 {
            Some(&orig_cells[i - 1])
        } else {
            None
        };
        let raw_cells = &orig_cells[i];
        let row_words = &rows[i];
        let word_range = |w: &Word| -> Range<usize> {
            let pos = row_words.iter().position(|x| std::ptr::eq(*x, w)).unwrap_or(0);
            pos..pos + 1
        };

        let starts_repair = |p: usize| {
            (is_currency_sign(&row_words[p].text)
                && p + 1 < row_words.len()
                && is_amount(&row_words[p + 1].text))
                || is_attached_currency(&row_words[p].text)
        };
        let label_ok_at = |p: usize| {
            p == 0 || row_words[p].bbox.x0 - row_words[p - 1].bbox.x1 >= 0.6 * size
        };
        let max_p = raw_cells
            .first()
            .map_or(0, |c| c.words.end)
            .min(row_words.len().saturating_sub(1));
        let found_p = if row_words.is_empty() {
            None
        } else {
            (0..=max_p).find(|&p| starts_repair(p) && label_ok_at(p))
        };
        if let Some(p) = found_p {
            let (label_words, rest_words) = row_words.split_at(p);
            let label_cells = cells_of(label_words);
            let label_ok = label_words.is_empty()
                || (label_cells.len() == 1
                    && rest_words[0].bbox.x0 - label_words[p - 1].bbox.x1 >= 0.6 * size);
            if label_ok {
                let mut items: Vec<RepairItem> = Vec::new();
                let mut currency_items = 0usize;
                let mut ok = true;
                let mut k = 0;
                while k < rest_words.len() {
                    let w = rest_words[k];
                    if is_currency_sign(&w.text) {
                        if k + 1 < rest_words.len() && is_amount(&rest_words[k + 1].text) {
                            items.push(RepairItem::Pair(w, rest_words[k + 1]));
                            currency_items += 1;
                            k += 2;
                            continue;
                        }
                        ok = false;
                        break;
                    }
                    if is_attached_currency(&w.text) {
                        items.push(RepairItem::Plain(w));
                        currency_items += 1;
                        k += 1;
                        continue;
                    }
                    if is_amount(&w.text) || is_dash_placeholder(&w.text) {
                        items.push(RepairItem::Plain(w));
                        k += 1;
                        continue;
                    }
                    ok = false;
                    break;
                }
                if ok && currency_items >= 2 && !items.is_empty() {
                    let item_left = |it: &RepairItem| match it {
                        RepairItem::Pair(sign, _) => sign.bbox.x0,
                        RepairItem::Plain(w) => w.bbox.x0,
                    };
                    let item_right = |it: &RepairItem| match it {
                        RepairItem::Pair(_, amount) => amount.bbox.x1,
                        RepairItem::Plain(w) => w.bbox.x1,
                    };
                    let rights: Vec<f32> = items.iter().map(&item_right).collect();
                    let separated = rights.windows(2).all(|w| w[1] - w[0] >= 0.5 * gap);
                    let already_clean = if separated {
                        let mut expected: Vec<(f32, f32)> = Vec::new();
                        if !label_words.is_empty() {
                            expected.push((label_cells[0].x0, label_cells[0].x1));
                        }
                        for it in &items {
                            match it {
                                RepairItem::Pair(sign, amount) => expected.push((sign.bbox.x0, amount.bbox.x1)),
                                RepairItem::Plain(w) => expected.push((w.bbox.x0, w.bbox.x1)),
                            }
                        }
                        raw_cells.len() == expected.len()
                            && raw_cells
                                .iter()
                                .zip(&expected)
                                .all(|(c, e)| (c.x0 - e.0).abs() < 0.01 && (c.x1 - e.1).abs() < 0.01)
                    } else {
                        false
                    };
                    if separated && already_clean {
                        currency_clean[i] = true;
                    }
                    if separated && !already_clean {
                        let tol = 0.5 * gap;
                        let mut matched_rows: Vec<usize> = Vec::new();
                        let mut item_rows: Vec<Vec<usize>> = Vec::new();
                        let mut unmatched: Vec<usize> = Vec::new();
                        for (idx, it) in items.iter().enumerate() {
                            let right = item_right(it);
                            let matches: Vec<(usize, bool)> = edges
                                .iter()
                                .filter(|(x, _, _)| (x - right).abs() <= tol)
                                .map(|(_, r, d)| (*r, *d))
                                .collect();
                            if matches.is_empty() {
                                unmatched.push(idx);
                                item_rows.push(Vec::new());
                                continue;
                            }
                            // Prefer digit-bearing confirmations when a column has them.
                            let digit_rows: Vec<usize> = matches.iter().filter(|(_, d)| *d).map(|(r, _)| *r).collect();
                            let chosen: Vec<usize> = if digit_rows.is_empty() {
                                matches.iter().map(|(r, _)| *r).collect()
                            } else {
                                digit_rows
                            };
                            item_rows.push(chosen.clone());
                            matched_rows.extend(chosen);
                        }
                        let mut all_ok = true;
                        for idx in &unmatched {
                            let it = &items[*idx];
                            let overlaps_prev = prev_row.is_some_and(|cells| {
                                cells
                                    .iter()
                                    .any(|c| c.x0 <= item_right(it) && c.x1 >= item_left(it))
                            });
                            if !overlaps_prev {
                                all_ok = false;
                                break;
                            }
                        }
                        let fallback_items = unmatched.len();
                        matched_rows.sort_unstable();
                        matched_rows.dedup();
                        let nearby_items = items.len() - fallback_items;
                        let fallback_ok = fallback_items <= 2
                            && (fallback_items == 0 || (nearby_items >= 2 && matched_rows.len() >= 2));
                        let confirmed = all_ok
                            && fallback_ok
                            && (matched_rows.len() >= 2
                                || (matched_rows.len() == 1
                                    && fallback_items == 0
                                    && item_rows.iter().all(|rows| rows.contains(&matched_rows[0]))
                                    && items.iter().all(|it| {
                                        let text = match it {
                                            RepairItem::Pair(_, amount) => amount.text.as_str(),
                                            RepairItem::Plain(w) => w.text.as_str(),
                                        };
                                        !text.chars().any(|c| c.is_ascii_digit())
                                            || edges.iter().any(|(x, r, d)| {
                                                *r == matched_rows[0]
                                                    && *d
                                                    && (x - item_right(it)).abs() <= tol
                                            })
                                    })
                                    && (label_words.is_empty()
                                        || rest_words[0].bbox.x0 - label_words[p - 1].bbox.x1 >= gap)));
                        if confirmed {
                            let mut fixed: Vec<StreamCell> = Vec::new();
                            let mut lefts: Vec<f32> = Vec::new();
                            if !label_words.is_empty() {
                                fixed.push(label_cells[0].clone());
                                lefts.push(label_cells[0].x0);
                            }
                            for it in &items {
                                match it {
                                    RepairItem::Pair(sign, amount) => {
                                        let a = row_words.iter().position(|x| std::ptr::eq(*x, *sign)).unwrap_or(0);
                                        let b = row_words.iter().position(|x| std::ptr::eq(*x, *amount)).unwrap_or(a);
                                        let range = a.min(b)..a.max(b) + 1;
                                        fixed.push(StreamCell {
                                            x0: amount.bbox.x0,
                                            x1: amount.bbox.x1,
                                            text: format!("{} {}", sign.text, amount.text),
                                            words: range,
                                        });
                                        lefts.push(sign.bbox.x0);
                                    }
                                    RepairItem::Plain(w) => {
                                        fixed.push(StreamCell {
                                            x0: w.bbox.x0,
                                            x1: w.bbox.x1,
                                            text: w.text.clone(),
                                            words: word_range(w),
                                        });
                                        lefts.push(w.bbox.x0);
                                    }
                                }
                            }
                            cells[i] = fixed;
                            repaired[i] = Some(lefts);
                        }
                    }
                }
            }
        }

        // A currency-free row can still have adjacent numeric columns packed closer than the
        // cell gap, merging them into one cell; split such a cell when two other rows keep the
        // same right edges as separate columns. Likewise a long label can run into the next
        // numeric column (a model name beside its epoch); split a trailing numeric run when its
        // left edge matches a separate numeric column in two other rows.
        if repaired[i].is_none() && !currency_clean[i] {
            let row_size = median(rows[i].iter().map(|w| w.bbox.height()).collect()).max(1.0);
            let tol = 0.5 * gap;
            let mut rebuilt: Vec<StreamCell> = Vec::new();
            let mut split_any = false;
            for cell in raw_cells {
                let cell_words: &[&Word] = rows[i].get(cell.words.clone()).unwrap_or(&[]);
                if cell_words.len() == 2 && is_currency_sign(&cell_words[0].text) {
                    rebuilt.push(cell.clone());
                    continue;
                }
                let mut parts: Option<Vec<StreamCell>> = None;
                let all_numeric = cell_words.len() >= 2
                    && cell_words.iter().all(|w| is_numeric_cell(&w.text))
                    && cell_words.windows(2).all(|w| {
                        w[1].bbox.x0 - w[0].bbox.x1 >= 0.45 * row_size
                            && w[1].bbox.x1 - w[0].bbox.x1 >= 0.5 * gap
                    });
                if all_numeric {
                    let mut confirming = Vec::new();
                    let mut word_confirming = Vec::new();
                    let mut saw_digit = vec![false; cell_words.len()];
                    for (wi, w) in cell_words.iter().enumerate() {
                        saw_digit[wi] = w.text.chars().any(|c| c.is_ascii_digit());
                    }
                    let word_tol = tol.min(0.35 * row_size);
                    for &k in &nearby {
                        let other_cells = &orig_cells[k];
                        if other_cells.len() <= 1 || !edges.iter().any(|e| e.1 == k) {
                            continue;
                        }
                        let mut used_ci = vec![false; other_cells.len()];
                        let mut all = true;
                        for w in cell_words {
                            let candidate = other_cells.iter().enumerate().find(|(ci, c)| {
                                !used_ci[*ci] && is_numeric_cell(&c.text) && (c.x1 - w.bbox.x1).abs() <= tol
                            });
                            match candidate {
                                Some((ci, _)) => used_ci[ci] = true,
                                None => {
                                    all = false;
                                    break;
                                }
                            }
                        }
                        if all {
                            confirming.push(k);
                        }
                        // Also confirm against gutter-separated numeric words in `rows[k]` when
                        // every nearby row is itself packed tighter than `1.2 * size`.
                        let k_edges = &sep_edges[k];
                        let mut used_wi = vec![false; k_edges.len()];
                        let mut matched_digits = vec![false; cell_words.len()];
                        let mut all_words = true;
                        for (wi, w) in cell_words.iter().enumerate() {
                            let candidate = k_edges.iter().enumerate().find(|(ei, (x1, _))| {
                                !used_wi[*ei] && (x1 - w.bbox.x1).abs() <= word_tol
                            });
                            match candidate {
                                Some((ei, (_, d))) => {
                                    used_wi[ei] = true;
                                    matched_digits[wi] = *d;
                                }
                                None => {
                                    all_words = false;
                                    break;
                                }
                            }
                        }
                        if all_words {
                            for (s, d) in saw_digit.iter_mut().zip(matched_digits) {
                                *s |= d;
                            }
                            word_confirming.push(k);
                        }
                    }
                    confirming.sort_unstable();
                    confirming.dedup();
                    word_confirming.sort_unstable();
                    word_confirming.dedup();
                    // Only split via `word_confirming` when at least one nearby row already split
                    // an interior boundary of this cell (which would otherwise collide with an
                    // existing anchor in the post-placement gutter splitter); when every row is
                    // merged uniformly (including a tight header like "First Second"), leave it to
                    // the post-placement gutter splitter so the header splits along the same cut.
                    let has_interior_split = word_confirming.len() >= 2
                        && nearby.iter().any(|&k| {
                            orig_cells[k].iter().any(|c| {
                                cell_words.iter().any(|w| {
                                    (c.x1 - w.bbox.x1).abs() <= tol
                                        && (c.x0 > cell.x0 + 0.5 * row_size || c.x1 < cell.x1 - 0.5 * row_size)
                                })
                            })
                        });
                    if confirming.len() >= 2 || (has_interior_split && saw_digit.iter().all(|&d| d)) {
                        parts = Some(
                            cell_words
                                .iter()
                                .enumerate()
                                .map(|(wi, w)| {
                                    let pos = cell.words.start + wi;
                                    StreamCell { x0: w.bbox.x0, x1: w.bbox.x1, text: w.text.clone(), words: pos..pos + 1 }
                                })
                                .collect(),
                        );
                    }
                }
                if parts.is_none() && cell_words.len() >= 2 {
                    let mut q = cell_words.len();
                    while q > 0 && is_numeric_cell(&cell_words[q - 1].text) {
                        q -= 1;
                    }
                    if q > 0 && is_currency_sign(&cell_words[q - 1].text) {
                        q -= 1;
                    }
                    if q > 0
                        && q < cell_words.len()
                        && cell_words[q].bbox.x0 - cell_words[q - 1].bbox.x1 >= 0.45 * row_size
                        && cell_words[q..].windows(2).all(|w| w[1].bbox.x0 - w[0].bbox.x1 >= 0.45 * row_size)
                    {
                        let mut confirming = Vec::new();
                        for &k in &nearby {
                            let other_cells = &orig_cells[k];
                            if other_cells.len() <= 1 || raw_cells.len() >= other_cells.len() || !edges.iter().any(|e| e.1 == k) {
                                continue;
                            }
                            let mut used_ci = vec![false; other_cells.len()];
                            let mut all = true;
                            for w in &cell_words[q..] {
                                let candidate = other_cells.iter().enumerate().find(|(ci, c)| {
                                    !used_ci[*ci] && is_numeric_cell(&c.text) && (c.x0 - w.bbox.x0).abs() <= tol
                                });
                                match candidate {
                                    Some((ci, _)) => used_ci[ci] = true,
                                    None => {
                                        all = false;
                                        break;
                                    }
                                }
                            }
                            if all {
                                confirming.push(k);
                            }
                        }
                        confirming.sort_unstable();
                        confirming.dedup();
                        if confirming.len() >= 2 {
                            let mut split = Vec::new();
                            let prefix_text = reading_order(cell_words[..q].to_vec())
                                .iter()
                                .map(|w| w.text.as_str())
                                .collect::<Vec<_>>()
                                .join(" ");
                            let prefix_x1 = cell_words[..q].iter().map(|w| w.bbox.x1).fold(f32::MIN, f32::max);
                            split.push(StreamCell {
                                x0: cell_words[0].bbox.x0,
                                x1: prefix_x1,
                                text: prefix_text,
                                words: cell.words.start..cell.words.start + q,
                            });
                            for (wi, w) in cell_words[q..].iter().enumerate() {
                                let pos = cell.words.start + q + wi;
                                split.push(StreamCell { x0: w.bbox.x0, x1: w.bbox.x1, text: w.text.clone(), words: pos..pos + 1 });
                            }
                            parts = Some(split);
                        }
                    }
                }
                if let Some(parts) = parts {
                    split_any = true;
                    rebuilt.extend(parts);
                } else {
                    rebuilt.push(cell.clone());
                }
            }
            if split_any {
                cells[i] = rebuilt;
                tight_split[i] = true;
            }
        }
    }
    let has_figure = |r: usize| repaired[r].is_some() || cells[r].iter().any(|c| figure(&c.text));
    let tail_has_figure = |r: usize| repaired[r].is_some() || cells[r].iter().skip(1).any(|c| figure(&c.text));
    let tail_all_figures = |r: usize| repaired[r].is_some() || cells[r][1..].iter().all(|c| figure(&c.text));
    let mut previous: Option<(usize, usize)> = None;
    let mut i = 0;
    while i < rows.len() {
        check_cancel(cancel, scan_ops)?;
        if !tabular(&cells[i]) {
            i += 1;
            continue;
        }
        // A row's wrapped cell goes on below it, its key column (the first) empty: a statement's
        // transaction details over four lines under its date. Such a line is one cell, starting
        // where a later column of the rows above does (not an indented line of code, nor columns
        // of text running on side by side), close under the line before; the rows run on past it
        // when more follow, or it ends the last row.
        //
        // A single-cell group subheader (a category label between sections of a borderless table)
        // stays inside the leading column's horizontal slot with consistent row spacing and is
        // followed by a tabular row aligned with the established columns. Wide prose lines spanning
        // into later columns, sentences, captions, oversized headings, or multi-line paragraphs
        // break the run instead.
        let left = |r: usize| cells[r].first().map_or(f32::MAX, |c| c.x0);
        let close = |r: usize| row_y[r].0 - row_y[r - 1].1 < 0.8 * size;
        let mut starts: Vec<f32> = cells[i][1..].iter().take(32).map(|c| c.x0).collect();
        let mut col_spans: Vec<(f32, f32)> = cells[i].iter().take(32).map(|c| (c.x0, c.x1)).collect();
        let col_matches = |s: &(f32, f32), x0: f32, x1: f32| (x0 <= s.1 + 0.5 * gap && x1 >= s.0 - 0.5 * gap) || (x0 - s.0).abs() < gap * 1.5;
        let mut first_body_rule_pitch: Option<f32> = None;
        let mut pitches: Vec<f32> = Vec::new();
        let mut groups: Vec<usize> = Vec::new();
        let mut wrapped: Vec<usize> = Vec::new();
        let (mut j, mut end) = (i + 1, i + 1);
        while j < rows.len() {
            check_cancel(cancel, scan_ops)?;
            // A horizontal divider rule spanning the table's width ends the run, except a tight
            // underline directly below a header row. A large vertical gap relative to font size
            // (and row pitch, when known) also separates distinct page blocks (e.g. chart ticks
            // above a table) while keeping irregular intra-table spacing intact.
            let gap_y = row_y[j].0 - row_y[j - 1].1;
            let pitch = row_y[j].0 - row_y[j - 1].0;
            let ref_pitch = if !pitches.is_empty() {
                Some(median(pitches.clone()).max(size))
            } else if j + 1 < rows.len() && tabular(&cells[j]) && tabular(&cells[j + 1]) {
                let next_p = row_y[j + 1].0 - row_y[j].0;
                (next_p > 0.0).then(|| next_p.max(size))
            } else {
                None
            };
            let table_x0 = col_spans.first().map_or(f32::MAX, |s| s.0);
            let table_x1 = col_spans.last().map_or(f32::MIN, |s| s.1);
            let span_w = (table_x1 - table_x0).max(1.0);
            let rule_before = |r: usize| {
                let lo = hs.partition_point(|h| h.at <= row_y[r - 1].1);
                hs[lo..].iter().take_while(|h| h.at < row_y[r].0)
                    .any(|h| h.b.min(table_x1) - h.a.max(table_x0) >= 0.7 * span_w)
            };
            let has_rule = rule_before(j);
            let row_fills_cols = |r: usize| {
                tabular(&cells[r])
                    && cells[r].len() == col_spans.len()
                    && col_spans.len() <= 32
                    && {
                        let mut hit = 0u32;
                        cells[r].iter().all(|cell| {
                            let (x0, x1) = (cell.x0, cell.x1);
                            col_spans.iter().enumerate().any(|(k, s)| {
                                if (hit & (1u32 << k)) == 0 && col_matches(s, x0, x1) {
                                    hit |= 1u32 << k;
                                    true
                                } else {
                                    false
                                }
                            })
                        })
                    }
            };
            // A totals row below a body rule may leave its leading label column empty and fill
            // the remaining columns with figures.
            let row_fills_tail = |r: usize| {
                tabular(&cells[r])
                    && col_spans.len() >= 2
                    && cells[r].len() == col_spans.len() - 1
                    && col_spans.len() <= 32
                    && {
                        let mut hit = 0u32;
                        cells[r].iter().all(|cell| {
                            let (x0, x1) = (cell.x0, cell.x1);
                            col_spans.iter().enumerate().skip(1).any(|(k, s)| {
                                if (hit & (1u32 << k)) == 0 && col_matches(s, x0, x1) {
                                    hit |= 1u32 << k;
                                    true
                                } else {
                                    false
                                }
                            })
                        })
                    }
            };
            let header_rule = j == i + 1
                && repaired[i].is_none()
                && gap_y <= 1.8 * size
                && ref_pitch.is_none_or(|rp| pitch <= rp * 2.0)
                && (cells[i].iter().all(|c| !figure(&c.text))
                    || (cells[i].iter().any(|c| !figure(&c.text))
                        && row_fills_cols(j)
                        && has_figure(j)));
            // Two body rules may enclose the last rows of a section. Across a second
            // body divider, allow half a line over body pitch or the first divider's
            // own pitch (so identically padded subtotal + total rules stay in the table).
            // A header underline doesn't count, so a spaced total below the body still belongs.
            let total_rule = j > i + 1
                && gap_y <= 1.8 * size
                && ref_pitch.is_none_or(|rp| {
                    pitch <= rp * 1.8
                        && first_body_rule_pitch.is_none_or(|fp| pitch <= fp.max(rp + 0.5 * size))
                })
                && (row_fills_cols(j) || row_fills_tail(j))
                && has_figure(j);
            let big_gap = gap_y > 3.5 * size || ref_pitch.is_some_and(|rp| gap_y > 2.5 * size && pitch > rp * 2.5);
            if (has_rule && !header_rule && !total_rule) || big_gap {
                break;
            }
            if has_rule && !header_rule && first_body_rule_pitch.is_none() {
                first_body_rule_pitch = Some(pitch);
            }
            if tabular(&cells[j]) {
                for c in &cells[j][1..] {
                    if starts.len() < 32 && !starts.iter().any(|&s| (s - c.x0).abs() < 0.25 * gap) {
                        starts.push(c.x0);
                    }
                }
                for cell in &cells[j] {
                    let (x0, x1) = (cell.x0, cell.x1);
                    if let Some(s) = col_spans.iter_mut().find(|s| col_matches(s, x0, x1)) {
                        s.0 = s.0.min(x0);
                        s.1 = s.1.max(x1);
                    } else if col_spans.len() < 32 {
                        col_spans.push((x0, x1));
                        col_spans.sort_by(|a, b| a.0.total_cmp(&b.0));
                    }
                }
                if pitches.len() < 64 && !wrapped.last().is_some_and(|&w| w == j - 1) {
                    let p = row_y[j].0 - row_y[j - 1].0;
                    if p > 0.0 {
                        pitches.push(p);
                    }
                }
                end = j + 1;
            } else if cells[j].len() == 1 && starts.iter().any(|s| (left(j) - s).abs() < 0.5 * gap) && close(j) {
                wrapped.push(j);
            } else if cells[j].len() == 1 && col_spans.len() >= 2 {
                let gx0 = cells[j][0].x0;
                let gx1 = cells[j][0].x1;
                let gtext = &cells[j][0].text;
                let t = gtext.trim();
                let label = !t.is_empty()
                    && t.chars().count() <= 40
                    && t.split_whitespace().count() <= 5
                    && !t.ends_with(['.', '?', '!'])
                    && !t.contains("..")
                    && !t.contains(". .")
                    && !crate::doc::caption(t);
                let rtl = t.chars().any(crate::page::is_rtl);
                // An outdented group can have an indented subgroup. Require the
                // same numeric columns on both sides before relaxing the margin.
                let nested = j + 2 < rows.len() && cells[j + 1].len() == 1
                    && !starts.iter().any(|s| (left(j + 1) - s).abs() < 0.5 * gap)
                    && gx0 < left(j + 1) && left(j + 1) <= left(j + 2);
                let next = j + 1 + usize::from(nested);
                let aligned = !rtl && next < rows.len() && col_spans.len() >= 3
                    && (j..=next).all(close) && !(j + 1..=next).any(rule_before)
                    && row_fills_cols(next) && row_fills_cols(j - 1)
                    && [j - 1, next].iter().all(|&r| tail_all_figures(r));
                // A preceding group could only have accepted this single-cell
                // row after checking the numeric rows around both labels.
                let subgroup = groups.last() == Some(&(j - 1));
                let margin = if aligned || subgroup { 1.5 * gap } else { 0.5 * gap };
                let in_lead_col = if rtl {
                    let last = col_spans[col_spans.len() - 1];
                    let prev = col_spans[col_spans.len() - 2];
                    gx1 <= last.1 + 0.5 * gap && gx1 >= last.1 - 1.5 * gap && gx0 > prev.1 + 0.25 * size
                } else {
                    gx0 >= col_spans[0].0 - margin && gx0 <= col_spans[0].0 + 1.5 * gap && gx1 < col_spans[1].0 - 0.25 * size
                };
                let gh = median(rows[j].iter().map(|w| w.bbox.height()).collect());
                let same_scale = gh <= 1.4 * size && gh >= 0.7 * size;
                if !(label && in_lead_col && same_scale) {
                    break;
                }
                // A label can continue under its own row's figures, even at the end of
                // the table. Require a tighter line spacing than both the usual row
                // pitch and the space to the next row so group headings stay separate.
                if !rtl && !figure(t) && close(j)
                    && ref_pitch.is_some_and(|rp| pitch < 0.75 * rp)
                    && (j + 1 == rows.len() || pitch < 0.75 * (row_y[j + 1].0 - row_y[j].0))
                    && (gx0 - left(j - 1)).abs() < 0.5 * gap
                    && tail_has_figure(j - 1)
                    && !t.ends_with(':')
                {
                    end = j + 1;
                    j += 1;
                    continue;
                }
                if next >= rows.len() || !tabular(&cells[next]) || (nested && !aligned) {
                    break;
                }
                let gap_below = row_y[j + 1].0 - row_y[j].0;
                let ref_pitch = if !pitches.is_empty() {
                    median(pitches.clone())
                } else if j + 2 < rows.len() && tabular(&cells[j + 2]) {
                    row_y[j + 2].0 - row_y[j + 1].0
                } else {
                    gap_below
                }
                .max(size);
                let spaced = pitch > 0.0
                    && gap_below > 0.0
                    && pitch <= 4.0 * size
                    && gap_below <= 4.0 * size
                    && pitch <= ref_pitch * 2.0
                    && gap_below <= ref_pitch * 2.0;
                let mut hit = 0u32;
                let mut all_aligned = true;
                for cell in &cells[next] {
                    let (cx0, cx1) = (cell.x0, cell.x1);
                    if let Some(ci) = col_spans.iter().position(|s| col_matches(s, cx0, cx1)) {
                        hit |= 1u32 << ci;
                    } else {
                        all_aligned = false;
                        break;
                    }
                }
                if !spaced || !all_aligned || hit.count_ones() < 2 {
                    break;
                }
                groups.push(j);
            } else {
                break;
            }
            j += 1;
        }
        // The last row's wrapped lines.
        if j > end && (end..j).all(|r| wrapped.binary_search(&r).is_ok()) {
            end = j;
        }
        let mut j = end;
        let mut keyed: Vec<usize> = (i..j).filter(|&r| tabular(&cells[r])).collect();
        groups.retain(|&k| k < j);
        wrapped.retain(|&k| k < j);
        // A long first cell after a row's wrapped lines ends the rows: a statement's totals under
        // its transactions.
        if !wrapped.is_empty()
            && let Some(&r) = keyed.iter().find(|&&r| r > i && wrapped.binary_search(&(r - 1)).is_ok() && cells[r][0].text.split_whitespace().count() > 3)
        {
            j = r;
            keyed.retain(|&k| k < r);
            groups.retain(|&k| k < r);
            wrapped.retain(|&k| k < r);
        }
        // Rows keyed by a short first cell (a date, a number, a name) that have three cells or
        // more, or a label and its value ("Anschrift:"), wrap: not a chart's axis figures beside
        // the lines of the next column, nor columns of running text.
        let wide = median(keyed.iter().map(|&r| cells[r].len() as f32).collect()) >= 3.0;
        let labels = keyed.iter().filter(|&&r| cells[r][0].text.trim_end().ends_with(':')).count() * 2 >= keyed.len();
        let keys = keyed.iter().all(|&r| cells[r][0].text.split_whitespace().count() <= 3);
        if !wrapped.is_empty() && !(keys && (wide || labels)) {
            j = wrapped[0];
            keyed.retain(|&k| k < j);
            groups.retain(|&k| k < j);
        }
        // A header over one row normally needs figures in two cells to rule out diagram labels.
        // An adjacent section can have just one value if it repeats the previous table's
        // column headings and positions. The first heading may name the section.
        let heading = |s: &str| !figure(s) && s.split_whitespace().count() <= 4 && !s.trim_end().ends_with('.');
        let head_and_row = keyed.len() == 2 && repaired[i].is_none() && cells[i].len() >= 3 && cells[i].iter().all(|c| heading(&c.text)) && {
            let data = &cells[keyed[1]];
            repaired[keyed[1]].is_some() || data.iter().filter(|c| figure(&c.text)).count() >= 2 || previous.is_some_and(|(start, end)| {
                end == i && j == i + 2 && cells[start].len() == cells[i].len() && data.len() == cells[i].len()
                    && cells[i].iter().enumerate().all(|(k, h)| {
                        let prior = &cells[start][k];
                        (k == 0 || prior.text == h.text) && (prior.x0 - h.x0).abs() < gap && (data[k].x0 - h.x0).abs() < gap
                    })
                    && data[1..].iter().any(|c| c.text.chars().any(|ch| ch.is_ascii_digit()) && !c.text.chars().any(char::is_alphabetic))
            })
        };
        if keyed.len() >= 3 || head_and_row {
            let mut lead_x0: Option<f32> = None;
            for &r in &keyed {
                if cells[r].len() >= 2 && !is_numeric_cell(&cells[r][0].text) {
                    lead_x0 = Some(lead_x0.map_or(cells[r][0].x0, |x| x.min(cells[r][0].x0)));
                }
            }
            let has_lead_col = lead_x0.is_some_and(|lx| {
                keyed
                    .iter()
                    .filter(|&&r| cells[r].len() >= 2 && !is_numeric_cell(&cells[r][0].text) && cells[r][0].x0 <= lx + gap * 1.5)
                    .count()
                    >= 2
            });
            let is_year = |s: &str| {
                let t = s.trim();
                t.len() == 4 && t.chars().all(|c| c.is_ascii_digit()) && t.parse::<u16>().is_ok_and(|y| (1900..=2199).contains(&y))
            };
            let span_len = j - i;
            let mut first_data_ri = 0usize;
            while first_data_ri < span_len {
                let r = i + first_data_ri;
                let all_non_figure = cells[r].iter().all(|c| !figure(&c.text));
                let header = repaired[r].is_none()
                    && (all_non_figure
                        || (has_lead_col
                            && cells[r][0].x0 > lead_x0.unwrap_or(f32::NEG_INFINITY) + gap * 1.5
                            && cells[r].iter().all(|c| !figure(&c.text) || is_year(&c.text))));
                if !header {
                    break;
                }
                first_data_ri += 1;
            }
            if first_data_ri >= span_len {
                first_data_ri = span_len.saturating_sub(1);
            }
            let data_start = first_data_ri.max(1);
            // A short amount can start nearer the next column. Right-align numeric cells by
            // right-edge clusters and use each cluster's leftmost start.
            let mut aligned_starts: Option<Vec<Vec<f32>>> = None;
            {
                #[derive(Clone, Copy)]
                struct NumericCell {
                    row: usize,
                    ci: usize,
                    x0: f32,
                    x1: f32,
                }
                let mut numeric_cells: Vec<NumericCell> = Vec::new();
                for &r in &keyed {
                    if r < i + first_data_ri {
                        continue;
                    }
                    let skip_leading = cells[r].first().is_some_and(|c| !is_numeric_cell(&c.text));
                    for (ci, c) in cells[r].iter().enumerate() {
                        if (ci == 0 && skip_leading) || !is_numeric_cell(&c.text) {
                            continue;
                        }
                        numeric_cells.push(NumericCell { row: r, ci, x0: c.x0, x1: c.x1 });
                    }
                }
                let tol = 0.5 * gap;
                numeric_cells.sort_by(|a, b| a.x1.total_cmp(&b.x1));
                let mut clusters: Vec<(Vec<NumericCell>, f32)> = Vec::new();
                for cell in numeric_cells {
                    check_cancel(cancel, scan_ops)?;
                    let joins = clusters.last().is_some_and(|(cl, sum)| (cell.x1 - *sum / cl.len() as f32).abs() <= tol);
                    if joins {
                        let entry = clusters.last_mut().unwrap();
                        entry.1 += cell.x1;
                        entry.0.push(cell);
                    } else {
                        clusters.push((vec![cell], cell.x1));
                    }
                }
                let mut kept: Vec<(f32, f32, Vec<NumericCell>)> = Vec::new();
                for (cl, _) in clusters {
                    let mut rows_seen: Vec<usize> = cl.iter().map(|c| c.row).collect();
                    rows_seen.sort_unstable();
                    let before = rows_seen.len();
                    rows_seen.dedup();
                    if rows_seen.len() != before || rows_seen.len() < 2 {
                        continue;
                    }
                    let min_x0 = cl.iter().map(|c| c.x0).fold(f32::INFINITY, f32::min);
                    let max_x1 = cl.iter().map(|c| c.x1).fold(f32::NEG_INFINITY, f32::max);
                    let overlaps_two = keyed.iter().any(|&r| {
                        cells[r].iter().filter(|o| o.x1 > min_x0 && o.x0 < max_x1).count() >= 2
                    });
                    if overlaps_two {
                        continue;
                    }
                    kept.push((min_x0, max_x1, cl));
                }
                let spaced = kept.windows(2).all(|w| w[1].0 - w[0].0 >= gap * 1.5 && w[0].1 <= w[1].0);
                let clear_of_labels = kept.iter().all(|(min_x0, _, cl)| {
                    let not_lead = cl.iter().all(|c| c.ci > 0 || lead_x0.is_none_or(|lx| c.x0 > lx + gap));
                    not_lead
                        && keyed.iter().all(|&r| {
                            if cells[r].len() < 2 || is_numeric_cell(&cells[r][0].text) {
                                return true;
                            }
                            let c = &cells[r][0];
                            if has_lead_col && lead_x0.is_some_and(|lx| c.x0 > lx + gap * 1.5) {
                                return true;
                            }
                            *min_x0 - c.x0 >= gap * 1.5
                        })
                });
                if spaced && clear_of_labels && !kept.is_empty() {
                    let mut starts: Vec<Vec<f32>> = cells[i..j].iter().map(|row| row.iter().map(|c| c.x0).collect()).collect();
                    for (min_x0, _, cl) in &kept {
                        for c in cl {
                            starts[c.row - i][c.ci] = *min_x0;
                        }
                    }
                    aligned_starts = Some(starts);
                }
            }
            let cell_x0 = |r: usize, ci: usize| {
                aligned_starts
                    .as_ref()
                    .and_then(|starts| {
                        r.checked_sub(i)
                            .and_then(|ri| starts.get(ri))
                            .and_then(|row| row.get(ci))
                            .copied()
                    })
                    .unwrap_or(cells[r][ci].x0)
            };
            #[derive(Clone, Copy)]
            struct AnchorCluster {
                mean: f32,
                count: usize,
                min_x0: f32,
                max_x1: f32,
            }
            let mut xs: Vec<(f32, f32, f32)> = Vec::new();
            for &r in &keyed {
                for (ci, cell) in cells[r].iter().enumerate() {
                    xs.push((cell_x0(r, ci), cell.x0, cell.x1));
                }
            }
            xs.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut clusters: Vec<AnchorCluster> = Vec::new();
            for (x, raw_x0, raw_x1) in xs {
                check_cancel(cancel, scan_ops)?;
                match clusters.last_mut() {
                    Some(c) if x - c.mean < gap * 1.5 => {
                        let n = c.count as f32;
                        c.mean = (c.mean * n + x) / (n + 1.0);
                        c.count += 1;
                        c.min_x0 = c.min_x0.min(raw_x0);
                        c.max_x1 = c.max_x1.max(raw_x1);
                    }
                    _ => clusters.push(AnchorCluster { mean: x, count: 1, min_x0: raw_x0, max_x1: raw_x1 }),
                }
            }
            let min_use = ((keyed.len() as f32 * 0.3).ceil() as usize).max(2);
            let mut kept: Vec<(f32, (f32, f32))> = clusters
                .iter()
                .copied()
                .filter(|c| c.count >= min_use)
                .map(|c| (c.mean, (c.min_x0, c.max_x1)))
                .collect();
            let dropped: Vec<AnchorCluster> = clusters.into_iter().filter(|c| c.count < min_use).collect();
            let mut anchors: Vec<f32> = kept.iter().map(|(a, _)| *a).collect();
            let regular = keyed.iter().all(|&r| cells[r].len() == anchors.len());
            // Columns of names and addresses (an author block) align too: a table has a column
            // of figures, or every row filled alike.
            let numeric = |s: &str| {
                let t = s.trim();
                !t.is_empty() && t.chars().filter(|c| c.is_ascii_digit()).count() * 2 >= t.chars().filter(|c| !c.is_whitespace()).count()
            };
            // Each row's cells by the column nearest them, a row's wrapped lines into its own, and
            // each group subheader as its own row; and where each column's cells end, under the
            // first row (a header's needn't line up).
            let place = |anchors: &[f32]| -> PlacedTable {
                let mut table: Vec<Vec<String>> = Vec::new();
                let mut ends: Vec<Vec<f32>> = vec![Vec::new(); anchors.len()];
                let mut assign: Vec<Vec<usize>> = vec![Vec::new(); cells[i..j].len()];
                let mut row_of: Vec<usize> = vec![0; cells[i..j].len()];
                for (ri, r) in cells[i..j].iter().enumerate() {
                    let row_idx = i + ri;
                    let is_group = groups.binary_search(&row_idx).is_ok();
                    if keyed.binary_search(&row_idx).is_ok() || is_group || table.is_empty() {
                        table.push(vec![String::new(); anchors.len()]);
                    }
                    let table_row = table.len() - 1;
                    row_of[ri] = table_row;
                    let row = table.last_mut().unwrap();
                    for (ci, cell) in r.iter().enumerate() {
                        let x = cell_x0(row_idx, ci);
                        let k = anchors.iter().enumerate().min_by(|a, b| (a.1 - x).abs().total_cmp(&(b.1 - x).abs())).map(|(k, _)| k).unwrap_or(0);
                        assign[ri].push(k);
                        if !row[k].is_empty() {
                            row[k].push(' ');
                        }
                        row[k].push_str(&cell.text);
                        if ri >= data_start && !is_group && is_numeric_cell(&cell.text) {
                            ends[k].push(cell.x1);
                        }
                    }
                }
                (table, ends, assign, row_of)
            };
            // A header (a first row without figures) makes each of its cells a column, also one
            // whose figures are few (a statement's deposits beside its withdrawals), if anything
            // below is in it.
            if anchors.len() >= 2 && repaired[keyed[0]].is_none() && cells[keyed[0]].iter().all(|c| !figure(&c.text)) {
                let mut with = kept.clone();
                for (ci, c) in cells[keyed[0]].iter().enumerate() {
                    let x = cell_x0(keyed[0], ci);
                    if with.iter().all(|(a, _)| *a < x - gap * 1.5 || *a > c.x1 + gap) {
                        with.push((x, (x, c.x1)));
                    }
                }
                with.sort_by(|a, b| a.0.total_cmp(&b.0));
                let means: Vec<f32> = with.iter().map(|(a, _)| *a).collect();
                let (t, _, _, _) = place(&means);
                kept = with
                    .into_iter()
                    .enumerate()
                    .filter(|&(k, (a, _))| anchors.contains(&a) || t[1..].iter().any(|r| !r[k].is_empty()))
                    .map(|(_, item)| item)
                    .collect();
                anchors = kept.iter().map(|(a, _)| *a).collect();
            }
            // Sparse or triangular columns can have fewer rows than `min_use` and be dropped;
            // a row's separate cells then collapse into the nearest kept column. Restore any
            // dropped cluster that matches a colliding numeric cell when its extent stays
            // disjoint from every existing column.
            if !anchors.is_empty() && !dropped.is_empty() && keyed.len().checked_mul(anchors.len()).is_some_and(|c| c <= MAX_STREAM_CELLS) {
                let nearest_anchor = |x: f32, anchors: &[f32]| -> usize {
                    anchors.iter().enumerate().min_by(|a, b| (a.1 - x).abs().total_cmp(&(b.1 - x).abs())).map(|(k, _)| k).unwrap_or(0)
                };
                let mut collisions: Vec<(usize, usize)> = Vec::new();
                for &r in &keyed {
                    let mapped: Vec<(usize, usize)> = cells[r]
                        .iter()
                        .enumerate()
                        .map(|(ci, _)| (nearest_anchor(cell_x0(r, ci), &anchors), ci))
                        .collect();
                    let mut counts = vec![0usize; anchors.len()];
                    for &(k, _) in &mapped {
                        counts[k] += 1;
                    }
                    for &(k, ci) in &mapped {
                        if counts[k] >= 2 && is_numeric_cell(&cells[r][ci].text) {
                            collisions.push((r, ci));
                        }
                    }
                }
                collisions.sort_by(|&(ra, ca), &(rb, cb)| cells[ra][ca].x0.total_cmp(&cells[rb][cb].x0));
                if !collisions.is_empty() {
                    let mut kept_ranges: Vec<(f32, f32)> = kept.iter().map(|(_, range)| *range).collect();
                    let mut non_colliding: Vec<Option<(f32, f32)>> = vec![None; anchors.len()];
                    for &r in &keyed {
                        let mapped: Vec<(usize, usize)> = cells[r]
                            .iter()
                            .enumerate()
                            .map(|(ci, _)| (nearest_anchor(cell_x0(r, ci), &anchors), ci))
                            .collect();
                        let mut counts = vec![0usize; anchors.len()];
                        for &(k, _) in &mapped {
                            counts[k] += 1;
                        }
                        for &(k, ci) in &mapped {
                            if counts[k] == 1 {
                                let (x0, x1) = (cells[r][ci].x0, cells[r][ci].x1);
                                non_colliding[k] = Some(non_colliding[k].map_or((x0, x1), |(a, b)| (a.min(x0), b.max(x1))));
                            }
                        }
                    }
                    for (k, range) in non_colliding.into_iter().enumerate() {
                        if let Some(range) = range {
                            kept_ranges[k] = range;
                        }
                    }
                    let mut candidates: Vec<AnchorCluster> = dropped
                        .iter()
                        .copied()
                        .filter(|c| {
                            let end = collisions.partition_point(|&(r, ci)| cells[r][ci].x0 <= c.max_x1 + 0.5 * gap);
                            collisions[..end].iter().any(|&(r, ci)| cells[r][ci].x1 >= c.min_x0 - 0.5 * gap)
                        })
                        .collect();
                    candidates.sort_by(|a, b| a.mean.total_cmp(&b.mean));
                    for cand in candidates {
                        let far = kept.iter().all(|(a, _)| (cand.mean - *a).abs() >= gap * 1.2);
                        if !far {
                            continue;
                        }
                        let disjoint = kept_ranges
                            .iter()
                            .all(|&(lo, hi)| cand.max_x1 + 1.0 <= lo || cand.min_x0 >= hi + 1.0);
                        if !disjoint {
                            continue;
                        }
                        kept.push((cand.mean, (cand.min_x0, cand.max_x1)));
                        kept_ranges.push((cand.min_x0, cand.max_x1));
                        anchors.push(cand.mean);
                    }
                    anchors.sort_by(f32::total_cmp);
                }
            }
            if anchors.len() >= 2 {
                let (mut table, mut ends, mut assign, row_of) = place(&anchors);
                // Right-aligned figures of different widths start in two columns that no row fills
                // both of, their cells ending at one edge: one column (a statement's amounts).
                let mut k = 0;
                while k + 1 < ends.len() {
                    let both = table.iter().any(|r| !r[k].is_empty() && !r[k + 1].is_empty());
                    let edge = median(ends[k].iter().chain(&ends[k + 1]).copied().collect());
                    let data_numeric = (data_start..cells[i..j].len()).all(|ri| {
                        let row_idx = i + ri;
                        if groups.binary_search(&row_idx).is_ok() {
                            return true;
                        }
                        cells[row_idx].iter().enumerate().all(|(ci, cell)| {
                            let col = assign[ri].get(ci).copied().unwrap_or(0);
                            (col != k && col != k + 1) || cell.text.trim().is_empty() || is_numeric_cell(&cell.text)
                        })
                    });
                    let aligned = !ends[k].is_empty()
                        && !ends[k + 1].is_empty()
                        && data_numeric
                        && ends[k].iter().chain(&ends[k + 1]).all(|x| (x - edge).abs() < 0.5 * gap);
                    if both || !aligned {
                        k += 1;
                        continue;
                    }
                    for r in &mut table {
                        let t = r.remove(k + 1);
                        if !t.is_empty() {
                            r[k] = t;
                        }
                    }
                    for row in assign.iter_mut() {
                        for col in row.iter_mut() {
                            if *col == k + 1 {
                                *col = k;
                            } else if *col > k + 1 {
                                *col -= 1;
                            }
                        }
                    }
                    let e = ends.remove(k + 1);
                    ends[k].extend(e);
                    anchors.remove(k + 1);
                }
                // Atomic tokens per row and column, for gutter splitting and exact column bounds.
                let rows_len = cells[i..j].len();
                let ncols = anchors.len();
                if rows_len.checked_mul(ncols).is_none_or(|c| c > MAX_STREAM_CELLS) {
                    i = j;
                    continue;
                }
                let mut row_tokens: Vec<Vec<Vec<CellToken<'a>>>> = (0..rows_len)
                    .map(|_| (0..ncols).map(|_| Vec::new()).collect())
                    .collect();
                for ri in 0..rows_len {
                    check_cancel(cancel, scan_ops)?;
                    let row_idx = i + ri;
                    for (ci, cell) in cells[row_idx].iter().enumerate() {
                        let k = assign[ri].get(ci).copied().unwrap_or(0);
                        if k >= ncols {
                            continue;
                        }
                        if repaired[row_idx].is_some() {
                            let left = repaired[row_idx].as_ref().and_then(|l| l.get(ci)).copied().unwrap_or(cell.x0);
                            let words = rows[row_idx].get(cell.words.clone()).unwrap_or(&[]).to_vec();
                            row_tokens[ri][k].push(CellToken { x0: left, x1: cell.x1, text: cell.text.clone(), words });
                        } else {
                            let words: &[&Word] = rows[row_idx].get(cell.words.clone()).unwrap_or(&[]);
                            let mut wi = 0;
                            while wi < words.len() {
                                let w = words[wi];
                                if is_currency_sign(&w.text) && wi + 1 < words.len() && is_amount(&words[wi + 1].text) {
                                    let amount = words[wi + 1];
                                    row_tokens[ri][k].push(CellToken {
                                        x0: w.bbox.x0,
                                        x1: amount.bbox.x1,
                                        text: format!("{} {}", w.text, amount.text),
                                        words: vec![w, amount],
                                    });
                                    wi += 2;
                                } else {
                                    row_tokens[ri][k].push(CellToken { x0: w.bbox.x0, x1: w.bbox.x1, text: w.text.clone(), words: vec![w] });
                                    wi += 1;
                                }
                            }
                        }
                    }
                    for col in &mut row_tokens[ri] {
                        col.sort_by(|a, b| a.x0.total_cmp(&b.x0));
                    }
                }
                // A column can have two adjacent numeric columns closer than the cell gap in every
                // row; a consistent empty vertical gutter between its tokens splits them apart.
                let table_size = median(rows[i..j].iter().flat_map(|r| r.iter().map(|w| w.bbox.height())).collect()).max(4.0);
                let header_nonnumeric = repaired[keyed[0]].is_none() && cells[keyed[0]].iter().all(|c| !figure(&c.text));
                let mut splits: Vec<Vec<f32>> = vec![Vec::new(); ncols];
                for (col, cuts) in splits.iter_mut().enumerate() {
                    check_cancel(cancel, scan_ops)?;
                    let mut data: Vec<Vec<&CellToken<'a>>> = Vec::new();
                    for ri in 0..rows_len {
                        let row_idx = i + ri;
                        if groups.binary_search(&row_idx).is_ok() {
                            continue;
                        }
                        if header_nonnumeric && row_of[ri] == 0 {
                            continue;
                        }
                        data.push(row_tokens[ri][col].iter().collect());
                    }
                    let nonempty = data.iter().filter(|tokens| !tokens.is_empty()).count();
                    let multi = data.iter().filter(|tokens| tokens.len() >= 2).count();
                    if multi < 2 || multi * 2 < nonempty {
                        continue;
                    }
                    let mut intervals: Vec<(f32, f32)> = data.iter().flatten().map(|t| (t.x0, t.x1)).collect();
                    if intervals.is_empty() {
                        continue;
                    }
                    intervals.sort_by(|a, b| a.0.total_cmp(&b.0));
                    let mut merged: Vec<(f32, f32)> = Vec::new();
                    for (a, b) in intervals {
                        match merged.last_mut() {
                            Some(last) if a <= last.1 + 1e-4 => last.1 = last.1.max(b),
                            _ => merged.push((a, b)),
                        }
                    }
                    let mut found: Vec<f32> = Vec::new();
                    let mut pos = vec![0usize; data.len()];
                    for pair in merged.windows(2) {
                        let (g0, g1) = (pair[0].1, pair[1].0);
                        if g1 - g0 < 0.45 * table_size {
                            continue;
                        }
                        let mut both_rows = 0usize;
                        let mut all_numeric = true;
                        let mut left_digit = false;
                        let mut right_digit = false;
                        for (ri, tokens) in data.iter().enumerate() {
                            while pos[ri] < tokens.len() && tokens[pos[ri]].x1 <= g0 + 1e-4 {
                                pos[ri] += 1;
                            }
                            let left = pos[ri].checked_sub(1).and_then(|p| tokens.get(p));
                            let right = tokens.get(pos[ri]).filter(|t| t.x0 >= g1 - 1e-4);
                            if let (Some(left), Some(right)) = (left, right) {
                                if !is_numeric_cell(&left.text) || !is_numeric_cell(&right.text) {
                                    all_numeric = false;
                                    break;
                                }
                                both_rows += 1;
                                left_digit |= left.text.chars().any(|c| c.is_ascii_digit());
                                right_digit |= right.text.chars().any(|c| c.is_ascii_digit());
                            }
                        }
                        if all_numeric && both_rows >= 2 && left_digit && right_digit {
                            found.push((g0 + g1) / 2.0);
                        }
                    }
                    if !found.is_empty() {
                        found.sort_by(f32::total_cmp);
                        found.dedup_by(|a, b| (*a - *b).abs() < 0.01);
                        *cuts = found;
                    }
                }
                let mut split_any = splits.iter().any(|cuts| !cuts.is_empty());
                if split_any {
                    let eligible = |ri: usize| {
                        let row_idx = i + ri;
                        groups.binary_search(&row_idx).is_err() && !(header_nonnumeric && row_of[ri] == 0)
                    };
                    let flat_anchors: Vec<f32> = loop {
                        let mut flat: Vec<f32> = Vec::new();
                        let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(ncols);
                        for (col, cuts) in splits.iter().enumerate() {
                            let start = flat.len();
                            if cuts.is_empty() {
                                flat.push(anchors[col]);
                            } else {
                                let mut mins = vec![f32::INFINITY; cuts.len() + 1];
                                for (ri, tokens_by_col) in row_tokens.iter().enumerate() {
                                    check_cancel(cancel, scan_ops)?;
                                    if !eligible(ri) {
                                        continue;
                                    }
                                    for token in &tokens_by_col[col] {
                                        let center = (token.x0 + token.x1) / 2.0;
                                        let sub = cuts.partition_point(|cut| *cut <= center);
                                        mins[sub] = mins[sub].min(token.x0);
                                    }
                                }
                                for sub in 0..=cuts.len() {
                                    let anchor = if mins[sub].is_finite() {
                                        mins[sub]
                                    } else if sub == 0 {
                                        anchors[col]
                                    } else {
                                        cuts[sub - 1]
                                    };
                                    flat.push(anchor);
                                }
                            }
                            ranges.push((start, flat.len()));
                        }
                        if flat.windows(2).all(|w| w[0] < w[1]) || splits.iter().all(|cuts| cuts.is_empty()) {
                            break flat;
                        }
                        let mut bad = vec![false; ncols];
                        for p in 0..flat.len().saturating_sub(1) {
                            if flat[p] >= flat[p + 1] {
                                for (col, (s, e)) in ranges.iter().enumerate() {
                                    if ((p >= *s && p < *e) || (p + 1 >= *s && p + 1 < *e)) && !splits[col].is_empty() {
                                        bad[col] = true;
                                    }
                                }
                            }
                        }
                        let mut cleared = false;
                        for col in 0..ncols {
                            if bad[col] {
                                splits[col].clear();
                                cleared = true;
                            }
                        }
                        if !cleared {
                            for cuts in &mut splits {
                                cuts.clear();
                            }
                            break anchors.clone();
                        }
                    };
                    split_any = splits.iter().any(|cuts| !cuts.is_empty());
                    let mut offset = vec![0usize; ncols];
                    let mut new_ncols = 0usize;
                    for (col, cuts) in splits.iter().enumerate() {
                        offset[col] = new_ncols;
                        new_ncols += 1 + cuts.len();
                    }
                    if table.len().checked_mul(new_ncols).is_none_or(|c| c > MAX_STREAM_CELLS) {
                        for cuts in &mut splits {
                            cuts.clear();
                        }
                        split_any = false;
                    } else {
                        let mut new_tokens: Vec<Vec<Vec<CellToken<'a>>>> = (0..rows_len)
                            .map(|_| (0..new_ncols).map(|_| Vec::new()).collect())
                            .collect();
                        for ri in 0..rows_len {
                            check_cancel(cancel, scan_ops)?;
                            let is_group = groups.binary_search(&(i + ri)).is_ok();
                            let is_header = header_nonnumeric && row_of[ri] == 0;
                            for (col, tokens) in row_tokens[ri].iter().enumerate() {
                                for token in tokens {
                                    let sub = if splits[col].is_empty() || is_group {
                                        0
                                    } else if is_header {
                                        splits[col].partition_point(|cut| *cut <= token.x0)
                                    } else {
                                        let center = (token.x0 + token.x1) / 2.0;
                                        splits[col].partition_point(|cut| *cut <= center)
                                    };
                                    new_tokens[ri][offset[col] + sub].push(token.clone());
                                }
                            }
                            for col in &mut new_tokens[ri] {
                                col.sort_by(|a, b| a.x0.total_cmp(&b.x0));
                            }
                        }
                        let mut new_table: Vec<Vec<String>> = vec![vec![String::new(); new_ncols]; table.len()];
                        let mut split_words: Vec<Vec<Vec<&'a Word>>> = vec![vec![Vec::new(); new_ncols]; table.len()];
                        for ri in 0..rows_len {
                            check_cancel(cancel, scan_ops)?;
                            let tr = row_of[ri];
                            for nc in 0..new_ncols {
                                for token in &new_tokens[ri][nc] {
                                    split_words[tr][nc].extend(token.words.iter().copied());
                                }
                            }
                        }
                        for (col, cuts) in splits.iter().enumerate() {
                            if cuts.is_empty() {
                                let nc = offset[col];
                                for tr in 0..table.len() {
                                    new_table[tr][nc] = table[tr][col].clone();
                                }
                            } else {
                                for sub in 0..=cuts.len() {
                                    let nc = offset[col] + sub;
                                    for tr in 0..table.len() {
                                        let ws = std::mem::take(&mut split_words[tr][nc]);
                                        new_table[tr][nc] = reading_order(ws).iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
                                    }
                                }
                            }
                        }
                        table = new_table;
                        row_tokens = new_tokens;
                        anchors = flat_anchors;
                    }
                }
                let figures = (0..anchors.len()).any(|c| {
                    let filled: Vec<&String> = table.iter().map(|r: &Vec<String>| &r[c]).filter(|s| !s.is_empty()).collect();
                    filled.len() >= 2 && filled.iter().filter(|s| numeric(s)).count() * 2 >= filled.len()
                });
                // A header over a single row (an account with one transaction this month): figures in
                // two of its columns.
                let headed = anchors.len() >= 3 && repaired[keyed[0]].is_none() && table.len() >= 2 && table[0].iter().filter(|c| !c.is_empty()).count() >= 3 && table[0].iter().all(|c| !figure(c)) && table[table.len() - 1].iter().filter(|c| numeric(c)).count() >= 2;
                // Blocks side by side in different sizes, not a table's rows (a statement's calendar in
                // 6 points beside its amount due in 11 and its points in 7): in half its rows a word
                // larger than the row's own type by 40%.
                let larger = |r: usize| {
                    let m = median(rows[r].iter().map(|w| w.bbox.height()).collect());
                    rows[r].iter().any(|w| w.bbox.height() > 1.4 * m)
                };
                let mixed = keyed.iter().filter(|&&r| larger(r)).count() * 2 >= keyed.len();
                // The page's own columns, not a table's: the same columns go on, line after line
                // at the same left edges, as far past the rows as they are tall. A report set in
                // three columns reads as rows wherever a few of its lines happen to be short
                // enough (census P60-282 page 10, where four rows of body text came out a table
                // and left the columns around them spliced into one paragraph); a table's columns
                // start where the rest of the page's lines don't.
                let at_anchors = |r: usize| anchors.iter().all(|&a| cells[r].iter().any(|c| (c.x0 - a).abs() < 0.5 * gap));
                let top = |r: usize| rows[r].iter().map(|w| w.bbox.y0).fold(f32::MAX, f32::min);
                // The rows' own spacing, so that a run goes on line by line and doesn't jump a
                // gap to the next block of the page.
                let pitch = median((i..j - 1).map(|r| top(r + 1) - top(r)).collect()).max(size);
                let run_on = |mut r: usize, step: isize| {
                    let mut n = 0;
                    while let Some(next) = r.checked_add_signed(step).filter(|&q| q < rows.len()) {
                        if !at_anchors(next) || (top(next) - top(r)).abs() > 1.5 * pitch {
                            break;
                        }
                        (r, n) = (next, n + 1);
                    }
                    n
                };
                let page_columns = anchors.len() >= 3 && run_on(i, -1) + run_on(j - 1, 1) >= j - i;
                if mixed || page_columns || (!figures && !regular && !headed) || justified_list(&table) {
                    i = j;
                    continue;
                }
                let mine: Vec<&Word> = rows[i..j].iter().flatten().copied().collect();
                // Read each side independently, without further splits. Accept only two
                // complete tables. The fallback below claims the same words either way.
                if let Some(x) = divider(vs, &anchors, &mine, gap) {
                    let (left, right) = mine.iter().copied().partition(|w| w.bbox.x0 < x);
                    let mut sides = Vec::new();
                    stream(hs, &[], left, used, &mut sides, cancel, scan_ops)?;
                    stream(hs, &[], right, used, &mut sides, cancel, scan_ops)?;
                    // Optional amounts can end early too. Require each side to have
                    // its own row labels paired with values below the header.
                    let independent = |t: &Found| {
                        t.rows.iter().skip(t.header_rows).filter(|r| {
                            r[0].chars().any(char::is_alphabetic) && !figure(&r[0]) && r[1..].iter().any(|v| figure(v))
                        }).take(2).count() == 2
                    };
                    if sides.len() == 2 && sides.iter().all(independent) && mine.iter().all(|w| used[w.idx]) {
                        out.extend(sides);
                        previous = None;
                        i = j;
                        continue;
                    }
                }
                let bbox = mine.iter().fold(Rect::EMPTY, |r, w| r.union(&w.bbox));
                let order = mine.iter().map(|w| w.line).min();
                for w in &mine {
                    used[w.idx] = true;
                }
                // The header's cells' extents, each by the column nearest it.
                let mut extent: Vec<Option<(f32, f32)>> = vec![None; anchors.len()];
                let header_ri = keyed[0] - i;
                for (ncol, tokens) in row_tokens[header_ri].iter().enumerate() {
                    for token in tokens {
                        extent[ncol] = Some(extent[ncol].map_or((token.x0, token.x1), |(a, b)| (a.min(token.x0), b.max(token.x1))));
                    }
                }
                let header_rows = usize::from(table.len() < 2 || !row_looks_like_data(&table[0], &table[1..]));
                let spans = if header_rows > 0 {
                    header_spans(&table[0], &extent, &anchors, 0.5 * gap)
                } else {
                    Vec::new()
                };
                let mut bands: Vec<(f32, f32)> = Vec::new();
                for (r, row) in rows.iter().enumerate().take(j).skip(i) {
                    let Some(b) = band_of(row.iter().copied()) else { continue };
                    let own = keyed.binary_search(&r).is_ok() || groups.binary_search(&r).is_ok() || bands.is_empty();
                    if own {
                        bands.push(b);
                    } else if let Some(last) = bands.last_mut() {
                        last.0 = last.0.min(b.0);
                        last.1 = last.1.max(b.1);
                    }
                }
                let had_repair = keyed.iter().any(|&r| repaired[r].is_some());
                let had_tight_split = keyed.iter().any(|&r| tight_split[r]);
                let cols: Vec<(f32, f32)> = if had_repair || had_tight_split || split_any || aligned_starts.is_some() {
                    let is_header_row = |ri: usize| (header_nonnumeric && row_of[ri] == 0) || ri < first_data_ri;
                    let mut data_bounds: Vec<Option<(f32, f32)>> = vec![None; anchors.len()];
                    for (ri, tokens_by_col) in row_tokens.iter().enumerate() {
                        let row_idx = i + ri;
                        if groups.binary_search(&row_idx).is_ok() || is_header_row(ri) {
                            continue;
                        }
                        for (ncol, tokens) in tokens_by_col.iter().enumerate() {
                            for token in tokens {
                                data_bounds[ncol] = Some(data_bounds[ncol].map_or((token.x0, token.x1), |(a, b)| (a.min(token.x0), b.max(token.x1))));
                            }
                        }
                    }
                    let mut col_bounds = data_bounds.clone();
                    for (ri, tokens_by_col) in row_tokens.iter().enumerate() {
                        if !is_header_row(ri) {
                            continue;
                        }
                        for (ncol, tokens) in tokens_by_col.iter().enumerate() {
                            let next_min = data_bounds.get(ncol + 1).and_then(|b| b.map(|b| b.0));
                            for token in tokens {
                                if next_min.is_some_and(|nx| token.x1 > nx) {
                                    continue;
                                }
                                col_bounds[ncol] = Some(col_bounds[ncol].map_or((token.x0, token.x1), |(a, b)| (a.min(token.x0), b.max(token.x1))));
                            }
                        }
                    }
                    if let Some(bounds) = col_bounds.into_iter().collect::<Option<Vec<_>>>() {
                        if bounds.windows(2).all(|w| w[0].1 < w[1].0) {
                            bounds
                        } else {
                            anchors.iter().map(|&a| (a, a)).collect()
                        }
                    } else {
                        anchors.iter().map(|&a| (a, a)).collect()
                    }
                } else {
                    anchors.iter().map(|&a| (a, a)).collect()
                };
                let xs = x_edges(bbox, &cols);
                let ys = y_edges(bbox, &bands);
                previous = Some((i, j));
                out.push(Found { bbox, rows: table, header_rows, method: TableMethod::Stream, order, cols: Vec::new(), spans, widths: Vec::new(), xs, ys, chars: Vec::new() });
            }
        }
        i = j;
    }
    Ok(())
}

/// Ruled tables that are only a header (a statement's: its body unruled, under it): each runs on
/// below in its columns (the header's vertical rules), before the rules under the body's totals
/// take its figures without their labels.
fn ruled_heads(hs: &[Seg], words: &[Word], used: &mut [bool], out: &mut [Found]) {
    let size = median(words.iter().map(|w| w.bbox.height()).collect()).max(4.0);
    let figure = |s: &str| s.chars().filter(|c| c.is_ascii_digit()).count() * 2 > s.chars().filter(|c| !c.is_whitespace()).count().max(1);
    for t in out.iter_mut() {
        // A header: a few rows of short headings, no figures.
        if t.method != TableMethod::Lattice || t.rows.len() > 3 || t.rows.iter().flatten().any(|c| figure(c) || c.chars().count() > 40) {
            continue;
        }
        let Some((body, bottom)) = run_on(&t.cols, &t.bbox, None, hs, words, used, size) else { continue };
        // A statement's body: rows of short figures beside their labels (most rows have one), not
        // a paragraph or a note below a small ruled table.
        let value = |c: &Vec<&Word>| c.iter().map(|w| w.text.chars().count() + 1).sum::<usize>();
        let figures = body.iter().filter(|r| r[1..].iter().any(|c| c.iter().any(|w| figure(&w.text)))).count();
        if body.len() < 3 || figures * 10 < body.len() * 6 || body.iter().any(|r| r[1..].iter().any(|c| value(c) > 26)) {
            continue;
        }
        // A group's heading over several columns ("This Month" over three) heads each of them.
        let mut head = std::mem::take(&mut t.rows);
        for r in 0..head.len().saturating_sub(1) {
            for c in 1..head[r].len() {
                if head[r][c].is_empty() && !head[r][c - 1].is_empty() && !head[r + 1][c].is_empty() {
                    head[r][c] = head[r][c - 1].clone();
                }
            }
        }
        let n = head.len();
        let top = t.ys.first().copied().unwrap_or(t.bbox.y0);
        let header_bottom = t.ys.get(n).copied().unwrap_or(bottom);
        let raw_bands: Vec<(f32, f32)> = body
            .iter()
            .map(|r| band_of(r.iter().flatten().copied()).unwrap_or((f32::NAN, f32::NAN)))
            .collect();
        // A label wrapped over two lines is one row's: the first line alone (not a section's
        // heading, which ends in ':') before the line with the figures.
        let mut rows: Vec<Vec<String>> = Vec::new();
        let mut bands: Vec<(f32, f32)> = Vec::new();
        for (row, band) in body_rows(&body, used).into_iter().zip(raw_bands) {
            match rows.last_mut() {
                Some(prev) if prev[1..].iter().all(String::is_empty) && !prev[0].ends_with(':') && row[1..].iter().any(|c| !c.is_empty()) => {
                    prev[0] = format!("{} {}", prev[0], row[0]);
                    prev[1..].clone_from_slice(&row[1..]);
                    if let Some(last) = bands.last_mut() {
                        last.0 = last.0.min(band.0);
                        last.1 = last.1.max(band.1);
                    }
                }
                _ => {
                    rows.push(row);
                    bands.push(band);
                }
            }
        }
        head.extend(rows);
        t.rows = one_header(head, n);
        // Its header rows are one now, each column headed: no cell spans them.
        t.spans.clear();
        t.bbox.y1 = bottom;
        // The header's rule stays its bottom edge; the unruled body rows split at their gaps.
        let mut ys = Vec::with_capacity(t.rows.len() + 1);
        ys.push(top);
        ys.push(header_bottom);
        for pair in bands.windows(2) {
            ys.push((pair[0].1 + pair[1].0) / 2.0);
        }
        ys.push(bottom);
        if ys.len() != t.rows.len() + 1 || !ys.windows(2).all(|w| w[0] < w[1]) {
            let rows_n = t.rows.len();
            let cuts: Vec<f32> = (1..rows_n).map(|i| top + (bottom - top) * i as f32 / rows_n as f32).collect();
            ys = axis_edges(top, bottom, &cuts);
        }
        t.ys = ys;
    }
}

/// The page's tables; `code[line]` marks lines set in a fixed-pitch font (no stream tables).
/// A header cell whose text reaches over the empty header cells right of it heads them too ("Percent
/// change (2023 less 2022)" over its estimate and margin): one cell over them. `extent`: each
/// header cell's words' extent; `starts`: where each column starts.
fn header_spans(header: &[String], extent: &[Option<(f32, f32)>], starts: &[f32], slack: f32) -> Vec<CellSpan> {
    let mut out = Vec::new();
    let n = header.len().min(extent.len()).min(starts.len());
    let mut c = 0;
    while c < n {
        let mut k = c + 1;
        if let (false, Some((_, x1))) = (header[c].is_empty(), extent[c]) {
            while k < n && header[k].is_empty() && x1 > starts[k] + slack {
                k += 1;
            }
        }
        if k > c + 1 {
            out.push(CellSpan { row: 0, col: c, rows: 1, cols: k - c });
        }
        c = k;
    }
    out
}

/// A form's checkboxes, squares of four short rules (3 to 12 points a side): no table's grid (their
/// sides made a W-4's 8-point columns and rows, its labels squeezed into one beside them). The
/// rules' indices.
fn checkboxes(rules: &[Rect], cancel: &CancelToken, scan_ops: &mut usize) -> Result<std::collections::HashSet<usize>> {
    let short = |len: f32| (3.0..=12.0).contains(&len);
    let mut hs: Vec<usize> = (0..rules.len()).filter(|&k| finite_rect(&rules[k]) && rules[k].width() >= rules[k].height() && short(rules[k].width())).collect();
    let mut vs: Vec<usize> = (0..rules.len()).filter(|&k| finite_rect(&rules[k]) && rules[k].width() < rules[k].height() && short(rules[k].height())).collect();
    hs.sort_by(|&a, &b| rules[a].x0.total_cmp(&rules[b].x0));
    vs.sort_by(|&a, &b| rules[a].center().x.total_cmp(&rules[b].center().x));
    let near = |a: f32, b: f32| (a - b).abs() <= 1.5;
    let mut out = std::collections::HashSet::new();
    let mut ops = 0usize;
    for (n, &i) in hs.iter().enumerate() {
        let a = rules[i];
        for &j in &hs[n + 1..] {
            let b = rules[j];
            if b.x0 - a.x0 > 1.5 {
                break;
            }
            check_cancel(cancel, &mut ops)?;
            if ops > MAX_CHECKBOX_OPS {
                *scan_ops = scan_ops.saturating_add(ops);
                return Ok(out);
            }
            let (top, bottom) = (a.center().y.min(b.center().y), a.center().y.max(b.center().y));
            if !near(a.x1, b.x1) || !short(bottom - top) {
                continue;
            }
            let side = |x: f32| {
                let lo = vs.partition_point(|&v| rules[v].center().x < x - 1.5);
                vs[lo..].iter().copied().take_while(|&v| rules[v].center().x <= x + 1.5).find(|&v| rules[v].y0 <= top + 1.5 && rules[v].y1 >= bottom - 1.5)
            };
            if let (Some(l), Some(r)) = (side(a.x0), side(a.x1)) {
                out.extend([i, j, l, r]);
            }
        }
    }
    *scan_ops = scan_ops.saturating_add(ops);
    Ok(out)
}

/// Word indices sorted by vertical center for windowed scans inside trailing-column joins.
struct WordIndex {
    by_y: Vec<usize>,
    max_h: f32,
}

impl WordIndex {
    fn new(words: &[Word]) -> Self {
        let mut by_y: Vec<usize> = (0..words.len()).collect();
        by_y.sort_by(|&a, &b| {
            let ya = words[a].bbox.center().y;
            let yb = words[b].bbox.center().y;
            match (ya.is_nan(), yb.is_nan()) {
                (true, true) => a.cmp(&b),
                (true, false) => std::cmp::Ordering::Greater,
                (false, true) => std::cmp::Ordering::Less,
                (false, false) => ya.total_cmp(&yb),
            }
        });
        let mut max_h = 0.0f32;
        for w in words {
            let h = w.bbox.y1 - w.bbox.y0;
            if h.is_finite() {
                max_h = max_h.max(h.abs());
            } else {
                max_h = f32::INFINITY;
                break;
            }
        }
        Self { by_y, max_h }
    }

    /// Word indices whose vertical center lies in `[lo, hi]`.
    fn y_range(&self, words: &[Word], lo: f32, hi: f32) -> &[usize] {
        if lo.is_nan() || hi.is_nan() || lo > hi {
            return &[];
        }
        let start = self.by_y.partition_point(|&k| words[k].bbox.center().y < lo);
        let end = self.by_y.partition_point(|&k| words[k].bbox.center().y <= hi);
        if start >= end { &[] } else { &self.by_y[start..end] }
    }

    /// Word indices whose box can overlap `[lo, hi]`, padded by the tallest word.
    fn around_y(&self, words: &[Word], lo: f32, hi: f32) -> &[usize] {
        self.y_range(words, lo - self.max_h, hi + self.max_h)
    }
}

/// Budget and outer-rule clearance for trailing-column joins on one page.
struct Join<'a> {
    cancel: &'a CancelToken,
    ops: usize,
    clear_top: bool,
    clear_bottom: bool,
}

impl Join<'_> {
    fn tick(&mut self, work: usize) -> Result<bool> {
        let prev = self.ops;
        self.ops = self.ops.saturating_add(work.max(1));
        if (prev == 0 || (self.ops >> 10) != (prev >> 10)) && self.cancel.is_cancelled() {
            return Err(Error::cancelled());
        }
        Ok(self.ops <= MAX_JOIN_OPS)
    }
}

/// Horizontal rules over just the last columns can split a table in two. Join
/// only complete detections so a failed match cannot lose words to another
/// ruled table or to the code filter.
fn join_trailing_columns(
    tables: &mut Vec<Found>,
    words: &[Word],
    vs: &[Seg],
    used: &mut [bool],
    cancel: &CancelToken,
    scan_ops: &mut usize,
) -> Result<()> {
    let mut join = Join { cancel, ops: 0, clear_top: false, clear_bottom: false };
    let result: Result<()> = (|| {
        let has_hybrid = tables.iter().any(|t| {
            t.method == TableMethod::Hybrid && t.rows.len() >= 4 && t.rows[0].len() >= 2 && !t.rows[0].iter().any(String::is_empty)
        });
        let has_stream = tables.iter().any(|t| t.method == TableMethod::Stream && t.rows.len() >= 4 && t.rows[0].len() >= 2);
        if !join.tick(tables.len().saturating_mul(2))? || !has_hybrid || !has_stream {
            return Ok(());
        }
        if !join.tick(words.len().saturating_mul(2))? {
            return Ok(());
        }
        let index = WordIndex::new(words);
        for i in (0..tables.len()).rev() {
            if !join.tick(1)? {
                break;
            }
            let right = &tables[i];
            if right.method != TableMethod::Hybrid
                || right.rows.len() < 4
                || right.rows[0].len() < 2
                || right.rows[0].iter().any(String::is_empty)
            {
                continue;
            }
            let right_bbox = right.bbox;
            if !join.tick(tables.len())? {
                break;
            }
            let mut candidates: Vec<usize> = tables
                .iter()
                .enumerate()
                .filter(|(j, t)| {
                    *j != i
                        && t.method == TableMethod::Stream
                        && t.rows.len() >= 4
                        && t.rows[0].len() >= 2
                        && t.bbox.x0 < right_bbox.x0
                        && t.bbox.x1 <= right_bbox.x0 + 4.0
                        && t.bbox.y0 >= right_bbox.y0
                        && t.bbox.y1 <= right_bbox.y1
                })
                .map(|(j, _)| j)
                .collect();
            if candidates.is_empty() {
                continue;
            }
            if !join.tick(candidates.len() + 1)? {
                break;
            }
            candidates.sort_by(|&a, &b| tables[b].bbox.x1.total_cmp(&tables[a].bbox.x1));
            for j in candidates {
                let left = &tables[j];
                let new_x1 = right_bbox.x1;
                if left.rows.is_empty()
                    || left.ys.len() != left.rows.len() + 1
                    || left.xs.len() != left.rows[0].len() + 1
                {
                    continue;
                }
                if !join.tick(tables.len().saturating_mul(3) + 1)? {
                    return Ok(());
                }
                if tables.iter().enumerate().any(|(k, t)| {
                    k != i
                        && k != j
                        && t.bbox.x1 > left.bbox.x0
                        && t.bbox.x0 < right_bbox.x1
                        && t.bbox.y1 > left.bbox.y0
                        && t.bbox.y0 < left.bbox.y1
                }) {
                    continue;
                }
                join.clear_top = !tables.iter().enumerate().any(|(k, t)| {
                    k != i
                        && k != j
                        && t.bbox.x1 > left.bbox.x0
                        && t.bbox.x0 < new_x1
                        && t.bbox.y1 > right_bbox.y0
                        && t.bbox.y0 < left.bbox.y0
                });
                join.clear_bottom = !tables.iter().enumerate().any(|(k, t)| {
                    k != i
                        && k != j
                        && t.bbox.x1 > left.bbox.x0
                        && t.bbox.x0 < new_x1
                        && t.bbox.y1 > left.bbox.y1
                        && t.bbox.y0 < right_bbox.y1
                });
                let Ok([left, right]) = tables.get_disjoint_mut([j, i]) else { continue };
                if append_trailing_columns(left, right, words, vs, used, &index, &mut join)?.is_some() {
                    tables.remove(i);
                    break;
                }
                if join.ops > MAX_JOIN_OPS {
                    return Ok(());
                }
            }
        }
        Ok(())
    })();
    *scan_ops = scan_ops.saturating_add(join.ops);
    result
}

// A caption can be on two lines, or staggered relative to the other title.
// Look back to the preceding paragraph, including subtitles on either side.
fn separate_titles(
    left: Rect,
    right: Rect,
    words: &[Word],
    depth: f32,
    index: &WordIndex,
    join: &mut Join<'_>,
) -> Result<bool> {
    let near = index.around_y(words, right.y0 - depth, right.y0);
    if !join.tick(near.len())? {
        return Ok(true);
    }
    let above: Vec<&Word> = near
        .iter()
        .map(|&k| &words[k])
        .filter(|w| {
            w.bbox.y1 <= right.y0
                && right.y0 - w.bbox.y1 < depth
                && w.bbox.x1 > left.x0
                && w.bbox.x0 < right.x1
        })
        .collect();
    let (mut first, mut second) = (false, false);
    for mut line in rows_of(above).into_iter().rev() {
        if !join.tick(1)? {
            return Ok(true);
        }
        line.sort_by(|a, b| a.bbox.x0.total_cmp(&b.bbox.x0));
        let cut = line.partition_point(|w| w.bbox.x0 < left.x1);
        let (a, b) = line.split_at_mut(cut);
        if let (Some(l), Some(r)) = (a.last(), b.first())
            && r.bbox.x0 - l.bbox.x1 < l.bbox.height()
        {
            break;
        }
        if !b.is_empty() && crate::doc::caption(&cell_text(b)) {
            return Ok(true);
        }
        // A title can end in an abbreviation. Only stop at a sentence
        // in running text, never between two distinct headings.
        if b.is_empty() && a.len() >= 5 && a.last().is_some_and(|w| w.text.ends_with('.')) {
            break;
        }
        first |= !a.is_empty();
        second |= !b.is_empty();
        if first && second {
            return Ok(true);
        }
    }
    Ok(false)
}

fn append_trailing_columns(
    left: &mut Found,
    right: &mut Found,
    words: &[Word],
    vs: &[Seg],
    used: &mut [bool],
    index: &WordIndex,
    join: &mut Join<'_>,
) -> Result<Option<()>> {
    if right.rows.is_empty()
        || right.rows[0].len() < 2
        || !finite_rect(&left.bbox)
        || !finite_rect(&right.bbox)
    {
        return Ok(None);
    }
    let width = right.bbox.width() / right.rows[0].len() as f32;
    let inside = index.y_range(words, right.bbox.y0, right.bbox.y1);
    if !join.tick(inside.len())? {
        return Ok(None);
    }
    let mut inside_words = Vec::with_capacity(inside.len());
    for &k in inside {
        let w = &words[k];
        if right.bbox.contains(w.bbox.center()) {
            inside_words.push(w);
        }
    }
    let rows = rows_of(inside_words);
    if rows.len() != right.rows.len() {
        return Ok(None);
    }
    // A rule can pair with a rule on the next table. Only release text below
    // the last left row if a line of prose runs across the gap there.
    let n = rows.partition_point(|row| row[0].bbox.center().y < left.bbox.y1);
    if rows[n..].iter().flatten().any(|w| w.bbox.center().y <= left.bbox.y1) {
        return Ok(None);
    }
    let all_rows = n == rows.len();
    if n < 4 || right.spans.iter().any(|s| s.row < n) {
        return Ok(None);
    }
    let released: Vec<usize> = rows[n..].iter().flatten().map(|w| w.idx).collect();
    if n < rows.len() {
        let y = rows[n][0].bbox.center().y;
        let near = index.around_y(words, y, y);
        if !join.tick(near.len())? {
            return Ok(None);
        }
        let line: Vec<&Word> = near
            .iter()
            .map(|&k| &words[k])
            .filter(|w| w.bbox.y0 <= y && y <= w.bbox.y1)
            .collect();
        let last_column = left.xs[left.rows[0].len() - 1];
        if !phrases(&line).iter().any(|&(a, b)| a < last_column && b > right.bbox.x0)
            || right.rows[n..].iter().any(|r| r[1..].iter().any(|s| !s.is_empty()) || r[0].bytes().any(|b| b.is_ascii_digit()))
        {
            return Ok(None);
        }
    }
    let mut bands = vec![(f32::MAX, f32::MIN); left.rows.len()];
    let span = index.y_range(words, left.bbox.y0, left.bbox.y1);
    if !join.tick(span.len())? {
        return Ok(None);
    }
    for &k in span {
        let w = &words[k];
        if !left.bbox.contains(w.bbox.center()) {
            continue;
        }
        let r = left.ys.partition_point(|&y| y < w.bbox.center().y).saturating_sub(1);
        let Some(band) = bands.get_mut(r) else { return Ok(None) };
        band.0 = band.0.min(w.bbox.y0);
        band.1 = band.1.max(w.bbox.y1);
    }
    // Use the actual word extents, including the headings. Midpoints between
    // column starts can put part of a heading in the next editable cell.
    let mut bounds = vec![(f32::MAX, f32::MIN); right.rows[0].len()];
    let mut indices = Vec::with_capacity(n);
    let mut expected = left.rows.iter().enumerate().filter(|(i, r)| *i == 0 || r[1..].iter().any(|s| !s.is_empty()));
    for (mut row, cells) in rows.into_iter().take(n).zip(&right.rows) {
        if !join.tick(1)? {
            return Ok(None);
        }
        let Some((r, label)) = expected.next() else { return Ok(None) };
        if r > 0
            && (!label[0].chars().any(char::is_alphabetic)
                || !label.last().is_some_and(|s| s.bytes().any(|b| b.is_ascii_digit()))
                || !cells.iter().all(|s| s.bytes().any(|b| b.is_ascii_digit()) && !s.chars().any(char::is_alphabetic)))
        {
            return Ok(None);
        }
        row.sort_by(|a, b| a.bbox.x0.total_cmp(&b.bbox.x0));
        let mut ws = row.into_iter();
        for (cell, bound) in cells.iter().zip(&mut bounds) {
            let mut text = cell.as_str();
            while !text.is_empty() {
                let Some(w) = ws.next() else { return Ok(None) };
                let (top, bottom) = bands[r];
                if w.bbox.y0 < left.ys[r] || w.bbox.y1 > left.ys[r + 1]
                    || w.bbox.y0.max(top) >= w.bbox.y1.min(bottom)
                {
                    return Ok(None);
                }
                let Some(rest) = text.strip_prefix(&w.text) else { return Ok(None) };
                text = rest.trim_start();
                bound.0 = bound.0.min(w.bbox.x0);
                bound.1 = bound.1.max(w.bbox.x1);
            }
        }
        if ws.next().is_some() {
            return Ok(None);
        }
        indices.push(r);
    }
    let start = bounds[0].0;
    if !start.is_finite()
        || start <= left.bbox.x1
        || start - left.bbox.x1 > width
        || bounds.windows(2).any(|w| w[0].1 >= w[1].0)
    {
        return Ok(None);
    }
    // Words in the gutter between the two boxes are not part of either table.
    if !join.tick(span.len())? {
        return Ok(None);
    }
    if span.iter().any(|&k| {
        let c = words[k].bbox.center();
        c.x > left.bbox.x1 && c.x < start && c.y >= left.bbox.y0 && c.y <= left.bbox.y1
    }) {
        return Ok(None);
    }
    let lo = vs.partition_point(|v| v.at < left.bbox.x1);
    let hi = vs.partition_point(|v| v.at <= start);
    if !join.tick(hi.saturating_sub(lo))? {
        return Ok(None);
    }
    if vs[lo..hi].iter().any(|v| v.a < left.bbox.y1 && v.b > left.bbox.y0) {
        return Ok(None);
    }
    if separate_titles(left.bbox, right.bbox, words, width, index, join)? {
        return Ok(None);
    }
    // Keep rule endpoints that fall in the gutters so row edits can still
    // identify and move the horizontal rules belonging to these columns.
    let cols = left.rows[0].len();
    let rule_left = right.bbox.x0 + 2.0;
    let mid = if rule_left > left.bbox.x1 {
        rule_left.min(start)
    } else {
        (left.bbox.x1 + 0.5).min((left.bbox.x1 + start) / 2.0)
    };
    let new_x1 = right.bbox.x1;
    let xs_tail = x_edges(Rect { x0: mid, x1: new_x1, ..left.bbox }, &bounds);
    if xs_tail.len() != bounds.len() + 1
        || !xs_tail.iter().all(|x| x.is_finite())
        || xs_tail[0] <= left.xs[cols - 1] + 0.5
        || xs_tail.windows(2).any(|w| w[1] <= w[0] + 0.5)
    {
        return Ok(None);
    }
    let old_y0 = left.bbox.y0;
    let old_y1 = left.bbox.y1;
    let mut new_y0 = old_y0;
    let mut new_y1 = old_y1;
    if right.bbox.y0 < old_y0 && join.clear_top {
        let strip = index.y_range(words, right.bbox.y0, old_y0);
        if !join.tick(strip.len())? {
            return Ok(None);
        }
        let clear = !strip.iter().any(|&k| {
            let c = words[k].bbox.center();
            c.y >= right.bbox.y0 && c.y < old_y0 && c.x >= left.bbox.x0 && c.x <= new_x1
        });
        if clear {
            new_y0 = right.bbox.y0;
        }
    }
    if all_rows && right.bbox.y1 > old_y1 && join.clear_bottom {
        let strip = index.y_range(words, old_y1, right.bbox.y1);
        if !join.tick(strip.len())? {
            return Ok(None);
        }
        let clear = !strip.iter().any(|&k| {
            let c = words[k].bbox.center();
            c.y > old_y1 && c.y <= right.bbox.y1 && c.x >= left.bbox.x0 && c.x <= new_x1
        });
        if clear {
            new_y1 = right.bbox.y1;
        }
    }
    left.bbox.y0 = new_y0;
    left.bbox.x1 = new_x1;
    left.bbox.y1 = new_y1;
    if new_y0 != old_y0 {
        left.ys[0] = new_y0;
    }
    if new_y1 != old_y1 {
        *left.ys.last_mut().unwrap() = new_y1;
    }
    left.xs.truncate(cols);
    left.xs.extend(xs_tail);
    for (r, cells) in indices.into_iter().zip(&mut right.rows) {
        left.rows[r].append(cells);
    }
    for row in &mut left.rows {
        row.resize(cols + bounds.len(), String::new());
    }
    if left.rows.len() >= 2 {
        if left.header_rows > 0 && row_looks_like_data(&left.rows[0], &left.rows[1..]) {
            left.header_rows = 0;
            left.spans.retain(|s| s.row > 0);
        } else if left.header_rows == 0 && right.header_rows > 0 && !row_looks_like_data(&left.rows[0], &left.rows[1..]) {
            left.header_rows = right.header_rows;
        }
    }
    for k in released {
        used[k] = false;
    }
    Ok(Some(()))
}

pub(crate) fn find(tp: &TextPage, rules: &[Rect], mode: Tables, code: &[bool], cancel: &CancelToken, scan_ops: &mut usize, keep_empty: bool) -> Result<Vec<Found>> {
    let words = words(tp);
    let mut used = vec![false; words.len()];
    let mut out = Vec::new();
    let mut deferred = Vec::new();
    let (hs, vs) = if !rules.is_empty() {
        let boxes = checkboxes(rules, cancel, scan_ops)?;
        // Drop non-finite rule rectangles before clustering/merging (T14-001/T14-002 guard).
        let rules: Vec<Rect> = rules.iter().enumerate().filter(|(k, r)| !boxes.contains(k) && finite_rect(r)).map(|(_, r)| *r).collect();
        let hs = merge(rules.iter().filter(|r| r.width() >= r.height()).map(|r| Seg { at: (r.y0 + r.y1) / 2.0, a: r.x0, b: r.x1 }).collect());
        let vs = merge(rules.iter().filter(|r| r.width() < r.height()).map(|r| Seg { at: (r.x0 + r.x1) / 2.0, a: r.y0, b: r.y1 }).collect());
        if matches!(mode, Tables::Auto | Tables::Lattice) {
            let h_used = lattice(&hs, &vs, &words, &mut used, &mut out, &mut Budget { cancel, scan_ops }, keep_empty)?;
            ruled_heads(&hs, &words, &mut used, &mut out);
            deferred = hybrid(&hs, &h_used, &words, code, &mut used, &mut out, &mut Scan { auto: mode == Tables::Auto, page_w: tp.size.w, vs: &vs, cancel, scan_ops })?;
        }
        (hs, vs)
    } else {
        (Vec::new(), Vec::new())
    };
    let mut code_words = vec![false; words.len()];
    if matches!(mode, Tables::Auto | Tables::Stream) {
        for (k, w) in words.iter().enumerate() {
            if code.get(w.line).copied().unwrap_or(false) && !used[k] {
                used[k] = true;
                code_words[k] = true;
            }
        }
        let enclosed = |d: &Deferred, tables: &[Found]| {
            let d_cols = d.enclosed_rows.first().map_or(0, Vec::len);
            tables.iter().any(|t| {
                let middle = t.bbox.y0 < d.top
                    && t.bbox.y1 > d.bottom
                    && t.bbox.x0 >= d.region.x0
                    && t.bbox.x1 <= d.region.x1
                    && t.rows.len() >= d.enclosed_rows.len() + 2
                    && t.rows[1..t.rows.len() - 1]
                        .windows(d.enclosed_rows.len())
                        .any(|window| window == d.enclosed_rows);
                if middle {
                    return true;
                }
                if !d.partial_trailing || d_cols == 0 {
                    return false;
                }
                let t_cols = t.rows.first().map_or(0, Vec::len);
                if t_cols <= d_cols
                    || t.bbox.y0 >= d.top
                    || t.bbox.x0 >= d.region.x0 - 2.0
                    || t.rows.len() < d.enclosed_rows.len()
                    || !d.mine.iter().all(|&k| t.bbox.contains(words[k].bbox.center()))
                {
                    return false;
                }
                // Subsequence match on trailing `d_cols` cells so an intervening left-only group
                // label row (absent from `d.enclosed_rows`) does not prevent matching.
                let mut di = 0usize;
                for tr in &t.rows {
                    if di < d.enclosed_rows.len() && tr.len() >= d_cols && tr[tr.len() - d_cols..] == d.enclosed_rows[di][..] {
                        di += 1;
                    }
                }
                di == d.enclosed_rows.len()
            })
        };
        let free = |used: &[bool]| words.iter().filter(|w| !used[w.idx]).collect();
        if deferred.is_empty() {
            stream(&hs, &vs, free(&used), &mut used, &mut out, cancel, scan_ops)?;
            *scan_ops = scan_ops.saturating_add(words.len());
        } else {
            loop {
                let mut probe_used = used.clone();
                let mut probe_tables = Vec::new();
                stream(&hs, &vs, free(&used), &mut probe_used, &mut probe_tables, cancel, scan_ops)?;
                *scan_ops = scan_ops.saturating_add(words.len());
                let mut committed = false;
                let mut kept = Vec::new();
                for d in deferred {
                    if !enclosed(&d, &probe_tables) {
                        if d.mine.iter().all(|&k| !used[k]) {
                            for k in d.mine {
                                used[k] = true;
                            }
                            out.push(d.found);
                            committed = true;
                        }
                    } else {
                        kept.push(d);
                    }
                }
                deferred = kept;
                if !committed {
                    used = probe_used;
                    out.extend(probe_tables);
                    break;
                }
            }
        }
    }
    if mode == Tables::Auto {
        join_trailing_columns(&mut out, &words, &vs, &mut used, cancel, scan_ops)?;
    }
    // No cell covered by two spans: callers merging or skipping covered cells can rely on it.
    for t in &mut out {
        let cols = t.rows.iter().map(Vec::len).max().unwrap_or(0);
        t.spans = sanitize_spans(t.rows.len(), cols, std::mem::take(&mut t.spans));
    }
    // Each word a cell holds, by the table whose box holds it: every character in one cell or in
    // the flow, never both (a line across a table's edge gave its words to the cells and stayed a
    // paragraph: the 1040's "must sign ... Date").
    for (k, w) in words.iter().enumerate() {
        if used[k] && !code_words[k]
            && let Some(t) = out.iter().position(|t| t.bbox.contains(w.bbox.center()))
        {
            out[t].chars.push(w.chars.clone());
        }
    }
    Ok(out)
}
