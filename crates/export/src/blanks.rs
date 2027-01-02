//! The blanks of a form that has no fields: cells and boxes left empty, lines to write on (ruled,
//! or typed as underscores or dots) and squares to tick, each with the words that name it. From
//! the page's ruling lines and text alone, as its tables are found.

use crate::page::{Turn, in_rows, is_rtl};
use crate::tables::cluster;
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
/// The most characters of a page's text read.
const MAX_CHARS: usize = 200_000;
/// The most work finding a page's blanks (rules, words, boxes and labels).
const MAX_BLANK_OPS: usize = 2_000_000;
/// Larger pages overflow f32 midpoints, areas and cluster sums.
const MAX_PAGE_PT: f32 = 1e6;
/// A glyph's tick box in points: smaller is noise, larger is not a tick.
const TICK_MIN: f32 = 3.0;
const TICK_MAX: f32 = 24.0;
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

fn finite_rect(r: &Rect) -> bool {
    r.x0.is_finite() && r.y0.is_finite() && r.x1.is_finite() && r.y1.is_finite()
}

fn wide_enough(r: &Rect) -> bool {
    // Checked in f64 with strict inequality to match form_author::valid_rect after f64::from.
    finite_rect(r) && f64::from(r.x1) - f64::from(r.x0) > 0.01 && f64::from(r.y1) - f64::from(r.y0) > 0.01
}

/// `r` clipped to the page, when it is finite and strictly wider than 0.01 points each way.
fn clamp_rect(r: &Rect, w: f32, h: f32) -> Option<Rect> {
    if !finite_rect(r) {
        return None;
    }
    let r = Rect::new(r.x0.max(0.0), r.y0.max(0.0), r.x1.min(w), r.y1.min(h));
    wide_enough(&r).then_some(r)
}

fn tick_rect(r: &Rect, w: f32, h: f32) -> Option<Rect> {
    let r = clamp_rect(r, w, h)?;
    ((TICK_MIN..=TICK_MAX).contains(&r.width()) && (TICK_MIN..=TICK_MAX).contains(&r.height())).then_some(r)
}

/// Per-page op budget and periodic cancellation check, as the table scans keep.
struct Work<'a> {
    cancel: &'a CancelToken,
    ops: usize,
}

impl<'a> Work<'a> {
    fn new(cancel: &'a CancelToken) -> Self {
        Self { cancel, ops: 0 }
    }

    fn tick(&mut self) -> Result<bool> {
        let prev = self.ops;
        self.ops = self.ops.saturating_add(1);
        if (prev == 0 || (self.ops >> 10) != (prev >> 10)) && self.cancel.is_cancelled() {
            return Err(Error::cancelled());
        }
        Ok(self.ops <= MAX_BLANK_OPS)
    }

    fn work(&mut self, work: usize) -> Result<bool> {
        let prev = self.ops;
        self.ops = self.ops.saturating_add(work.max(1));
        if (prev == 0 || (self.ops >> 10) != (prev >> 10)) && self.cancel.is_cancelled() {
            return Err(Error::cancelled());
        }
        Ok(self.ops <= MAX_BLANK_OPS)
    }

    fn over(&self) -> bool {
        self.ops > MAX_BLANK_OPS
    }
}

struct Labels<'a> {
    cells: &'a [Rect],
    ticks: &'a [Rect],
    blanks: &'a [Rect],
}

impl Page {
    /// Most of its words run right to left.
    fn rtl(&self) -> bool {
        2 * self.words.iter().filter(|w| w.text.chars().any(is_rtl)).count() > self.words.len()
    }

    fn read(tp: &TextPage, work: &mut Work<'_>) -> Result<Option<Page>> {
        let (w, h) = (tp.size.w, tp.size.h);
        let (mut words, mut runs, mut ticks) = (Vec::new(), Vec::new(), Vec::new());
        for tw in &tp.words {
            if !work.tick()? {
                return Ok(None);
            }
            let Some(cs) = tp.chars.get(tw.chars.clone()) else { continue };
            if cs.is_empty() {
                continue;
            }
            let span = |r: std::ops::Range<usize>| cs[r].iter().fold(Rect::EMPTY, |b, c| b.union(&c.quad.bbox()));
            let mut from = 0;
            let mut k = 0;
            while k < cs.len() {
                if !work.tick()? {
                    return Ok(None);
                }
                let c = cs[k].c;
                let mut end = k + 1;
                if is_box(c) {
                    if let Some(t) = tick_rect(&span(k..end), w, h) {
                        ticks.push(t);
                        if ticks.len() > MAX_PIECES {
                            return Ok(None);
                        }
                    }
                } else {
                    while matches!(c, '_' | '.' | '…') && end < cs.len() && cs[end].c == c {
                        end += 1;
                    }
                    if end - k < if c == '.' { 8 } else { 3 } || !matches!(c, '_' | '.' | '…') {
                        k = end;
                        continue;
                    }
                    if let Some(r) = clamp_rect(&span(k..end), w, h) {
                        runs.push((r, c));
                        if runs.len() > MAX_PIECES {
                            return Ok(None);
                        }
                    }
                }
                if from < k {
                    let b = span(from..k);
                    if finite_rect(&b) {
                        words.push(Word { text: cs[from..k].iter().map(|c| c.c).collect(), b });
                        if words.len() > MAX_WORDS {
                            return Ok(None);
                        }
                    }
                }
                (from, k) = (end, end);
            }
            if from < cs.len() {
                let b = span(from..cs.len());
                if finite_rect(&b) {
                    words.push(Word { text: cs[from..cs.len()].iter().map(|c| c.c).collect(), b });
                    if words.len() > MAX_WORDS {
                        return Ok(None);
                    }
                }
            }
            if words.len() > MAX_WORDS || runs.len() > MAX_PIECES || ticks.len() > MAX_PIECES {
                return Ok(None);
            }
        }
        let mut heights: Vec<f32> = words.iter().map(|w| w.b.height()).filter(|h| h.is_finite()).collect();
        heights.sort_by(f32::total_cmp);
        let line = heights.get(heights.len() / 2).copied().unwrap_or(11.0).clamp(5.0, 30.0);
        // A run broken in two words goes on as one.
        runs.sort_by(|a, b| a.0.y1.round().total_cmp(&b.0.y1.round()).then(a.0.x0.total_cmp(&b.0.x0)));
        let mut joined: Vec<(Rect, char)> = Vec::new();
        for (r, c) in runs {
            if !work.tick()? {
                return Ok(None);
            }
            match joined.last_mut() {
                Some((l, k)) if *k == c && (l.y1 - r.y1).abs() < 2.0 && r.x0 - l.x1 < 4.0 => *l = l.union(&r),
                _ => {
                    joined.push((r, c));
                    if joined.len() > MAX_PIECES {
                        return Ok(None);
                    }
                }
            }
        }
        Ok(Some(Page { words, runs: joined, ticks, line }))
    }

    /// The words that name `r`: a text blank's before it on its line, else over it, the nearest up
    /// its column (a table's heading); a tick's after it, or before it where its row's words come
    /// first (`Yes ☐ No ☐`). Those of its own cell of `cells`, or of the cell before an empty
    /// one, else the page's.
    fn label(&self, r: &Rect, tick: bool, alone: bool, labels: &Labels<'_>, work: &mut Work<'_>) -> Result<String> {
        let label = self.label_in(r, tick, alone, labels, work)?;
        if label.is_empty() && !labels.cells.is_empty() {
            let bare = Labels { cells: &[], ticks: labels.ticks, blanks: labels.blanks };
            self.label_in(r, tick, alone, &bare, work)
        } else {
            Ok(label)
        }
    }

    fn label_in(&self, r: &Rect, tick: bool, alone: bool, labels: &Labels<'_>, work: &mut Work<'_>) -> Result<String> {
        if !work.tick()? {
            return Ok(String::new());
        }
        let mid = r.center();
        let area = if tick { 2.0 * r.area() } else { 0.0 };
        let mut cell: Option<&Rect> = None;
        for c in labels.cells {
            if !work.tick()? {
                return Ok(String::new());
            }
            if c.area() > area && c.contains(mid) && cell.is_none_or(|b| c.area() < b.area()) {
                cell = Some(c);
            }
        }
        // The words of a cell, when they say something (a lone `*` doesn't).
        let held = |c: &Rect, work: &mut Work<'_>| -> Result<Option<Vec<&Word>>> {
            let mut words = Vec::new();
            for w in &self.words {
                if !work.tick()? {
                    return Ok(None);
                }
                if c.inflate(1.0, 1.0).contains(w.b.center()) {
                    words.push(w);
                }
            }
            Ok(words.iter().any(|w| w.text.chars().any(char::is_alphanumeric)).then_some(words))
        };
        let own = match cell {
            Some(c) => held(c, work)?,
            None => None,
        };
        if work.over() {
            return Ok(String::new());
        }
        if own.is_none()
            && !tick
            && let Some(c) = cell
        {
            let mut adjacent = None;
            for l in labels.cells {
                if !work.tick()? {
                    return Ok(String::new());
                }
                if (l.x1 - c.x0).abs() < 3.0 && l.y0 < mid.y && l.y1 > mid.y {
                    adjacent = Some(l);
                    break;
                }
            }
            if let Some(l) = adjacent {
                let words = held(l, work)?;
                if work.over() {
                    return Ok(String::new());
                }
                if let Some(words) = words {
                    return Ok(named(&in_rows(words, |w| w.b)));
                }
            }
        }
        let all: Vec<&Word> = match own {
            Some(words) => words,
            None => {
                let mut all = Vec::with_capacity(self.words.len());
                for w in &self.words {
                    if !work.tick()? {
                        return Ok(String::new());
                    }
                    all.push(w);
                }
                all
            }
        };
        let stops = if tick { labels.ticks } else { labels.blanks };
        let half = |r: &Rect| 0.35 * r.height().min(2.0 * self.line);
        // The words on `r`'s line next to it, up to a gap or another blank.
        let beside = |r: &Rect, back: bool, reach: f32, work: &mut Work<'_>| -> Result<Vec<&Word>> {
            let mid = r.center().y;
            let on = |b: &Rect| b.y0 < mid + half(r) && b.y1 > mid - half(r);
            let mut stop = if back { f32::NEG_INFINITY } else { f32::INFINITY };
            for t in stops {
                if !work.tick()? {
                    return Ok(Vec::new());
                }
                if on(t) && if back { t.x1 <= r.x0 + 1.0 } else { t.x0 >= r.x1 - 1.0 } {
                    let edge = if back { t.x1 } else { t.x0 };
                    stop = if back { stop.max(edge) } else { stop.min(edge) };
                }
            }
            let mut near: Vec<&Word> = Vec::new();
            for w in &all {
                if !work.tick()? {
                    return Ok(Vec::new());
                }
                if on(&w.b) && if back { w.b.x1 <= r.x0 + 1.0 && w.b.x0 >= stop - 1.0 } else { w.b.x0 >= r.x1 - 1.0 && w.b.x1 <= stop + 1.0 } {
                    near.push(w);
                }
            }
            near.sort_by(|a, b| a.b.x0.total_cmp(&b.b.x0));
            if back {
                near.reverse();
            }
            let mut at = if back { r.x0 } else { r.x1 };
            let mut out: Vec<&Word> = Vec::new();
            for w in near {
                if !work.tick()? {
                    return Ok(Vec::new());
                }
                let gap = if back { at - w.b.x1 } else { w.b.x0 - at };
                if gap > if out.is_empty() { reach } else { 0.9 * self.line } || out.len() == 14 {
                    break;
                }
                out.push(w);
                at = if back { w.b.x0 } else { w.b.x1 };
            }
            Ok(out)
        };
        // A label of two lines reads down them.
        let read = |words: Vec<&Word>, work: &mut Work<'_>| -> Result<String> {
            if !work.work(words.len())? {
                return Ok(String::new());
            }
            Ok(named(&in_rows(words, |w| w.b)))
        };
        if tick {
            let reach = 3.0 * self.line;
            let row_half = half(r);
            let (mut first, mut last) = (*r, *r);
            for t in labels.ticks {
                if !work.tick()? {
                    return Ok(String::new());
                }
                if (t.center().y - mid.y).abs() < row_half && cell.is_none_or(|c| c.contains(t.center())) {
                    if t.x0 < first.x0 {
                        first = *t;
                    }
                    if t.x0 > last.x0 {
                        last = *t;
                    }
                }
            }
            let before = beside(&first, true, reach, work)?;
            if work.over() {
                return Ok(String::new());
            }
            let after = beside(&first, false, reach, work)?;
            if work.over() {
                return Ok(String::new());
            }
            let after_last = beside(&last, false, reach, work)?;
            if work.over() {
                return Ok(String::new());
            }
            let words_first = match (!before.is_empty(), !after_last.is_empty()) {
                (true, false) => true,
                (false, true) => false,
                _ => match (before.first(), after.first()) {
                    (Some(b), _) if is_yes(&b.text) => true,
                    (_, Some(a)) if is_yes(&a.text) => false,
                    (Some(b), _) => !asks(b) && after_last.is_empty(),
                    _ => false,
                },
            };
            for back in [words_first, !words_first] {
                if !work.tick()? {
                    return Ok(String::new());
                }
                let words = beside(r, back, reach, work)?;
                if work.over() {
                    return Ok(String::new());
                }
                let l = read(words, work)?;
                if work.over() {
                    return Ok(String::new());
                }
                if !l.is_empty() {
                    return Ok(l);
                }
            }
        }
        let before = if tick {
            String::new()
        } else {
            let words = beside(r, true, 4.0 * self.line, work)?;
            if work.over() {
                return Ok(String::new());
            }
            read(words, work)?
        };
        if work.over() {
            return Ok(String::new());
        }
        if !before.is_empty() {
            return Ok(before);
        }
        // The whole of the words of a row, those past the blank's ends too, that reach over or
        // under it.
        let across = |w: &Word| w.b.x1 > r.x0 && w.b.x0 < r.x1;
        let row = |near: &dyn Fn(&Word) -> bool, work: &mut Work<'_>| -> Result<Vec<&Word>> {
            let mut row: Vec<&Word> = Vec::new();
            for w in &all {
                if !work.tick()? {
                    return Ok(Vec::new());
                }
                if near(w) {
                    row.push(w);
                }
            }
            if !work.work(row.len())? {
                return Ok(Vec::new());
            }
            row.sort_by(|a, b| a.b.x0.total_cmp(&b.b.x0));
            Ok(row.chunk_by(|a, b| b.b.x0 - a.b.x1 < 0.9 * self.line).filter(|c| c.iter().any(|w| across(w))).flatten().copied().collect())
        };
        let mut foot: Option<f32> = None;
        for w in &all {
            if !work.tick()? {
                return Ok(String::new());
            }
            if w.b.center().y < r.y0 + 1.0 && across(w) {
                foot = Some(foot.map_or(w.b.y1, |f| f.max(w.b.y1)));
            }
        }
        let mut over = Vec::new();
        if let Some(foot) = foot {
            over = row(&|w| (foot - w.b.y1).abs() < 0.5 * self.line, work)?;
            if work.over() {
                return Ok(String::new());
            }
        }
        let gap = foot.map_or(f32::INFINITY, |f| r.y0 - f);
        // Words right under a line that stands `alone`, with none right over it, are its own.
        if alone && gap > 0.7 * self.line {
            let mut head: Option<f32> = None;
            for w in &all {
                if !work.tick()? {
                    return Ok(String::new());
                }
                if w.b.center().y > r.y1 && w.b.y0 < r.y1 + 0.6 * self.line && across(w) {
                    head = Some(head.map_or(w.b.y0, |h| h.min(w.b.y0)));
                }
            }
            let mut under = String::new();
            if let Some(head) = head {
                let words = row(&|w| (head - w.b.y0).abs() < 0.5 * self.line, work)?;
                if work.over() {
                    return Ok(String::new());
                }
                if !work.work(words.len())? {
                    return Ok(String::new());
                }
                under = named(&words);
            }
            if work.over() {
                return Ok(String::new());
            }
            if !under.is_empty() {
                return Ok(under);
            }
        }
        if !work.work(over.len())? {
            return Ok(String::new());
        }
        Ok(named(&over))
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
    all.trim_matches(|c: char| c.is_whitespace() || matches!(c, ':' | '*' | '.' | '_' | '\u{061F}' | '\u{FF1A}' | '\u{FF1F}' | '\u{E000}'..='\u{F8FF}')).to_string()
}

/// "Yes" in the app's languages: it comes first of its pair, so it says which side a row's words are.
fn is_yes(w: &str) -> bool {
    // Not the one a question quotes (`If "YES",`).
    let w = w.trim_matches(|c: char| c.is_whitespace() || matches!(c, ':' | '.' | '*' | '/' | '\u{061F}' | '\u{FF1A}' | '\u{FF1F}' | '\u{E000}'..='\u{F8FF}')).to_lowercase();
    ["yes", "ja", "oui", "sí", "sì", "sim", "да", "evet", "ya", "はい", "예", "是", "نعم", "हाँ"].contains(&w.as_str())
}

fn nearest(v: &[f32], x: f32) -> usize {
    let i = v.partition_point(|&a| a < x);
    if i == v.len() || i > 0 && x - v[i - 1] < v[i] - x { i - 1 } else { i }
}

/// Overlapping rules on one line merged into one, so no side is counted twice.
fn merge_rules(rules: &[Rule], work: &mut Work<'_>) -> Result<Vec<Rule>> {
    if rules.is_empty() {
        return Ok(Vec::new());
    }
    if !work.work(rules.len())? {
        return Ok(Vec::new());
    }
    let ats = cluster(rules.iter().map(|r| r.at).collect(), 1.6);
    let mut groups: Vec<Vec<Rule>> = vec![Vec::new(); ats.len()];
    for r in rules {
        if !work.tick()? {
            return Ok(Vec::new());
        }
        let i = nearest(&ats, r.at);
        groups[i].push(Rule { at: ats[i], a: r.a, b: r.b });
    }
    let mut out = Vec::new();
    for mut group in groups {
        if !work.work(group.len())? {
            return Ok(Vec::new());
        }
        group.sort_by(|x, y| x.a.total_cmp(&y.a));
        let mut merged: Vec<Rule> = Vec::new();
        for r in group {
            if !work.tick()? {
                return Ok(Vec::new());
            }
            match merged.last_mut() {
                Some(l) if r.a <= l.b + 1.5 => l.b = l.b.max(r.b),
                _ => merged.push(r),
            }
        }
        out.extend(merged);
    }
    Ok(out)
}

/// The closed boxes the rules draw, each the smallest: a table's cells, a frame, a square.
fn boxes(across: &[Rule], down: &[Rule], work: &mut Work<'_>) -> Result<Vec<Rect>> {
    let across = merge_rules(across, work)?;
    let down = merge_rules(down, work)?;
    if work.over() {
        return Ok(Vec::new());
    }
    let xs = cluster(down.iter().map(|r| r.at).chain(across.iter().flat_map(|r| [r.a, r.b])).collect(), 1.6);
    let ys = cluster(across.iter().map(|r| r.at).chain(down.iter().flat_map(|r| [r.a, r.b])).collect(), 1.6);
    if xs.len() < 2 || ys.len() < 2 {
        return Ok(Vec::new());
    }
    let grid = (xs.len() - 1).saturating_mul(ys.len() - 1);
    if grid > MAX_GRID {
        return Ok(Vec::new());
    }
    let (nx, ny) = (xs.len() - 1, ys.len() - 1);
    // How much of each side of the grid's squares a rule draws.
    let (mut left, mut top) = (vec![0.0f32; (nx + 1) * ny], vec![0.0f32; nx * (ny + 1)]);
    for r in &down {
        if !work.tick()? {
            return Ok(Vec::new());
        }
        let i = nearest(&xs, r.at);
        for j in ys.partition_point(|&y| y < r.a - 2.0).saturating_sub(1)..ny {
            if !work.tick()? {
                return Ok(Vec::new());
            }
            if ys[j] > r.b {
                break;
            }
            left[i * ny + j] += ((r.b + 1.0).min(ys[j + 1]) - (r.a - 1.0).max(ys[j])).max(0.0);
        }
    }
    for r in &across {
        if !work.tick()? {
            return Ok(Vec::new());
        }
        let j = nearest(&ys, r.at);
        for i in xs.partition_point(|&x| x < r.a - 2.0).saturating_sub(1)..nx {
            if !work.tick()? {
                return Ok(Vec::new());
            }
            if xs[i] > r.b {
                break;
            }
            top[j * nx + i] += ((r.b + 1.0).min(xs[i + 1]) - (r.a - 1.0).max(xs[i])).max(0.0);
        }
    }
    let mut seen = vec![false; nx * ny];
    let mut out = Vec::new();
    for start in 0..nx * ny {
        if !work.tick()? {
            return Ok(Vec::new());
        }
        if std::mem::replace(&mut seen[start], true) {
            continue;
        }
        let (mut todo, mut n, mut open) = (vec![start], 0, false);
        let (mut i0, mut i1, mut j0, mut j1) = (nx, 0, ny, 0);
        while let Some(at) = todo.pop() {
            if !work.tick()? {
                return Ok(Vec::new());
            }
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
    Ok(out)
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
    w.text.ends_with([':', '?', '*', '\u{061F}', '\u{FF1A}', '\u{FF1F}'])
}

struct Finder<'a> {
    page: &'a Page,
    size: reader_core::Size,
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

    fn runs(&mut self, work: &mut Work<'_>) -> Result<()> {
        let p = self.page;
        for (r, c) in &p.runs {
            if !work.tick()? {
                return Ok(());
            }
            // A contents page's dots lead to a number.
            let mut leads = false;
            if *c != '_' {
                for w in &p.words {
                    if !work.tick()? {
                        return Ok(());
                    }
                    if (w.b.y1 - r.y1).abs() < 3.0 && (0.0..30.0).contains(&(w.b.x0 - r.x1)) && w.text.chars().all(|c| c.is_ascii_digit() || c == '.') {
                        leads = true;
                        break;
                    }
                }
            }
            if r.width() >= 12.0 && !leads {
                let y0 = (r.y1 - p.line.max(11.0) - 1.0).max(0.0);
                let y1 = r.y1.min(self.size.h);
                self.out.push((Rect::new(r.x0.max(0.0), y0, r.x1.min(self.size.w), y1), false, Found::Run));
            }
        }
        Ok(())
    }

    fn cells(&mut self, size: reader_core::Size, across: &[Rule], down: &[Rule], work: &mut Work<'_>) -> Result<()> {
        if !work.tick()? {
            return Ok(());
        }
        let (p, line) = (self.page, self.page.line);
        let square = |f: &Rect| (4.5..=16.0).contains(&f.width()) && (4.5..=16.0).contains(&f.height()) && f.width().max(f.height()) < 1.35 * f.width().min(f.height());
        let all = boxes(across, down, work)?;
        if work.over() {
            return Ok(());
        }
        if all.len() > MAX_PIECES {
            return Ok(());
        }
        let holds = |f: &Rect, work: &mut Work<'_>| -> Result<Option<Vec<&Word>>> {
            let mut out = Vec::new();
            for t in &p.words {
                if !work.tick()? {
                    return Ok(None);
                }
                if f.inflate(1.0, 1.0).contains(t.b.center()) {
                    out.push(t);
                }
            }
            Ok(Some(out))
        };
        let (squares, cells): (Vec<Rect>, Vec<Rect>) = all.into_iter().partition(square);
        self.used.extend(&squares);
        let mut tick_boxes = Vec::new();
        for f in squares {
            if !work.tick()? {
                return Ok(());
            }
            let inside = match holds(&f, work)? {
                Some(v) => v,
                None => return Ok(()),
            };
            if inside.is_empty() {
                tick_boxes.push(f);
            }
        }
        self.out.extend(tick_boxes.iter().map(|f| (*f, true, Found::Box)));
        self.ticks.extend(&tick_boxes);
        let mut held: Vec<Vec<&Word>> = Vec::with_capacity(cells.len());
        for f in &cells {
            if !work.tick()? {
                return Ok(());
            }
            let inside = match holds(f, work)? {
                Some(v) => v,
                None => return Ok(()),
            };
            held.push(inside);
        }
        let empty: Vec<Rect> = cells.iter().zip(&held).filter(|(_, inside)| inside.is_empty()).map(|(f, _)| *f).collect();
        for (f, inside) in cells.into_iter().zip(held) {
            if !work.tick()? {
                return Ok(());
            }
            let (w, h) = (f.width(), f.height());
            // The gap between two boxes, or the page's own frame.
            if w < 12.0 || h < 9.0 || h < 0.95 * line || w > 0.97 * size.w && h > 0.6 * size.h {
                continue;
            }
            self.used.push(f);
            let mut over_run = false;
            for (r, _, from) in &self.out {
                if !work.tick()? {
                    return Ok(());
                }
                if *from == Found::Run && overlap(&f, r) > 0.3 * r.area() {
                    over_run = true;
                    break;
                }
            }
            if over_run {
                continue;
            }
            // A cell of boxes to tick asks for nothing more.
            let mut ticks = false;
            for t in &self.ticks {
                if !work.tick()? {
                    return Ok(());
                }
                if f.contains(t.center()) {
                    ticks = true;
                    break;
                }
            }
            if inside.is_empty() {
                if !ticks {
                    self.text(f.x0 + 1.0, f.y0 + 1.0, f.x1 - 1.0, f.y1 - 1.0, Found::Box);
                }
                continue;
            }
            let mut b = Rect::EMPTY;
            for t in &inside {
                if !work.tick()? {
                    return Ok(());
                }
                b = b.union(&t.b);
            }
            let (below, right) = (f.y1 - b.y1, f.x1 - b.x1);
            let mut n = 0usize;
            let mut last: Option<&Word> = None;
            let mut all_symbols = true;
            for t in &inside {
                if !work.tick()? {
                    return Ok(());
                }
                n += t.text.chars().count();
                if last.is_none_or(|l| (t.b.y1.round(), t.b.x1) >= (l.b.y1.round(), l.b.x1)) {
                    last = Some(t);
                }
                if t.text.chars().any(char::is_alphanumeric) {
                    all_symbols = false;
                }
            }
            let asked = last.is_some_and(asks) || all_symbols;
            let mut rows_seen = std::collections::HashSet::new();
            for t in &inside {
                if !work.tick()? {
                    return Ok(());
                }
                if t.b.y0 > b.y0 + 0.6 * line {
                    rows_seen.insert(t.b.y0.round() as i32);
                }
            }
            let rows = 1 + rows_seen.len().min(1);
            if ticks {
                continue;
            }
            // The cell of a label whose blank is the empty one after it.
            let mut labels = false;
            for e in &empty {
                if !work.tick()? {
                    return Ok(());
                }
                if (e.x0 - f.x1).abs() < 3.0 && (e.y0 - f.y0).abs() < 3.0 && (e.y1 - f.y1).abs() < 3.0 {
                    labels = true;
                    break;
                }
            }
            if labels {
                continue;
            }
            if below >= (0.75 * line).max(9.0) && w >= 25.0 {
                self.text(f.x0 + 1.0, b.y1, f.x1 - 1.0, f.y1 - 1.0, Found::Box);
            } else if n <= 60 && (asked && right >= 40.0 && right >= 0.3 * w && h < 2.2 * line || rows == 2 && right >= 60.0 && right >= 0.4 * w && h < 3.4 * line) {
                self.text(b.x1 + 2.0, f.y0 + 1.0, f.x1 - 1.0, f.y1 - 1.0, Found::Box);
            }
        }
        Ok(())
    }

    /// Rules to write on: beside or under a label, or one under another.
    fn lines(&mut self, width: f32, across: &[Rule], down: &[Rule], work: &mut Work<'_>) -> Result<()> {
        let mut sorted = across.to_vec();
        sorted.sort_by(|x, y| x.at.round().total_cmp(&y.at.round()).then(x.a.total_cmp(&y.a)));
        let mut lines: Vec<Rule> = Vec::new();
        for r in sorted {
            if !work.tick()? {
                return Ok(());
            }
            match lines.last_mut() {
                Some(l) if (l.at - r.at).abs() < 1.0 && r.a - l.b < 1.5 => l.b = l.b.max(r.b),
                _ => lines.push(r),
            }
        }
        let mut pieces = 0usize;
        for l in &lines {
            if !work.tick()? {
                return Ok(());
            }
            // Where a vertical rule meets it from above, a row's cells without side walls part.
            let mut cuts = vec![l.a, l.b];
            for v in down {
                if !work.tick()? {
                    return Ok(());
                }
                if v.at > l.a + 3.0 && v.at < l.b - 3.0 && v.a < l.at - 6.0 && v.b >= l.at - 2.5 {
                    cuts.push(v.at);
                }
            }
            cuts.sort_by(f32::total_cmp);
            let row = cuts.len() > 2;
            let mut met = row || l.b - l.a > FULL * width;
            if !met {
                for v in down {
                    if !work.tick()? {
                        return Ok(());
                    }
                    if ((v.at - l.a).abs() < 3.0 || (v.at - l.b).abs() < 3.0) && v.a < l.at + 3.0 && v.b > l.at - 3.0 {
                        met = true;
                        break;
                    }
                }
            }
            pieces = pieces.saturating_add(cuts.len() - 1);
            if pieces > MAX_PIECES {
                break;
            }
            for w in cuts.windows(2) {
                if !work.tick()? {
                    return Ok(());
                }
                self.line(Rule { at: l.at, a: w[0], b: w[1] }, row, if met { Found::Box } else { Found::Line }, &lines, width, work)?;
            }
        }
        Ok(())
    }

    fn line(&mut self, r: Rule, row: bool, from: Found, lines: &[Rule], width: f32, work: &mut Work<'_>) -> Result<()> {
        let (p, line) = (self.page, self.page.line);
        let Rule { at: y, a, b } = r;
        // A side of boxes, one or a row of them (a number's, a digit to each).
        let side = |edge: fn(&Rect) -> f32, work: &mut Work<'_>| -> Result<bool> {
            let mut sum = 0.0f32;
            for f in &self.used {
                if !work.tick()? {
                    return Ok(false);
                }
                if (y - edge(f)).abs() < 2.0 {
                    sum += (f.x1.min(b) - f.x0.max(a)).max(0.0);
                }
            }
            Ok(sum >= 0.85 * (b - a))
        };
        if b - a < 18.0 || side(|f| f.y0, work)? {
            return Ok(());
        }
        if work.over() {
            return Ok(());
        }
        if side(|f| f.y1, work)? {
            return Ok(());
        }
        if work.over() {
            return Ok(());
        }
        let mut up = f32::NEG_INFINITY;
        for l in lines {
            if !work.tick()? {
                return Ok(());
            }
            if l.at < y - 1.2 && l.a < b - 2.0 && l.b > a + 2.0 {
                up = up.max(l.at);
            }
        }
        let top = (y - line.max(11.0)).max(up);
        // A row of boxes to tick, its rule the row's own.
        let mut ticks = false;
        if row {
            for t in &self.ticks {
                if !work.tick()? {
                    return Ok(());
                }
                let c = t.center();
                if c.x > a && c.x < b && c.y > up && c.y < y {
                    ticks = true;
                    break;
                }
            }
        }
        if y - up < 8.0 || ticks {
            return Ok(());
        }
        let along = |t: &Word| t.b.x1 > a + 1.0 && t.b.x0 < b - 1.0;
        let mut on: Vec<&Word> = Vec::new();
        for t in &p.words {
            if !work.tick()? {
                return Ok(());
            }
            if t.b.y1 > top + 2.0 && t.b.y0 < y - 3.0 && along(t) {
                on.push(t);
            }
        }
        let mut left = false;
        for t in &p.words {
            if !work.tick()? {
                return Ok(());
            }
            if (t.b.y1 - y).abs() < 0.8 * line && (-2.0..14.0).contains(&(a - t.b.x1)) {
                left = true;
                break;
            }
        }
        let mut under = false;
        for t in &p.words {
            if !work.tick()? {
                return Ok(());
            }
            if (0.0..0.6 * line).contains(&(t.b.y0 - y)) && t.b.x0 < b && t.b.x1 > a {
                under = true;
                break;
            }
        }
        let mut above = false;
        for t in &p.words {
            if !work.tick()? {
                return Ok(());
            }
            if t.b.y1 <= top + 2.5 && t.b.y0 >= up - 2.0 && top - t.b.y1 < 1.6 * line && along(t) {
                above = true;
                break;
            }
        }
        let full = b - a > FULL * width;
        if !on.is_empty() {
            let mut last = on[0];
            for t in &on[1..] {
                if !work.tick()? {
                    return Ok(());
                }
                if t.b.x1.total_cmp(&last.b.x1) != std::cmp::Ordering::Less {
                    last = t;
                }
            }
            // A heading underlined past its end, or a paragraph's last line over a rule, is no label.
            let mut n = 0usize;
            let mut first = f32::INFINITY;
            let mut head = f32::INFINITY;
            let mut says = false;
            for t in &on {
                if !work.tick()? {
                    return Ok(());
                }
                n += t.text.chars().count() + 1;
                first = first.min(t.b.x0);
                head = head.min(t.b.y0);
                says |= t.text.chars().any(char::is_alphanumeric);
            }
            let mut paragraph = 0usize;
            for t in &p.words {
                if !work.tick()? {
                    return Ok(());
                }
                if (0.0..0.5 * line).contains(&(head - t.b.y1)) && t.b.x0 < b && t.b.x1 > a {
                    paragraph += t.text.chars().count();
                }
            }
            // A `$` on the line is where it starts.
            if says && !asks(last) && (!row && first - a < 3.0 && b - last.b.x1 > 0.5 * (b - a) || n > 45 || n > 22 && paragraph > 30 || full) {
                return Ok(());
            }
        } else if !left && !under {
            let mut twin = false;
            for l in lines {
                if !work.tick()? {
                    return Ok(());
                }
                if l.at != y && (l.at - y).abs() < 34.0 && (l.a - a).abs() < 3.0 && (l.b - b).abs() < 3.0 {
                    twin = true;
                    break;
                }
            }
            if !(above && y - up < if full { 40.0 } else { 70.0 }) && (!twin || full) {
                return Ok(());
            }
        } else if !left && full && !above {
            return Ok(());
        }
        let mut spans = Vec::with_capacity(on.len());
        for t in &on {
            if !work.tick()? {
                return Ok(());
            }
            spans.push((t.b.x0, t.b.x1));
        }
        if !work.work(spans.len())? {
            return Ok(());
        }
        for (x0, x1) in gaps(a, b, spans) {
            if !work.tick()? {
                return Ok(());
            }
            if x1 - x0 >= 18.0 {
                self.text(x0, top, x1, y, from);
            }
        }
        Ok(())
    }
}

/// The blanks of page `page` (0-based), in reading order. None on a page of drawings, or one that
/// draws no boxes, lines or squares.
pub fn blanks(doc: &Document, page: usize, cancel: &CancelToken) -> Result<Vec<Blank>> {
    if cancel.is_cancelled() {
        return Err(Error::cancelled());
    }
    let (mut tp, mut content) = doc.styled_page(page)?;
    if !tp.size.w.is_finite() || !tp.size.h.is_finite() || tp.size.w <= 0.0 || tp.size.h <= 0.0 || tp.size.w > MAX_PAGE_PT || tp.size.h > MAX_PAGE_PT {
        return Ok(Vec::new());
    }
    if tp.words.len() > MAX_WORDS || tp.chars.len() > MAX_CHARS {
        return Ok(Vec::new());
    }
    let (orig_w, orig_h) = (tp.size.w, tp.size.h);
    let turn = Turn::of(&tp);
    turn.apply(&mut tp, &mut content);
    let mut work = Work::new(cancel);
    let Some(mut read) = Page::read(&tp, &mut work)? else {
        return Ok(Vec::new());
    };
    if read.words.len() > MAX_WORDS || read.runs.len() > MAX_PIECES || read.ticks.len() > MAX_PIECES {
        return Ok(Vec::new());
    }
    let (w, h) = (tp.size.w, tp.size.h);
    let (mut across, mut down) = (Vec::new(), Vec::new());
    if content.rules.len() <= MAX_RULES {
        // What of them is on the page.
        for r in content.rules.iter().filter(|r| finite_rect(r) && r.x0 <= w && r.x1 >= 0.0 && r.y0 <= h && r.y1 >= 0.0) {
            if !work.tick()? {
                return Ok(Vec::new());
            }
            let r = Rect::new(r.x0.max(0.0), r.y0.max(0.0), r.x1.min(w), r.y1.min(h));
            if r.width() <= 0.0 && r.height() <= 0.0 {
                continue;
            }
            if r.width() >= r.height() {
                across.push(Rule { at: r.center().y, a: r.x0, b: r.x1 });
            } else {
                down.push(Rule { at: r.center().x, a: r.y0, b: r.y1 });
            }
        }
    }
    // A right-to-left page reads, and is named, as a left-to-right one in a mirror.
    let rtl = read.rtl();
    if rtl {
        for word in &mut read.words {
            word.b = mirrored(&word.b, w);
        }
        for run in &mut read.runs {
            run.0 = mirrored(&run.0, w);
        }
        for tick in &mut read.ticks {
            *tick = mirrored(tick, w);
        }
        for r in &mut across {
            let (a, b) = (w - r.b, w - r.a);
            r.a = a;
            r.b = b;
        }
        for r in &mut down {
            r.at = w - r.at;
        }
    }
    let mut f = Finder { page: &read, size: tp.size, out: Vec::new(), used: Vec::new(), ticks: read.ticks.clone() };
    // Glyph ticks go first so a line or run found over one cannot drop it.
    f.out.extend(read.ticks.iter().map(|t| (*t, true, Found::Box)));
    f.runs(&mut work)?;
    if work.over() {
        return Ok(Vec::new());
    }
    f.cells(tp.size, &across, &down, &mut work)?;
    if work.over() {
        return Ok(Vec::new());
    }
    f.lines(tp.size.w, &across, &down, &mut work)?;
    if work.over() {
        return Ok(Vec::new());
    }
    let (used, ticks) = (std::mem::take(&mut f.used), std::mem::take(&mut f.ticks));
    // One place, found twice.
    let mut kept: Vec<(Rect, bool, Found)> = Vec::new();
    for (r, tick, from) in f.out {
        if kept.len() >= MAX_BLANKS {
            break;
        }
        if !work.tick()? {
            return Ok(Vec::new());
        }
        let Some(r) = clamp_rect(&r, w, h) else { continue };
        let mut dup = false;
        for (k, k_tick, _) in &kept {
            if !work.tick()? {
                return Ok(Vec::new());
            }
            // A small tick glyph must not swallow a larger overlapping text line or run.
            let basis = if !tick && *k_tick { r.area() } else { r.area().min(k.area()) };
            if overlap(&r, k) > 0.6 * basis {
                dup = true;
                break;
            }
        }
        if !dup {
            kept.push((r, tick, from));
        }
    }
    let all: Vec<Rect> = kept.iter().map(|k| k.0).collect();
    let labels = Labels { cells: &used, ticks: &ticks, blanks: &all };
    let mut out = Vec::with_capacity(kept.len());
    for (r, tick, from) in in_rows(kept, |k| k.0) {
        if !work.tick()? {
            return Ok(Vec::new());
        }
        let kind = if tick { BlankKind::Checkbox } else if r.height() > 3.0 * read.line.max(9.0) { BlankKind::Multiline } else { BlankKind::Text };
        let label = read.label(&r, tick, from != Found::Box, &labels, &mut work)?;
        if work.over() {
            return Ok(Vec::new());
        }
        let rect = turn.back(if rtl { mirrored(&r, w) } else { r });
        let Some(rect) = clamp_rect(&rect, orig_w, orig_h) else { continue };
        out.push(Blank { page, rect, kind, label, turn: turn.degrees() });
    }
    Ok(out)
}

/// `blanks` as fields to add to a form that has `fields` already: named by their labels, drawn
/// with no frame of their own, those where a field is left out. `rotate` is each page's `/Rotate`.
#[cfg(feature = "edit")]
pub fn blank_fields(
    blanks: &[Blank],
    fields: &[reader_ops::edit::forms::FormField],
    rotate: &std::collections::HashMap<usize, i32>,
) -> Vec<reader_ops::edit::form_author::FieldSpec> {
    use reader_ops::edit::form_author::{FieldKindSpec, FieldSpec, WidgetLook};
    // A field's name holds its parents', `Address.Street`'s `Address`.
    let mut names: std::collections::HashSet<String> = fields.iter().flat_map(|f| f.name.match_indices('.').map(|(i, _)| f.name[..i].to_string()).chain([f.name.clone()])).collect();
    // The number the next blank of a name tries first.
    let mut next: std::collections::HashMap<String, usize> = Default::default();
    let mut widgets: std::collections::HashMap<usize, Vec<Rect>> = Default::default();
    for f in fields {
        for w in &f.widgets {
            let Some(page) = w.page else { continue };
            if !w.is_visible() {
                continue;
            }
            let [x0, y0, x1, y1] = w.rect.map(|v| v as f32);
            let r = Rect::new(x0, y0, x1, y1);
            if !finite_rect(&r) || r.width() <= 0.0 || r.height() <= 0.0 {
                continue;
            }
            widgets.entry(page).or_default().push(r);
        }
    }
    let taken = |b: &Blank| {
        let area = b.rect.area();
        if area <= 0.0 {
            return false;
        }
        widgets.get(&b.page).is_some_and(|ws| ws.iter().any(|r| {
            let ov = overlap(r, &b.rect);
            ov > 0.3 * area && ov > 0.1 * r.area()
        }))
    };
    blanks
        .iter()
        .filter(|b| wide_enough(&b.rect) && !taken(b))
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
            let turned = (rotate.get(&b.page).copied().unwrap_or(0) - b.turn).rem_euclid(360);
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
