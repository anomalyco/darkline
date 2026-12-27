//! Where to look for a link's destination, for a small view of it (a preview): the column its
//! text is in rather than the whole page with its margins, starting a line or two above it.

use crate::geom::Rect;
use crate::text::{TextLine, TextPage, TextWord};
use crate::{Document, Result};

/// Room above a destination, points: the line before an equation, a heading over its anchor.
const CONTEXT: f32 = 28.0;
/// How far below the destination's top its column is read from, points.
const WINDOW: f32 = 320.0;
/// The narrowest gap between two columns, points: wider than the spaces that line up in a few
/// lines of justified text (3 to 6), narrower than journals' gutters (12 to 24).
const GUTTER: f32 = 9.0;
/// What a figure's caption starts with in the languages the app speaks, longest first.
const FIGURE: [&str; 17] = ["abbildung", "рисунок", "figure", "figura", "gambar", "الشكل", "şekil", "चित्र", "figur", "شكل", "abb", "рис", "fig", "그림", "图", "圖", "図"];
/// The least height of a figure over its caption, points.
const FIGURE_LEAST: f32 = 40.0;

/// Whether `line` starts a figure's caption ("Figure 3: …", "Fig. A1", "图 2 …"), rather than a
/// sentence about one ("Figure 3 shows …") or another word.
fn is_caption(line: &str) -> bool {
    let line = line.trim_start();
    let lower = line.to_lowercase();
    let Some(word) = FIGURE.iter().find(|f| lower.starts_with(**f)) else { return false };
    let mut rest = line.chars().skip(word.chars().count()).skip_while(|c| *c == '.' || c.is_whitespace()).peekable();
    // An appendix's or a supplement's letter ("A1", "S.2").
    if rest.next_if(char::is_ascii_uppercase).is_some() {
        rest.next_if(|c| matches!(c, '.' | '-'));
    }
    if rest.next_if(|c| c.is_numeric()).is_none() {
        return false;
    }
    let mut after = rest.skip_while(|c| c.is_numeric()).peekable();
    match after.peek() {
        Some(c) if c.is_whitespace() => after.find(|c| !c.is_whitespace()).is_none_or(|c| !c.is_lowercase()),
        Some(c) => !c.is_alphabetic(),
        None => true,
    }
}

/// What a destination says about its place beside its page and top.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DestPlace {
    /// Its left edge in page space (`/XYZ` with a left).
    pub left: Option<f32>,
    /// Its rectangle in page space, `[x0, y0, x1, y1]` (`/FitR`).
    pub area: Option<[f32; 4]>,
}

/// The part of a page a destination is about, in page space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DestFrame {
    /// Left and right: the destination's rectangle, its column, or the whole page without text.
    pub x: [f32; 2],
    /// Where to start: a little above the destination, never through a line of text.
    pub y: f32,
    /// The height of what it's about: its rectangle's, or a figure's with its caption.
    pub height: Option<f32>,
    /// What has to be in view where not all of it fits: a figure's caption ends here.
    pub end: Option<f32>,
    /// The text's usual size there, points.
    pub text: Option<f32>,
    /// The text there reads from the right.
    pub rtl: bool,
}

/// Text side by side with no gap of a gutter's width.
struct Column {
    x: [f32; 2],
    chars: usize,
}

impl Document {
    /// The part of page `page` the destination at `top` and `place` is about. Reads the page's
    /// text (without keeping it), so not for the UI thread.
    pub fn dest_frame(&self, page: usize, top: Option<f32>, place: DestPlace) -> Result<DestFrame> {
        let size = self.page_size(page)?;
        if !(size.w.is_finite() && size.h.is_finite() && size.w >= 1.0 && size.h >= 1.0) {
            return Ok(DestFrame { x: [0.0, 1.0], y: 0.0, height: None, end: None, text: None, rtl: false });
        }
        let area = place.area.filter(|a| a.iter().all(|v| v.is_finite())).map(|a| [a[0].clamp(0.0, size.w), a[1].clamp(0.0, size.h), a[2].clamp(0.0, size.w), a[3].clamp(0.0, size.h)]).filter(|a| a[2] - a[0] >= 8.0 && a[3] - a[1] >= 8.0);
        let start = match (area, top.filter(|t| t.is_finite())) {
            (Some(a), _) => a[1],
            (None, Some(t)) => (t.min(size.h) - CONTEXT).max(0.0),
            (None, None) => 0.0,
        };
        let text = self.text_page_transient(page)?;
        // Words set sideways (a preprint server's stamp in the margin) aren't in a column.
        let words: Vec<_> = text.words.iter().filter(|w| w.bbox.x1 > w.bbox.x0.max(0.0) && w.bbox.x0 < size.w && (w.bbox.y1 - w.bbox.y0 <= 3.0 * (w.bbox.x1 - w.bbox.x0) || w.chars.len() < 3)).collect();
        let near: Vec<_> = words.iter().copied().filter(|w| w.bbox.y1 > start && w.bbox.y0 < area.map_or(start + WINDOW, |a| a[3])).collect();
        let mut sizes: Vec<f32> = near.iter().filter_map(|w| text.chars.get(w.chars.start)).map(|c| c.size).filter(|s| s.is_finite() && *s > 0.0).collect();
        sizes.sort_by(f32::total_cmp);
        let usual = sizes.get(sizes.len() / 2).copied();
        let there = |l: &&TextLine| l.bbox.y1 > start && l.bbox.y0 < start + WINDOW;
        let rtl = text.lines.iter().filter(there).map(|l| if l.rtl { 1 } else { -1 }).sum::<i32>() > 0;
        if let Some(a) = area {
            return Ok(DestFrame { x: [a[0], a[2]], y: a[1], height: Some(a[3] - a[1]), end: None, text: usual, rtl });
        }

        // Running heads and page numbers span the columns.
        let mut spans: Vec<([f32; 2], usize)> = near.iter().filter(|w| w.bbox.y0 > 0.08 * size.h && w.bbox.y1 < 0.92 * size.h).map(|w| ([w.bbox.x0.max(0.0), w.bbox.x1.min(size.w)], w.chars.len())).collect();
        spans.sort_by(|a, b| a.0[0].total_cmp(&b.0[0]));
        let mut columns: Vec<Column> = Vec::new();
        for (s, chars) in spans {
            match columns.last_mut() {
                Some(c) if s[0] - c.x[1] < GUTTER => {
                    c.x[1] = c.x[1].max(s[1]);
                    c.chars += chars;
                }
                _ => columns.push(Column { x: s, chars }),
            }
        }
        // The column the destination's left edge is in, when it reads as one: a lone equation and
        // its number are far apart too.
        let reads = |c: &&Column| c.chars >= 60 && c.x[1] - c.x[0] >= 0.25 * size.w;
        let off = |c: &Column, l: f32| (c.x[0] - l).max(l - c.x[1]).max(0.0);
        let column = place.left.and_then(|l| columns.iter().min_by(|a, b| off(a, l).total_cmp(&off(b, l))).filter(|c| off(c, l) <= 24.0)).filter(reads).map(|c| c.x);
        // With more than one and no telling which, what's over a caption may be the other's.
        let clear = column.is_some() || columns.iter().filter(reads).count() < 2;
        let extent = |words: &[&TextWord]| words.iter().fold([f32::MAX, f32::MIN], |x, w| [x[0].min(w.bbox.x0), x[1].max(w.bbox.x1)]);
        let wide = |x: &[f32; 2], part: f32| x[1] - x[0] >= part * size.w;
        // A figure's few labels say less about its width than the page's text does.
        let x = column.or_else(|| Some(extent(&near)).filter(|x| wide(x, 0.6))).or_else(|| Some(extent(&words)).filter(|x| wide(x, 0.4))).map_or([0.0, size.w], |x| [x[0].clamp(0.0, size.w), x[1].clamp(0.0, size.w)]);
        if let Some([y, end]) = top.filter(|t| clear && t.is_finite()).and_then(|t| figure_over(&text, x, t)) {
            return Ok(DestFrame { x, y, height: Some(end - y), end: Some(end), text: usual, rtl });
        }
        // Up to the top of the line it would cut, and no further than the line before that.
        let over = |b: &&Rect| b.y1 - b.y0 < 2.0 * CONTEXT && b.x1 > x[0] && b.x0 < x[1];
        let y = near.iter().map(|w| w.bbox).filter(|b| b.y0 < start && over(&b)).map(|b| b.y0).fold(start, f32::min);
        let y = if y < start { words.iter().map(|w| w.bbox).filter(|b| b.y1 < y + 3.0 && over(&b)).map(|b| b.y1 + 0.5).fold(y - 3.0, f32::max) } else { y };
        Ok(DestFrame { x, y: y.max(0.0), height: None, end: None, text: usual, rtl })
    }
}

/// The figure a caption at `top` is under, down to the caption's end, as top and bottom: LaTeX
/// links go to the caption by default, and the figure is what the link is about. `None` unless
/// there's a caption there with room for a figure between it and the text before it.
fn figure_over(text: &TextPage, x: [f32; 2], top: f32) -> Option<[f32; 2]> {
    let mut lines: Vec<_> = text.lines.iter().filter(|l| l.bbox.x1 > x[0] && l.bbox.x0 < x[1]).collect();
    lines.sort_by(|a, b| a.bbox.y0.total_cmp(&b.bbox.y0));
    let first = lines.iter().position(|l| l.bbox.y1 > top + 2.0 && l.bbox.y0 < top + CONTEXT)?;
    let caption = lines[first];
    if !is_caption(&text.text_range(caption.chars.start..caption.chars.end.min(caption.chars.start + 40))) {
        return None;
    }
    // A line of text fills the column; a row of a figure's labels has gaps, or is numbers.
    let prose = |l: &&&TextLine| {
        let width = l.bbox.x1 - l.bbox.x0;
        let inked: f32 = text.words.get(l.words.clone()).unwrap_or_default().iter().map(|w| w.bbox.x1 - w.bbox.x0).sum();
        width >= 0.6 * (x[1] - x[0]) && inked >= 0.7 * width && text.chars.get(l.chars.clone()).unwrap_or_default().iter().filter(|c| c.c.is_alphabetic()).count() >= 12
    };
    let before = lines[..first].iter().filter(prose).map(|l| l.bbox.y1).fold(0.05 * text.size.h, f32::max);
    if caption.bbox.y0 - before < FIGURE_LEAST {
        return None;
    }
    let mut end = caption.bbox;
    for l in &lines[first + 1..] {
        if l.bbox.y0 - end.y1 > 0.6 * (end.y1 - end.y0) {
            break;
        }
        end = Rect { y1: end.y1.max(l.bbox.y1), ..l.bbox };
    }
    Some([before, end.y1 + 4.0])
}

#[cfg(test)]
mod tests {
    #[test]
    fn captions_are_told_from_sentences_and_other_words() {
        for s in ["Figure 3: Results", "Fig. 3. Results", "FIGURE 12", " Figure A1: More", "Figure S2 More", "图 2 系统", "图2：系统", "Рис. 4. Схема", "Abb. 1: Aufbau", "Şekil 2. Model"] {
            assert!(super::is_caption(s), "{s}");
        }
        for s in ["Figure 3 shows the", "Fighting in 1945", "Abbreviations (Table 1)", "риск 2024", "图书馆 2", "Figures", "", "Table 1: Results"] {
            assert!(!super::is_caption(s), "{s}");
        }
    }
}
