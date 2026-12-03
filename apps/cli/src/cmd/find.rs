//! `find`: the matches of text, or of a kind of text (email addresses, card numbers...), in one
//! PDF: how many, on which pages, and ids for acting on them. The document tools' find
//! (`reader_mcp::pdf`), so the command line, its MCP server and the app's agents count and name
//! matches alike.

use crate::Global;
use crate::input::Input;
use crate::out::{Fail, line, note, print_json, schema};
use clap::{Args, ValueEnum};
use reader_mcp::pdf::{self, Kind};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, json};

#[derive(Args, Debug)]
pub struct FindArgs {
    /// The PDF to search, or `-` for stdin.
    pub file: String,
    /// Text to find (whitespace matches any run of it), or with --regex a regular expression.
    #[arg(required_unless_present = "pattern")]
    pub query: Option<String>,
    /// A kind of text instead, each match checked (an IBAN's check digits, a card number's Luhn digit).
    #[arg(long, value_parser = ["email", "phone", "iban", "card", "date", "url"], conflicts_with = "query")]
    pub pattern: Option<String>,
    /// Pages to search, 1-based (`1-5,9`, `3-`, `all`).
    #[arg(short, long, default_value = "all")]
    pub pages: String,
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
    /// What to say of each match: nothing (count: matches per page), its id, page and rectangles (ids), or its text and context too (text).
    #[arg(long, value_enum, default_value_t = Detail::Ids)]
    pub detail: Detail,
    /// Matches listed at most.
    #[arg(long, default_value_t = 500)]
    pub max: usize,
    #[command(flatten)]
    pub password: crate::secret::PasswordArgs,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Detail {
    Count,
    Ids,
    Text,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct FindPage {
    page: usize,
    /// Matches on the page.
    n: usize,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct FindMatch {
    /// For the MCP tools that act on matches (redact, annotations highlight, content replace) and
    /// `redact --id`; it holds until the file changes.
    id: String,
    page: usize,
    /// Highlight rectangles in page space, one per line the match spans.
    rects: Vec<[f64; 4]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    before: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    after: Option<String>,
}

/// `reader.find/1`
#[derive(Serialize, Deserialize, JsonSchema)]
pub struct FindDoc {
    #[serde(default)]
    schema: String,
    #[serde(default)]
    file: String,
    count: usize,
    pages: Vec<FindPage>,
    /// Left out with `--detail count`.
    #[serde(skip_serializing_if = "Option::is_none")]
    matches: Option<Vec<FindMatch>>,
    /// Said when more matched than were listed.
    #[serde(skip_serializing_if = "Option::is_none")]
    more: Option<String>,
}

pub fn run(a: &FindArgs, g: &Global) -> Result<(), Fail> {
    let input = Input::open(&a.file, a.password.get()?)?;
    let base = input.doc()?;
    let mut doc = crate::cmd::edit::open(&input, a.password.get()?)?;
    let mut args = Map::new();
    if let Some(q) = &a.query {
        args.insert("query".into(), json!(q));
    }
    if let Some(p) = &a.pattern {
        args.insert("pattern".into(), json!(p));
    }
    let detail = match a.detail {
        Detail::Count => "count",
        Detail::Ids => "ids",
        Detail::Text => "text",
    };
    for (k, v) in [("pages", json!(a.pages)), ("regex", json!(a.regex)), ("case_sensitive", json!(a.case_sensitive)), ("whole_word", json!(a.whole_word)), ("ignore_diacritics", json!(a.ignore_diacritics)), ("detail", json!(detail)), ("max", json!(a.max))] {
        args.insert(k.into(), v);
    }
    let host = crate::mcp::Files { password: a.password.get()?.map(|p| crate::secret::Secret::new(p.to_string())) };
    let done = pdf::call(Kind::File, "find", &args, &mut doc, base, &host).map_err(Fail::usage)?;
    let mut found: FindDoc = serde_json::from_value::<FindDoc>(done.answer).map_err(|e| Fail::new("internal", 6, e.to_string()))?;
    found.schema = schema("find");
    found.file = a.file.clone();
    if g.json {
        return print_json(&found);
    }
    match &found.matches {
        None => {
            for p in &found.pages {
                line(format!("page {}: {}", p.page, p.n))?;
            }
            line(format!("{} matches", found.count))?;
        }
        Some(ms) => {
            for m in ms {
                match &m.text {
                    Some(t) => line(format!("page {}: {}[{}]{}  {}", m.page, m.before.as_deref().unwrap_or(""), t, m.after.as_deref().unwrap_or(""), m.id))?,
                    None => line(format!("page {}: {}", m.page, m.id))?,
                }
            }
        }
    }
    if let Some(more) = &found.more {
        note(more);
    }
    if found.count == 0 {
        note("no matches");
    }
    Ok(())
}
