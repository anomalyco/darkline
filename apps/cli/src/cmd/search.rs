//! Finding text: `search` (one file, hits with highlight rectangles) and `grep` (many files,
//! line-oriented, grep-style).

use crate::Global;
use crate::input::{Input, expand};
use crate::out::{Fail, line, note, par_map, par_stream, print_json, rect, schema};
use clap::Args;
use reader_core::{SearchOptions, TextPage};
use regex::Regex;
use schemars::JsonSchema;
use serde::Serialize;

#[derive(Args, Debug)]
pub struct SearchArgs {
    /// The PDF to search, or `-` for stdin.
    pub file: String,
    /// Text to find. Whitespace matches any run of whitespace, including line breaks. With
    /// --regex, a regular expression (Rust syntax) over the page text, lines joined by `\n`.
    pub query: String,
    /// Pages to search, 1-based (`1-5,9`, `3-`, `last`, `all`).
    #[arg(short, long, default_value = "all")]
    pub pages: String,
    #[command(flatten)]
    pub password: crate::secret::PasswordArgs,
    /// Treat the query as a regular expression.
    #[arg(long, short = 'e')]
    pub regex: bool,
    #[arg(long, short = 's')]
    pub case_sensitive: bool,
    #[arg(long, short = 'w')]
    pub whole_word: bool,
    /// Match letters regardless of accents ("cafe" finds "café").
    #[arg(long)]
    pub ignore_diacritics: bool,
    /// Characters of context around each hit.
    #[arg(long, default_value_t = 40)]
    pub context: usize,
    /// Stop after this many hits (0: no limit).
    #[arg(long, default_value_t = 0)]
    pub max_hits: usize,
    /// Recognise text in scanned pages and images first: `off`, `auto` or `force`.
    #[arg(long, value_enum, default_value_t = crate::cmd::ocr::OcrMode::Off)]
    pub ocr: crate::cmd::ocr::OcrMode,
    #[command(flatten)]
    pub ocr_opts: crate::cmd::ocr::OcrOpts,
}

#[derive(Serialize, JsonSchema)]
struct Hit {
    page: usize,
    text: String,
    before: String,
    after: String,
    /// Highlight rectangles in page space, one per line the hit spans.
    rects: Vec<[f32; 4]>,
}

/// `reader.search/1`
#[derive(Serialize, JsonSchema)]
pub struct SearchResult {
    schema: String,
    file: String,
    query: String,
    regex: bool,
    hit_count: usize,
    hits: Vec<Hit>,
}

/// The page text as one string (lines joined by `\n`, hyphenated words joined) with the caret
/// index of every byte.
pub fn page_string(tp: &TextPage) -> (String, Vec<usize>) {
    let mut s = String::with_capacity(tp.chars.len() + tp.lines.len());
    let mut map = Vec::with_capacity(s.capacity());
    let mut join = false;
    for l in &tp.lines {
        if join {
            if s.ends_with('-') {
                s.pop();
                map.pop();
            }
        } else if !s.is_empty() {
            s.push('\n');
            map.push(l.chars.start);
        }
        join = l.hyphenated;
        for i in l.chars.clone() {
            let c = tp.chars[i].c;
            let start = s.len();
            s.push(c);
            map.extend(std::iter::repeat_n(i, s.len() - start));
        }
    }
    map.push(tp.chars.len());
    (s, map)
}

pub fn build_regex(pattern: &str, literal: bool, case_sensitive: bool, whole_word: bool) -> Result<Regex, Fail> {
    let mut p = if literal {
        // Whitespace in a literal query matches any run of whitespace.
        pattern.split_whitespace().map(regex::escape).collect::<Vec<_>>().join(r"\s+")
    } else {
        pattern.to_string()
    };
    if whole_word {
        p = format!(r"\b(?:{p})\b");
    }
    regex::RegexBuilder::new(&p).case_insensitive(!case_sensitive).multi_line(true).build().map_err(|e| Fail::usage(format!("bad regular expression: {e}")).hint("regexes use Rust syntax (https://docs.rs/regex); pass --fixed-strings for plain text"))
}

pub fn run(a: &SearchArgs, g: &Global) -> Result<(), Fail> {
    if a.query.trim().is_empty() {
        return Err(Fail::usage("the query is empty"));
    }
    let input = Input::open(&a.file, a.password.get()?)?;
    let doc_ref = input.doc_for_ocr(a.ocr)?;
    let settled = crate::input::settle_ref(&doc_ref)?;
    let doc = settled.as_ref().unwrap_or(&*doc_ref);
    let pages = crate::input::parse_pages(&a.pages, doc.page_count(), false)?;
    crate::cmd::ocr::prepare(doc, &pages, a.ocr, &a.ocr_opts)?;
    let opts = SearchOptions { case_sensitive: a.case_sensitive, whole_word: a.whole_word, ignore_diacritics: a.ignore_diacritics, regex: a.regex };
    let query = reader_core::Query::new(&a.query, opts).map_err(|e| Fail::from(e).hint("regexes use Rust syntax (https://docs.rs/regex)"))?;
    let flat = |s: String| s.replace('\n', " ");
    let hits_for = |page: usize, tp: &TextPage, found: Vec<reader_core::SearchHit>| -> Vec<Hit> {
        found
            .into_iter()
            .map(|h| {
                let (start, end) = (h.start, h.end);
                let before = tp.text_range(start.saturating_sub(a.context)..start);
                let after = tp.text_range(end..end.saturating_add(a.context).min(tp.chars.len()));
                Hit { page: page + 1, text: flat(tp.text_range(start..end)), before: flat(before), after: flat(after), rects: h.rects.iter().map(rect).collect() }
            })
            .collect()
    };
    let mut hits = if !crate::input::cached() {
        // A one-shot search extracts each page once: no index to keep and no second pass for
        // the hit pages. Release a long scan's freed page buffers back to the system as it goes.
        use std::sync::atomic::{AtomicUsize, Ordering};
        let cap = if a.max_hits > 0 { a.max_hits } else { usize::MAX };
        let threads = if g.threads > 0 { g.threads } else { std::thread::available_parallelism().map_or(4, std::num::NonZeroUsize::get).min(16) };
        let delivered = AtomicUsize::new(0);
        let (mut hits, mut collected, mut scanned, mut failed) = (Vec::new(), 0usize, 0usize, None);
        par_stream(
            &pages,
            threads,
            |&p| -> Result<Vec<Hit>, Fail> {
                let remaining = cap.saturating_sub(delivered.load(Ordering::Relaxed));
                if remaining == 0 {
                    return Ok(Vec::new());
                }
                let (tp, found) = doc.search_page_transient(p, &query, remaining)?;
                Ok(hits_for(p, &tp, found))
            },
            |_, r| {
                scanned += 1;
                if scanned.is_multiple_of(256) {
                    doc.release_memory();
                }
                match r {
                    Ok(page_hits) => {
                        for h in page_hits.into_iter().take(cap.saturating_sub(collected)) {
                            collected += 1;
                            hits.push(h);
                        }
                        delivered.store(collected, Ordering::Relaxed);
                        collected < cap
                    }
                    Err(e) => {
                        failed = Some(e);
                        false
                    }
                }
            },
        );
        if scanned >= 256 && !scanned.is_multiple_of(256) {
            doc.release_memory();
        }
        if let Some(e) = failed {
            return Err(e);
        }
        hits
    } else {
        // The core's search: its text index when the document stays open (batch, mcp).
        let mut req = reader_core::FindRequest::new(query);
        req.pages = Some(pages.clone());
        req.threads = g.threads;
        req.build_index = a.ocr == crate::cmd::ocr::OcrMode::Off;
        req.max_matches = if a.max_hits > 0 { a.max_hits } else { usize::MAX };
        let mut found = Vec::new();
        let mut collected = 0usize;
        doc.find(&req, &reader_core::CancelToken::new(), |ev| {
            if let reader_core::FindEvent::Page(pm) = ev
                && !pm.matches.is_empty()
            {
                collected += pm.matches.len();
                found.push(pm);
                if a.max_hits > 0 && collected >= a.max_hits {
                    return false;
                }
            }
            true
        })
        .map_err(Fail::from)?;
        let per_page = par_map(&found, g.threads, |pm| -> Result<Vec<Hit>, Fail> {
            let tp = doc.text_page(pm.page)?;
            Ok(hits_for(pm.page, &tp, doc.resolve_matches(pm.page, &pm.matches)?))
        });
        let mut hits = Vec::new();
        for h in per_page {
            hits.extend(h?);
        }
        hits
    };
    if a.max_hits > 0 {
        hits.truncate(a.max_hits);
    }
    if g.json {
        return print_json(&SearchResult { schema: schema("search"), file: a.file.clone(), query: a.query.clone(), regex: a.regex, hit_count: hits.len(), hits });
    }
    for h in &hits {
        line(format!("page {}: {}[{}]{}", h.page, h.before, h.text, h.after))?;
    }
    if hits.is_empty() {
        note("no matches");
    }
    Ok(())
}

// ---- grep ----

#[derive(Args, Debug)]
pub struct GrepArgs {
    /// Regular expression (Rust syntax), or plain text with -F.
    pub pattern: String,
    /// PDF files, quoted globs or directories.
    #[arg(required = true, num_args = 1.., value_name = "FILE")]
    pub files: Vec<String>,
    /// The pattern is plain text, not a regular expression.
    #[arg(short = 'F', long)]
    pub fixed_strings: bool,
    #[arg(short = 'i', long)]
    pub ignore_case: bool,
    #[arg(short = 'w', long)]
    pub word: bool,
    /// Print only the number of matching lines per file.
    #[arg(short = 'c', long)]
    pub count: bool,
    /// Print only the names of files with a match.
    #[arg(short = 'l', long)]
    pub files_with_matches: bool,
    /// Stop reading a file after this many matching lines (0: no limit).
    #[arg(short = 'm', long, default_value_t = 0)]
    pub max_count: usize,
    /// Pages to search in every file.
    #[arg(short, long, default_value = "all")]
    pub pages: String,
    #[command(flatten)]
    pub password: crate::secret::PasswordArgs,
}

#[derive(Serialize, JsonSchema)]
struct Span {
    /// Character offsets in the line, end exclusive.
    start: usize,
    end: usize,
    text: String,
    rects: Vec<[f32; 4]>,
}

/// `reader.grep/1`, one per matching line (or per file with --count / --files-with-matches).
#[derive(Serialize, JsonSchema)]
pub struct GrepLine {
    schema: String,
    file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    page: Option<usize>,
    /// 1-based line on the page, in reading order.
    #[serde(skip_serializing_if = "Option::is_none")]
    line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    matches: Vec<Span>,
    /// Matching lines in the file (with --count).
    #[serde(skip_serializing_if = "Option::is_none")]
    count: Option<usize>,
}

enum GrepFileResult {
    Count(usize),
    Lines(Vec<GrepLine>),
}

fn grep_file(a: &GrepArgs, re: &Regex, name: &str, threads: usize, json: bool) -> Result<GrepFileResult, Fail> {
    let input = Input::open(name, a.password.get()?)?;
    let base = input.doc()?;
    let settled = crate::input::settle_ref(base)?;
    let doc = settled.as_ref().unwrap_or(base);
    let pages = crate::input::parse_pages(&a.pages, doc.page_count(), false)?;
    let count_only = a.count || a.files_with_matches;
    let stop_at = if a.files_with_matches && !json { 1 } else { a.max_count };
    let chunk_size = if stop_at == 1 {
        threads.max(1)
    } else if stop_at > 0 {
        (threads.max(1) * 4).min(pages.len().max(1))
    } else {
        pages.len().max(1)
    };
    if count_only {
        let mut total = 0usize;
        for chunk in pages.chunks(chunk_size) {
            let early = std::sync::atomic::AtomicBool::new(false);
            let per = par_map(chunk, threads, |&p| -> Result<usize, Fail> {
                if stop_at == 1 && early.load(std::sync::atomic::Ordering::Relaxed) {
                    return Ok(0);
                }
                let tp = doc.text_page(p)?;
                let mut count = 0usize;
                let mut text = String::new();
                for l in &tp.lines {
                    text.clear();
                    for c in &tp.chars[l.chars.clone()] {
                        text.push(c.c);
                    }
                    if re.find_iter(&text).any(|m| !m.is_empty()) {
                        count += 1;
                        if stop_at > 0 && count >= stop_at {
                            if stop_at == 1 {
                                early.store(true, std::sync::atomic::Ordering::Relaxed);
                            }
                            break;
                        }
                    }
                }
                Ok(count)
            });
            for c in per {
                total += c?;
                if stop_at > 0 && total >= stop_at {
                    return Ok(GrepFileResult::Count(stop_at));
                }
            }
        }
        return Ok(GrepFileResult::Count(total));
    }
    let mut all = Vec::new();
    for chunk in pages.chunks(chunk_size) {
        let per = par_map(chunk, threads, |&p| -> Result<Vec<GrepLine>, Fail> {
            let tp = doc.text_page(p)?;
            let mut out = Vec::new();
            for (li, l) in tp.lines.iter().enumerate() {
                let text: String = tp.chars[l.chars.clone()].iter().map(|c| c.c).collect();
                let mut spans = Vec::new();
                for m in re.find_iter(&text) {
                    if m.is_empty() {
                        continue;
                    }
                    let (cs, ce) = (text[..m.start()].chars().count(), text[..m.end()].chars().count());
                    let range = l.chars.start + cs..l.chars.start + ce;
                    spans.push(Span { start: cs, end: ce, text: m.as_str().to_string(), rects: tp.range_rects(range).iter().map(rect).collect() });
                }
                if !spans.is_empty() {
                    out.push(GrepLine { schema: schema("grep"), file: name.to_string(), page: Some(p + 1), line: Some(li + 1), text: Some(text), matches: spans, count: None });
                    if stop_at > 0 && out.len() >= stop_at {
                        break;
                    }
                }
            }
            Ok(out)
        });
        for v in per {
            all.extend(v?);
            if stop_at > 0 && all.len() >= stop_at {
                all.truncate(stop_at);
                return Ok(GrepFileResult::Lines(all));
            }
        }
    }
    Ok(GrepFileResult::Lines(all))
}

pub fn grep(a: &GrepArgs, g: &Global) -> Result<(), Fail> {
    let re = build_regex(&a.pattern, a.fixed_strings, !a.ignore_case, a.word)?;
    let files = expand(&a.files)?;
    let many = files.len() > 1;
    // Many small files: one file per worker. A few files: one at a time, pages in parallel.
    let cores = if g.threads > 0 { g.threads } else { std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4) };
    let (outer, inner) = if files.len() >= cores { (cores, 1) } else { (1, cores) };
    let mut any = false;
    let mut fails = crate::out::Failures::default();
    let mut err = None;
    par_stream(&files, outer, |f| grep_file(a, &re, f, inner, g.json), |i, r| {
        let name = &files[i];
        let res = (|| -> Result<(), Fail> {
            match r? {
                GrepFileResult::Count(n) => {
                    any |= n > 0;
                    if a.files_with_matches {
                        if n > 0 {
                            if g.json {
                                print_json(&GrepLine { schema: schema("grep"), file: name.clone(), page: None, line: None, text: None, matches: vec![], count: Some(n) })?;
                            } else {
                                line(name)?;
                            }
                        }
                        return Ok(());
                    }
                    if g.json {
                        print_json(&GrepLine { schema: schema("grep"), file: name.clone(), page: None, line: None, text: None, matches: vec![], count: Some(n) })
                    } else if many {
                        line(format!("{name}:{n}"))
                    } else {
                        line(n.to_string())
                    }
                }
                GrepFileResult::Lines(lines) => {
                    any |= !lines.is_empty();
                    for l in lines {
                        if g.json {
                            print_json(&l)?;
                        } else {
                            line(format!("{}:{}:{}:{}", l.file, l.page.unwrap_or(0), l.line.unwrap_or(0), l.text.unwrap_or_default()))?;
                        }
                    }
                    Ok(())
                }
            }
        })();
        match res {
            Ok(()) => true,
            Err(e) if e.code == "broken_pipe" => {
                err = Some(e);
                false
            }
            Err(e) => {
                fails.add(e.file(name), g.json);
                true
            }
        }
    });
    if let Some(e) = err {
        return Err(e);
    }
    fails.finish()?;
    if !any {
        // grep's convention: 1 when nothing matched.
        return Err(Fail { reported: true, ..Fail::new("no_match", 1, "") });
    }
    Ok(())
}
