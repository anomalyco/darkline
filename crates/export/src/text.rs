//! Plain text: paragraphs from the document model, or a page's lines as they are.

use crate::model::{Block, plain};
use crate::Options;
use reader_core::{Document, TextPage};
use std::collections::HashSet;

/// A document's words, for telling a word broken at a line's end from a compound ("single-race"):
/// those of the pages export takes its measures from, read as export reads them.
#[derive(Clone, Debug, Default)]
pub struct Vocabulary(pub(crate) HashSet<String>);

impl Vocabulary {
    /// `doc`'s, from a sample of its pages (all of a short one).
    pub fn sample(doc: &Document) -> Vocabulary {
        let mut words = HashSet::new();
        for p in crate::sample_pages(doc.page_count()) {
            if let Ok(tp) = doc.text_page(p) {
                for l in &tp.lines {
                    crate::doc::add_words(&mut words, &tp.chars[l.chars.clone()].iter().map(|c| c.c).collect::<String>());
                }
            }
        }
        Vocabulary(words)
    }
}

/// A page's lines in order, one per line, a word broken by a hyphen at a line's end joined
/// on the first line (as `pdftotext` does): the hyphen goes when the next line starts in
/// lower case, unless it's the word's own, as export decides it: the document's `vocab` or the
/// page spells the word with it and not without, or its second half makes compounds.
pub fn lines_text(tp: &TextPage, vocab: &Vocabulary) -> String {
    let chars = |l: &reader_core::TextLine| tp.chars[l.chars.clone()].iter().map(|c| c.c);
    let drawn_shy = |c: &reader_core::TextChar| {
        let [a, b, ..] = c.quad.points;
        (b.x - a.x).hypot(b.y - a.y) > 0.15 * c.size
    };
    let lines: Vec<&reader_core::TextLine> = tp.lines.iter().filter(|l| chars(l).any(|c| !c.is_whitespace())).collect();
    let broken = |a: &reader_core::TextLine, b: &reader_core::TextLine| {
        let mut it = chars(a).rev().filter(|c| !c.is_whitespace());
        matches!(it.next(), Some('-' | '\u{2010}' | '\u{00AD}')) && it.next().is_some_and(char::is_alphabetic) && chars(b).find(|c| !c.is_whitespace()).is_some_and(char::is_lowercase)
    };
    // Most pages have no broken word and no soft hyphen: their text as it is.
    if !lines.windows(2).any(|w| broken(w[0], w[1])) && !tp.chars.iter().any(|c| c.c == '\u{00AD}') {
        return tp.text();
    }
    // The page's own words with the document's.
    let page = tp.text();
    let mut own = HashSet::new();
    for l in page.lines() {
        crate::doc::add_words(&mut own, l);
    }
    let has = |w: &str| vocab.0.contains(w) || own.contains(w);
    let mut out = String::with_capacity(page.len() + 16);
    // Characters of the next line already written (its first word, joined to this line's end).
    let mut skip = 0usize;
    for (i, l) in lines.iter().enumerate() {
        // A line that was only the joined word leaves nothing.
        let start = out.len();
        if i > 0 && !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        let line_chars = &tp.chars[l.chars.clone()];
        let last_vis = line_chars.iter().rposition(|c| !c.c.is_whitespace());
        let mut cs = line_chars.iter().enumerate().skip(skip).peekable();
        if skip > 0 {
            while cs.next_if(|(_, c)| c.c.is_whitespace()).is_some() {}
        }
        for (idx, c) in cs {
            if c.c == '\u{00AD}' && Some(idx) != last_vis {
                continue;
            }
            out.push(c.c);
        }
        while out.ends_with(char::is_whitespace) && out.len() > start {
            out.pop();
        }
        skip = 0;
        let trailing_drawn = last_vis.map(|k| &line_chars[k]).is_some_and(|c| c.c == '\u{00AD}' && drawn_shy(c));
        if let Some(next) = lines.get(i + 1)
            && broken(l, next)
        {
            let stem_start = out.rfind(char::is_whitespace).map_or(0, |k| k + 1);
            let hy = out.chars().last().map_or(0, char::len_utf8);
            let stem = out[stem_start..out.len() - hy].to_string();
            let next_chars = &tp.chars[next.chars.clone()];
            let next_last_vis = next_chars.iter().rposition(|c| !c.c.is_whitespace());
            let lead = next_chars.iter().take_while(|c| c.c.is_whitespace()).count();
            let right_slice: Vec<(usize, &reader_core::TextChar)> = next_chars
                .iter()
                .enumerate()
                .skip(lead)
                .take_while(|(_, c)| !c.c.is_whitespace())
                .collect();
            let right_clean: String = right_slice
                .iter()
                .filter_map(|&(idx, c)| if c.c == '\u{00AD}' && Some(idx) != next_last_vis { None } else { Some(c.c) })
                .collect();
            let token: String = right_clean.trim_end_matches(|c: char| !c.is_alphanumeric()).to_lowercase();
            let keep = crate::doc::compound_hyphen_in(&stem, &token, has);
            let soft = out.ends_with('\u{AD}');
            if !keep || soft {
                out.truncate(out.len() - hy);
            }
            if keep && soft && trailing_drawn {
                out.push('-');
            }
            out.push_str(&right_clean);
            skip = lead + right_slice.len();
        } else if out.ends_with('\u{AD}') {
            out.pop();
            if trailing_drawn {
                out.push('-');
            }
        }
    }
    out
}

/// The document model as plain text.
pub(crate) fn write(blocks: &[Block], opts: &Options) -> String {
    let mut out = String::new();
    let mut first_page = true;
    let sep = |out: &mut String| {
        if !out.is_empty() && !out.ends_with("\n\n") && !out.ends_with('\x0c') {
            out.push_str(if out.ends_with('\n') { "\n" } else { "\n\n" });
        }
    };
    for b in blocks {
        match b {
            Block::Page { .. } => {
                if opts.page_breaks && !first_page {
                    while out.ends_with('\n') {
                        out.pop();
                    }
                    out.push_str("\n\x0c");
                }
                first_page = false;
                continue;
            }
            Block::Figure { .. } => continue,
            _ => sep(&mut out),
        }
        match b {
            Block::Title(t) | Block::Heading { text: t, .. } | Block::Para(t) | Block::Caption(t) => out.push_str(plain(t).trim()),
            Block::List { ordered, items } => {
                for (k, (depth, n, t)) in items.iter().enumerate() {
                    if k > 0 {
                        out.push('\n');
                    }
                    out.push_str(&"  ".repeat(*depth as usize));
                    match (ordered, n) {
                        (true, Some(n)) => out.push_str(&format!("{n}. ")),
                        _ => out.push_str("- "),
                    }
                    out.push_str(plain(t).trim());
                }
            }
            Block::Code(lines) => out.push_str(&lines.join("\n")),
            Block::Table { rows, .. } => out.push_str(&rows.iter().map(|r| r.join("\t")).collect::<Vec<_>>().join("\n")),
            Block::Footnote { mark, text, .. } => {
                if !mark.is_empty() {
                    out.push_str(mark);
                    out.push(' ');
                }
                out.push_str(plain(text).trim());
            }
            Block::Figure { .. } | Block::Page { .. } => {}
        }
        out.push('\n');
    }
    while out.ends_with("\n\n") {
        out.pop();
    }
    out
}
