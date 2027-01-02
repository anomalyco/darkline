//! Blocks and reading order.
//!
//! Lines are deskewed by the page's dominant text angle, grouped into blocks
//! (paragraphs, labels), and blocks are ordered by a recursive XY-cut that
//! prefers column splits when both sides hold running text, so multi-column
//! pages read column by column while tables and figure labels read by rows.

use crate::types::{Block, Direction, Line, Point, Quad, Rect, is_cjk};

/// Per-call bound on line-grouping scan work (matching the export page pass), so a synthetic
/// page with thousands of isolated lines stays linear instead of running cubic scans.
const MAX_SCAN_OPS: usize = 500_000;

fn rotate(p: Point, c: f32, s: f32) -> Point {
    Point::new(p.x * c - p.y * s, p.x * s + p.y * c)
}

fn median(mut v: Vec<f32>) -> Option<f32> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    Some(v[v.len() / 2])
}

struct Item {
    rect: Rect,
    /// Top to bottom.
    lines: Vec<usize>,
}

struct Page<'a> {
    lines: &'a [Line],
    rects: &'a [Rect],
    items: &'a [Item],
    vertical: bool,
    rtl: bool,
    med_h: f32,
}

pub(crate) fn build_blocks(lines: Vec<Line>) -> Vec<Block> {
    if lines.is_empty() {
        return Vec::new();
    }
    // Dominant angle of horizontal-script lines (vertical lines count as -90).
    let angles: Vec<f32> = lines
        .iter()
        .filter(|l| l.quad.length() > 1.5 * l.quad.thickness() || l.direction == Direction::Ttb)
        .map(|l| {
            let a = l.quad.angle();
            if l.direction == Direction::Ttb { a - std::f32::consts::FRAC_PI_2 } else { a }
        })
        .collect();
    let theta = median(angles).unwrap_or(0.0);
    let (c, s) = ((-theta).cos(), (-theta).sin());
    let lines = merge_fragments(lines, c, s);
    let vertical = lines.iter().filter(|l| l.direction == Direction::Ttb).count() * 2 > lines.len();
    let rtl = !vertical && lines.iter().filter(|l| l.direction == Direction::Rtl).count() * 2 > lines.len();

    // Deskewed rect per line; for vertical pages transpose so columns become rows.
    // Each line's own length and thickness around its deskewed centre, so
    // residual slant (perspective, curl) does not inflate the boxes.
    let rects: Vec<Rect> = lines
        .iter()
        .map(|l| {
            let cen = rotate(l.quad.center(), c, s);
            let (len, th) = (l.quad.length(), l.quad.thickness());
            let r = if l.direction == Direction::Ttb {
                Rect::new(cen.x - th / 2.0, cen.y - len / 2.0, th, len)
            } else {
                Rect::new(cen.x - len / 2.0, cen.y - th / 2.0, len, th)
            };
            if vertical { Rect::new(r.y, -r.right(), r.height, r.width) } else { r }
        })
        .collect();
    let med_h = median(rects.iter().map(|r| r.height).collect()).unwrap_or(10.0).max(1.0);

    // Lines that span across a sustained vertical gutter (a spanning header or
    // footer) are kept out of the narrower column blocks below them.
    let mut gutter_budget = MAX_SCAN_OPS;
    let spans_gutter = if vertical {
        vec![false; rects.len()]
    } else {
        sustained_gutter_spans(&rects, med_h, &mut gutter_budget)
    };

    // Group lines into blocks, top to bottom.
    let mut order: Vec<usize> = (0..lines.len()).collect();
    order.sort_by(|&a, &b| rects[a].y.total_cmp(&rects[b].y));
    let cy = |i: usize| rects[i].y + rects[i].height / 2.0;
    // Whether a line well before `i` on its row is over or under `j` too: of a title and its dates,
    // read a pixel higher or lower, it's the title that goes under the block above and has the text
    // below. Not a sentence read in two pieces. Precomputed once per line, bounded by MAX_SCAN_OPS.
    let mut by_cy: Vec<usize> = (0..lines.len()).collect();
    by_cy.sort_by(|&a, &b| cy(a).total_cmp(&cy(b)));
    let mut earlier: Vec<Option<f32>> = vec![None; lines.len()];
    let mut budget = MAX_SCAN_OPS;
    'earlier: for i in 0..lines.len() {
        let yi = cy(i);
        let band = 0.4 * rects[i].height;
        let lo = by_cy.partition_point(|&m| cy(m) < yi - band);
        let mut best: Option<f32> = None;
        for &m in &by_cy[lo..] {
            if cy(m) >= yi + band {
                break;
            }
            if budget == 0 {
                break 'earlier;
            }
            budget -= 1;
            if rects[m].width > 0.0 {
                let gap = if rtl { rects[m].x - rects[i].right() } else { rects[i].x - rects[m].right() };
                let h = rects[m].height.min(rects[i].height);
                if gap > 3.0 * h && (cy(m) - yi).abs() < 0.4 * h {
                    if rtl {
                        best = Some(best.map_or(rects[m].x, |v| v.min(rects[m].x)));
                    } else {
                        best = Some(best.map_or(rects[m].right(), |v| v.max(rects[m].right())));
                    }
                }
            }
        }
        earlier[i] = best;
    }
    let first = |i: usize, j: usize| match earlier[i] {
        Some(edge) if rtl => edge < rects[j].right(),
        Some(edge) => edge > rects[j].x,
        None => false,
    };
    let mut blocks: Vec<Vec<usize>> = Vec::new();
    for &i in &order {
        let ri = rects[i];
        let mut best: Option<(usize, f32)> = None;
        for (bi, b) in blocks.iter().enumerate() {
            let j = *b.last().unwrap();
            let rj = rects[j];
            if lines[i].direction != lines[j].direction {
                continue;
            }
            if spans_gutter[i] != spans_gutter[j] {
                continue;
            }
            let (hi, hj) = (ri.height, rj.height);
            if !hi.is_finite() || !hj.is_finite() || hi <= 0.0 || hj <= 0.0 {
                continue;
            }
            if hi.max(hj) / hi.min(hj).max(0.1) > 1.7 {
                continue;
            }
            let h = hi.min(hj);
            let gap = ri.y - rj.bottom();
            if !gap.is_finite() || gap < -0.4 * h || gap > 1.0 * h {
                continue;
            }
            let min_w = ri.width.min(rj.width);
            if !min_w.is_finite() || min_w <= 0.0 {
                continue;
            }
            let overlap = ri.right().min(rj.right()) - ri.x.max(rj.x);
            let aligned = (ri.x - rj.x).abs() < 1.5 * h || (ri.right() - rj.right()).abs() < 1.5 * h;
            if overlap < 0.3 * min_w && !aligned {
                continue;
            }
            if !overlap.is_finite() || overlap <= 0.0 {
                continue;
            }
            if first(i, j) || first(j, i) {
                continue;
            }
            if best.is_none_or(|(_, g)| gap < g) {
                best = Some((bi, gap));
            }
        }
        match best {
            Some((bi, _)) => blocks[bi].push(i),
            None => blocks.push(vec![i]),
        }
    }

    let items: Vec<Item> = blocks
        .into_iter()
        .map(|mut b| {
            b.sort_by(|&a, &b| cy(a).total_cmp(&cy(b)));
            Item { rect: b.iter().skip(1).fold(rects[b[0]], |r, &i| r.union(&rects[i])), lines: b }
        })
        .collect();
    let mut idx: Vec<usize> = (0..items.len()).collect();
    let mut ordered: Vec<OutEntry> = Vec::with_capacity(items.len());
    let mut asides = vec![Vec::new(); lines.len()];
    let mut scan_budget = MAX_SCAN_OPS;
    xy_cut(&Page { lines: &lines, rects: &rects, items: &items, vertical, rtl, med_h }, &mut idx, &mut asides, &mut ordered, &mut scan_budget);
    // A line with others at its right is a block of its own, with them.
    let mut out_blocks: Vec<(Vec<usize>, bool)> = Vec::with_capacity(items.len());
    for entry in ordered {
        match entry {
            OutEntry::Row(members) => {
                if !members.is_empty() {
                    out_blocks.push((members, true));
                }
            }
            OutEntry::Block(b) => {
                out_blocks.push((Vec::new(), false));
                for &i in &items[b].lines {
                    if asides[i].is_empty() {
                        out_blocks.last_mut().unwrap().0.push(i);
                    } else {
                        let mut row = vec![i];
                        let mut k = 0;
                        while let Some(&cur) = row.get(k) {
                            k += 1;
                            for &j in &asides[cur] {
                                if !row.contains(&j) {
                                    row.push(j);
                                }
                            }
                        }
                        out_blocks.extend([(row, true), (Vec::new(), false)]);
                    }
                }
            }
        }
    }
    out_blocks.retain(|b| !b.0.is_empty());

    let mut lines: Vec<Option<Line>> = lines.into_iter().map(Some).collect();
    let (ci, si) = (theta.cos(), theta.sin());
    out_blocks
        .into_iter()
        .filter_map(|(members, is_row)| {
            // Block quad: deskewed bounds of its lines' corners.
            let pts: Vec<Point> = members
                .iter()
                .filter_map(|&i| lines[i].as_ref())
                .flat_map(|l| l.quad.0)
                .map(|p| rotate(p, c, s))
                .collect();
            let r = if pts.is_empty() {
                Rect::new(0.0, 0.0, 0.0, 0.0)
            } else {
                let r = Quad([pts[0], pts[0], pts[0], pts[0]]).bounds();
                pts.iter().fold(r, |r, p| r.union(&Rect::new(p.x, p.y, 0.0, 0.0)))
            };
            let quad = Quad::from_rect(r).map(|p| rotate(p, ci, si));
            let mut block_lines: Vec<Line> = members.into_iter().filter_map(|i| lines[i].take()).collect();
            if block_lines.is_empty() {
                return None;
            }
            if !is_row {
                mark_hyphens(&mut block_lines);
            }
            let direction = block_lines[0].direction;
            Some(Block { quad, direction, lines: block_lines })
        })
        .collect()
}

/// Whether each line spans across a sustained vertical whitespace gutter in
/// its local vertical neighbourhood. A gutter is sustained when at least three
/// other lines sit on each side and at most one crosses it; a line that spans
/// the full whitespace gap is marked so it does not fuse with a single column.
fn sustained_gutter_spans(rects: &[Rect], med_h: f32, budget: &mut usize) -> Vec<bool> {
    let n = rects.len();
    let mut out = vec![false; n];
    if n < 7 {
        return out;
    }
    let ytol = 12.0 * med_h.max(1.0);
    let min_gap = 0.05 * med_h.max(1.0);
    for i in 0..n {
        if *budget == 0 {
            break;
        }
        let ri = rects[i];
        if !ri.x.is_finite() || !ri.y.is_finite() || ri.width <= 0.0 || ri.height <= 0.0 {
            continue;
        }
        let cyi = ri.y + ri.height / 2.0;
        let mut events: Vec<(f32, i8)> = Vec::new();
        let mut others = 0usize;
        for (j, &rj) in rects.iter().enumerate() {
            if j == i {
                continue;
            }
            if *budget == 0 {
                break;
            }
            *budget -= 1;
            if !rj.x.is_finite() || !rj.y.is_finite() || rj.width <= 0.0 || rj.height <= 0.0 {
                continue;
            }
            let cyj = rj.y + rj.height / 2.0;
            if (cyj - cyi).abs() > ytol {
                continue;
            }
            events.push((rj.x, 1));
            events.push((rj.right(), -1));
            others += 1;
        }
        if others < 6 {
            continue;
        }
        events.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut started = 0usize;
        let mut ended = 0usize;
        let mut prev_x = f32::NEG_INFINITY;
        let mut k = 0usize;
        while k < events.len() {
            let x = events[k].0;
            if prev_x.is_finite() && x - prev_x > min_gap {
                let left = ended;
                let right = others.saturating_sub(started);
                let cross = started.saturating_sub(ended);
                if left >= 3 && right >= 3 && cross <= 1 {
                    let margin = 0.25 * med_h;
                    if ri.x < prev_x - margin && ri.right() > x + margin {
                        out[i] = true;
                        break;
                    }
                }
            }
            while k < events.len() && events[k].0 == x {
                if events[k].1 > 0 {
                    started += 1;
                } else {
                    ended += 1;
                }
                k += 1;
            }
            prev_x = x;
        }
    }
    out
}

/// Per-call bound on line-grouping scan work (matching the export page pass), so a synthetic
/// page with thousands of isolated lines stays linear instead of running cubic scans.
fn merge_fragments(mut lines: Vec<Line>, c: f32, s: f32) -> Vec<Line> {
    if lines.len() < 2 {
        return lines;
    }
    let frame = |l: &Line| {
        let cen = rotate(l.quad.center(), c, s);
        let (len, th) = (l.quad.length(), l.quad.thickness());
        (cen.x - len / 2.0, cen.x + len / 2.0, cen.y, th)
    };
    let med_h = median(lines.iter().map(|l| l.quad.thickness()).collect()).unwrap_or(10.0).max(1.0);
    let mut budget = MAX_SCAN_OPS;
    loop {
        let mut merged = false;
        let mut order: Vec<usize> = (0..lines.len()).collect();
        order.sort_by(|&a, &b| frame(&lines[a]).0.total_cmp(&frame(&lines[b]).0));
        let frames: Vec<(f32, f32, f32, f32)> = lines.iter().map(frame).collect();
        'outer: for (k, &i) in order.iter().enumerate() {
            if lines[i].direction == Direction::Ttb {
                continue;
            }
            let (_, r0, y0, h0) = frames[i];
            for &j in &order[k + 1..] {
                if budget == 0 {
                    return lines;
                }
                budget -= 1;
                if lines[j].direction != lines[i].direction {
                    continue;
                }
                let (l1, _, y1, h1) = frames[j];
                let h = h0.min(h1);
                let gap = l1 - r0;
                if gap >= 1.2 * h0 {
                    break;
                }
                if (y0 - y1).abs() < 0.35 * h && h0.max(h1) / h.max(0.1) < 1.4 && gap > -0.3 * h && gap < 1.2 * h {
                    if gap >= 0.35 * h {
                        let in_gutter = in_sustained_gutter(&frames, i, j, (r0, l1, y0, h), med_h, &mut budget);
                        if budget == 0 {
                            return lines;
                        }
                        if in_gutter {
                            continue;
                        }
                    }
                    let hi = i.max(j);
                    let lo = i.min(j);
                    let hi_line = lines.remove(hi);
                    let lo_line = lines.remove(lo);
                    // Left piece is the one at `i` (smaller x in `order`), right piece at `j`.
                    let (left, right) = if i < j { (lo_line, hi_line) } else { (hi_line, lo_line) };
                    let (first, second) = if left.direction == Direction::Rtl { (right, left) } else { (left, right) };
                    lines.push(join_lines(first, second));
                    merged = true;
                    break 'outer;
                }
            }
        }
        if !merged {
            return lines;
        }
    }
}

fn in_sustained_gutter(
    frames: &[(f32, f32, f32, f32)],
    skip_a: usize,
    skip_b: usize,
    span: (f32, f32, f32, f32),
    med_h: f32,
    budget: &mut usize,
) -> bool {
    let (r0, l1, y0, h) = span;
    let gap = l1 - r0;
    if !gap.is_finite() || gap <= 0.0 {
        return false;
    }
    let mid = 0.5 * (r0 + l1);
    let ytol = 12.0 * med_h.max(h);
    let xnear = 2.5 * h;
    let g0 = r0 + 0.1 * gap;
    let g1 = l1 - 0.1 * gap;
    let mut left = 0usize;
    let mut right = 0usize;
    let mut cross = 0usize;
    let mut total = 0usize;
    for (k, &(x0, x1, y, _)) in frames.iter().enumerate() {
        if *budget == 0 {
            return false;
        }
        *budget -= 1;
        if k == skip_a || k == skip_b {
            continue;
        }
        if (y - y0).abs() > ytol {
            continue;
        }
        total += 1;
        if x0 < g1 && x1 > g0 {
            cross += 1;
        }
        if x1 <= mid && x1 >= r0 - xnear {
            left += 1;
        } else if x0 >= mid && x0 <= l1 + xnear {
            right += 1;
        }
    }
    left >= 3 && right >= 3 && (cross <= 2 || (cross as f32) < 0.2 * total as f32)
}

/// `a` then `b` in reading order (for RTL, `a` is the right-hand piece).
fn join_lines(a: Line, b: Line) -> Line {
    let rtl = a.direction == Direction::Rtl;
    let off = a.text.chars().count() as u32 + 1;
    let n = (a.text.chars().count() + b.text.chars().count()) as f32;
    let conf = (a.confidence * a.text.chars().count() as f32 + b.confidence * b.text.chars().count() as f32) / n.max(1.0);
    let quad = if rtl {
        Quad([b.quad.0[0], a.quad.0[1], a.quad.0[2], b.quad.0[3]])
    } else {
        Quad([a.quad.0[0], b.quad.0[1], b.quad.0[2], a.quad.0[3]])
    };
    let mut words = a.words;
    words.extend(b.words.into_iter().map(|mut w| {
        w.range = [w.range[0] + off, w.range[1] + off];
        w
    }));
    Line { text: format!("{} {}", a.text, b.text), quad, confidence: conf, direction: a.direction, hyphenated: false, words }
}

fn mark_hyphens(lines: &mut [Line]) {
    for k in 0..lines.len().saturating_sub(1) {
        let mut it = lines[k].text.chars().rev();
        let (last, before) = (it.next(), it.next());
        let next_first = lines[k + 1].text.chars().next();
        if let (Some(h), Some(b), Some(n)) = (last, before, next_first)
            && matches!(h, '-' | '\u{2010}' | '\u{00AD}') && b.is_alphabetic() && n.is_lowercase() {
                lines[k].hyphenated = true;
            }
    }
}

/// Split `idx` into groups along one axis wherever there is a gap wider than `min_gap`.
fn split(items: &[Item], idx: &[usize], x_axis: bool, min_gap: f32) -> Vec<Vec<usize>> {
    let span = |i: usize| {
        let r = items[i].rect;
        if x_axis { (r.x, r.right()) } else { (r.y, r.bottom()) }
    };
    let mut sorted = idx.to_vec();
    sorted.sort_by(|&a, &b| span(a).0.total_cmp(&span(b).0));
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut end = f32::MIN;
    for i in sorted {
        let (a, b) = span(i);
        if groups.is_empty() || a - end > min_gap {
            groups.push(vec![i]);
            end = b;
        } else {
            groups.last_mut().unwrap().push(i);
            end = end.max(b);
        }
    }
    groups
}

fn is_bullet_text(text: &str) -> bool {
    let t = text.trim_start();
    t.starts_with(['•', '◦', '▪', '●', '■', '·', '-', '–', '*', '>'])
        || t.strip_prefix("o ").is_some_and(|rest| rest.starts_with(char::is_uppercase))
}

fn ends_hyphen(text: &str) -> bool {
    let text = text.trim_end();
    let mut it = text.chars().rev();
    matches!(it.next(), Some('-' | '\u{2010}' | '\u{00AD}')) && it.next().is_some_and(|c| c.is_alphabetic())
}

/// True for a short numeric, amount, date, percentage or unit-tagged number.
fn is_numeric_or_amount(text: &str) -> bool {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    if tokens.is_empty() || tokens.len() > 4 {
        return false;
    }
    let has_digit = tokens.iter().any(|t| t.chars().any(|c| c.is_numeric()));
    if !has_digit {
        return false;
    }
    for t in &tokens {
        let letters: Vec<char> = t.chars().filter(|c| c.is_alphabetic()).collect();
        if letters.is_empty() {
            continue;
        }
        if t.chars().any(|c| c.is_numeric()) && letters.len() <= 3 {
            continue;
        }
        if letters.len() <= 3 {
            let all_upper = letters.iter().all(|c| c.is_uppercase());
            let all_lower = letters.iter().all(|c| c.is_lowercase());
            let no_inner_alnum = t.chars().filter(|c| !c.is_alphabetic()).all(|c| !c.is_alphanumeric());
            if (all_upper || all_lower) && no_inner_alnum {
                continue;
            }
        }
        return false;
    }
    true
}

#[derive(Default)]
struct TextStats {
    lines: usize,
    med_chars: f32,
    med_words: f32,
    cjk_frac: f32,
    numeric: usize,
    numeric_frac: f32,
    colon_frac: f32,
    bullets: usize,
    lower_cont: usize,
    hyphen_end: usize,
    digit_lines: usize,
    no_letters: bool,
}

fn group_stats(page: &Page, g: &[usize]) -> TextStats {
    let mut idxs: Vec<usize> = Vec::new();
    for &b in g {
        idxs.extend_from_slice(&page.items[b].lines);
    }
    let n = idxs.len();
    if n == 0 {
        return TextStats::default();
    }
    let mut chars = Vec::with_capacity(n);
    let mut words = Vec::with_capacity(n);
    let mut cjk_chars = 0usize;
    let mut total_chars = 0usize;
    let mut numeric = 0usize;
    let mut colon = 0usize;
    let mut bullets = 0usize;
    let mut digit_lines = 0usize;
    let mut no_letters = true;
    for &i in &idxs {
        let text = page.lines[i].text.trim();
        let cc = text.chars().count();
        let wc = text.split_whitespace().count();
        chars.push(cc as f32);
        words.push(wc as f32);
        for ch in text.chars() {
            if !ch.is_whitespace() {
                total_chars += 1;
            }
            if is_cjk(ch) {
                cjk_chars += 1;
            }
        }
        if is_numeric_or_amount(text) {
            numeric += 1;
        }
        if text.ends_with(':') || text.ends_with('：') {
            colon += 1;
        }
        if is_bullet_text(text) {
            bullets += 1;
        }
        if text.chars().any(|c| c.is_numeric()) {
            digit_lines += 1;
        }
        if text.chars().any(|c| c.is_alphabetic()) {
            no_letters = false;
        }
    }
    let mut lower_cont = 0usize;
    let mut hyphen_end = 0usize;
    for &b in g {
        let ls = &page.items[b].lines;
        for w in ls.windows(2) {
            let next = page.lines[w[1]].text.trim_start();
            if next.chars().next().is_some_and(|c| c.is_lowercase()) {
                lower_cont += 1;
            }
            if ends_hyphen(&page.lines[w[0]].text) {
                hyphen_end += 1;
            }
        }
    }
    TextStats {
        lines: n,
        med_chars: median(chars).unwrap_or(0.0),
        med_words: median(words).unwrap_or(0.0),
        cjk_frac: if total_chars > 0 { cjk_chars as f32 / total_chars as f32 } else { 0.0 },
        numeric,
        numeric_frac: numeric as f32 / n as f32,
        colon_frac: colon as f32 / n as f32,
        bullets,
        lower_cont,
        hyphen_end,
        digit_lines,
        no_letters,
    }
}

fn is_prose_group(page: &Page, g: &[usize]) -> bool {
    let s = group_stats(page, g);
    if s.lines < 2 || s.numeric_frac >= 0.4 {
        return false;
    }
    if (s.lower_cont >= 1 || s.hyphen_end >= 1) && s.med_chars >= 20.0 {
        return true;
    }
    if s.bullets >= 2 {
        return true;
    }
    if s.cjk_frac > 0.5 {
        if s.lines >= 3 && s.med_chars >= 8.0 {
            return true;
        }
    } else {
        if s.lines >= 3 && (s.med_chars >= 28.0 || s.med_words >= 5.0) && s.numeric_frac < 0.3 && s.colon_frac < 0.5 {
            return true;
        }
        if s.lines >= 2 && s.med_chars >= 32.0 && s.med_words >= 5.0 {
            return true;
        }
    }
    false
}

fn is_wrapped_prose(page: &Page, g: &[usize]) -> bool {
    let s = group_stats(page, g);
    if s.lines == 0 {
        return false;
    }
    if s.bullets >= 2 {
        return true;
    }
    if s.cjk_frac > 0.5 && s.med_chars >= 12.0 {
        return true;
    }
    if s.med_chars >= 40.0 {
        return true;
    }
    if (s.lower_cont >= 1 || s.hyphen_end >= 1) && s.med_chars >= 20.0 {
        return true;
    }
    false
}

fn cy_aligns(rects: &[Rect], a: usize, b: usize) -> bool {
    let (ra, rb) = (rects[a], rects[b]);
    let h = ra.height.min(rb.height);
    if !h.is_finite() || h <= 0.0 {
        return false;
    }
    let cya = ra.y + ra.height / 2.0;
    let cyb = rb.y + rb.height / 2.0;
    (cya - cyb).abs() < 0.45 * h
}

fn aligned_counts(page: &Page, cols: &[Vec<usize>], budget: &mut usize) -> Option<Vec<usize>> {
    let mut per_group: Vec<Vec<(f32, f32)>> = Vec::with_capacity(cols.len());
    for g in cols {
        let mut v: Vec<(f32, f32)> = Vec::new();
        for &b in g {
            for &i in &page.items[b].lines {
                if *budget == 0 {
                    return None;
                }
                *budget -= 1;
                let r = page.rects[i];
                if r.height > 0.0 {
                    v.push((r.y + r.height / 2.0, r.height));
                }
            }
        }
        v.sort_by(|a, b| a.0.total_cmp(&b.0));
        per_group.push(v);
    }
    let mut counts = vec![0usize; cols.len()];
    for (gi, g) in cols.iter().enumerate() {
        for &b in g {
            for &i in &page.items[b].lines {
                let r = page.rects[i];
                if !r.height.is_finite() || r.height <= 0.0 {
                    continue;
                }
                let (cy, h) = (r.y + r.height / 2.0, r.height);
                let tol = 0.45 * h;
                let mut hit = false;
                'other: for (gj, other) in per_group.iter().enumerate() {
                    if gj == gi || other.is_empty() {
                        continue;
                    }
                    if *budget == 0 {
                        return None;
                    }
                    *budget -= 1;
                    let lo = other.partition_point(|x| x.0 < cy - tol);
                    for &(cy2, h2) in &other[lo..] {
                        if *budget == 0 {
                            return None;
                        }
                        *budget -= 1;
                        if cy2 > cy + tol {
                            break;
                        }
                        if (cy - cy2).abs() < 0.45 * h.min(h2) {
                            hit = true;
                            break 'other;
                        }
                    }
                }
                if hit {
                    counts[gi] += 1;
                }
            }
        }
    }
    Some(counts)
}

fn is_tabular_band(page: &Page, cols: &[Vec<usize>], budget: &mut usize) -> bool {
    if page.vertical || cols.len() < 2 || *budget == 0 {
        return false;
    }
    let stats: Vec<TextStats> = cols.iter().map(|g| group_stats(page, g)).collect();
    let prose_cols = cols.iter().filter(|g| is_prose_group(page, g)).count();
    if prose_cols >= 2 {
        return false;
    }
    if cols.iter().any(|g| is_wrapped_prose(page, g)) {
        return false;
    }
    if stats.iter().any(|s| s.lines == 0) {
        return false;
    }
    let Some(aligned) = aligned_counts(page, cols, budget) else {
        return false;
    };
    let total_rows = aligned.iter().copied().max().unwrap_or(0);
    // Numeric/amount table or receipt rows.
    for (gi, s) in stats.iter().enumerate() {
        let aligned_g = aligned[gi];
        let enough_aligned = aligned_g * 100 >= 60 * s.lines;
        if s.lines >= 3 {
            let numeric_enough = s.numeric * 100 >= 60 * s.lines;
            if numeric_enough && enough_aligned && total_rows >= 3 {
                return true;
            }
        } else if s.lines == 2
            && s.numeric == 2 && s.no_letters && prose_cols == 0 && aligned_g == 2 && total_rows >= 2
        {
            return true;
        }
    }
    // Short key-value form or short multi-column table rows.
    let bullets_any: usize = stats.iter().map(|s| s.bullets).sum();
    if prose_cols == 0 && bullets_any == 0 && total_rows >= 3 {
        let all_aligned = stats.iter().enumerate().all(|(gi, s)| aligned[gi] * 100 >= 65 * s.lines);
        if all_aligned {
            let leading = if page.rtl { cols.len() - 1 } else { 0 };
            let colon_rule = stats[leading].lines > 0 && stats[leading].colon_frac >= 0.5;
            let short_cols_3 = cols.len() >= 3 && stats.iter().all(|s| s.med_words <= 4.0 && s.med_chars <= 24.0);
            let short_cols_digits = stats.iter().all(|s| s.med_words <= 3.0 && s.med_chars <= 20.0)
                && stats.iter().any(|s| s.lines > 0 && s.digit_lines * 10 >= 4 * s.lines);
            if colon_rule || short_cols_3 || short_cols_digits {
                return true;
            }
        }
    }
    false
}

fn is_tabular_overlap(page: &Page, idx: &[usize], budget: &mut usize) -> bool {
    if page.vertical || idx.len() < 2 || *budget == 0 {
        return false;
    }
    for &b in idx {
        if is_wrapped_prose(page, &[b]) {
            return false;
        }
        if is_prose_group(page, &[b]) {
            return false;
        }
    }
    for &v in idx {
        let vs = group_stats(page, &[v]);
        if vs.lines < 3 || vs.numeric * 100 < 60 * vs.lines {
            continue;
        }
        let mut aligned = 0usize;
        for &a in &page.items[v].lines {
            let ra = page.rects[a];
            let mut hit = false;
            'blocks: for &o in idx {
                if o == v {
                    continue;
                }
                for &b in &page.items[o].lines {
                    if *budget == 0 {
                        return false;
                    }
                    *budget -= 1;
                    let rb = page.rects[b];
                    let min_w = ra.width.min(rb.width);
                    let overlap = (ra.right().min(rb.right()) - ra.x.max(rb.x)).max(0.0);
                    let non_overlap = if min_w > 0.0 { overlap <= 0.1 * min_w } else { overlap <= 0.0 };
                    if non_overlap && cy_aligns(page.rects, a, b) {
                        hit = true;
                        break 'blocks;
                    }
                }
            }
            if hit {
                aligned += 1;
            }
        }
        if aligned * 100 >= 60 * vs.lines {
            return true;
        }
    }
    false
}

fn emit_tabular_rows(
    page: &Page,
    idx: &[usize],
    asides: &mut [Vec<usize>],
    out: &mut Vec<OutEntry>,
    budget: &mut usize,
) {
    let &Page { rects, items, .. } = page;
    let est: usize = idx.iter().map(|&b| items[b].lines.len()).sum();
    let mut seen = std::collections::HashSet::with_capacity(est);
    let mut all: Vec<usize> = Vec::with_capacity(est);
    let mut queue: Vec<usize> = Vec::new();
    for &b in idx {
        for &i in &items[b].lines {
            if seen.contains(&i) {
                continue;
            }
            queue.clear();
            queue.push(i);
            let mut k = 0;
            while let Some(&cur) = queue.get(k) {
                k += 1;
                if seen.insert(cur) {
                    all.push(cur);
                }
                let extra = std::mem::take(&mut asides[cur]);
                for j in extra {
                    if !seen.contains(&j) {
                        queue.push(j);
                    }
                }
            }
        }
    }
    let cy = |i: usize| rects[i].y + rects[i].height / 2.0;
    all.sort_by(|&a, &b| cy(a).total_cmp(&cy(b)).then(rects[a].x.total_cmp(&rects[b].x)));
    let mut rows: Vec<Vec<usize>> = Vec::new();
    let mut row_cy: Vec<f32> = Vec::new();
    let mut row_h: Vec<f32> = Vec::new();
    for i in all {
        let ri = rects[i];
        let ci = cy(i);
        let mut placed = false;
        if let Some(last) = rows.last_mut() {
            let ref_cy = *row_cy.last().unwrap();
            let h_min = ri.height.min(*row_h.last().unwrap());
            if h_min > 0.0 && (ci - ref_cy).abs() < 0.45 * h_min {
                let mut conflict = false;
                for &m in last.iter() {
                    if *budget == 0 {
                        conflict = true;
                        break;
                    }
                    *budget -= 1;
                    let rm = rects[m];
                    let min_w = ri.width.min(rm.width);
                    let overlap = (ri.right().min(rm.right()) - ri.x.max(rm.x)).max(0.0);
                    let bad = if min_w > 0.0 { overlap > 0.3 * min_w } else { overlap > 0.0 };
                    if bad {
                        conflict = true;
                        break;
                    }
                }
                if !conflict {
                    let cnt = last.len() as f32;
                    *row_cy.last_mut().unwrap() = (ref_cy * cnt + ci) / (cnt + 1.0);
                    last.push(i);
                    placed = true;
                }
            }
        }
        if !placed {
            rows.push(vec![i]);
            row_cy.push(ci);
            row_h.push(ri.height);
        }
    }
    for mut row in rows {
        row.sort_by(|&a, &b| {
            if page.rtl {
                rects[b].x.total_cmp(&rects[a].x)
            } else {
                rects[a].x.total_cmp(&rects[b].x)
            }
        });
        out.push(OutEntry::Row(row));
    }
}

/// The lines of `idx`'s blocks that have another alone at their right, and that one: a job's title
/// and its dates, a label and its amount. Several under one another go one to a row when they end
/// at one edge, as a column's lines don't. All of a block's or none: beside a column it has none,
/// nor where a line beside a note in the margin goes on below.
fn beside(page: &Page, idx: &[usize], budget: &mut usize) -> Vec<(usize, usize, usize)> {
    let &Page { lines, rects, items, .. } = page;
    if page.vertical || *budget == 0 {
        return Vec::new();
    }
    // Where a line starts and ends along the page, mirrored for right to left.
    let span = |i: usize| if page.rtl { (-rects[i].right(), -rects[i].x) } else { (rects[i].x, rects[i].right()) };
    let cy = |i: usize| rects[i].y + rects[i].height / 2.0;
    // A hollow bullet is often read as an "o", an arrow as ">".
    let bullet = |i: usize| is_bullet_text(&lines[i].text);
    let value = |i: usize| {
        let year = |w: &str| w.len() == 4 && (w.starts_with("19") || w.starts_with("20")) && w.bytes().all(|b| b.is_ascii_digit());
        !lines[i].text.contains(char::is_alphabetic) || lines[i].text.split(|c: char| !c.is_alphanumeric()).any(year)
    };
    let mut all: Vec<(f32, usize, usize)> = idx.iter().flat_map(|&b| items[b].lines.iter().map(move |&i| (cy(i), b, i))).collect();
    all.sort_by(|a, b| a.0.total_cmp(&b.0));
    *budget = (*budget).saturating_sub(all.len());
    if *budget == 0 {
        return Vec::new();
    }
    let mut found: Vec<(usize, usize, usize)> = Vec::new();
    'blocks: for &b in idx.iter().filter(|&&b| items[b].lines.len() > 1) {
        let ls = &items[b].lines;
        let edge = ls.iter().map(|&i| span(i).1).fold(f32::MIN, f32::max);
        // The line ends on purpose: the next is a bullet, or its first word would have fitted.
        let ends = |i: usize, next: usize| {
            let text = lines[next].text.trim_start();
            let word = text.split_whitespace().next().unwrap_or("").chars().count() + 1;
            let room = rects[next].width * word as f32 / text.chars().count().max(1) as f32;
            bullet(next) || !text.starts_with(char::is_lowercase) && span(i).1 + room + rects[i].height < edge
        };
        // Where in the block, the line at its right, and that one's block.
        let mut pairs: Vec<(usize, usize, usize)> = Vec::new();
        let mut fits = true;
        for (k, &i) in ls.iter().enumerate() {
            let ci = cy(i);
            let h = rects[i].height;
            let lo = all.partition_point(|x| x.0 < ci - 0.4 * h);
            let mut candidate: Option<(usize, usize)> = None;
            let mut multiple = false;
            for &(yj, o, j) in &all[lo..] {
                if yj >= ci + 0.4 * h {
                    break;
                }
                if *budget == 0 {
                    break 'blocks;
                }
                *budget -= 1;
                if o != b && (yj - ci).abs() < 0.4 * h.min(rects[j].height) && span(j).0 >= span(i).1 {
                    if candidate.is_none() {
                        candidate = Some((o, j));
                    } else {
                        multiple = true;
                        break;
                    }
                }
            }
            let Some((o, j)) = candidate else { continue };
            // The dates under a place are the job's, not its first point's.
            let point = bullet(i) && pairs.last().is_some_and(|p| p.2 == o);
            if multiple || point || pairs.iter().any(|p| p.1 == j) || found.iter().any(|f| f.1 == j) {
                fits = false;
                break;
            }
            let sh = h.min(rects[j].height);
            let stack = &items[o].lines;
            if stack.len() >= 2 {
                if stack.windows(2).any(|w| ends_hyphen(&lines[w[0]].text) || lines[w[1]].text.trim_start().starts_with(char::is_lowercase)) {
                    fits = false;
                    break;
                }
                let edges_aligned = stack.iter().all(|&m| (span(m).0 - span(stack[0]).0).abs() < 0.25 * sh);
                let short_values = stack.iter().any(|&m| value(m)) && stack.iter().all(|&m| lines[m].text.split_whitespace().count() <= 4);
                if edges_aligned && !short_values {
                    fits = false;
                    break;
                }
            }
            if !stack.iter().all(|&m| (span(m).1 - span(stack[0]).1).abs() < 0.25 * sh) {
                fits = false;
                break;
            }
            if !ls.get(k + 1).is_none_or(|&next| ends(i, next)) {
                fits = false;
                break;
            }
            pairs.push((k, j, o));
        }
        if !fits {
            continue;
        }
        let whole = pairs.chunk_by(|x, y| x.2 == y.2).all(|p| {
            p.len() == items[p[0].2].lines.len()
                && p.iter().enumerate().all(|(idx, x)| x.1 == items[p[0].2].lines[idx])
        });
        // Dates or amounts down a list, or text under each: a letter's date stays out of the
        // address beside it.
        let listed = pairs.len() > 1 && pairs.iter().all(|p| value(p.1));
        let filled = pairs.iter().enumerate().all(|(n, &(k, j, _))| {
            let next = pairs.get(n + 1).map(|p| p.0);
            next == Some(k + 1) || ls[k + 1..next.unwrap_or(ls.len())].iter().any(|&i| bullet(i) || span(i).1 > span(j).0)
        });
        if whole && (listed || filled) {
            found.extend(pairs.iter().map(|p| (ls[p.0], p.1, p.2)));
        }
    }
    found
}

enum OutEntry {
    Block(usize),
    Row(Vec<usize>),
}

fn item_prose_like(page: &Page, b: usize) -> bool {
    if is_prose_group(page, &[b]) {
        return true;
    }
    let s = group_stats(page, &[b]);
    if s.lines == 0 || s.numeric_frac >= 0.5 {
        return false;
    }
    if s.lines >= 2 && s.med_chars >= 20.0 {
        return true;
    }
    s.med_chars >= 32.0
}

fn peel_spanner(
    page: &Page,
    idx: &[usize],
    asides: &mut [Vec<usize>],
    out: &mut Vec<OutEntry>,
    budget: &mut usize,
) -> bool {
    let &Page { items, med_h, .. } = page;
    if idx.len() < 3 || *budget < idx.len() {
        return false;
    }
    *budget -= idx.len();
    let region = idx.iter().skip(1).fold(items[idx[0]].rect, |r, &b| r.union(&items[b].rect));
    let rw = region.width;
    if !rw.is_finite() || rw <= 0.0 {
        return false;
    }
    let mut by_x: Vec<(usize, f32, f32)> = idx.iter().map(|&b| {
        let r = items[b].rect;
        (b, r.x, r.right())
    }).collect();
    by_x.sort_by(|a, b| a.1.total_cmp(&b.1));
    let mut chosen: Option<(usize, bool)> = None;
    let mut best_width = 0.0f32;
    let total = idx.len() - 1;
    for &cand in idx {
        let rc = items[cand].rect;
        if !rc.width.is_finite() || rc.width <= 0.6 * rw {
            continue;
        }
        if *budget < idx.len() {
            break;
        }
        *budget -= idx.len();
        let sep = 0.1 * med_h;
        let mut spans_two = false;
        let mut end = f32::NEG_INFINITY;
        let mut first = true;
        for &(o, a, b) in &by_x {
            if o == cand {
                continue;
            }
            if first {
                end = b;
                first = false;
                continue;
            }
            if a - end > sep && rc.x < end + sep && rc.right() > a - sep {
                spans_two = true;
                break;
            }
            end = end.max(b);
        }
        if !spans_two {
            continue;
        }
        let cyc = rc.y + rc.height / 2.0;
        let mut above = 0usize;
        let mut below = 0usize;
        let mut contained = false;
        for &o in idx {
            if o == cand {
                continue;
            }
            let ro = items[o].rect;
            if rc.y >= ro.y - 0.01 && rc.bottom() <= ro.bottom() + 0.01 {
                contained = true;
                break;
            }
            let cyo = ro.y + ro.height / 2.0;
            if cyo > cyc + 0.01 {
                below += 1;
            } else if cyo < cyc - 0.01 {
                above += 1;
            }
        }
        if contained {
            continue;
        }
        let is_top = total > 0 && below * 4 >= total * 3;
        let is_bottom = total > 0 && above * 4 >= total * 3;
        if !(is_top || is_bottom) {
            continue;
        }
        if rc.width > best_width {
            best_width = rc.width;
            chosen = Some((cand, is_top));
        }
    }
    let Some((cand, is_top)) = chosen else { return false; };
    let mut rest: Vec<usize> = idx.iter().copied().filter(|&b| b != cand).collect();
    if is_top {
        let mut one = [cand];
        xy_cut(page, &mut one, asides, out, budget);
        xy_cut(page, &mut rest, asides, out, budget);
    } else {
        xy_cut(page, &mut rest, asides, out, budget);
        let mut one = [cand];
        xy_cut(page, &mut one, asides, out, budget);
    }
    true
}

fn order_topologically(
    page: &Page,
    idx: &[usize],
    out: &mut Vec<OutEntry>,
    budget: &mut usize,
) {
    let &Page { items, rtl, med_h, vertical, .. } = page;
    let n = idx.len();
    if n == 0 {
        return;
    }
    if n == 1 {
        out.push(OutEntry::Block(idx[0]));
        return;
    }
    let cy = |b: usize| {
        let r = items[b].rect;
        r.y + r.height / 2.0
    };
    let cx = |b: usize| {
        let r = items[b].rect;
        r.x + r.width / 2.0
    };
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut indeg = vec![0usize; n];
    let mut build_budget = *budget;
    let mut ok = true;
    'pairs: for a in 0..n {
        let ra = items[idx[a]].rect;
        let cya = cy(idx[a]);
        for b in (a + 1)..n {
            if build_budget == 0 {
                ok = false;
                break 'pairs;
            }
            build_budget -= 1;
            let rb = items[idx[b]].rect;
            let cyb = cy(idx[b]);
            let min_w = ra.width.min(rb.width);
            let x_overlap = (ra.right().min(rb.right()) - ra.x.max(rb.x)).max(0.0);
            let xsig = if min_w > 0.0 { x_overlap > 0.1 * min_w } else { x_overlap > 0.0 };
            let mut dir: i8 = 0;
            if xsig {
                if cya < cyb {
                    dir = 1;
                } else if cyb < cya {
                    dir = -1;
                } else if ra.bottom() <= rb.y + 0.3 * med_h {
                    dir = 1;
                } else if rb.bottom() <= ra.y + 0.3 * med_h {
                    dir = -1;
                }
            } else {
                let min_h = ra.height.min(rb.height);
                let y_overlap = (ra.bottom().min(rb.bottom()) - ra.y.max(rb.y)).max(0.0);
                let ysig = if min_h > 0.0 { y_overlap > 0.25 * min_h } else { y_overlap > 0.0 };
                if ysig {
                    let left_a = if ra.x < rb.x {
                        true
                    } else if rb.x < ra.x {
                        false
                    } else {
                        cx(idx[a]) <= cx(idx[b])
                    };
                    let a_to_b = if rtl { !left_a } else { left_a };
                    dir = if a_to_b { 1 } else { -1 };
                }
            }
            if dir == 1 {
                adj[a].push(b);
                indeg[b] += 1;
            } else if dir == -1 {
                adj[b].push(a);
                indeg[a] += 1;
            }
        }
    }
    *budget = build_budget;
    let fallback_sort = |v: &mut Vec<usize>, items: &[Item], rtl: bool, med_h: f32| {
        v.sort_by(|&a, &b| {
            let (ra, rb) = (items[a].rect, items[b].rect);
            let ka = (ra.y / med_h).round();
            let kb = (rb.y / med_h).round();
            let kax = if rtl { -ra.x } else { ra.x };
            let kbx = if rtl { -rb.x } else { rb.x };
            ka.total_cmp(&kb).then(kax.total_cmp(&kbx)).then(a.cmp(&b))
        });
    };
    if !ok {
        let mut v: Vec<usize> = idx.to_vec();
        fallback_sort(&mut v, items, rtl, med_h);
        for b in v {
            out.push(OutEntry::Block(b));
        }
        return;
    }
    let prose_like = idx.iter().filter(|&&b| item_prose_like(page, b)).count();
    let prefer_x = !vertical && prose_like >= 2;
    let better = |k: usize, p: usize| -> bool {
        let (a, b) = (idx[k], idx[p]);
        let (ra, rb) = (items[a].rect, items[b].rect);
        let xa = if rtl { -ra.x } else { ra.x };
        let xb = if rtl { -rb.x } else { rb.x };
        if prefer_x {
            xa.total_cmp(&xb).then(ra.y.total_cmp(&rb.y)).then(a.cmp(&b)).is_lt()
        } else {
            let ya = (ra.y / med_h).round();
            let yb = (rb.y / med_h).round();
            ya.total_cmp(&yb).then(xa.total_cmp(&xb)).then(a.cmp(&b)).is_lt()
        }
    };
    let mut done = vec![false; n];
    let mut order: Vec<usize> = Vec::with_capacity(n);
    let mut work_budget = *budget;
    'main: for _ in 0..n {
        let mut pick: Option<usize> = None;
        for k in 0..n {
            if done[k] || indeg[k] != 0 {
                continue;
            }
            if work_budget == 0 {
                break 'main;
            }
            work_budget -= 1;
            pick = Some(match pick {
                None => k,
                Some(p) => if better(k, p) { k } else { p },
            });
        }
        if pick.is_none() {
            if work_budget == 0 {
                break 'main;
            }
            for (k, is_done) in done.iter().enumerate() {
                if *is_done {
                    continue;
                }
                if work_budget == 0 {
                    break 'main;
                }
                work_budget -= 1;
                pick = Some(match pick {
                    None => k,
                    Some(p) => if better(k, p) { k } else { p },
                });
            }
        }
        let Some(k) = pick else { break };
        done[k] = true;
        order.push(idx[k]);
        for &m in &adj[k] {
            if indeg[m] > 0 {
                indeg[m] -= 1;
            }
        }
    }
    *budget = work_budget;
    for b in order {
        out.push(OutEntry::Block(b));
    }
    let mut rest: Vec<usize> = idx.iter().enumerate().filter(|(k, _)| !done[*k]).map(|(_, &b)| b).collect();
    if !rest.is_empty() {
        fallback_sort(&mut rest, items, rtl, med_h);
        for b in rest {
            out.push(OutEntry::Block(b));
        }
    }
}

/// The blocks of `idx` in reading order. A block read a line at a time with those at its right
/// (`beside`) has them in `asides`, and they are not in `out`.
fn xy_cut(page: &Page, idx: &mut [usize], asides: &mut [Vec<usize>], out: &mut Vec<OutEntry>, budget: &mut usize) {
    let &Page { items, rtl, med_h, vertical, .. } = page;
    if idx.is_empty() {
        return;
    }
    if idx.len() == 1 {
        out.push(OutEntry::Block(idx[0]));
        return;
    }
    let cols = split(items, idx, true, 0.5 * med_h);
    let rows = split(items, idx, false, 0.0);
    // Right-hand lines alone make no column. With no gap down or across the page, all are taken in.
    let found = beside(page, idx, budget);
    if !found.is_empty() {
        let mut aside_blocks: Vec<usize> = found.iter().map(|&(_, _, o)| o).collect();
        aside_blocks.sort_unstable();
        aside_blocks.dedup();
        let aside = |b: usize| aside_blocks.binary_search(&b).is_ok();
        let mut take: Vec<usize> = cols.iter().filter(|g| g.iter().all(|&b| aside(b))).flatten().copied().collect();
        if cols.len() == 1 && rows.len() == 1 {
            take = idx.iter().copied().filter(|&b| aside(b)).collect();
        }
        take.sort_unstable();
        take.dedup();
        if !take.is_empty() {
            for &(i, j, _) in found.iter().filter(|f| take.binary_search(&f.2).is_ok()) {
                asides[i].push(j);
            }
            let mut rest: Vec<usize> = idx.iter().copied().filter(|b| take.binary_search(b).is_err()).collect();
            xy_cut(page, &mut rest, asides, out, budget);
            return;
        }
    }
    if vertical {
        if rows.len() > 1 {
            for mut g in rows {
                xy_cut(page, &mut g, asides, out, budget);
            }
            return;
        }
        let tight_cols = split(items, idx, true, 0.0);
        if tight_cols.len() > 1 {
            for mut g in tight_cols {
                xy_cut(page, &mut g, asides, out, budget);
            }
            return;
        }
        order_topologically(page, idx, out, budget);
        return;
    }
    let prose_count = |gs: &[Vec<usize>]| gs.iter().filter(|g| is_prose_group(page, g)).count();
    let split_cols = |mut groups: Vec<Vec<usize>>, asides: &mut [Vec<usize>], out: &mut Vec<OutEntry>, budget: &mut usize| {
        if rtl {
            groups.reverse();
        }
        for mut g in groups {
            xy_cut(page, &mut g, asides, out, budget);
        }
    };
    let split_rows = |groups: Vec<Vec<usize>>, asides: &mut [Vec<usize>], out: &mut Vec<OutEntry>, budget: &mut usize| {
        for mut g in groups {
            xy_cut(page, &mut g, asides, out, budget);
        }
    };
    if cols.len() > 1 && prose_count(&cols) >= 2 {
        split_cols(cols, asides, out, budget);
        return;
    }
    if rows.len() > 1 {
        split_rows(rows, asides, out, budget);
        return;
    }
    if cols.len() > 1 {
        if is_tabular_band(page, &cols, budget) {
            emit_tabular_rows(page, idx, asides, out, budget);
        } else {
            split_cols(cols, asides, out, budget);
        }
        return;
    }
    let tight_cols = split(items, idx, true, 0.0);
    if tight_cols.len() > 1 {
        if prose_count(&tight_cols) >= 2 {
            split_cols(tight_cols, asides, out, budget);
        } else if is_tabular_band(page, &tight_cols, budget) {
            emit_tabular_rows(page, idx, asides, out, budget);
        } else {
            split_cols(tight_cols, asides, out, budget);
        }
        return;
    }
    let tol_rows = split(items, idx, false, -0.25 * med_h);
    if tol_rows.len() > 1 {
        split_rows(tol_rows, asides, out, budget);
        return;
    }
    let tol_cols = split(items, idx, true, -0.25 * med_h);
    if tol_cols.len() > 1 && prose_count(&tol_cols) >= 2 {
        split_cols(tol_cols, asides, out, budget);
        return;
    }
    if peel_spanner(page, idx, asides, out, budget) {
        return;
    }
    if is_tabular_overlap(page, idx, budget) {
        emit_tabular_rows(page, idx, asides, out, budget);
        return;
    }
    order_topologically(page, idx, out, budget);
}
#[cfg(test)]
mod tests {
    use super::*;

    fn mk_line(text: &str, x: f32, y: f32, w: f32, h: f32, dir: Direction) -> Line {
        let quad = if dir == Direction::Ttb {
            Quad([
                Point::new(x, y),
                Point::new(x, y + w),
                Point::new(x + h, y + w),
                Point::new(x + h, y),
            ])
        } else {
            Quad::from_rect(Rect::new(x, y, w, h))
        };
        Line { text: text.into(), quad, confidence: 1.0, direction: dir, hyphenated: false, words: Vec::new() }
    }

    fn tw(text: &str, x: f32, y: f32, w: f32) -> Line {
        mk_line(text, x, y, w, 20.0, Direction::Ltr)
    }

    fn flat_texts(blocks: &[Block]) -> Vec<String> {
        blocks.iter().flat_map(|b| b.lines.iter().map(|l| l.text.clone())).collect()
    }

    fn assert_order(blocks: &[Block], expected: &[&str]) {
        let got = flat_texts(blocks);
        let want: Vec<String> = expected.iter().map(|s| (*s).to_string()).collect();
        assert_eq!(got, want);
    }

    fn assert_each_once<S: AsRef<str>>(blocks: &[Block], input: &[S]) {
        let got = flat_texts(blocks);
        assert_eq!(got.len(), input.len(), "line count changed: {got:?}");
        for text in input {
            let text = text.as_ref();
            assert_eq!(got.iter().filter(|t| t.as_str() == text).count(), 1, "marker {text} in {got:?}");
        }
    }

    #[test]
    fn merge_fragments_ignores_distant_short_line_when_breaking() {
        let blocks = build_blocks(vec![
            mk_line("hello", 0.0, 0.0, 100.0, 20.0, Direction::Ltr),
            mk_line(".", 105.0, 500.0, 4.0, 3.0, Direction::Ltr),
            mk_line("world", 110.0, 0.0, 100.0, 20.0, Direction::Ltr),
        ]);
        assert_order(&blocks, &["hello world", "."]);
    }

    #[test]
    fn degenerate_empty_and_overlapping_boxes_are_safe() {
        assert!(build_blocks(Vec::new()).is_empty());
        let one = build_blocks(vec![mk_line("word", 10.0, 10.0, 40.0, 20.0, Direction::Ltr)]);
        assert_order(&one, &["word"]);
        let input = vec![
            mk_line("zero", 0.0, 0.0, 0.0, 0.0, Direction::Ltr),
            mk_line("flat", 50.0, 50.0, 80.0, 0.0, Direction::Ltr),
            mk_line("nan", f32::NAN, 10.0, 40.0, 20.0, Direction::Ltr),
            mk_line("a", 100.0, 100.0, 80.0, 20.0, Direction::Ltr),
            mk_line("b", 100.0, 100.0, 80.0, 20.0, Direction::Ltr),
            mk_line("c", 140.0, 105.0, 80.0, 20.0, Direction::Ltr),
        ];
        let names: Vec<String> = input.iter().map(|l| l.text.clone()).collect();
        let blocks = build_blocks(input);
        assert_each_once(&blocks, &names);
    }

    #[test]
    fn merge_fragments_joins_swapped_indices_in_visual_order() {
        let lines = vec![
            mk_line("world", 100.0, 100.0, 50.0, 20.0, Direction::Ltr),
            mk_line("hello", 50.0, 100.0, 40.0, 20.0, Direction::Ltr),
        ];
        let out = merge_fragments(lines, 1.0, 0.0);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].text, "hello world");
    }

    #[test]
    fn merge_fragments_keeps_narrow_sustained_gutter() {
        let h = 20.0;
        let gap = 0.8 * h;
        let w = 120.0;
        let x1 = 50.0;
        let x2 = x1 + w + gap;
        let x3 = x2 + w + gap;
        let mut lines = Vec::new();
        let mut expect = Vec::new();
        for (row, y) in [100.0f32, 125.0, 150.0, 175.0].iter().enumerate() {
            let texts = [format!("left{row}"), format!("mid{row}"), format!("right{row}")];
            expect.extend(texts.iter().cloned());
            lines.push(mk_line(&texts[0], x1, *y, w, h, Direction::Ltr));
            lines.push(mk_line(&texts[1], x2, *y, w, h, Direction::Ltr));
            lines.push(mk_line(&texts[2], x3, *y, w, h, Direction::Ltr));
        }
        let out = merge_fragments(lines, 1.0, 0.0);
        assert_eq!(out.len(), 12);
        let mut got: Vec<String> = out.iter().map(|l| l.text.clone()).collect();
        got.sort();
        expect.sort();
        assert_eq!(got, expect);
    }

    #[test]
    fn one_column_prose_reads_top_to_bottom() {
        let input = [
            "The first line of a single column page",
            "and the next line continues the same paragraph",
            "with a final line that ends the passage here.",
        ];
        let lines = input
            .iter()
            .enumerate()
            .map(|(i, text)| tw(text, 50.0, 50.0 + i as f32 * 25.0, 420.0))
            .collect();
        assert_order(&build_blocks(lines), &input);
    }

    #[test]
    fn two_column_prose_with_aligned_rows_stays_column_by_column() {
        let left = [
            "Left column line one opens the topic",
            "and continues with more detail below",
            "while the argument develops steadily",
            "until the left column reaches its end.",
        ];
        let right = [
            "Right column starts another section",
            "and follows its own separate thread",
            "with examples that build on each point",
            "until the right column closes too.",
        ];
        let mut lines = Vec::new();
        for (r, y) in [100.0f32, 125.0, 150.0, 175.0].iter().enumerate() {
            lines.push(tw(left[r], 50.0, *y, 330.0));
            lines.push(tw(right[r], 500.0, *y, 330.0));
        }
        let mut expect: Vec<&str> = left.to_vec();
        expect.extend(right);
        assert_order(&build_blocks(lines), &expect);
    }

    #[test]
    fn three_column_prose_with_header_footer_and_narrow_gutter() {
        for gap in [0.4 * 20.0, 0.8 * 20.0] {
            let col_w = 220.0;
            let x1 = 50.0;
            let x2 = x1 + col_w + gap;
            let x3 = x2 + col_w + gap;
            let cols = [
                [
                    "First column begins its running text here",
                    "and carries the paragraph down the page",
                    "with a third line that adds more detail",
                    "until the first column finishes its point.",
                ],
                [
                    "Second column opens on the middle side",
                    "and moves through its own separate prose",
                    "with each line staying inside this column",
                    "until the middle column reaches its end.",
                ],
                [
                    "Third column starts a little above them",
                    "and keeps its narrow column intact throughout",
                    "with lines that never bleed into neighbours",
                    "until the third column closes every thought.",
                ],
            ];
            let header = "Document header spanning across all columns";
            let footer = "Document footer note at the bottom";
            let total_w = 3.0 * col_w + 2.0 * gap;
            let mut lines = vec![tw(header, 50.0, 40.0, total_w)];
            let starts = [90.0f32, 90.0, 76.0];
            let xs = [x1, x2, x3];
            for (c, col) in cols.iter().enumerate() {
                for (r, text) in col.iter().enumerate() {
                    lines.push(tw(text, xs[c], starts[c] + r as f32 * 25.0, col_w));
                }
            }
            lines.push(tw(footer, 50.0, 210.0, total_w));
            let mut expect = vec![header];
            for col in &cols {
                expect.extend(col.iter().copied());
            }
            expect.push(footer);
            assert_order(&build_blocks(lines), &expect);
        }
    }

    #[test]
    fn overlapping_column_bounds_fall_back_to_ordered_topology() {
        let header = "Header spanning across columns";
        let footer = "Footer note at the bottom of the page";
        let cols: [[&str; 3]; 3] = [
            [
                "Left column prose starts here",
                "and continues clearly down this side",
                "until the column reaches its end.",
            ],
            [
                "Middle column lines open higher",
                "and keep their own separate flow",
                "until the middle column closes.",
            ],
            [
                "Right column begins above them all",
                "and runs down its narrow space",
                "until the right column finishes.",
            ],
        ];
        let mut input = vec![header];
        for col in &cols {
            input.extend(col.iter().copied());
        }
        input.push(footer);
        let mut lines = vec![tw(header, 50.0, 50.0, 335.0)];
        let xs = [50.0f32, 270.0, 490.0];
        let starts = [100.0f32, 94.0, 60.0];
        for (c, col) in cols.iter().enumerate() {
            for (r, text) in col.iter().enumerate() {
                lines.push(tw(text, xs[c], starts[c] + r as f32 * 25.0, 230.0));
            }
        }
        lines.push(tw(footer, 300.0, 185.0, 335.0));
        assert_order(&build_blocks(lines), &input);
    }

    #[test]
    fn sparse_three_column_receipt_reads_by_rows() {
        let items = [
            ("Stapler refill ZQAA", 100.0, "102", 101.0, "USD 12.51", 99.0, 518.0, 152.0),
            ("Desk notebook ZQBB", 125.0, "101", 124.0, "6.02 SR", 126.0, 522.0, 148.0),
            ("Blue pens pack ZQCC", 150.0, "103", 149.0, "15.73 USD", 151.0, 519.0, 151.0),
            ("Shipping fee ZQDD", 200.0, "104", 200.0, "8.04 SR", 199.0, 521.0, 147.0),
        ];
        let mut lines = Vec::new();
        for (item, iy, qty, qy, price, py, px, pw) in items {
            lines.push(tw(item, 50.0, iy, 300.0));
            lines.push(tw(qty, 400.0, qy, 80.0));
            lines.push(tw(price, px, py, pw));
        }
        lines.push(tw("with spare parts ZQEE", 68.0, 175.0, 282.0));
        let blocks = build_blocks(lines);
        let expect = [
            "Stapler refill ZQAA",
            "102",
            "USD 12.51",
            "Desk notebook ZQBB",
            "101",
            "6.02 SR",
            "Blue pens pack ZQCC",
            "103",
            "15.73 USD",
            "with spare parts ZQEE",
            "Shipping fee ZQDD",
            "104",
            "8.04 SR",
        ];
        assert_order(&blocks, &expect);
        assert_each_once(&blocks, &expect);
    }

    #[test]
    fn embedded_wide_line_receipt_unbundles_into_rows() {
        let rows = [
            ("Pencil set ZRAA", 100.0, "USD 5.01"),
            ("Notebook ZRBB", 124.0, "2.02 SR"),
            ("Eraser ZRCC", 148.0, "12.41"),
            ("Ruler ZRDD", 186.0, "9.03 USD"),
        ];
        let mut lines = Vec::new();
        for (item, y, price) in rows {
            lines.push(tw(item, 50.0, y, 250.0));
            lines.push(tw(price, 500.0, y + 1.0, 150.0));
        }
        lines.push(tw("Total amount ZRWW", 50.0, 165.0, 600.0));
        let expect = [
            "Pencil set ZRAA",
            "USD 5.01",
            "Notebook ZRBB",
            "2.02 SR",
            "Eraser ZRCC",
            "12.41",
            "Total amount ZRWW",
            "Ruler ZRDD",
            "9.03 USD",
        ];
        assert_order(&build_blocks(lines), &expect);
    }

    #[test]
    fn key_value_form_rows_read_label_then_value() {
        let labels = ["Customer name:", "Invoice date:", "Reference code:", "Amount due:"];
        let values = ["Alice Example", "1 May 2024", "Tor-41", "EUR 42.00"];
        let mut lines = Vec::new();
        for i in 0..4 {
            let y = 100.0 + i as f32 * 25.0;
            lines.push(tw(labels[i], 50.0, y, 200.0));
            lines.push(tw(values[i], 400.0, y, 250.0));
        }
        let mut expect = Vec::new();
        for i in 0..4 {
            expect.push(labels[i]);
            expect.push(values[i]);
        }
        assert_order(&build_blocks(lines), &expect);
    }

    #[test]
    fn rtl_columns_read_right_to_left_and_rows_stay_vertical_order() {
        let right = [
            "العمود الأيمن يبدأ النص هنا بوضوح",
            "ويستمر في السطر الثاني من الفقرة",
            "حتى ينتهي العمود الأيمن بهدوء",
        ];
        let middle = [
            "العمود الأوسط يقع في الوسط",
            "ويستمر بسلاسة في السطور",
            "حتى يصل إلى نهايته هنا",
        ];
        let left = [
            "العمود الأيسر يتبع بعد ذلك",
            "ويحمل فقرة مستقلة بالكامل",
            "حتى ينتهي العمود الأيسر أيضا",
        ];
        let mut lines = Vec::new();
        for (r, y) in [100.0f32, 125.0, 150.0].iter().enumerate() {
            lines.push(mk_line(right[r], 550.0, *y, 250.0, 20.0, Direction::Rtl));
            lines.push(mk_line(left[r], 50.0, *y, 250.0, 20.0, Direction::Rtl));
        }
        let mut expect: Vec<&str> = right.to_vec();
        expect.extend(left);
        assert_order(&build_blocks(lines), &expect);

        let mut lines = Vec::new();
        for (r, y) in [100.0f32, 125.0, 150.0].iter().enumerate() {
            lines.push(mk_line(right[r], 580.0, *y, 200.0, 20.0, Direction::Rtl));
            lines.push(mk_line(middle[r], 320.0, *y, 200.0, 20.0, Direction::Rtl));
            lines.push(mk_line(left[r], 60.0, *y, 200.0, 20.0, Direction::Rtl));
        }
        let mut expect3: Vec<&str> = right.to_vec();
        expect3.extend(middle);
        expect3.extend(left);
        assert_order(&build_blocks(lines), &expect3);

        let lines = vec![
            mk_line("الصف الأول", 50.0, 100.0, 120.0, 20.0, Direction::Rtl),
            mk_line("الصف الثاني", 500.0, 150.0, 120.0, 20.0, Direction::Rtl),
        ];
        assert_order(&build_blocks(lines), &["الصف الأول", "الصف الثاني"]);
    }

    #[test]
    fn vertical_cjk_reads_rightmost_column_first_top_to_bottom() {
        let lines = vec![
            mk_line("右上", 320.0, 100.0, 80.0, 20.0, Direction::Ttb),
            mk_line("右下", 320.0, 200.0, 80.0, 20.0, Direction::Ttb),
            mk_line("左上", 200.0, 100.0, 80.0, 20.0, Direction::Ttb),
            mk_line("左下", 200.0, 200.0, 80.0, 20.0, Direction::Ttb),
        ];
        assert_order(&build_blocks(lines), &["右上", "右下", "左上", "左下"]);
    }
}
