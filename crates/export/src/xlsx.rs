//! Excel (.xlsx): the flow's tables as worksheets, through rust_xlsxwriter. A sheet per table (the
//! default), per page, or one for the document; a table that runs on over the next page joined
//! into one; numbers written as numbers, column by column, and what only looks like one (an ID, a
//! postcode, a date) kept as text.

use crate::model::{Block, CellSpan, plain};
use crate::{Flow, Options, Pass, Sheets};
use reader_core::{CancelToken, Document, Error, ErrorKind, Result};
use rust_xlsxwriter::{Format, Note, Workbook, XlsxError};

/// Excel's most characters in a cell.
const MAX_CELL: usize = 32_767;
/// Columns are as wide as their longest cell, between these (in characters).
const MIN_WIDTH: usize = 4;
const MAX_WIDTH: usize = 60;
/// Footnote marks stripped from a number cell (and kept as its note).
const FOOTNOTE_MARKS: &str = "*†‡§¶ᵃᵇᶜᵈᵉ¹²³⁴⁵⁶⁷⁸⁹⁰";
/// Minus signs accepted before a number or currency sign.
const MINUS_SIGNS: [char; 3] = ['-', '\u{2212}', '\u{2013}'];

/// A table of the flow: its first page (0-based), the pages it runs over, header rows and rows.
struct Table {
    page: usize,
    last: usize,
    header_rows: usize,
    rows: Vec<Vec<String>>,
    /// Cells over several rows or columns, and the columns' shares of its width (its first page's).
    spans: Vec<CellSpan>,
    widths: Vec<f32>,
}

/// An .xlsx of the flow's tables (or, with none, its paragraphs, one a row). Returns the file,
/// the tables written (with the pages they span) and the characters of text written.
pub(crate) fn write(flow: &Flow, doc: &Document, pass: &Pass, opts: &Options, cancel: &CancelToken) -> Result<(Vec<u8>, usize, usize)> {
    let tables = tables(flow, opts.sheets != Sheets::Page);
    let mark = document_mark(&tables)
        .or_else(|| pass.sampled_table_mark())
        .or_else(|| {
            let (dot, comma) = flow_prose_votes(flow);
            (dot != comma).then_some(if dot > comma { '.' } else { ',' })
        })
        .or_else(|| pass.sampled_prose_mark())
        .or_else(|| lang_mark(doc.info().lang.as_deref()));
    let mut wb = Workbook::new();
    let bold = Format::new().set_bold();
    let plain_format = Format::new();
    let text_format = Format::new().set_num_format("@");
    let mut chars = 0;
    let x = |e: XlsxError| Error::new(ErrorKind::Io, e.to_string());
    if tables.is_empty() {
        let ws = wb.add_worksheet().set_name("Text").map_err(x)?;
        let mut r = 0;
        for b in &flow.blocks {
            let text = match &b.block {
                Block::Title(t) | Block::Heading { text: t, .. } | Block::Para(t) | Block::Caption(t) | Block::Footnote { text: t, .. } => plain(t),
                Block::List { items, .. } => items.iter().map(|(_, _, t)| plain(t)).collect::<Vec<_>>().join("\n"),
                Block::Code(lines) => lines.join("\n"),
                _ => continue,
            };
            let text = clean(&text);
            if text.trim().is_empty() {
                continue;
            }
            chars += text.chars().count();
            ws.write_string(r, 0, &text).map_err(x)?;
            r += 1;
        }
        ws.set_column_width(0, 100).map_err(x)?;
    }
    let mut k = 0;
    let mut i = 0;
    while i < tables.len() {
        if cancel.is_cancelled() {
            return Err(Error::cancelled());
        }
        // The tables this sheet holds.
        let take = match opts.sheets {
            Sheets::Table => 1,
            Sheets::Page => tables[i..].iter().take_while(|t| t.page == tables[i].page).count(),
            Sheets::Document => tables.len(),
        };
        let group = &tables[i..i + take];
        let name = match opts.sheets {
            Sheets::Table => {
                k = if i > 0 && tables[i - 1].page == group[0].page { k + 1 } else { 1 };
                format!("p{}-t{k}", group[0].page + 1)
            }
            Sheets::Page => format!("p{}", group[0].page + 1),
            Sheets::Document => "Tables".into(),
        };
        let ws = wb.add_worksheet().set_name(&name).map_err(x)?;
        let mut widths: Vec<usize> = Vec::new();
        let mut r = 0u32;
        for t in group {
            if r > 0 {
                r += 1; // A blank row between tables.
            }
            let first = r;
            let n = t.rows.iter().map(|row| row.len()).max().unwrap_or(0);
            // No overlapping merges, however the table's page spans were carried over.
            let spans = crate::tables::sanitize_spans(t.rows.len(), n, t.spans.clone());
            let fallback = mark.or_else(|| table_integer_mark(t));
            let kinds: Vec<Vec<Cell>> = (0..n).map(|c| column(t, c, fallback)).collect();
            // Cells over several rows or columns merged (their text written into the first), and
            // columns at least their share of the page's width (a hundred characters' worth).
            for s in &spans {
                let f = if s.row < t.header_rows { &bold } else { &plain_format };
                ws.merge_range(first + s.row as u32, s.col as u16, first + (s.row + s.rows - 1) as u32, (s.col + s.cols - 1) as u16, "", f).map_err(x)?;
            }
            if widths.len() < n {
                widths.resize(n, MIN_WIDTH);
            }
            if t.widths.len() == n {
                for (c, share) in t.widths.iter().enumerate() {
                    widths[c] = widths[c].max(((share * 100.0).round() as usize).clamp(MIN_WIDTH, MAX_WIDTH));
                }
            }
            // Empty and covered cells written too, blank in their column's format (Excel leaves out a
            // cell with neither): a reader going by the cells' order, not their references, keeps
            // each value in its column (attention's Table 3: its "(A)" row's values moved left).
            let blanks: Vec<Format> = kinds
                .iter()
                .map(|k| k.iter().find_map(|c| if let Cell::Number { format, .. } = c { Some(Format::new().set_num_format(format)) } else { None }).unwrap_or_else(|| text_format.clone()))
                .collect();
            for (j, row) in t.rows.iter().enumerate() {
                for c in 0..n {
                    let text = row.get(c).map(|s| clean(s.trim())).unwrap_or_default();
                    if text.is_empty() {
                        ws.write_blank(r, c as u16, if j < t.header_rows { &bold } else { &blanks[c] }).map_err(x)?;
                        continue;
                    }
                    chars += text.chars().count();
                    let (rr, cc) = (r, c as u16);
                    // A cell over several columns widens none of them.
                    if !spans.iter().any(|s| s.row == j && s.col == c && s.cols > 1) {
                        widths[c] = widths[c].max(text.chars().count().min(MAX_WIDTH));
                    }
                    if j < t.header_rows {
                        ws.write_string_with_format(rr, cc, &text, &bold).map_err(x)?;
                        continue;
                    }
                    match &kinds[c][j - t.header_rows] {
                        Cell::Number { value, format, marker } => {
                            ws.write_number_with_format(rr, cc, *value, &Format::new().set_num_format(format)).map_err(x)?;
                            if let Some(m) = marker {
                                ws.insert_note(rr, cc, &Note::new(format!("Marked {m} in the document: {text}")).set_author("PDF")).map_err(x)?;
                            }
                        }
                        Cell::Text => {
                            ws.write_string(rr, cc, &text).map_err(x)?;
                        }
                    }
                }
                r += 1;
            }
            // A table on its own sheet: its header rows stay in view, and filter it.
            if opts.sheets == Sheets::Table && n > 0 && t.header_rows > 0 && t.header_rows < t.rows.len() {
                ws.set_freeze_panes(first + t.header_rows as u32, 0).map_err(x)?;
                ws.autofilter(first + t.header_rows as u32 - 1, 0, r - 1, (n - 1) as u16).map_err(x)?;
            }
        }
        for (c, w) in widths.iter().enumerate() {
            ws.set_column_width(c as u16, (*w + 2) as f64).map_err(x)?;
        }
        i += take;
    }
    if cancel.is_cancelled() {
        return Err(Error::cancelled());
    }
    let bytes = wb.save_to_buffer().map_err(x)?;
    Ok((bytes, tables.len(), chars))
}

fn strip_continued(s: &str) -> &str {
    let t = s.trim();
    for suffix in ["(continued)", "(cont.)", "(cont'd)", "(cont)"] {
        if let Some(n) = t.len().checked_sub(suffix.len())
            && let Some(rest) = t.get(..n)
            && t[n..].eq_ignore_ascii_case(suffix)
        {
            return rest.trim_end();
        }
    }
    t
}

fn same_heading(old: &[String], head: &[String]) -> bool {
    old == head
        || (old.len() > 1
            && old.len() == head.len()
            && old[1..] == head[1..]
            && strip_continued(&old[0]).to_lowercase() == strip_continued(&head[0]).to_lowercase())
}

// A page can start with data, even all words ("West", "Pending"). Only split
// on a heading we recognise: another table's on the preceding page, or a
// different section with the same column labels ("Added" then "Reduced").
fn new_section(previous: &[Table], last: &Table, rows: &[Vec<String>]) -> bool {
    let (old, head) = (&last.rows[0], &rows[0]);
    let has_alpha = |cell: &String| cell.chars().any(char::is_alphabetic);
    if last.header_rows != 1 || same_heading(old, head) || !head.iter().all(has_alpha) {
        return false;
    }
    if previous.iter().rev().take_while(|t| t.last == last.last).any(|t| t.header_rows == 1 && t.rows[0] == *head)
        && !last.rows[1..].iter().chain(&rows[1..]).any(|r| r == head)
    {
        return true;
    }
    head.len() >= 3
        && old.len() == head.len()
        && has_alpha(&old[0])
        && old[1..] == head[1..]
        && !last.rows[1..].iter().chain(&rows[1..]).any(|r| r.get(1..) == Some(&old[1..]))
}

/// The flow's tables in order; with `join`, one that runs on over the next page joined to it, its
/// header rows dropped when they repeat the first's. It runs on when it's as wide and starts the
/// next page, with nothing before it there but a caption labelled as the first's ("Table 5 –
/// Entries … (continued)" after "Table 5 – Entries …").
fn tables(flow: &Flow, join: bool) -> Vec<Table> {
    let mut out: Vec<Table> = Vec::new();
    // Since the last table: something other than page starts and its continuation's caption.
    let mut between = true;
    let mut last_bounds = None;
    // The caption just before the last table began, and the last caption seen.
    let (mut caption, mut seen): (Option<String>, Option<String>) = (None, None);
    let label = |t: &str| t.split_whitespace().take(2).collect::<Vec<_>>().join(" ");
    for b in &flow.blocks {
        match &b.block {
            Block::Page { .. } => {}
            Block::Caption(t) if !between && caption.as_deref().is_some_and(|c| label(c) == label(&plain(t))) => {
                seen = Some(plain(t));
                continue;
            }
            Block::Table { rows, header_rows, spans, widths, .. } if !rows.is_empty() => {
                let page = b.region.map(|r| r.0).or_else(|| b.source.first().map(|s| s.page)).unwrap_or(0);
                let width = rows.iter().map(|r| r.len()).max().unwrap_or(0);
                // With side-by-side tables, the last table on one page and the first
                // on the next can have the same column count but occupy opposite sides.
                let bounds = b.region.map(|(_, r)| (r.x0, r.x1));
                let disjoint = last_bounds.zip(bounds).is_some_and(|((a, b), (x, y))| b <= x || y <= a);
                last_bounds = bounds;
                let runs_on = join && !between && !disjoint && out.split_last().is_some_and(|(t, previous)| {
                    t.last + 1 == page && t.rows.iter().map(|r| r.len()).max().unwrap_or(0) == width
                        && !(t.header_rows == 0 && *header_rows > 0)
                        && (*header_rows != 1 || !new_section(previous, t, rows))
                });
                if runs_on && let Some(t) = out.last_mut() {
                    let repeats = *header_rows > 0
                        && rows.len() > *header_rows
                        && t.rows.len() >= *header_rows
                        && (rows[..*header_rows] == t.rows[..*header_rows]
                            || (*header_rows == 1 && t.header_rows == 1 && same_heading(&t.rows[0], &rows[0])));
                    let skip = if repeats { *header_rows } else { 0 };
                    let at = t.rows.len();
                    t.spans.extend(spans.iter().filter(|s| s.row >= skip).map(|s| CellSpan { row: s.row - skip + at, ..*s }));
                    t.rows.extend(rows.iter().skip(skip).cloned());
                    t.last = page;
                    seen = None;
                } else {
                    out.push(Table { page, last: page, header_rows: (*header_rows).min(rows.len()), rows: rows.clone(), spans: spans.clone(), widths: widths.clone() });
                    caption = seen.take();
                }
                between = false;
                continue;
            }
            Block::Caption(t) => seen = Some(plain(t)),
            _ => seen = None,
        }
        if !matches!(b.block, Block::Page { .. }) {
            between = true;
        }
    }
    out
}

/// What a body cell holds.
#[derive(Clone, Debug, PartialEq)]
enum Cell {
    Text,
    /// A number, its Excel format, and the footnote mark it carried.
    Number { value: f64, format: String, marker: Option<String> },
}

/// The decimal mark most of the document's numbers use, when they say ('.' or ',').
fn document_mark(tables: &[Table]) -> Option<char> {
    let (mut dot, mut comma) = (0, 0);
    for t in tables {
        for r in t.rows.iter().skip(t.header_rows) {
            for c in r {
                match vote(c) {
                    Some('.') => dot += 1,
                    Some(',') => comma += 1,
                    _ => {}
                }
            }
        }
    }
    (dot != comma).then_some(if dot > comma { '.' } else { ',' })
}

/// The decimal mark a PDF's catalog `/Lang` tag implies, when it unambiguously names one
/// (comma for German, French, Italian, ...; dot for English, Japanese, Chinese, Korean, and
/// Swiss tags, which group with an apostrophe and write decimals with a dot).
fn lang_mark(lang: Option<&str>) -> Option<char> {
    let tag = lang?.trim();
    let mut parts = tag.split(['-', '_']);
    let primary = parts.next()?.to_ascii_lowercase();
    if primary.len() < 2 || !primary.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    let mut region = None;
    for sub in parts {
        if sub.len() == 1 {
            break;
        }
        if sub.len() == 4 && sub.bytes().all(|b| b.is_ascii_alphabetic()) {
            continue;
        }
        if (sub.len() == 2 && sub.bytes().all(|b| b.is_ascii_alphabetic()))
            || (sub.len() == 3 && sub.bytes().all(|b| b.is_ascii_digit()))
        {
            region = Some(sub.to_ascii_lowercase());
            break;
        }
    }
    if matches!(region.as_deref(), Some("ch" | "li")) {
        return Some('.');
    }
    match primary.as_str() {
        "es" => match region.as_deref() {
            Some("mx" | "us" | "gt" | "hn" | "ni" | "pa" | "pr" | "do" | "sv") => Some('.'),
            Some("419") => None,
            _ => Some(','),
        },
        "en" => match region.as_deref() {
            Some(
                "de" | "at" | "fr" | "it" | "es" | "pt" | "nl" | "be" | "pl" | "se" | "dk" | "no" | "fi" | "cz"
                | "sk" | "hu" | "ro" | "bg" | "hr" | "rs" | "si" | "ua" | "ru" | "gr" | "tr" | "br" | "ar" | "cl"
                | "co" | "id" | "vn" | "150",
            ) => None,
            _ => Some('.'),
        },
        "de" | "fr" | "it" | "pt" | "nl" | "pl" | "sv" | "da" | "nb" | "nn" | "no" | "fi" | "cs" | "sk" | "hu" | "ro"
        | "bg" | "hr" | "sr" | "sl" | "uk" | "ru" | "el" | "tr" | "id" | "vi" => Some(','),
        "ja" | "zh" | "ko" => Some('.'),
        _ => None,
    }
}

/// A number's affixes, stripped from its borrowed core: sign, accounting parentheses, outer
/// currency (with whether it came before the core), percent sign and footnote mark.
struct Affixes<'a> {
    core: &'a str,
    negative: bool,
    parens: bool,
    currency: Option<(char, bool)>,
    percent: bool,
    marker: Option<&'a str>,
}

/// Strip a number's footnote mark, leading minus, outer currency, accounting parentheses (with
/// an inner currency), a minus after a leading currency and a trailing percent sign (only when no
/// currency sign is present). None when `s` is empty.
fn strip_affixes(s: &str) -> Option<Affixes<'_>> {
    let orig = s.trim();
    if orig.is_empty() {
        return None;
    }
    let mut t = orig;
    // A footnote mark after it: "12.5*", "12.5†", "12.5ᵃ".
    let mut marker = None;
    let ends = |t: &str| t.chars().last().is_some_and(|c| FOOTNOTE_MARKS.contains(c));
    if ends(t) && t.chars().count() > 1 {
        let cut = t.char_indices().rev().take_while(|(_, c)| FOOTNOTE_MARKS.contains(*c)).last().map(|(i, _)| i)?;
        marker = Some(&orig[cut..]);
        t = orig[..cut].trim_end();
    }
    let mut negative = false;
    let mut parens = false;
    let mut currency = None;
    // A leading minus before the currency sign or number: "-$12", "-12".
    if let Some(rest) = t.strip_prefix(MINUS_SIGNS) {
        negative = true;
        t = rest.trim_start();
    }
    // An outer currency sign before or after parentheses or a plain number: "$12", "12 $".
    if let Some((sym, before, rest)) = strip_currency(t) {
        currency = Some((sym, before));
        t = rest;
    }
    // Accounting parentheses, stripped at most once and never over a leading minus.
    if !negative && let Some(inner) = t.strip_prefix('(').and_then(|r| r.strip_suffix(')')) {
        negative = true;
        parens = true;
        t = inner.trim();
        if currency.is_none() && let Some((sym, before, rest)) = strip_currency(t) {
            currency = Some((sym, before));
            t = rest;
        }
    }
    // A minus after a leading currency sign: "$-12".
    if !negative
        && matches!(currency, Some((_, true)))
        && let Some(rest) = t.strip_prefix(MINUS_SIGNS)
    {
        negative = true;
        t = rest.trim_start();
    }
    let percent = currency.is_none() && t.ends_with('%');
    if percent {
        t = t[..t.len() - 1].trim_end();
    }
    Some(Affixes { core: t, negative, parens, currency, percent, marker })
}

/// A number's core after outer parentheses, sign, currency sign, spacing, footnote mark and
/// percent sign, plus whether it carried a percent sign and a currency sign. None when what is
/// left isn't digits and decimal separators.
fn numeric_core(s: &str) -> Option<(&str, bool, bool)> {
    let a = strip_affixes(s)?;
    if a.core.is_empty() || !a.core.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'.' | b',')) {
        return None;
    }
    Some((a.core, a.percent, a.currency.is_some()))
}

/// A cell like `14.261` or `-5.556`: one dot three-digit group, which could be either a
/// decimal or dot thousands grouping.
fn is_ambiguous_dot_triple(s: &str) -> bool {
    let Some((core, percent, _)) = numeric_core(s) else { return false };
    if percent {
        return false;
    }
    let Some((int, frac)) = core.split_once('.') else { return false };
    !int.is_empty() && int.len() <= 3 && int.bytes().all(|b| b.is_ascii_digit()) && !int.starts_with('0')
        && frac.len() == 3 && frac.bytes().all(|b| b.is_ascii_digit())
}

/// A cell like `14,261`: one comma three-digit group.
fn is_ambiguous_comma_triple(s: &str) -> bool {
    let Some((core, percent, _)) = numeric_core(s) else { return false };
    if percent {
        return false;
    }
    let Some((int, frac)) = core.split_once(',') else { return false };
    !int.is_empty() && int.len() <= 3 && int.bytes().all(|b| b.is_ascii_digit()) && !int.starts_with('0')
        && frac.len() == 3 && frac.bytes().all(|b| b.is_ascii_digit())
}

/// A non-zero integer below 1,000 standing alone (`270`, `-185`).
fn is_nonzero_short_integer(s: &str) -> bool {
    let Some((core, percent, _)) = numeric_core(s) else { return false };
    !percent && !core.is_empty() && core.len() <= 3 && core.bytes().all(|b| b.is_ascii_digit()) && !core.starts_with('0')
}

/// An ungrouped integer of four or more digits (`1000`, `2025`).
fn is_long_bare_integer(s: &str) -> bool {
    let Some((core, percent, _)) = numeric_core(s) else { return false };
    !percent && core.len() >= 4 && core.bytes().all(|b| b.is_ascii_digit()) && !core.starts_with('0')
}

/// The comma decimal mark a table implies when all its values are integers: a column mixing
/// `14.261`-style groups with a non-zero integer below 1,000 in the same column can only be
/// dot-thousands-grouped when the table has no explicit decimal vote.
fn table_integer_mark(t: &Table) -> Option<char> {
    if t.rows.iter().skip(t.header_rows).any(|r| r.iter().any(|c| vote(c).is_some() || is_ambiguous_comma_triple(c))) {
        return None;
    }
    let n = t.rows.iter().map(Vec::len).max().unwrap_or(0);
    (0..n).find_map(|c| {
        let (mut triples, mut ints, mut long) = (false, false, false);
        for s in t.rows.iter().skip(t.header_rows).filter_map(|r| r.get(c)) {
            triples |= is_ambiguous_dot_triple(s);
            ints |= is_nonzero_short_integer(s);
            long |= is_long_bare_integer(s);
        }
        (triples && ints && !long).then_some(',')
    })
}

/// Trim sentence punctuation around a prose token, keeping tight currency+parentheses tokens
/// like `€(1.234,50)` or `(1.234,50)€` intact and stripping only unmatched outer brackets.
fn trim_prose_token(s: &str) -> &str {
    fn is_punct(c: char) -> bool {
        matches!(c, '.' | ',' | ';' | ':' | '!' | '?')
    }
    fn pair(first: char, last: char) -> bool {
        matches!(
            (first, last),
            ('(', ')') | ('[', ']') | ('{', '}') | ('"', '"') | ('\'', '\'') | ('“', '”') | ('‘', '’') | ('«', '»')
        )
    }
    fn opener_mate(c: char) -> Option<char> {
        match c {
            '(' => Some(')'),
            '[' => Some(']'),
            '{' => Some('}'),
            '"' => Some('"'),
            '\'' => Some('\''),
            '“' => Some('”'),
            '‘' => Some('’'),
            '«' => Some('»'),
            _ => None,
        }
    }
    fn closer_mate(c: char) -> Option<char> {
        match c {
            ')' => Some('('),
            ']' => Some('['),
            '}' => Some('{'),
            '"' => Some('"'),
            '\'' => Some('\''),
            '”' => Some('“'),
            '’' => Some('‘'),
            '»' => Some('«'),
            _ => None,
        }
    }
    let mut t = s.trim();
    loop {
        let before = t.len();
        t = t.trim_start_matches(is_punct).trim_end_matches(is_punct);
        if let (Some(first), Some(last)) = (t.chars().next(), t.chars().last()) {
            if t.chars().count() > 1 && pair(first, last) {
                t = &t[first.len_utf8()..t.len() - last.len_utf8()];
                continue;
            }
            let first_len = first.len_utf8();
            if let Some(closing) = opener_mate(first)
                && !t[first_len..].contains(closing)
            {
                t = &t[first_len..];
                continue;
            }
            let last_len = last.len_utf8();
            if let Some(opening) = closer_mate(last)
                && !t[..t.len() - last_len].contains(opening)
            {
                t = &t[..t.len() - last_len];
                continue;
            }
        }
        if t.len() == before {
            break;
        }
    }
    t
}

fn is_currency_token(s: &str) -> bool {
    matches!(s, "$" | "€" | "£" | "¥")
}

/// Whether a prose token is unmistakably a number in one decimal convention: marked with a
/// percent or currency sign, a leading-zero decimal (`0.5`, `0,635`), or a multi-separator
/// number (`1.234,56`, `1,234,567`). Section numbers (`3.2`) and dates (`31.12.2024`) don't
/// qualify.
fn is_high_confidence_number(s: &str, marked: bool) -> bool {
    let Some((core, percent, currency)) = numeric_core(s) else { return false };
    if marked || percent || currency {
        return true;
    }
    if core.starts_with("0.") || core.starts_with("0,") {
        return true;
    }
    core.chars().filter(|c| matches!(c, '.' | ',')).count() >= 2
}

/// Decimal-mark votes of unambiguous numbers in prose, by convention.
fn prose_votes(text: &str) -> (usize, usize) {
    let tokens: Vec<(&str, &str)> = text.split_whitespace().map(|r| (r, trim_prose_token(r))).collect();
    let (mut dot, mut comma) = (0, 0);
    let mut count = |v: Option<char>| match v {
        Some('.') => dot += 1,
        Some(',') => comma += 1,
        _ => {}
    };
    let mut i = 0;
    while i < tokens.len() {
        let (raw, t) = tokens[i];
        if t.is_empty() {
            i += 1;
            continue;
        }
        let next = tokens.get(i + 1).map_or("", |&(_, n)| n);
        // A detached currency sign belongs to the number after it.
        if is_currency_token(t) && !next.is_empty() {
            if is_high_confidence_number(next, true) {
                count(vote(next));
            }
            i += 2;
            continue;
        }
        let trailing_mark = numeric_core(t).is_some()
            && (next == "%" || (is_currency_token(next) && !raw.ends_with([',', ';', ':', '.'])));
        if is_high_confidence_number(t, trailing_mark) {
            count(vote(t));
        }
        i += if trailing_mark { 2 } else { 1 };
    }
    (dot, comma)
}

/// Decimal-mark votes of the flow's prose blocks (headings, paragraphs, captions, footnotes,
/// list items), not its tables.
fn flow_prose_votes(flow: &Flow) -> (usize, usize) {
    let (mut dot, mut comma) = (0, 0);
    for b in &flow.blocks {
        let mut add = |text: &str| {
            let (d, c) = prose_votes(text);
            dot += d;
            comma += c;
        };
        match &b.block {
            Block::Title(t) | Block::Heading { text: t, .. } | Block::Para(t) | Block::Caption(t) | Block::Footnote { text: t, .. } => add(&plain(t)),
            Block::List { items, .. } => {
                for (_, _, t) in items {
                    add(&plain(t));
                }
            }
            _ => {}
        }
    }
    (dot, comma)
}

/// The decimal marks a sample of the document's pages shows: its tables' explicit votes and
/// its prose's, separately, when either leans one way.
pub(crate) fn sampled_marks(drafts: &[crate::page::PageDraft]) -> (Option<char>, Option<char>) {
    let (mut td, mut tc) = (0, 0);
    let (mut pd, mut pc) = (0, 0);
    for d in drafts {
        for item in &d.items {
            match item {
                crate::page::Item::Table { rows, header_rows, .. } => {
                    for r in rows.iter().skip(*header_rows) {
                        for c in r {
                            match vote(c) {
                                Some('.') => td += 1,
                                Some(',') => tc += 1,
                                _ => {}
                            }
                        }
                    }
                }
                crate::page::Item::Lines(lines) => {
                    for l in lines {
                        let (dot, comma) = prose_votes(&l.text);
                        pd += dot;
                        pc += comma;
                    }
                }
                _ => {}
            }
        }
    }
    (
        (td != tc).then_some(if td > tc { '.' } else { ',' }),
        (pd != pc).then_some(if pd > pc { '.' } else { ',' }),
    )
}

/// The decimal mark a number says it uses: "1,234.5" and "12.5" say '.', "1.234,5" and "12,5"
/// say ','; "1,234" could be either, and says nothing. Only values `number()` accepts can vote.
fn vote(s: &str) -> Option<char> {
    match (number(s, '.').is_some(), number(s, ',').is_some()) {
        (true, false) => Some('.'),
        (false, true) => Some(','),
        _ => None,
    }
}

/// A string's outer currency symbol (one at most): prefix or suffix, with the rest trimmed.
fn strip_currency(s: &str) -> Option<(char, bool, &str)> {
    for sym in ['$', '€', '£', '¥'] {
        if let Some(rest) = s.strip_prefix(sym) {
            return Some((sym, true, rest.trim_start()));
        }
        if let Some(rest) = s.strip_suffix(sym) {
            return Some((sym, false, rest.trim_end()));
        }
    }
    None
}

/// A column's body cells: numbers where the column reads as numbers in its decimal mark (its
/// own, else the document's, else '.').
fn column(t: &Table, c: usize, doc: Option<char>) -> Vec<Cell> {
    let body: Vec<&str> = t.rows.iter().skip(t.header_rows).map(|r| r.get(c).map(String::as_str).unwrap_or("")).collect();
    let (mut dot, mut comma) = (0, 0);
    for s in &body {
        match vote(s) {
            Some('.') => dot += 1,
            Some(',') => comma += 1,
            _ => {}
        }
    }
    let mark = if dot != comma { if dot > comma { '.' } else { ',' } } else { doc.unwrap_or('.') };
    body.iter().map(|s| number(s, mark).unwrap_or(Cell::Text)).collect()
}

/// `s` as a number in decimal mark `mark`, with its format: thousands separators, a minus sign
/// or parentheses, a percent sign, a currency sign before or after, and a footnote mark after
/// (stripped). None for anything else: words, dates, codes with leading zeros, more digits than a
/// number keeps (16 or more).
fn number(s: &str, mark: char) -> Option<Cell> {
    let a = strip_affixes(s)?;
    let t = a.core;
    let (int, frac) = match t.rfind(mark) {
        Some(p) => (&t[..p], Some(&t[p + mark.len_utf8()..])),
        None => (t, None),
    };
    if frac.is_some_and(|f| f.is_empty() || !f.chars().all(|c| c.is_ascii_digit())) {
        return None;
    }
    // The integer part: digits, grouped in threes by one separator (not the decimal mark).
    let groups: Vec<&str> = int.split(|c: char| !c.is_ascii_digit()).collect();
    let seps: Vec<char> = int.chars().filter(|c| !c.is_ascii_digit()).collect();
    if int.is_empty() || groups.iter().any(|g| g.is_empty()) {
        return None;
    }
    let grouped = !seps.is_empty();
    if grouped {
        let sep = seps[0];
        if sep == mark || !seps.iter().all(|&c| c == sep) || ![',', '.', ' ', '\u{a0}', '\u{202f}', '\''].contains(&sep) || groups[0].len() > 3 || groups[1..].iter().any(|g| g.len() != 3) {
            return None;
        }
    }
    let digits: String = groups.concat();
    // Leading zeros are a code's (an ID, a postcode), not a number's.
    if digits.len() > 1 && digits.starts_with('0') {
        return None;
    }
    let frac = frac.unwrap_or("");
    if (digits.trim_start_matches('0').len() + frac.len()) > 15 {
        return None;
    }
    let mut value: f64 = format!("{digits}.{}", if frac.is_empty() { "0" } else { frac }).parse().ok()?;
    if a.negative && value != 0.0 {
        value = -value;
    }
    let places = if frac.is_empty() { String::new() } else { format!(".{}", "0".repeat(frac.len())) };
    let base = format!("{}0{places}", if grouped { "#,##" } else { "" });
    let mut format = if a.percent {
        value /= 100.0;
        format!("0{places}%")
    } else {
        base
    };
    if let Some((sym, before)) = a.currency {
        format = if before { format!("\"{sym}\"{format}") } else { format!("{format}\" {sym}\"") };
    }
    if a.parens {
        format = format!("{format};({format})");
    }
    Some(Cell::Number { value, format, marker: a.marker.map(str::to_string) })
}

/// Text for a cell: no control characters (Excel won't open a file with them), at most Excel's
/// length.
fn clean(s: &str) -> String {
    let t: String = s.chars().filter(|c| !c.is_control() || *c == '\n' || *c == '\t').collect();
    if t.chars().count() > MAX_CELL { t.chars().take(MAX_CELL).collect() } else { t }
}
