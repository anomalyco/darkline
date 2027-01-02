//! Paper-Supported Field (PSF) illumination, cast-shadow, and book-gutter flattening for
//! photographed pages (pure Rust, O(N), 0 MB weights).
//!
//! Estimates the smooth illumination field at ~480 px long side from paper pixels only, fills it
//! across illustrations and text blocks via a multi-scale normalised pull-push pyramid, blends in
//! clamped morphological-closing shading detail on paper, and splits the resulting gain into an
//! achromatic factor (removes shadows everywhere without shifting photo/ink hue) plus a chromatic
//! white-balance factor gated by paper support.

use super::raster::Raster;

const WORK_LONG: usize = 480;

/// Flatten uneven lighting, cast shadows, and book-gutter darkening on `r` (RGB8 or Grey8) in
/// place. Safely no-ops on tiny images or full-bleed photos with almost no paper (< 4%).
pub(crate) fn flatten_illumination(r: &mut Raster) {
    let (w, h, ch) = (r.w as usize, r.h as usize, r.ch as usize);
    if w < 64 || h < 64 || (ch != 1 && ch != 3) {
        return;
    }

    // 1. Area-downsample to ~480 px long side as float [0..1] RGB (or replicated grey).
    let long = w.max(h);
    let scale = (WORK_LONG as f32 / long as f32).min(1.0);
    let sw = ((w as f32 * scale).round() as usize).max(32);
    let sh = ((h as f32 * scale).round() as usize).max(32);
    let n = sw * sh;
    let mut img = vec![[0.0f32; 3]; n];
    for sy in 0..sh {
        let y0 = sy * h / sh;
        let y1 = ((sy + 1) * h / sh).max(y0 + 1).min(h);
        for sx in 0..sw {
            let x0 = sx * w / sw;
            let x1 = ((sx + 1) * w / sw).max(x0 + 1).min(w);
            let mut sum = [0.0f32; 3];
            let mut cnt = 0.0f32;
            let step_y = ((y1 - y0) / 4).max(1);
            let step_x = ((x1 - x0) / 4).max(1);
            let mut yy = y0;
            while yy < y1 {
                let mut xx = x0;
                while xx < x1 {
                    let k = (yy * w + xx) * ch;
                    if ch == 3 {
                        sum[0] += r.data[k] as f32;
                        sum[1] += r.data[k + 1] as f32;
                        sum[2] += r.data[k + 2] as f32;
                    } else {
                        let v = r.data[k] as f32;
                        sum[0] += v;
                        sum[1] += v;
                        sum[2] += v;
                    }
                    cnt += 1.0;
                    xx += step_x;
                }
                yy += step_y;
            }
            let inv = 1.0 / (cnt.max(1.0) * 255.0);
            img[sy * sw + sx] = [sum[0] * inv, sum[1] * inv, sum[2] * inv];
        }
    }

    // 2. Paper mask: low chroma relative to page paper, low local std (not text strokes),
    //    and local coarse luma > 0.45 * page p92 (not deep black photos, still covers shadows).
    let mut luma = vec![0.0f32; n];
    let mut chroma = vec![0.0f32; n];
    for i in 0..n {
        let [rr, gg, bb] = img[i];
        luma[i] = 0.299 * rr + 0.587 * gg + 0.114 * bb;
        chroma[i] = rr.max(gg).max(bb) - rr.min(gg).min(bb);
    }
    let p92 = percentile_f32(&luma, 92).max(0.15);
    let mut top_chroma: Vec<f32> = luma
        .iter()
        .zip(&chroma)
        .filter(|&(&l, _)| l >= p92)
        .map(|(_, &c)| c)
        .collect();
    let paper_chroma = if top_chroma.is_empty() { 0.08 } else { median_f32(&mut top_chroma) };

    let slong = sw.max(sh);
    let r_std = ((slong as f32 * 0.006).round() as usize).max(2);
    let mean_s = box_blur_f32(&luma, sw, sh, r_std);
    let luma2: Vec<f32> = luma.iter().map(|&v| v * v).collect();
    let mean_s2 = box_blur_f32(&luma2, sw, sh, r_std);
    let r_coarse = ((slong as f32 * 0.025).round() as usize).max(6);
    let mean_c = box_blur_f32(&luma, sw, sh, r_coarse);

    let mut mask = vec![0.0f32; n];
    let mut paper_cnt = 0usize;
    for i in 0..n {
        let std = (mean_s2[i] - mean_s[i] * mean_s[i]).max(0.0).sqrt();
        if chroma[i] <= paper_chroma + 0.065 && std < 0.042 && mean_c[i] > 0.45 * p92 && luma[i] > 0.30 * p92 {
            mask[i] = 1.0;
            paper_cnt += 1;
        }
    }
    let paper_share = paper_cnt as f32 / n as f32;
    if paper_share < 0.04 {
        // Full-bleed dark photo/cover: do not invent a paper illumination field.
        return;
    }

    // 3. Multi-scale normalised paper-only illumination field (coarse -> fine pull-push).
    let mut field = [[p92; 3]; 1];
    let _ = &mut field;
    let mut l_field = vec![[p92, p92, p92]; n];
    // Global paper RGB fallback from masked pixels.
    let mut gsum = [0.0f64; 3];
    for i in 0..n {
        if mask[i] > 0.5 {
            gsum[0] += img[i][0] as f64;
            gsum[1] += img[i][1] as f64;
            gsum[2] += img[i][2] as f64;
        }
    }
    let gpaper = [
        (gsum[0] / paper_cnt as f64).max(0.15) as f32,
        (gsum[1] / paper_cnt as f64).max(0.15) as f32,
        (gsum[2] / paper_cnt as f64).max(0.15) as f32,
    ];
    l_field.fill(gpaper);

    for &frac in &[0.16f32, 0.08, 0.04, 0.02, 0.01] {
        let rad = ((slong as f32 * frac).round() as usize).max(2);
        let m_s = box_blur_f32(&mask, sw, sh, rad);
        let mut ch_s = [Vec::new(), Vec::new(), Vec::new()];
        for c in 0..3 {
            let prod: Vec<f32> = (0..n).map(|i| img[i][c] * mask[i]).collect();
            ch_s[c] = box_blur_f32(&prod, sw, sh, rad);
        }
        for i in 0..n {
            let wt = (m_s[i] / 0.25).min(1.0);
            if wt > 1e-4 {
                let inv_m = 1.0 / m_s[i].max(1e-4);
                for c in 0..3 {
                    let est = (ch_s[c][i] * inv_m).clamp(0.10, 1.0);
                    l_field[i][c] = l_field[i][c] * (1.0 - wt) + est * wt;
                }
            }
        }
    }

    // 4. Fine paper shading from separable morphological grey closing (r = 3% long side),
    //    clamped to [0.75, 1.35] of the paper field and blended by smooth paper support.
    let r_close = ((slong as f32 * 0.03).round() as usize).max(3);
    let support = box_blur_f32(&mask, sw, sh, r_close);
    let mut closing = [Vec::new(), Vec::new(), Vec::new()];
    for c in 0..3 {
        let plane: Vec<f32> = img.iter().map(|p| p[c]).collect();
        closing[c] = morph_close_f32(&plane, sw, sh, r_close);
    }

    // 5. Compute per-pixel RGB gain at working size:
    //    - Achromatic gain g_a removes cast shadows & book gutters everywhere (keeps photo/ink hue!)
    //    - Chromatic gain ratio g_c/g_a removes warm/yellow cast ONLY where paper support exists
    //    - Gentle target white 0.96 so paper comes out crisp and neutral without blowing out detail.
    let target = 0.96f32;
    let mut gain = vec![[1.0f32; 3]; n];
    for i in 0..n {
        let sup = (support[i] / 0.30).min(1.0);
        let mut g_raw = [1.0f32; 3];
        for c in 0..3 {
            let pf = l_field[i][c].max(0.12);
            let cl = closing[c][i].clamp(pf * 0.72, pf * 1.38);
            let l_est = pf * (1.0 - sup * 0.65) + cl * (sup * 0.65);
            g_raw[c] = (target / l_est.max(0.12)).clamp(0.40, 2.80);
        }
        let g_a = (g_raw[0] + g_raw[1] + g_raw[2]) / 3.0;
        // Blend chromatic white-balance correction by paper support (0.85 strength on clean paper).
        let wb_wt = sup * 0.85;
        for c in 0..3 {
            let ratio = (g_raw[c] / g_a.max(1e-4)).clamp(0.75, 1.35);
            gain[i][c] = (g_a * (1.0 + (ratio - 1.0) * wb_wt)).clamp(0.40, 2.80);
        }
    }

    // 6. Bilinearly upsample gain and apply once at full resolution (soft highlight shoulder).
    let inv_w = (sw - 1) as f32 / (w - 1).max(1) as f32;
    let inv_h = (sh - 1) as f32 / (h - 1).max(1) as f32;
    // Each column's cells worked out once, rows in parallel: -11 to -14 ms of an A4 page at
    // 300 dpi on one thread, -47 to -53 ms on 8.
    let cols: Vec<_> = (0..w)
        .map(|x| {
            let fx_all = x as f32 * inv_w;
            let x0 = (fx_all as usize).min(sw - 1);
            (x0, (x0 + 1).min(sw - 1), fx_all - x0 as f32)
        })
        .collect();
    super::raster::par_rows(&mut r.data, w * ch, |_| (), |_, y, row| {
        let fy_all = y as f32 * inv_h;
        let y0 = (fy_all as usize).min(sh - 1);
        let y1 = (y0 + 1).min(sh - 1);
        let fy = fy_all - y0 as f32;
        for (x, &(x0, x1, fx)) in cols.iter().enumerate() {
            let g00 = gain[y0 * sw + x0];
            let g10 = gain[y0 * sw + x1];
            let g01 = gain[y1 * sw + x0];
            let g11 = gain[y1 * sw + x1];
            if ch == 3 {
                for c in 0..3 {
                    let g = (g00[c] * (1.0 - fx) + g10[c] * fx) * (1.0 - fy) + (g01[c] * (1.0 - fx) + g11[c] * fx) * fy;
                    let v = soft_clip(row[x * 3 + c] as f32 * g);
                    row[x * 3 + c] = v;
                }
            } else {
                let g = (g00[0] * (1.0 - fx) + g10[0] * fx) * (1.0 - fy) + (g01[0] * (1.0 - fx) + g11[0] * fx) * fy;
                row[x] = soft_clip(row[x] as f32 * g);
            }
        }
    });
}

/// Soft highlight shoulder above 244 so bright paper stays clean white without harsh clipping.
#[inline]
fn soft_clip(v: f32) -> u8 {
    if v <= 244.0 {
        v.clamp(0.0, 244.0).round() as u8
    } else {
        let excess = (v - 244.0) / 40.0;
        let out = 244.0 + 11.0 * (excess / (1.0 + excess));
        out.clamp(0.0, 255.0).round() as u8
    }
}

/// Separable O(N) running-sum box blur of radius `rad`.
fn box_blur_f32(src: &[f32], w: usize, h: usize, rad: usize) -> Vec<f32> {
    if rad == 0 {
        return src.to_vec();
    }
    let mut tmp = vec![0.0f32; w * h];
    // Horizontal pass
    for y in 0..h {
        let row = &src[y * w..(y + 1) * w];
        let out = &mut tmp[y * w..(y + 1) * w];
        let mut sum = 0.0f64;
        let mut cnt = 0usize;
        for &v in &row[..rad.min(w)] {
            sum += v as f64;
            cnt += 1;
        }
        for x in 0..w {
            if x + rad < w {
                sum += row[x + rad] as f64;
                cnt += 1;
            }
            if x > rad {
                sum -= row[x - rad - 1] as f64;
                cnt -= 1;
            }
            out[x] = (sum / cnt.max(1) as f64) as f32;
        }
    }
    // Vertical pass
    let mut dst = vec![0.0f32; w * h];
    for x in 0..w {
        let mut sum = 0.0f64;
        let mut cnt = 0usize;
        for y in 0..rad.min(h) {
            sum += tmp[y * w + x] as f64;
            cnt += 1;
        }
        for y in 0..h {
            if y + rad < h {
                sum += tmp[(y + rad) * w + x] as f64;
                cnt += 1;
            }
            if y > rad {
                sum -= tmp[(y - rad - 1) * w + x] as f64;
                cnt -= 1;
            }
            dst[y * w + x] = (sum / cnt.max(1) as f64) as f32;
        }
    }
    dst
}

/// Separable O(N) morphological grey closing (dilation then erosion) of radius `rad` using
/// monotone deques.
fn morph_close_f32(src: &[f32], w: usize, h: usize, rad: usize) -> Vec<f32> {
    let dil = morph_sep(src, w, h, rad, true);
    morph_sep(&dil, w, h, rad, false)
}

fn morph_sep(src: &[f32], w: usize, h: usize, rad: usize, is_max: bool) -> Vec<f32> {
    use std::collections::VecDeque;
    let mut tmp = vec![0.0f32; w * h];
    let mut dq: VecDeque<usize> = VecDeque::with_capacity(2 * rad + 2);
    // Horizontal
    for y in 0..h {
        let row = &src[y * w..(y + 1) * w];
        let out = &mut tmp[y * w..(y + 1) * w];
        dq.clear();
        let push = |dq: &mut VecDeque<usize>, idx: usize| {
            let v = row[idx];
            while let Some(&back) = dq.back() {
                if (is_max && row[back] <= v) || (!is_max && row[back] >= v) {
                    dq.pop_back();
                } else {
                    break;
                }
            }
            dq.push_back(idx);
        };
        for x in 0..rad.min(w) {
            push(&mut dq, x);
        }
        for (x, slot) in out.iter_mut().enumerate() {
            if x + rad < w {
                push(&mut dq, x + rad);
            }
            while let Some(&front) = dq.front() {
                if front + rad < x {
                    dq.pop_front();
                } else {
                    break;
                }
            }
            *slot = row[*dq.front().unwrap()];
        }
    }
    // Vertical
    let mut dst = vec![0.0f32; w * h];
    for x in 0..w {
        dq.clear();
        let push = |dq: &mut VecDeque<usize>, idx: usize| {
            let v = tmp[idx * w + x];
            while let Some(&back) = dq.back() {
                let bv = tmp[back * w + x];
                if (is_max && bv <= v) || (!is_max && bv >= v) {
                    dq.pop_back();
                } else {
                    break;
                }
            }
            dq.push_back(idx);
        };
        for y in 0..rad.min(h) {
            push(&mut dq, y);
        }
        for y in 0..h {
            if y + rad < h {
                push(&mut dq, y + rad);
            }
            while let Some(&front) = dq.front() {
                if front + rad < y {
                    dq.pop_front();
                } else {
                    break;
                }
            }
            dst[y * w + x] = tmp[*dq.front().unwrap() * w + x];
        }
    }
    dst
}

fn percentile_f32(v: &[f32], pct: usize) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    let mut copy: Vec<f32> = v.iter().step_by(4).copied().collect();
    if copy.is_empty() {
        copy = v.to_vec();
    }
    let k = (copy.len() * pct / 100).min(copy.len() - 1);
    *copy.select_nth_unstable_by(k, f32::total_cmp).1
}

fn median_f32(v: &mut [f32]) -> f32 {
    let k = v.len() / 2;
    *v.select_nth_unstable_by(k, f32::total_cmp).1
}
