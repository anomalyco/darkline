//! What a page is: its skew, its dark feeder backing, which way up its text is, whether it's
//! blank, and whether it needs colour, grey or only black and white.

use crate::ColourMode;

/// Ink (darker than 55% of the paper) on a grid `f` pixels apart, each cell the darkest of its
/// pixels (so thin strokes survive), within the inner 94% of the page.
struct Ink {
    w: usize,
    h: usize,
    on: Vec<bool>,
}

fn ink(grey: &[u8], w: u32, h: u32, paper: u8, f: usize) -> Ink {
    let (w, h) = (w as usize, h as usize);
    let (iw, ih) = (w / f, h / f);
    let thr = (paper as u32 * 55 / 100) as u8;
    let mut on = vec![false; iw * ih];
    let (mx, my) = (iw * 3 / 100, ih * 3 / 100);
    for cy in my..ih.saturating_sub(my) {
        for cx in mx..iw.saturating_sub(mx) {
            let mut dark = false;
            'cell: for y in cy * f..cy * f + f {
                for &v in &grey[y * w + cx * f..y * w + cx * f + f] {
                    if v < thr {
                        dark = true;
                        break 'cell;
                    }
                }
            }
            on[cy * iw + cx] = dark;
        }
    }
    Ink { w: iw, h: ih, on }
}

/// The skew of the page's text lines in degrees (positive: they slope down to the right), within
/// ±5°, or 0 when the page has too little text to say.
///
/// Postl's projection profile at about 75 dpi: the ink is sheared through candidate angles and
/// the angle whose row counts change most sharply (the sum of squared differences) wins, at 0.25°
/// steps, then 0.05°, then 0.01°. 2-5 ms a page.
pub(crate) fn skew(grey: &[u8], w: u32, h: u32, dpi: f32, paper: u8) -> f32 {
    let f = ((dpi / 75.0).round() as usize).max(1);
    let ink = ink(grey, w, h, paper, f);
    let pts: Vec<(f32, f32)> = (0..ink.h).flat_map(|y| (0..ink.w).map(move |x| (x, y))).filter(|&(x, y)| ink.on[y * ink.w + x]).map(|(x, y)| (x as f32, y as f32)).collect();
    if pts.len() < 400 {
        return 0.0;
    }
    let cx = ink.w as f32 / 2.0;
    let margin = (ink.w as f32 * 0.1) as usize + 2;
    let mut bins = vec![0i32; ink.h + 2 * margin];
    let score_into = |deg: f32, bins: &mut Vec<i32>| -> f64 {
        let t = deg.to_radians().tan();
        bins.iter_mut().for_each(|b| *b = 0);
        for &(x, y) in &pts {
            let yy = (y - (x - cx) * t).round() as isize + margin as isize;
            if yy >= 0 && (yy as usize) < bins.len() {
                bins[yy as usize] += 1;
            }
        }
        bins.windows(2).map(|p| ((p[1] - p[0]) as f64).powi(2)).sum()
    };
    let mut score = |deg: f32| score_into(deg, &mut bins);
    let mut best = (0.0f32, score(0.0));
    let flat = best.1;
    let mut coarse = Vec::new();
    for (step, span) in [(0.25f32, 5.0f32), (0.05, 0.25), (0.01, 0.05)] {
        let c = best.0;
        let n = (span / step).round() as i32;
        for i in -n..=n {
            let a = c + i as f32 * step;
            if a.abs() > 5.0 {
                continue;
            }
            let s = score(a);
            if step == 0.25 {
                coarse.push(s);
            }
            if s > best.1 {
                best = (a, s);
            }
        }
    }
    // Text lines give a sharp peak: well above the mean of the angles tried, clearly above level
    // when it isn't level, and five or more lines at it. A stamp, a pattern or a picture doesn't.
    let mean = coarse.iter().sum::<f64>() / coarse.len().max(1) as f64;
    drop(score);
    score_into(best.0, &mut bins);
    let lines = runs(&bins.iter().map(|&b| b.max(0) as u32).collect::<Vec<_>>());
    if best.0.abs() >= 4.99 || best.1 < mean * 1.3 || (best.0.abs() >= 0.2 && best.1 < flat * 1.15) || lines < 5 { 0.0 } else { (best.0 * 100.0).round() / 100.0 }
}

/// Lines in a profile: runs above a tenth of its peak, apart by gaps under a fiftieth.
fn runs(p: &[u32]) -> usize {
    let peak = p.iter().copied().max().unwrap_or(0);
    let (on, off) = (peak / 10, peak / 50);
    let (mut n, mut inside) = (0, false);
    for &v in p {
        if !inside && v > on.max(1) {
            inside = true;
            n += 1;
        } else if inside && v <= off {
            inside = false;
        }
    }
    n
}

/// The dark scanner backing showing around a fed sheet: the rows and columns from each edge that
/// are mostly far darker than the paper, at most 15% of the page each side. `None` when there's
/// none to trim.
pub(crate) fn backing(grey: &[u8], w: u32, h: u32, paper: u8) -> Option<[u32; 4]> {
    let (wu, hu) = (w as usize, h as usize);
    let dark = (paper as u32 * 55 / 100) as u8;
    let row_dark = |y: usize| {
        let r = &grey[y * wu..][..wu];
        r.iter().step_by(3).filter(|&&v| v < dark).count() * 3 > wu * 6 / 10
    };
    let col_dark = |x: usize| (0..hu).step_by(3).filter(|&y| grey[y * wu + x] < dark).count() * 3 > hu * 6 / 10;
    let (mut top, mut bottom, mut left, mut right) = (0, hu, 0, wu);
    while top < hu * 15 / 100 && row_dark(top) {
        top += 1;
    }
    while bottom > hu * 85 / 100 && row_dark(bottom - 1) {
        bottom -= 1;
    }
    while left < wu * 15 / 100 && col_dark(left) {
        left += 1;
    }
    while right > wu * 85 / 100 && col_dark(right - 1) {
        right -= 1;
    }
    let trimmed = top + (hu - bottom) + left + (wu - right);
    (trimmed >= 2).then_some([left as u32, top as u32, right as u32, bottom as u32])
}

/// The page's `/Rotate` (0, 90, 180 or 270) that shows its text upright, from the text itself:
/// lines run across the page one way and not the other, and Latin, Greek and Cyrillic letters
/// rise above their x-height (b d f h k l t, capitals, digits) more than they fall below it (g j p
/// q y). 0 unless it's clear: at least 6 lines voting, three to one.
pub(crate) fn upright(grey: &[u8], w: u32, h: u32, dpi: f32, paper: u8) -> u16 {
    let f = ((dpi / 100.0).round() as usize).max(1);
    let ink = ink(grey, w, h, paper, f);
    let rows: Vec<u32> = (0..ink.h).map(|y| ink.on[y * ink.w..][..ink.w].iter().filter(|&&b| b).count() as u32).collect();
    let cols: Vec<u32> = (0..ink.w).map(|x| (0..ink.h).filter(|&y| ink.on[y * ink.w + x]).count() as u32).collect();
    // Lines across the page show as a profile that keeps dropping to nothing between them.
    let tv = |p: &[u32]| p.windows(2).map(|d| d[0].abs_diff(d[1]) as f64).sum::<f64>() / p.iter().map(|&v| v as f64).sum::<f64>().max(1.0);
    let (across, down) = (tv(&rows), tv(&cols));
    let sideways = down > 1.5 * across;
    if !sideways && across < 1.2 * down {
        return 0;
    }
    let (before, after) = rise(if sideways { &cols } else { &rows });
    let (clear_before, clear_after) = (before >= 6 && before >= 3 * after, after >= 6 && after >= 3 * before);
    match (sideways, clear_before, clear_after) {
        // Ascenders above (before, in reading order down the page): upright.
        (false, true, _) => 0,
        (false, _, true) => 180,
        // Lines down the page; the tops of the letters to the left: turned a quarter clockwise
        // the other way, so shown with a quarter turn clockwise.
        (true, true, _) => 90,
        (true, _, true) => 270,
        _ => 0,
    }
}

/// Over the text lines of a profile, votes: lines with clearly more ink before their core (their
/// x-height band) than after it, and the other way. A line of capitals or digits has no core to
/// speak of and doesn't vote.
fn rise(p: &[u32]) -> (usize, usize) {
    let peak = p.iter().copied().max().unwrap_or(0);
    if peak == 0 {
        return (0, 0);
    }
    let gap = (peak / 50).max(1);
    let (mut before, mut after) = (0, 0);
    let mut i = 0;
    while i < p.len() {
        if p[i] <= gap {
            i += 1;
            continue;
        }
        let start = i;
        while i < p.len() && p[i] > gap {
            i += 1;
        }
        let line = &p[start..i];
        if line.len() < 4 {
            continue;
        }
        let top = *line.iter().max().unwrap();
        let at = line.iter().position(|&v| v == top).unwrap();
        let (mut a, mut b) = (at, at);
        while a > 0 && line[a - 1] * 2 >= top {
            a -= 1;
        }
        while b + 1 < line.len() && line[b + 1] * 2 >= top {
            b += 1;
        }
        let core: f64 = line[a..=b].iter().map(|&v| v as f64).sum();
        let up: f64 = line[..a].iter().map(|&v| v as f64).sum();
        let down: f64 = line[b + 1..].iter().map(|&v| v as f64).sum();
        // Ascenders and descenders together are a real share of a line of lowercase text.
        if up + down < 0.08 * core {
            continue;
        }
        if up > 1.4 * down {
            before += 1;
        } else if down > 1.4 * up {
            after += 1;
        }
    }
    (before, after)
}

/// Whether a page is blank, conservatively: with reader-ocr's marks (contrast against the local
/// paper, sizes in mm) on the page normalised to its paper, anything within 10% of the paper
/// taken for paper, nothing at least 0.8 mm with 32 grey levels of contrast, nothing 10 mm or
/// larger with 24 (show-through's letters run together into long marks of 5-20 levels; a light
/// photo or drawing is 25 or more), and fewer than 8 marks of 0.8 mm with 20 (a faint word's letters), more than
/// 4 mm in from the edges.
/// Specks and feeder dust (a speck measures up to twice its size on the half-resolution grid the
/// marks are found on), a faint stain and light show-through from the other side leave a page
/// blank; a page number (a digit is 2-3 mm), a pencil mark or a light stamp keeps it, and a page
/// whose paper is dark (under 55% white: a cover, cloth) is never blank.
pub(crate) fn blank(norm: &Normal, w: u32, h: u32, dpi: f32, paper: u8) -> bool {
    // Blank paper is light (yellowed paper too): a dark cover, cloth or a photo never is.
    if paper < 140 {
        return false;
    }
    // Within 10% of the local paper is paper: show-through and the paper's texture go, so they
    // neither count nor join a speck into something bigger.
    let img = reader_ocr::GrayImage { width: w, height: h, data: norm.data.iter().map(|&v| if v >= 230 { 255 } else { v }).collect() };
    let mm = dpi / 25.4;
    let Some(marks) = img.marks(mm) else { return false };
    let (pw, ph) = (w as f32 / mm, h as f32 / mm);
    let inner = marks.marks.iter().filter(|m| !m.in_margin && m.x0 > 4.0 && m.y0 > 4.0 && m.x1 < pw - 4.0 && m.y1 < ph - 4.0);
    let mut faint = 0;
    for m in inner {
        if (m.size() >= 0.8 && m.contrast >= 32.0) || (m.size() >= 10.0 && m.contrast >= 24.0) {
            return false;
        }
        if m.size() >= 0.8 && m.contrast >= 20.0 {
            faint += 1;
        }
    }
    faint < 8
}

/// Colour, grey or black and white, for a page decoded as `ch` channels.
///
/// Colour when more than 0.5% of the page (in from its edges) differs in chroma from the
/// paper's own tint: by 20 across it or against it, or 48 along it (a logo, a photo; yellowed paper and its
/// foxing don't make a page colour), or when fewer such samples share a hue in a cell of the page
/// (coloured marks: a blue signature, a stamp, a red tick, whose colour says something; a lens's
/// colour fringes along black text don't share one). Else grey when more than 3%
/// of it is shaded (its local paper under 80% of the paper around it: a tinted box, a photo), or more
/// than 2% is mid-tone against its local paper (between the page's ink level and 85%) more than
/// 0.4 mm from any ink (strokes' blurred edges are mid-tone too, but next to ink): a photo, a
/// pencil drawing.
/// Else black and white: unevenly aged paper, its stains and gradients, is still paper.
/// Coloured marks (§class§): a cell's side in samples (about 1 cm), the colourful samples a cell
/// needs and how strongly they must share a hue (their mean chroma off the paper's), and the
/// samples all such cells need between them (about 8 mm² of ink: a signature, a stamp; not a speck).
const CELL: usize = 20;
const MARK_CELL: u32 = 8;
const MARK_HUE: f64 = 20.0;
const MARK_SAMPLES: u32 = 30;

pub(crate) fn class(rgb: Option<&[u8]>, grey: &[u8], norm: &Normal, w: u32, h: u32, dpi: f32, paper: u8) -> ColourMode {
    let (wu, hu) = (w as usize, h as usize);
    let (mx, my) = (wu * 3 / 100, hu * 3 / 100);
    if let Some(rgb) = rgb {
        let step = ((dpi / 50.0) as usize).max(1);
        let mut samples = Vec::new();
        // Each sample's cell, CELL samples (about 1 cm) a side, for coloured marks.
        let mut cells = Vec::new();
        let across = (wu - 2 * mx).div_ceil(step).div_ceil(CELL);
        for (iy, y) in (my..hu - my).step_by(step).enumerate() {
            for (ix, x) in (mx..wu - mx).step_by(step).enumerate() {
                let p = &rgb[(y * wu + x) * 3..][..3];
                let (r, g, b) = (p[0] as i32, p[1] as i32, p[2] as i32);
                let cb = (-43 * r - 85 * g + 128 * b) >> 8;
                let cr = (128 * r - 107 * g - 21 * b) >> 8;
                samples.push((grey[y * wu + x], cb, cr));
                cells.push(iy / CELL * across + ix / CELL);
            }
        }
        let paper_tint: Vec<(i32, i32)> = samples.iter().filter(|s| s.0 as u32 * 10 >= paper as u32 * 8).map(|s| (s.1, s.2)).collect();
        if !paper_tint.is_empty() {
            let median = |mut v: Vec<i32>| {
                let mid = v.len() / 2;
                *v.select_nth_unstable(mid).1
            };
            let cb0 = median(paper_tint.iter().map(|c| c.0).collect());
            let cr0 = median(paper_tint.iter().map(|c| c.1).collect());
            // Across the paper's own tint (yellowed paper, foxing and stains are that hue, only
            // stronger) a little difference is colour; along it, only a lot.
            let len = ((cb0 * cb0 + cr0 * cr0) as f64).sqrt();
            let is_colourful = |s: &(u8, i32, i32)| {
                let (dcb, dcr) = ((s.1 - cb0) as f64, (s.2 - cr0) as f64);
                if len < 6.0 {
                    return dcb.abs() + dcr.abs() >= 28.0;
                }
                let along = (dcb * cb0 as f64 + dcr * cr0 as f64) / len;
                let across = (dcb * cr0 as f64 - dcr * cb0 as f64).abs() / len;
                // Against the tint (bluer than yellowed paper: blue ink under warm light) is no
                // stain of the paper's: a little is colour, as across it.
                across >= 20.0 || along >= 48.0 || along <= -20.0
            };
            let colourful = samples.iter().filter(|s| is_colourful(s)).count();
            if colourful * 200 > samples.len() {
                return ColourMode::Colour;
            }
            // Coloured marks too few for that (a blue signature, a stamp, a red tick): cells of
            // colourful samples of one hue. A lens's colour fringes along black text are as many
            // but of opposite hues on a stroke's two sides, and cancel.
            let mut sums: std::collections::HashMap<usize, (u32, f64, f64)> = std::collections::HashMap::new();
            for (s, &c) in samples.iter().zip(&cells) {
                if is_colourful(s) {
                    let e = sums.entry(c).or_default();
                    *e = (e.0 + 1, e.1 + (s.1 - cb0) as f64, e.2 + (s.2 - cr0) as f64);
                }
            }
            let marked: u32 = sums.values().filter(|(n, cb, cr)| *n >= MARK_CELL && (cb * cb + cr * cr).sqrt() / *n as f64 >= MARK_HUE).map(|s| s.0).sum();
            if marked >= MARK_SAMPLES {
                return ColourMode::Colour;
            }
        }
    }
    if norm.shaded > 0.03 {
        return ColourMode::Grey;
    }
    let grey = &norm.data;
    // Ink is what the page's own ink is: darker than where its histogram splits (faded or brown
    // print sits well above half the paper's level).
    let mut hist = [0u32; 256];
    for &v in grey.iter().step_by(5) {
        hist[v as usize] += 1;
    }
    let (dark, light) = (super::encode::otsu(&hist).clamp(96, 200) as u32, 217u32);
    let r = ((dpi / 60.0).round() as usize).max(1);
    let (mut mid, mut total) = (0usize, 0usize);
    // A page smaller than the ink radius has no inside to look at (a scanner's 4 x 4 page).
    for y in (my.max(r)..(hu - my).min(hu.saturating_sub(r))).step_by(4) {
        for x in (mx.max(r)..(wu - mx).min(wu.saturating_sub(r))).step_by(2) {
            total += 1;
            let v = grey[y * wu + x] as u32;
            if v < dark || v >= light {
                continue;
            }
            let near_ink = (y - r..=y + r).any(|yy| grey[yy * wu + x - r..=yy * wu + x + r].iter().any(|&q| (q as u32) < dark));
            if !near_ink {
                mid += 1;
            }
        }
    }
    if mid * 50 > total { ColourMode::Grey } else { ColourMode::BlackAndWhite }
}

/// Grey against its local paper: each pixel divided by the paper nearby (a block a tenth of an
/// inch across, widened by its neighbours, so a block that is all ink takes the paper around it),
/// so yellowed, shaded or unevenly lit paper all come out white.
pub(crate) struct Normal {
    pub data: Vec<u8>,
    /// The share of the page (in from its edges) whose local paper is under 80% of the paper
    /// around it: tinted boxes and photos, which normalising would wash out.
    pub shaded: f32,
}

pub(crate) fn normalize(grey: &[u8], w: u32, h: u32, dpi: f32, paper: u8) -> Normal {
    let (wu, hu) = (w as usize, h as usize);
    let b = ((dpi / 10.0).round() as usize).max(8);
    let (bw, bh) = (wu.div_ceil(b), hu.div_ceil(b));
    // Each block's paper: its 80th percentile (the brightest pixel would be the paper's grain at
    // its lightest, leaving the rest of the paper grey).
    let mut bmax = vec![0u8; bw * bh];
    let mut s = Vec::with_capacity(b * b);
    for by in 0..bh {
        for bx in 0..bw {
            s.clear();
            for y in (by * b..((by + 1) * b).min(hu)).step_by(2) {
                s.extend(grey[y * wu + bx * b..y * wu + ((bx + 1) * b).min(wu)].iter().step_by(2));
            }
            let (n, k) = (s.len(), s.len() * 8 / 10);
            bmax[by * bw + bx] = if n == 0 { 0 } else { *s.select_nth_unstable(k.min(n - 1)).1 };
        }
    }
    let floor = paper / 2;
    let bg: Vec<f32> = (0..bw * bh)
        .map(|i| {
            let (bx, by) = (i % bw, i / bw);
            let mut m = 0u8;
            for y in by.saturating_sub(1)..(by + 2).min(bh) {
                for x in bx.saturating_sub(1)..(bx + 2).min(bw) {
                    m = m.max(bmax[y * bw + x]);
                }
            }
            m.max(floor).max(1) as f32
        })
        .collect();
    // Shading against the paper around it: the brightest paper within about three inches
    // (blocks of an inch, widened by their neighbours). A page's slow yellowing or uneven light
    // stays within that; a tinted box or a photo is darker than the paper beside it.
    let k = 10;
    let (cw, chh) = (bw.div_ceil(k), bh.div_ceil(k));
    let mut cmax = vec![0f32; cw * chh];
    for (i, &v) in bg.iter().enumerate() {
        let c = (i / bw / k) * cw + (i % bw) / k;
        cmax[c] = cmax[c].max(v);
    }
    let around = |bx: usize, by: usize| {
        let (cx, cy) = (bx / k, by / k);
        let mut m = 0f32;
        for y in cy.saturating_sub(1)..(cy + 2).min(chh) {
            for x in cx.saturating_sub(1)..(cx + 2).min(cw) {
                m = m.max(cmax[y * cw + x]);
            }
        }
        m
    };
    let (ix0, ix1, iy0, iy1) = (bw * 3 / 100, bw - bw * 3 / 100, bh * 3 / 100, bh - bh * 3 / 100);
    let inner = ((ix1 - ix0) * (iy1 - iy0)).max(1);
    let shaded = (iy0..iy1).flat_map(|y| (ix0..ix1).map(move |x| (x, y))).filter(|&(x, y)| bg[y * bw + x] < around(x, y) * 0.8).count() as f32 / inner as f32;
    let mut data = vec![0u8; wu * hu];
    // Rows in parallel: -13 to -15 ms a call at A4 300 dpi on 8 threads.
    super::raster::par_rows(&mut data, wu, |_| (), |_, y, row| {
        let fy = ((y as f32 + 0.5) / b as f32 - 0.5).clamp(0.0, (bh - 1) as f32);
        let (y0, ty) = (fy as usize, fy.fract());
        let y1 = (y0 + 1).min(bh - 1);
        for (x, out) in row.iter_mut().enumerate() {
            let fx = ((x as f32 + 0.5) / b as f32 - 0.5).clamp(0.0, (bw - 1) as f32);
            let (x0, tx) = (fx as usize, fx.fract());
            let x1 = (x0 + 1).min(bw - 1);
            let top = bg[y0 * bw + x0] * (1.0 - tx) + bg[y0 * bw + x1] * tx;
            let bot = bg[y1 * bw + x0] * (1.0 - tx) + bg[y1 * bw + x1] * tx;
            let p = top * (1.0 - ty) + bot * ty;
            *out = (grey[y * wu + x] as f32 * 255.0 / p).min(255.0) as u8;
        }
    });
    Normal { data, shaded }
}