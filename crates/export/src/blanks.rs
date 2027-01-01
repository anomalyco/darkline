//! The blanks of a form that has no fields: cells and boxes left empty, lines to write on (ruled,
//! or typed as underscores or dots) and squares to tick, each with the words that name it. From
//! the page's ruling lines and text alone, as its tables are found.

use crate::page::{Turn, in_rows, is_rtl};
use reader_core::{CancelToken, Document, Error, Rect, Result, TextPage};

/// What a blank takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, schemars::JsonSchema))]
#[cfg_attr(feature = "serde", serde(rename_all = "lowercase"))]
pub enum BlankKind {
    /// A line of text.
    Text,
    /// Several lines.
    Multiline,
    /// A tick.
    Checkbox,
}

/// A place on a page to write or tick.
#[derive(Clone, Debug, PartialEq)]
pub struct Blank {
    /// 0-based.
    pub page: usize,
    /// In page space.
    pub rect: Rect,
    pub kind: BlankKind,
    /// The words that name it; empty when none are near.
    pub label: String,
    /// How far its words are turned from upright on the page as shown, clockwise in degrees.
    pub turn: i32,
}

/// More rules than a form draws (a map, a drawing): the page's boxes and lines aren't read.
const MAX_RULES: usize = 4000;
/// The most squares of a page's grid of rules.
const MAX_GRID: usize = 90_000;
/// The most blanks of a page.
const MAX_BLANKS: usize = 2000;
/// More words, boxes, or pieces of line than a form's page has: they aren't read.
const MAX_WORDS: usize = 20_000;
const MAX_PIECES: usize = 5000;
/// A rule across this much of the page's width parts its text.
const FULL: f32 = 0.68;

/// How a blank was found.
#[derive(Clone, Copy, PartialEq)]
enum Found {
    /// Underscores or dots.
    Run,
    /// A rule no other meets.
    Line,
    Box,
}

struct Word {
    text: String,
    b: Rect,
}

/// A horizontal rule (`at` its height, from `a` to `b` across), or a vertical one.
#[derive(Clone, Copy)]
struct Rule {
    at: f32,
    a: f32,
    b: f32,
}

struct Page {
    words: Vec<Word>,
    /// Runs of underscores or leader dots.
    runs: Vec<(Rect, char)>,
    /// Box glyphs (☐, or a symbol font's).
    ticks: Vec<Rect>,
    /// A line of its text's height.
    line: f32,
}

/// Characters drawn as an empty box: Unicode's, and Wingdings' and Webdings' by their codes.
fn is_box(c: char) -> bool {
    matches!(c, '☐' | '□' | '❏' | '❑' | '❒' | '▢' | '◻' | '\u{F063}' | '\u{F06F}' | '\u{F0A8}' | '\u{F071}' | '\u{F072}' | '\u{F0A3}')
}

fn overlap(a: &Rect, b: &Rect) -> f32 {
    (a.x1.min(b.x1) - a.x0.max(b.x0)).max(0.0) * (a.y1.min(b.y1) - a.y0.max(b.y0)).max(0.0)
}

/// `r` as a mirror shows it, on a page `w` wide.
fn mirrored(r: &Rect, w: f32) -> Rect {
    Rect::new(w - r.x1, r.y0, w - r.x0, r.y1)
}

impl Page {
    /// Most of its words run right to left.
    fn rtl(&self) -> bool {
        2 * self.words.iter().filter(|w| w.text.chars().any(is_rtl)).count() > self.words.len()
    }

    fn read(tp: &TextPage) -> Page {
        let (mut words, mut runs, mut ticks) = (Vec::new(), Vec::new(), Vec::new());
        for w in &tp.words {
            let cs = &tp.chars[w.chars.clone()];
            let span = |r: std::ops::Range<usize>| cs[r].iter().fold(Rect::EMPTY, |b, c| b.union(&c.quad.bbox()));
            let mut from = 0;
            let mut word = |r: std::ops::Range<usize>| {
                if !r.is_empty() {
                    words.push(Word { text: cs[r.clone()].iter().map(|c| c.c).collect(), b: span(r) });
                }
            };
            let mut k = 0;
            while k < cs.len() {
                let c = cs[k].c;
                let mut end = k + 1;
                if is_box(c) {
                    ticks.push(span(k..end));
                } else {
                    while matches!(c, '_' | '.' | '…') && end < cs.len() && cs[end].c == c {
                        end += 1;
                    }
                    if end - k < if c == '.' { 8 } else { 3 } || !matches!(c, '_' | '.' | '…') {
                        k = end;
                        continue;
                    }
                    runs.push((span(k..end), c));
                }
                word(from..k);
                (from, k) = (end, end);
            }
            word(from..cs.len());
        }
        let mut heights: Vec<f32> = words.iter().map(|w| w.b.height()).filter(|h| h.is_finite()).collect();
        heights.sort_by(f32::total_cmp);
        let line = heights.get(heights.len() / 2).copied().unwrap_or(11.0).clamp(5.0, 30.0);
        // A run broken in two words goes on as one.
        runs.sort_by(|a, b| a.0.y1.round().total_cmp(&b.0.y1.round()).then(a.0.x0.total_cmp(&b.0.x0)));
        let mut joined: Vec<(Rect, char)> = Vec::new();
        for (r, c) in runs {
            match joined.last_mut() {
                Some((l, k)) if *k == c && (l.y1 - r.y1).abs() < 2.0 && r.x0 - l.x1 < 4.0 => *l = l.union(&r),
                _ => joined.push((r, c)),
            }
        }
        Page { words, runs: joined, ticks, line }
    }

    /// The words that name `r`: a text blank's before it on its line, else over it, the nearest up
    /// its column (a table's heading); a tick's after it, or before it where its row's words come
    /// first (`Yes ☐ No ☐`). Those of its own cell of `cells`, or of the cell before an empty
    /// one, else the page's.
    fn label(&self, r: &Rect, tick: bool, alone: bool, cells: &[Rect], ticks: &[Rect], blanks: &[Rect]) -> String {
        let label = self.label_in(r, tick, alone, cells, ticks, blanks);
        if label.is_empty() && !cells.is_empty() { self.label_in(r, tick, alone, &[], ticks, blanks) } else { label }
    }

    fn label_in(&self, r: &Rect, tick: bool, alone: bool, cells: &[Rect], ticks: &[Rect], blanks: &[Rect]) -> String {
        let mid = r.center();
        let area = if tick { 2.0 * r.area() } else { 0.0 };
        let cell = cells.iter().filter(|c| c.area() > area && c.contains(mid)).min_by(|a, b| a.area().total_cmp(&b.area()));
        // The words of a cell, when they say something (a lone `*` doesn't).
        let held = |c: &Rect| {
            let words: Vec<&Word> = self.words.iter().filter(|w| c.inflate(1.0, 1.0).contains(w.b.center())).collect();
            words.iter().any(|w| w.text.chars().any(char::is_alphanumeric)).then_some(words)
        };
        let own = cell.and_then(held);
        if own.is_none()
            && !tick
            && let Some(c) = cell
            && let Some(words) = cells.iter().find(|l| (l.x1 - c.x0).abs() < 3.0 && l.y0 < mid.y && l.y1 > mid.y).and_then(held)
        {
            return named(&in_rows(words, |w| w.b));
        }
        let all = own.unwrap_or_else(|| self.words.iter().collect());
        let stops = if tick { ticks } else { blanks };
        let half = |r: &Rect| 0.35 * r.height().min(2.0 * self.line);
        // The words on `r`'s line next to it, up to a gap or another blank.
        let beside = |r: &Rect, back: bool, reach: f32| -> Vec<&Word> {
            let mid = r.center().y;
            let on = |b: &Rect| b.y0 < mid + half(r) && b.y1 > mid - half(r);
            let stop = stops.iter().filter(|t| on(t) && if back { t.x1 <= r.x0 + 1.0 } else { t.x0 >= r.x1 - 1.0 }).map(|t| if back { t.x1 } else { t.x0 });
            let stop = if back { stop.fold(f32::NEG_INFINITY, f32::max) } else { stop.fold(f32::INFINITY, f32::min) };
            let mut near: Vec<&Word> = all.iter().copied().filter(|w| on(&w.b) && if back { w.b.x1 <= r.x0 + 1.0 && w.b.x0 >= stop - 1.0 } else { w.b.x0 >= r.x1 - 1.0 && w.b.x1 <= stop + 1.0 }).collect();
            near.sort_by(|a, b| a.b.x0.total_cmp(&b.b.x0));
            if back {
                near.reverse();
            }
            let mut at = if back { r.x0 } else { r.x1 };
            let mut out: Vec<&Word> = Vec::new();
            for w in near {
                let gap = if back { at - w.b.x1 } else { w.b.x0 - at };
                if gap > if out.is_empty() { reach } else { 0.9 * self.line } || out.len() == 14 {
                    break;
                }
                out.push(w);
                at = if back { w.b.x0 } else { w.b.x1 };
            }
            out
        };
        // A label of two lines reads down them.
        let read = |words: Vec<&Word>| named(&in_rows(words, |w| w.b));
        if tick {
            let reach = 3.0 * self.line;
            let row = ticks.iter().filter(|t| (t.center().y - mid.y).abs() < half(r) && cell.is_none_or(|c| c.contains(t.center())));
            let (first, last) = row.fold((*r, *r), |(a, b), t| (if t.x0 < a.x0 { *t } else { a }, if t.x0 > b.x0 { *t } else { b }));
            let (before, after) = (beside(&first, true, reach), beside(&first, false, reach));
            let words_first = match (before.first(), after.first()) {
                (Some(b), _) if is_yes(&b.text) => true,
                (_, Some(a)) if is_yes(&a.text) => false,
                (Some(b), _) => !asks(b) && beside(&last, false, reach).is_empty(),
                _ => false,
            };
            if let Some(l) = [words_first, !words_first].into_iter().map(|back| read(beside(r, back, reach))).find(|l| !l.is_empty()) {
                return l;
            }
        }
        let before = if tick { String::new() } else { read(beside(r, true, 4.0 * self.line)) };
        if !before.is_empty() {
            return before;
        }
        // The whole of the words of a row, those past the blank's ends too, that reach over or
        // under it.
        let across = |w: &Word| w.b.x1 > r.x0 && w.b.x0 < r.x1;
        let row = |near: &dyn Fn(&Word) -> bool| -> Vec<&Word> {
            let mut row: Vec<&Word> = all.iter().copied().filter(|w| near(w)).collect();
            row.sort_by(|a, b| a.b.x0.total_cmp(&b.b.x0));
            row.chunk_by(|a, b| b.b.x0 - a.b.x1 < 0.9 * self.line).filter(|c| c.iter().any(|w| across(w))).flatten().copied().collect()
        };
        let foot = all.iter().filter(|w| w.b.center().y < r.y0 + 1.0 && across(w)).map(|w| w.b.y1).max_by(f32::total_cmp);
        let over = foot.map(|foot| row(&|w| (foot - w.b.y1).abs() < 0.5 * self.line)).unwrap_or_default();
        let gap = foot.map_or(f32::INFINITY, |f| r.y0 - f);
        // Words right under a line that stands `alone`, with none right over it, are its own.
        if alone && gap > 0.7 * self.line {
            let head = all.iter().filter(|w| w.b.center().y > r.y1 && w.b.y0 < r.y1 + 0.6 * self.line && across(w)).map(|w| w.b.y0).min_by(f32::total_cmp);
            let under = named(&head.map(|head| row(&|w| (head - w.b.y0).abs() < 0.5 * self.line)).unwrap_or_default());
            if !under.is_empty() {
                return under;
            }
        }
        named(&over)
    }
}

/// `words` as a name: the first of them, without what only leads to a blank; empty when they say
/// nothing.
fn named(words: &[&Word]) -> String {
    let all = words.iter().take(14).map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
    if !all.chars().any(char::is_alphanumeric) {
        return String::new();
    }
    // A symbol font's space is a private character.
    all.trim_matches(|c: char| c.is_whitespace() || matches!(c, ':' | '*' | '.' | '_' | '\u{E000}'..='\u{F8FF}')).to_string()
}

/// "Yes" in the app's languages: it comes first of its pair, so it says which side a row's words are.
fn is_yes(w: &str) -> bool {
    // Not the one a question quotes (`If "YES",`).
    let w = w.trim_matches(|c: char| c.is_whitespace() || matches!(c, ':' | '.' | '*' | '/' | '\u{E000}'..='\u{F8FF}')).to_lowercase();
    ["yes", "ja", "oui", "sí", "si", "sì", "sim", "да", "evet", "ya", "はい", "예", "是", "نعم", "हाँ"].contains(&w.as_str())
}

/// Values within 1.6 points of the one before are one: their middle.
fn cluster(mut v: Vec<f32>) -> Vec<f32> {
    v.sort_by(f32::total_cmp);
    let mut out: Vec<(f32, f32, usize)> = Vec::new();
    for x in v {
        match out.last_mut() {
            Some((last, sum, n)) if x - *last <= 1.6 => (*last, *sum, *n) = (x, *sum + x, *n + 1),
            _ => out.push((x, x, 1)),
        }
    }
    out.into_iter().map(|(_, sum, n)| sum / n as f32).collect()
}

fn nearest(v: &[f32], x: f32) -> usize {
    let i = v.partition_point(|&a| a < x);
    if i == v.len() || i > 0 && x - v[i - 1] < v[i] - x { i - 1 } else { i }
}

/// The closed boxes the rules draw, each the smallest: a table's cells, a frame, a square.
fn boxes(across: &[Rule], down: &[Rule]) -> Vec<Rect> {
    let xs = cluster(down.iter().map(|r| r.at).chain(across.iter().flat_map(|r| [r.a, r.b])).collect());
    let ys = cluster(across.iter().map(|r| r.at).chain(down.iter().flat_map(|r| [r.a, r.b])).collect());
    if xs.len() < 2 || ys.len() < 2 || (xs.len() - 1) * (ys.len() - 1) > MAX_GRID {
        return Vec::new();
    }
    let (nx, ny) = (xs.len() - 1, ys.len() - 1);
    // How much of each side of the grid's squares a rule draws.
    let (mut left, mut top) = (vec![0.0f32; (nx + 1) * ny], vec![0.0f32; nx * (ny + 1)]);
    for r in down {
        let i = nearest(&xs, r.at);
        for j in ys.partition_point(|&y| y < r.a - 2.0).saturating_sub(1)..ny {
            if ys[j] > r.b {
                break;
            }
            left[i * ny + j] += ((r.b + 1.0).min(ys[j + 1]) - (r.a - 1.0).max(ys[j])).max(0.0);
        }
    }
    for r in across {
        let j = nearest(&ys, r.at);
        for i in xs.partition_point(|&x| x < r.a - 2.0).saturating_sub(1)..nx {
            if xs[i] > r.b {
                break;
            }
            top[j * nx + i] += ((r.b + 1.0).min(xs[i + 1]) - (r.a - 1.0).max(xs[i])).max(0.0);
        }
    }
    let mut seen = vec![false; nx * ny];
    let mut out = Vec::new();
    for start in 0..nx * ny {
        if std::mem::replace(&mut seen[start], true) {
            continue;
        }
        let (mut todo, mut n, mut open) = (vec![start], 0, false);
        let (mut i0, mut i1, mut j0, mut j1) = (nx, 0, ny, 0);
        while let Some(at) = todo.pop() {
            let (i, j) = (at / ny, at % ny);
            n += 1;
            (i0, i1, j0, j1) = (i0.min(i), i1.max(i), j0.min(j), j1.max(j));
            let (w, h) = (xs[i + 1] - xs[i], ys[j + 1] - ys[j]);
            let sides = [
                (left[i * ny + j] / h, i > 0, at.wrapping_sub(ny)),
                (left[(i + 1) * ny + j] / h, i + 1 < nx, at + ny),
                (top[j * nx + i] / w, j > 0, at.wrapping_sub(1)),
                (top[(j + 1) * nx + i] / w, j + 1 < ny, at + 1),
            ];
            for (drawn, inside, next) in sides {
                if drawn >= 0.7 {
                    continue;
                }
                if !inside {
                    open = true;
                } else if !std::mem::replace(&mut seen[next], true) {
                    todo.push(next);
                }
            }
        }
        if !open && n == (i1 - i0 + 1) * (j1 - j0 + 1) {
            out.push(Rect::new(xs[i0], ys[j0], xs[i1 + 1], ys[j1 + 1]));
        }
    }
    out
}

/// What of `a..b` no word covers.
fn gaps(a: f32, b: f32, mut words: Vec<(f32, f32)>) -> Vec<(f32, f32)> {
    words.sort_by(|x, y| x.0.total_cmp(&y.0));
    let (mut out, mut at) = (Vec::new(), a);
    for (x0, x1) in words {
        if x0 - 2.0 > at {
            out.push((at, x0 - 2.0));
        }
        at = at.max(x1 + 2.0);
    }
    if b > at {
        out.push((at, b));
    }
    out
}

/// A label asks for what follows it.
fn asks(w: &Word) -> bool {
    w.text.ends_with([':', '?', '*'])
}

struct Finder<'a> {
    page: &'a Page,
    out: Vec<(Rect, bool, Found)>,
    /// The closed boxes read: a rule along one is its side, not a line to write on.
    used: Vec<Rect>,
    /// Every place to tick.
    ticks: Vec<Rect>,
}

impl Finder<'_> {
    fn text(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, from: Found) {
        self.out.push((Rect::new(x0, y0, x1, y1), false, from));
    }

    fn runs(&mut self) {
        let p = self.page;
        for (r, c) in &p.runs {
            // A contents page's dots lead to a number.
            let leads = *c != '_' && p.words.iter().any(|w| (w.b.y1 - r.y1).abs() < 3.0 && (0.0..30.0).contains(&(w.b.x0 - r.x1)) && w.text.chars().all(|c| c.is_ascii_digit() || c == '.'));
            if r.width() >= 12.0 && !leads {
                self.out.push((Rect::new(r.x0, r.y1 - p.line.max(11.0) - 1.0, r.x1, r.y1), false, Found::Run));
            }
        }
    }

    fn cells(&mut self, size: reader_core::Size, across: &[Rule], down: &[Rule]) {
        let (p, line) = (self.page, self.page.line);
        let holds = |f: &Rect| p.words.iter().filter(|t| f.inflate(1.0, 1.0).contains(t.b.center())).collect::<Vec<_>>();
        let square = |f: &Rect| (4.5..=16.0).contains(&f.width()) && (4.5..=16.0).contains(&f.height()) && f.width().max(f.height()) < 1.35 * f.width().min(f.height());
        let all = boxes(across, down);
        if all.len() > MAX_PIECES {
            return;
        }
        let (squares, cells): (Vec<Rect>, Vec<Rect>) = all.into_iter().partition(square);
        self.used.extend(&squares);
        let squares: Vec<Rect> = squares.into_iter().filter(|f| holds(f).is_empty()).collect();
        self.out.extend(squares.iter().map(|f| (*f, true, Found::Box)));
        self.ticks.extend(&squares);
        let empty: Vec<Rect> = cells.iter().filter(|f| holds(f).is_empty()).copied().collect();
        for f in cells {
            let (w, h) = (f.width(), f.height());
            let inside = holds(&f);
            // The gap between two boxes, or the page's own frame.
            if w < 12.0 || h < 9.0 || h < 0.95 * line || w > 0.97 * size.w && h > 0.6 * size.h {
                continue;
            }
            self.used.push(f);
            if self.out.iter().any(|(r, _, from)| *from == Found::Run && overlap(&f, r) > 0.3 * r.area()) {
                continue;
            }
            // A cell of boxes to tick asks for nothing more.
            let ticks = self.ticks.iter().any(|t| f.contains(t.center()));
            if inside.is_empty() {
                if !ticks {
                    self.text(f.x0 + 1.0, f.y0 + 1.0, f.x1 - 1.0, f.y1 - 1.0, Found::Box);
                }
                continue;
            }
            let b = inside.iter().fold(Rect::EMPTY, |b, t| b.union(&t.b));
            let (below, right) = (f.y1 - b.y1, f.x1 - b.x1);
            let n: usize = inside.iter().map(|t| t.text.chars().count()).sum();
            let asked = inside.iter().max_by(|a, b| (a.b.y1.round(), a.b.x1).partial_cmp(&(b.b.y1.round(), b.b.x1)).unwrap_or(std::cmp::Ordering::Equal)).is_some_and(|t| asks(t)) || inside.iter().all(|t| !t.text.chars().any(char::is_alphanumeric));
            let rows = 1 + inside.iter().filter(|t| t.b.y0 > b.y0 + 0.6 * line).map(|t| t.b.y0.round() as i32).collect::<std::collections::HashSet<_>>().len().min(1);
            if ticks {
                continue;
            }
            // The cell of a label whose blank is the empty one after it.
            let labels = empty.iter().any(|e| (e.x0 - f.x1).abs() < 3.0 && (e.y0 - f.y0).abs() < 3.0 && (e.y1 - f.y1).abs() < 3.0);
            if labels {
                continue;
            }
            if below >= (0.75 * line).max(9.0) && w >= 25.0 {
                self.text(f.x0 + 1.0, b.y1, f.x1 - 1.0, f.y1 - 1.0, Found::Box);
            } else if n <= 60 && (asked && right >= 40.0 && right >= 0.3 * w && h < 2.2 * line || rows == 2 && right >= 60.0 && right >= 0.4 * w && h < 3.4 * line) {
                self.text(b.x1 + 2.0, f.y0 + 1.0, f.x1 - 1.0, f.y1 - 1.0, Found::Box);
            }
        }
    }

    /// Rules to write on: beside or under a label, or one under another.
    fn lines(&mut self, width: f32, across: &[Rule], down: &[Rule], cancel: &CancelToken) -> Result<()> {
        let mut sorted = across.to_vec();
        sorted.sort_by(|x, y| x.at.round().total_cmp(&y.at.round()).then(x.a.total_cmp(&y.a)));
        let mut lines: Vec<Rule> = Vec::new();
        for r in sorted {
            match lines.last_mut() {
                Some(l) if (l.at - r.at).abs() < 1.0 && r.a - l.b < 1.5 => l.b = l.b.max(r.b),
                _ => lines.push(r),
            }
        }
        let mut pieces = 0;
        for l in &lines {
            if cancel.is_cancelled() {
                return Err(Error::cancelled());
            }
            // Where a vertical rule meets it from above, a row's cells without side walls part.
            let mut cuts = vec![l.a, l.b];
            cuts.extend(down.iter().filter(|v| v.at > l.a + 3.0 && v.at < l.b - 3.0 && v.a < l.at - 6.0 && v.b >= l.at - 2.5).map(|v| v.at));
            cuts.sort_by(f32::total_cmp);
            let row = cuts.len() > 2;
            let met = row || l.b - l.a > FULL * width || down.iter().any(|v| ((v.at - l.a).abs() < 3.0 || (v.at - l.b).abs() < 3.0) && v.a < l.at + 3.0 && v.b > l.at - 3.0);
            pieces += cuts.len() - 1;
            if pieces > MAX_PIECES {
                break;
            }
            for w in cuts.windows(2) {
                self.line(Rule { at: l.at, a: w[0], b: w[1] }, row, if met { Found::Box } else { Found::Line }, &lines, width);
            }
        }
        Ok(())
    }

    fn line(&mut self, r: Rule, row: bool, from: Found, lines: &[Rule], width: f32) {
        let (p, line) = (self.page, self.page.line);
        let Rule { at: y, a, b } = r;
        // A side of boxes, one or a row of them (a number's, a digit to each).
        let side = |edge: fn(&Rect) -> f32| self.used.iter().filter(|f| (y - edge(f)).abs() < 2.0).map(|f| (f.x1.min(b) - f.x0.max(a)).max(0.0)).sum::<f32>() >= 0.85 * (b - a);
        if b - a < 18.0 || side(|f| f.y0) || side(|f| f.y1) {
            return;
        }
        let up = lines.iter().filter(|l| l.at < y - 1.2 && l.a < b - 2.0 && l.b > a + 2.0).map(|l| l.at).fold(f32::NEG_INFINITY, f32::max);
        let top = (y - line.max(11.0)).max(up);
        // A row of boxes to tick, its rule the row's own.
        let ticks = row && self.ticks.iter().map(Rect::center).any(|t| t.x > a && t.x < b && t.y > up && t.y < y);
        if y - up < 8.0 || ticks {
            return;
        }
        let along = |t: &Word| t.b.x1 > a + 1.0 && t.b.x0 < b - 1.0;
        let on: Vec<&Word> = p.words.iter().filter(|t| t.b.y1 > top + 2.0 && t.b.y0 < y - 3.0 && along(t)).collect();
        let left = p.words.iter().any(|t| (t.b.y1 - y).abs() < 0.8 * line && (-2.0..14.0).contains(&(a - t.b.x1)));
        let under = p.words.iter().any(|t| (0.0..0.6 * line).contains(&(t.b.y0 - y)) && t.b.x0 < b && t.b.x1 > a);
        let above = p.words.iter().any(|t| t.b.y1 <= top + 2.5 && t.b.y0 >= up - 2.0 && top - t.b.y1 < 1.6 * line && along(t));
        let full = b - a > FULL * width;
        if let Some(last) = on.iter().max_by(|s, t| s.b.x1.total_cmp(&t.b.x1)) {
            // A heading underlined past its end, or a paragraph's last line over a rule, is no label.
            let n: usize = on.iter().map(|t| t.text.chars().count() + 1).sum();
            let first = on.iter().map(|t| t.b.x0).fold(f32::INFINITY, f32::min);
            let head = on.iter().map(|t| t.b.y0).fold(f32::INFINITY, f32::min);
            let paragraph: usize = p.words.iter().filter(|t| (0.0..0.5 * line).contains(&(head - t.b.y1)) && t.b.x0 < b && t.b.x1 > a).map(|t| t.text.chars().count()).sum();
            // A `$` on the line is where it starts.
            let says = on.iter().any(|t| t.text.chars().any(char::is_alphanumeric));
            if says && !asks(last) && (!row && first - a < 3.0 && b - last.b.x1 > 0.5 * (b - a) || n > 45 || n > 22 && paragraph > 30 || full) {
                return;
            }
        } else if !left && !under {
            let twin = lines.iter().any(|l| l.at != y && (l.at - y).abs() < 34.0 && (l.a - a).abs() < 3.0 && (l.b - b).abs() < 3.0);
            if !(above && y - up < if full { 40.0 } else { 70.0 }) && (!twin || full) {
                return;
            }
        } else if !left && full && !above {
            return;
        }
        for (x0, x1) in gaps(a, b, on.iter().map(|t| (t.b.x0, t.b.x1)).collect()) {
            if x1 - x0 >= 18.0 {
                self.text(x0, top, x1, y, from);
            }
        }
    }
}

/// The blanks of page `page` (0-based), in reading order. None on a page of drawings, or one that
/// draws no boxes, lines or squares.
pub fn blanks(doc: &Document, page: usize, cancel: &CancelToken) -> Result<Vec<Blank>> {
    if cancel.is_cancelled() {
        return Err(Error::cancelled());
    }
    let (mut tp, mut content) = doc.styled_page(page)?;
    let turn = Turn::of(&tp);
    turn.apply(&mut tp, &mut content);
    if tp.words.len() > MAX_WORDS {
        return Ok(Vec::new());
    }
    let mut read = Page::read(&tp);
    let (mut across, mut down) = (Vec::new(), Vec::new());
    if content.rules.len() <= MAX_RULES {
        // What of them is on the page.
        let (w, h) = (tp.size.w, tp.size.h);
        for r in content.rules.iter().filter(|r| r.x0 <= w && r.x1 >= 0.0 && r.y0 <= h && r.y1 >= 0.0) {
            let r = Rect::new(r.x0.max(0.0), r.y0.max(0.0), r.x1.min(w), r.y1.min(h));
            if r.width() >= r.height() {
                across.push(Rule { at: r.center().y, a: r.x0, b: r.x1 });
            } else {
                down.push(Rule { at: r.center().x, a: r.y0, b: r.y1 });
            }
        }
    }
    let mut f = Finder { page: &read, out: Vec::new(), used: Vec::new(), ticks: read.ticks.clone() };
    f.runs();
    f.cells(tp.size, &across, &down);
    f.lines(tp.size.w, &across, &down, cancel)?;
    f.out.extend(read.ticks.iter().map(|t| (*t, true, Found::Box)));
    let (mut used, mut ticks) = (std::mem::take(&mut f.used), std::mem::take(&mut f.ticks));
    // One place, found twice.
    let mut kept: Vec<(Rect, bool, Found)> = Vec::new();
    for (r, tick, from) in f.out {
        if kept.len() < MAX_BLANKS && r.width() > 0.0 && r.height() > 0.0 && !kept.iter().any(|(k, ..)| overlap(&r, k) > 0.6 * r.area().min(k.area())) {
            kept.push((r, tick, from));
        }
    }
    // A right-to-left page reads, and is named, as a left-to-right one in a mirror.
    let (rtl, w) = (read.rtl(), tp.size.w);
    if rtl {
        let words = read.words.iter_mut().map(|w| &mut w.b);
        for b in words.chain(&mut used).chain(&mut ticks).chain(kept.iter_mut().map(|k| &mut k.0)) {
            *b = mirrored(b, w);
        }
    }
    let all: Vec<Rect> = kept.iter().map(|k| k.0).collect();
    Ok(in_rows(kept, |k| k.0)
        .into_iter()
        .map(|(r, tick, from)| {
            let kind = if tick { BlankKind::Checkbox } else if r.height() > 3.0 * read.line.max(9.0) { BlankKind::Multiline } else { BlankKind::Text };
            let label = read.label(&r, tick, from != Found::Box, &used, &ticks, &all);
            Blank { page, rect: turn.back(if rtl { mirrored(&r, w) } else { r }), kind, label, turn: turn.degrees() }
        })
        .collect())
}

/// `blanks` as fields to add to a form that has `fields` already: named by their labels, drawn
/// with no frame of their own, those where a field is left out. `rotate` is each page's `/Rotate`.
#[cfg(feature = "edit")]
pub fn blank_fields(blanks: &[Blank], fields: &[reader_ops::edit::forms::FormField], rotate: &[i32]) -> Vec<reader_ops::edit::form_author::FieldSpec> {
    use reader_ops::edit::form_author::{FieldKindSpec, FieldSpec, WidgetLook};
    // A field's name holds its parents', `Address.Street`'s `Address`.
    let mut names: std::collections::HashSet<String> = fields.iter().flat_map(|f| f.name.match_indices('.').map(|(i, _)| f.name[..i].to_string()).chain([f.name.clone()])).collect();
    // The number the next blank of a name tries first.
    let mut next: std::collections::HashMap<String, usize> = Default::default();
    let taken = |b: &Blank| {
        fields.iter().flat_map(|f| &f.widgets).filter(|w| w.page == Some(b.page)).any(|w| {
            let [x0, y0, x1, y1] = w.rect.map(|v| v as f32);
            let r = Rect::new(x0, y0, x1, y1);
            overlap(&r, &b.rect) > 0.3 * r.area().min(b.rect.area())
        })
    };
    blanks
        .iter()
        .filter(|b| !taken(b))
        .map(|b| {
            // A dot in a name makes it another field's child.
            let words: Vec<&str> = b.label.split(|c: char| c == '.' || c.is_whitespace() || c.is_control()).filter(|w| !w.is_empty()).collect();
            let base: String = if words.is_empty() { "Field".into() } else { words.join(" ").chars().take(60).collect::<String>().trim_end().into() };
            let n = next.entry(base.clone()).or_insert(1);
            let name = loop {
                let name = if *n == 1 { base.clone() } else { format!("{base} {n}") };
                *n += 1;
                if names.insert(name.clone()) {
                    break name;
                }
            };
            let height = if b.turn % 180 == 0 { b.rect.height() } else { b.rect.width() };
            let size = match b.kind {
                BlankKind::Multiline => 10.0,
                _ => (height as f64 * 0.7).clamp(5.0, 11.0).round(),
            };
            // A widget turns with its page; its words stay as the page's are.
            let turned = (rotate.get(b.page).copied().unwrap_or(0) - b.turn).rem_euclid(360);
            FieldSpec {
                name,
                label: (!b.label.is_empty()).then(|| b.label.clone()),
                page: b.page,
                rect: [b.rect.x0, b.rect.y0, b.rect.x1, b.rect.y1].map(f64::from),
                kind: match b.kind {
                    BlankKind::Checkbox => FieldKindSpec::Check { on_state: "Yes".into(), checked: false, style: Default::default() },
                    k => FieldKindSpec::Text { multiline: k == BlankKind::Multiline, password: false, comb: false, max_len: None, default: None },
                },
                read_only: false,
                required: false,
                hidden: false,
                no_export: false,
                look: WidgetLook { border_color: None, background: None, border_width: 0.0, font_size: size, rotate: turned, ..Default::default() },
            }
        })
        .collect()
}
