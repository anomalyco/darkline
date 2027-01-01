//! Side-by-side tables and cross-page sections in structured exports: pages of two-column ledgers
//! without borders (one on each side of a rule down a wide gutter or one alone on a side) and
//! three-column section tables (distinct headings sharing column labels, headings matching an
//! earlier table on the preceding page, and genuine continuations with exact headers, "(continued)"
//! headers or bare data rows), and multi-level group heading tables (flush-right parent headings
//! over subheaded groups, partial middle levels and parenthetical unit columns), exported to
//! Markdown (automatic and stream-only), JSON and Excel after each page is added. Every table must
//! come out whole and on its own, every column under a multi-level heading must keep all its
//! headings, and Excel must join across a page break only for genuine continuations on the same
//! side and within the same section.

use crate::common;
use reader_core::{CancelToken, Document};
use reader_export::{Format, Options, Tables, export, page_tables};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Read;
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World, expect_eq, g};

const HOST: &str = "export-tables";
/// Planted in this host, not in the export: the pages are written without the rule between the
/// two ledgers, so each pair reads as one four-column table.
const BUG: &str = "side-by-side-divider-dropped";
/// Planted via `--bug-name`: distinct cross-page sections are written with a continuation marker
/// in the Excel copy so Excel joins them into one sheet while the oracle expects separate sheets.
const BUG_SECTIONS: &str = "xlsx-sections-joined";
/// Planted via `--bug-name`: places a divider rule on undivided weighted pages so Markdown leaves
/// the inline percentage separated after its spanning paragraph while the oracle expects it paired.
const BUG_WEIGHT: &str = "inline-weight-separated";
/// Planted via `--bug-name`: covers the heading beside an open border or inside an even-odd frame
/// with a solid fill so Markdown drops it while the oracle expects the heading to stay.
const BUG_BORDER: &str = "open-border-covers-text";
/// Planted via `--bug-name`: collapses the last two numeric columns of tight-gap tables to a
/// 0.15 em gap so the exporter merges them into one cell while the oracle expects 1-to-1 columns.
const BUG_TIGHT_MERGE: &str = "tight-numeric-columns-merged";
/// Planted via `--bug-name`: shifts each detached currency sign onto the preceding column's right
/// edge so it attaches to the wrong column while the oracle expects it paired with its own amount.
const BUG_TIGHT_CURRENCY: &str = "detached-currency-shifted";
/// Planted via `--bug-name`: forces `header_rows = 1` on headerless numeric tables so row 0
/// opening balances are treated as header text and skipped by numeric sums.
const BUG_HEADERLESS_HEADER: &str = "headerless-row0-forced-header";
/// Planted via `--bug-name`: sets footnotes between rollforward tables at full table font size so
/// the rule-run footnote break does not trigger and the two tables merge/drop rows.
const BUG_ROLLFORWARD_FOOTNOTES: &str = "rollforward-footnotes-merged";
/// Planted via `--bug-name`: omits the rightmost column's segment from segmented subtotal rules so
/// horizontal-rule detection clips the rightmost column while the oracle expects all columns intact.
const BUG_SEGMENTED_SUBTOTALS: &str = "segmented-subtotal-right-col-dropped";
/// Planted via `--bug-name`: moves a top-level parent heading onto the right-hand group's columns
/// so the exporter stops propagating it across its own group's columns (the text stays in the PDF
/// on one column) while the oracle expects it on every column of its group in JSON and Excel.
const BUG_MULTILEVEL_HEADINGS: &str = "multilevel-group-heading-dropped";
/// Row labels: words, as a ledger's are (a column of amounts beside one isn't a ledger of its own).
const LABELS: [&str; 12] = ["North", "South", "East", "West", "Online", "Store", "Retail", "Export", "Import", "Direct", "Partner", "Mail"];
const HEADS: [[&str; 2]; 2] = [["Region", "Sales"], ["Channel", "Orders"]];
const CATEGORIES: [&str; 4] = ["Retail", "Energy", "Health", "Media"];
const SUMMARY_HEAD: [&str; 3] = ["Summary", "Region", "Total"];
const MULTILEVEL_COL_RIGHT: [f32; 6] = [245.0, 305.0, 365.0, 425.0, 485.0, 545.0];
const MULTILEVEL_HEADERS: [[&str; 6]; 3] = [
    [
        "Lifetime loss Not impaired (Stage 2) 2024",
        "Lifetime loss Not impaired (Stage 2) 2023",
        "Lifetime loss Impaired (Stage 3) 2024",
        "Lifetime loss Impaired (Stage 3) 2023",
        "Total 2024",
        "Total 2023 (adj.)",
    ],
    [
        "Loans 2024",
        "Loans 2023",
        "Financial investments 2024",
        "Financial investments 2023",
        "Other assets 2024",
        "Other assets 2023",
    ],
    [
        "2024 Amt ($)",
        "2024 Amt (%)",
        "2023 Amt ($)",
        "2023 Amt (%)",
        "2022 Amt ($)",
        "2022 Amt (%)",
    ],
];
const MULTILEVEL_LEVELS: [&[&[(f32, &str)]]; 3] = [
    &[
        &[(425.0, "Lifetime loss"), (545.0, "Total")],
        &[(305.0, "Not impaired"), (425.0, "Impaired")],
        &[(305.0, "(Stage 2)"), (425.0, "(Stage 3)")],
    ],
    &[
        &[(425.0, "Financial"), (545.0, "Other")],
        &[(305.0, "Loans"), (425.0, "investments"), (545.0, "assets")],
    ],
    &[&[(305.0, "2024"), (425.0, "2023"), (545.0, "2022")]],
];
const MULTILEVEL_YEARS: [[&str; 6]; 3] = [
    ["2024", "2023", "2024", "2023", "2024", "2023 (adj.)"],
    ["2024", "2023", "2024", "2023", "2024", "2023"],
    ["Amt ($)", "Amt (%)", "Amt ($)", "Amt (%)", "Amt ($)", "Amt (%)"],
];
/// Where a right-hand ledger's labels start (its amounts 110 points further on); the rule is at 250.
const RIGHT_AT: [u32; 3] = [320, 340, 380];
const TOP: u32 = 700;
const STEP: u32 = 22;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Side {
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Section {
    Added,
    Reduced,
    Kept,
}

impl Section {
    fn head(self) -> [&'static str; 3] {
        match self {
            Section::Added => ["Added", "Category", "Share"],
            Section::Reduced => ["Reduced", "Category", "Share"],
            Section::Kept => ["Kept", "Category", "Share"],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SectionStart {
    Heading(Section),
    Continued,
    Data { words: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BorderKind {
    OpenBevel,
    OpenFive,
    SplitLines,
    EvenOddFrame,
    SolidCover,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Currency {
    None,
    Dollar,
    Euro,
    Pound,
}

impl Currency {
    fn sign(self) -> Option<&'static str> {
        match self {
            Currency::None => None,
            Currency::Dollar => Some("$"),
            Currency::Euro => Some("€"),
            Currency::Pound => Some("£"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TightStyle {
    Borderless,
    /// Horizontal rules spanning all trailing numeric columns (omitting the label column).
    TrailingRules,
    /// Horizontal rules spanning only the right half of the numeric columns.
    HalfRules,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HeaderlessStyle {
    Lattice,
    Hybrid,
    Stream,
}

/// A page: two side-by-side ledgers with a rule between them, one ledger alone on a side, a
/// three-column section table (new section or continuation), two stacked sections separated by
/// prose, a weighted holdings summary, a heading beside an open cell border / frame above a
/// small table, a tight-gap financial/academic numeric table, two consecutive booktabs tables, a
/// headerless numeric rollforward table (lattice, hybrid or stream), two stacked horizontal-
/// ruled rollforward tables with multi-tier headers and empty spacer bands, or a multi-level
/// grouped heading table (full parent over subgroups, partial middle levels or parenthetical units).
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum Page {
    Pair { left: usize, right: usize, at: u32 },
    Alone { side: Side, rows: usize, at: u32 },
    Section { start: SectionStart, rows: usize },
    Stacked { first: Section, rows_first: usize, rows_second: usize },
    Weighted { divided: bool, body_first: bool, body_lines: usize },
    Bordered { kind: BorderKind, close: bool },
    TightNumeric {
        cols: u8,
        gap_pct: u8,
        currency: Currency,
        style: TightStyle,
        group_row: bool,
        trailing_prose: bool,
    },
    BooktabsPair {
        cols_a: u8,
        cols_b: u8,
        gap_pct: u8,
        trailing_prose: bool,
    },
    Headerless {
        style: HeaderlessStyle,
        cols: u8,
        rows: u8,
    },
    RollforwardPair {
        cols: u8,
        rows_a: u8,
        rows_b: u8,
        footnotes: bool,
    },
    SegmentedSubtotals {
        cols: u8,
        rows_a: u8,
        rows_b: u8,
        gap_tenths: u8,
    },
    MultiLevelHeadings {
        variant: u8,
    },
}

impl Page {
    /// Its two-column ledgers in reading order: side, body rows.
    fn ledgers(&self) -> Vec<(Side, usize)> {
        match *self {
            Page::Pair { left, right, .. } => vec![(Side::Left, left), (Side::Right, right)],
            Page::Alone { side, rows, .. } => vec![(side, rows)],
            Page::Section { .. }
            | Page::Stacked { .. }
            | Page::Weighted { .. }
            | Page::Bordered { .. }
            | Page::TightNumeric { .. }
            | Page::BooktabsPair { .. }
            | Page::Headerless { .. }
            | Page::RollforwardPair { .. }
            | Page::SegmentedSubtotals { .. }
            | Page::MultiLevelHeadings { .. } => Vec::new(),
        }
    }
}

/// A ledger's rows as written: the header, then a label and an amount a row.
fn rows(page: usize, side: Side, body: usize) -> Vec<Vec<String>> {
    let h = HEADS[side as usize];
    let mut out = vec![vec![h[0].to_string(), h[1].to_string()]];
    for r in 0..body {
        let label = LABELS[(page * 5 + side as usize * 7 + r) % LABELS.len()];
        let amount = (page * 131 + side as usize * 57 + r * 29) % 900 + 10;
        out.push(vec![label.to_string(), amount.to_string()]);
    }
    out
}

fn section_body(page: usize, salt: usize, count: usize) -> Vec<Vec<String>> {
    (0..count)
        .map(|r| {
            let label = LABELS[(page * 5 + salt * 3 + r) % LABELS.len()];
            let cat = CATEGORIES[(page + salt + r) % CATEGORIES.len()];
            let pct = (page * 17 + salt * 11 + r * 7) % 40 + 4;
            vec![label.to_string(), cat.to_string(), format!("{pct}%")]
        })
        .collect()
}

fn summary_rows(page: usize, count: usize) -> Vec<Vec<String>> {
    let mut out = vec![SUMMARY_HEAD.iter().map(|s| (*s).to_string()).collect()];
    for r in 0..count {
        let a = LABELS[(page * 3 + r) % LABELS.len()];
        let b = LABELS[(page * 7 + r + 4) % LABELS.len()];
        let pct = (page * 13 + r * 9) % 50 + 10;
        out.push(vec![a.to_string(), b.to_string(), format!("{pct}%")]);
    }
    out
}

fn section_rows(page: usize, start: SectionStart, count: usize, prev: Option<Section>) -> Vec<Vec<String>> {
    match start {
        SectionStart::Heading(sec) => {
            let mut out = vec![sec.head().iter().map(|s| (*s).to_string()).collect()];
            out.extend(section_body(page, sec as usize + 1, count));
            out
        }
        SectionStart::Continued => {
            let h = prev.unwrap_or(Section::Added).head();
            let mut out = vec![vec![format!("{} (continued)", h[0]), h[1].to_string(), h[2].to_string()]];
            out.extend(section_body(page, 9, count));
            out
        }
        SectionStart::Data { words } => {
            let first = if words {
                vec![LABELS[page % LABELS.len()].to_string(), CATEGORIES[page % CATEGORIES.len()].to_string(), "Pending".to_string()]
            } else {
                vec![LABELS[page % LABELS.len()].to_string(), CATEGORIES[page % CATEGORIES.len()].to_string(), format!("{}%", (page * 7) % 30 + 5)]
            };
            let mut out = vec![first];
            out.extend(section_body(page, 13, count - 1));
            out
        }
    }
}

fn escape_winansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            '€' => out.push_str("\\200"),
            '£' => out.push_str("\\243"),
            '—' => out.push_str("\\227"),
            _ => out.push(ch),
        }
    }
    out
}

fn text_at_f(c: &mut String, size: f32, x: f32, y: f32, s: &str) {
    let escaped = escape_winansi(s);
    *c += &format!("BT /F1 {size} Tf {x:.2} {y:.2} Td ({escaped}) Tj ET\n");
}

fn text_at_size(c: &mut String, size: u32, x: u32, y: u32, s: &str) {
    let escaped = escape_winansi(s);
    *c += &format!("BT /F1 {size} Tf {x} {y} Td ({escaped}) Tj ET\n");
}

fn text_at(c: &mut String, x: u32, y: u32, s: &str) {
    text_at_size(c, 12, x, y, s);
}

/// Helvetica AFM advance width in points for the glyphs emitted by the tight-gap generators.
fn helv_width(size: f32, s: &str) -> f32 {
    let em: f32 = s
        .chars()
        .map(|ch| match ch {
            '0'..='9' | '$' | '€' | '£' | 'L' => 0.556,
            ',' | '.' | ' ' | ':' | 'I' => 0.278,
            '(' | ')' | '-' => 0.333,
            '%' => 0.889,
            '—' => 1.0,
            'G' | 'O' | 'Q' => 0.778,
            'C' | 'D' | 'H' | 'N' | 'U' => 0.722,
            'A' | 'B' | 'E' | 'K' | 'P' | 'R' | 'S' | 'V' | 'X' | 'Y' => 0.667,
            'F' | 'T' | 'Z' => 0.611,
            'J' => 0.5,
            'M' => 0.833,
            'W' => 0.944,
            _ => 0.556,
        })
        .sum();
    em * size
}

const TIGHT_SIZE: f32 = 10.0;
const TIGHT_SIGN_GAP: f32 = 1.2;
const TIGHT_LABEL_X: f32 = 36.0;
const TIGHT_FIRST_COL_X: f32 = 130.0;
const TIGHT_HEADS: [&str; 8] = ["Q1", "Q2", "Q3", "Q4", "Q5", "Q6", "Q7", "Q8"];
const TIGHT_GROSS: [&str; 8] = ["1,841", "1,973", "1,863", "1,861", "1,793", "1,624", "1,512", "1,408"];
const TIGHT_ALPHA: [&str; 8] = ["(1,234)", "—", "-567", "1,000", "4,200", "(82)", "-", "5,300"];
const TIGHT_BETA: [&str; 8] = ["2,345", "-567", "—", "(1,234)", "-", "4,222", "1,111", "5,333"];
const TIGHT_GAMMA: [&str; 8] = ["3,120", "2,450", "1,890", "4,010", "2,780", "3,640", "1,520", "2,930"];
const TIGHT_TOTAL: [&str; 8] = ["6,200", "5,810", "4,930", "7,140", "6,520", "8,090", "5,340", "9,120"];

#[derive(Clone)]
struct TightRow {
    label: String,
    indent: bool,
    /// Empty for a nested group-label row.
    values: Vec<String>,
    /// Detached currency sign placed before every numeric value in this row.
    sign: Option<&'static str>,
}

fn tight_spec(page: usize, cols: u8, currency: Currency, group_row: bool) -> (Vec<String>, Vec<TightRow>) {
    let n = cols as usize;
    let mut head = vec![format!("Line{}", page + 1)];
    head.extend(TIGHT_HEADS[..n].iter().map(|s| (*s).to_string()));
    let pick = |src: &[&str; 8], shift: usize| -> Vec<String> {
        (0..n).map(|k| src[(k + shift) % src.len()].to_string()).collect()
    };
    let sign = currency.sign();
    let mut body = Vec::new();
    if sign.is_some() {
        body.push(TightRow { label: "Gross".into(), indent: false, values: pick(&TIGHT_GROSS, page), sign });
    }
    if group_row {
        body.push(TightRow { label: "Operating".into(), indent: false, values: Vec::new(), sign: None });
    }
    body.push(TightRow { label: "Alpha".into(), indent: group_row, values: pick(&TIGHT_ALPHA, page), sign: None });
    body.push(TightRow { label: "Beta".into(), indent: group_row, values: pick(&TIGHT_BETA, page), sign: None });
    body.push(TightRow { label: "Gamma".into(), indent: group_row, values: pick(&TIGHT_GAMMA, page), sign: None });
    body.push(TightRow { label: "Total".into(), indent: false, values: pick(&TIGHT_TOTAL, page), sign });
    (head, body)
}

fn tight_rows(page: usize, cols: u8, currency: Currency, group_row: bool) -> Vec<Vec<String>> {
    let n = cols as usize;
    let (head, body) = tight_spec(page, cols, currency, group_row);
    let mut out = vec![head];
    for r in body {
        let mut row = Vec::with_capacity(n + 1);
        row.push(r.label);
        if r.values.is_empty() {
            row.resize(n + 1, String::new());
        } else {
            for v in r.values {
                if let Some(s) = r.sign {
                    row.push(format!("{s} {v}"));
                } else {
                    row.push(v);
                }
            }
        }
        out.push(row);
    }
    out
}

/// Computes `(left, right)` x-bounds of each numeric column so the minimum gap between adjacent
/// columns equals `gap_pct / 100.0 * TIGHT_SIZE` (0.60x-1.15x em).
fn tight_col_bounds(head: &[String], body: &[TightRow], gap_pct: u8) -> Vec<(f32, f32)> {
    let n = head.len() - 1;
    let gap = TIGHT_SIZE * (gap_pct as f32 / 100.0);
    let mut bounds = Vec::with_capacity(n);
    let mut cur = TIGHT_FIRST_COL_X;
    for k in 0..n {
        let mut w = helv_width(TIGHT_SIZE, &head[k + 1]);
        for r in body {
            if let Some(v) = r.values.get(k) {
                let mut cw = helv_width(TIGHT_SIZE, v);
                if let Some(s) = r.sign {
                    cw += helv_width(TIGHT_SIZE, s) + TIGHT_SIGN_GAP;
                }
                w = w.max(cw);
            }
        }
        bounds.push((cur, cur + w));
        cur += w + gap;
    }
    bounds
}

fn tight_prose(page: usize) -> String {
    format!("Note: Figures on page {} are rounded to the nearest thousand.", page + 1)
}

fn booktabs_caption(page: usize) -> String {
    format!("Table {}: Quarterly results for segment {}.", 2 * page + 2, page + 1)
}

fn booktabs_prose(page: usize) -> String {
    format!("Note: Segment {} figures exclude intercompany transfers.", page + 1)
}

fn headerless_rows(page: usize, cols: u8, count: u8) -> Vec<Vec<String>> {
    let nc = cols as usize;
    let nr = count as usize;
    let mut vals: Vec<Vec<i64>> = Vec::with_capacity(nr);
    let open: Vec<i64> = (0..nc).map(|c| 200 + ((page * 37 + c * 53) % 400) as i64).collect();
    vals.push(open);
    for r in 1..nr - 1 {
        let row: Vec<i64> = (0..nc)
            .map(|c| {
                let raw = ((page * 19 + r * 29 + c * 17) % 140) as i64 - 60;
                if raw == 0 { 15 } else { raw }
            })
            .collect();
        vals.push(row);
    }
    let close: Vec<i64> = (0..nc).map(|c| vals.iter().map(|r| r[c]).sum()).collect();
    vals.push(close);
    let mut out = Vec::with_capacity(nr);
    for (r, nums) in vals.into_iter().enumerate() {
        let label = if r == 0 {
            "Opening".to_string()
        } else if r + 1 == nr {
            "Closing".to_string()
        } else {
            format!("Change {r}")
        };
        let mut row = Vec::with_capacity(nc + 1);
        row.push(label);
        for v in nums {
            row.push(v.to_string());
        }
        out.push(row);
    }
    out
}

fn rollforward_title_b(page: usize) -> String {
    format!("Exposure breakdown schedule {}", page + 1)
}

fn rollforward_pair_rows(page: usize, second: bool, cols: u8, body_rows: u8) -> Vec<Vec<String>> {
    let nc = cols as usize;
    let mut head = vec!["In units".to_string()];
    for c in 0..nc {
        let yr = if c % 2 == 0 { "2024" } else { "2023" };
        let grp = c / 2 + 1;
        if nc >= 4 || c % 2 == 1 {
            head.push(format!("Group {grp} {yr}"));
        } else {
            head.push(yr.to_string());
        }
    }
    let mut out = vec![head];
    let data = headerless_rows(page + usize::from(second) * 11, cols, body_rows);
    out.extend(data);
    out
}

fn booktabs_rows(page: usize, second: bool, cols: u8) -> Vec<Vec<String>> {
    let n = cols as usize;
    let prefix = if second { "S" } else { "M" };
    let mut head = vec![format!("{}{}", if second { "Model" } else { "Metric" }, page + 1)];
    for k in 0..n {
        head.push(format!("{prefix}{}", k + 1));
    }
    let labels = if second { ["Delta", "Epsilon", "Zeta"] } else { ["Alpha", "Beta", "Gamma"] };
    let mut out = vec![head];
    for (r, label) in labels.iter().enumerate() {
        let mut row = vec![(*label).to_string()];
        for k in 0..n {
            let base = if second { 10 + r * 3 + k } else { 20 + r * 7 + k * 2 };
            let frac = (page * 13 + r * 17 + k * 11) % 90 + 10;
            row.push(format!("{base}.{frac}"));
        }
        out.push(row);
    }
    out
}

fn draw_booktabs_table(
    c: &mut String,
    top_y: f32,
    rows: &[Vec<String>],
    gap_pct: u8,
    rule_right: f32,
    merge_last: bool,
) -> f32 {
    let n = rows[0].len() - 1;
    let gap = TIGHT_SIZE * (gap_pct as f32 / 100.0);
    let mut bounds = Vec::with_capacity(n);
    let mut cur = TIGHT_FIRST_COL_X;
    for k in 0..n {
        let w = rows.iter().map(|r| helv_width(TIGHT_SIZE, &r[k + 1])).fold(0.0f32, f32::max);
        bounds.push((cur, cur + w));
        cur += w + gap;
    }
    let step = 18.0;
    let y_top_rule = top_y + 13.0;
    let y_mid_rule = top_y - 5.0;
    let y_bot_rule = top_y - (rows.len() as f32 - 1.0) * step - 6.0;
    *c += &format!("30 {y_top_rule:.2} m {rule_right:.2} {y_top_rule:.2} l S\n");
    *c += &format!("30 {y_mid_rule:.2} m {rule_right:.2} {y_mid_rule:.2} l S\n");
    *c += &format!("30 {y_bot_rule:.2} m {rule_right:.2} {y_bot_rule:.2} l S\n");
    for (ri, row) in rows.iter().enumerate() {
        let y = top_y - ri as f32 * step;
        text_at_f(c, TIGHT_SIZE, TIGHT_LABEL_X, y, &row[0]);
        for k in 0..n {
            let val = &row[k + 1];
            let x = if merge_last && k + 1 == n && n >= 2 {
                bounds[k - 1].1 + 1.5
            } else {
                bounds[k].1 - helv_width(TIGHT_SIZE, val)
            };
            text_at_f(c, TIGHT_SIZE, x, y, val);
        }
    }
    y_bot_rule
}

fn booktabs_width(rows: &[Vec<String>], gap_pct: u8) -> f32 {
    let n = rows[0].len() - 1;
    let gap = TIGHT_SIZE * (gap_pct as f32 / 100.0);
    let mut cur = TIGHT_FIRST_COL_X;
    for k in 0..n {
        let w = rows.iter().map(|r| helv_width(TIGHT_SIZE, &r[k + 1])).fold(0.0f32, f32::max);
        cur += w + if k + 1 < n { gap } else { 0.0 };
    }
    cur
}

fn has_standalone_line(md: &str, want: &str) -> bool {
    md.lines().any(|line| {
        let t = line.trim();
        !t.starts_with('|') && t == want
    })
}

fn weighted_label(page: usize) -> String {
    format!("{} Group {}", LABELS[page % LABELS.len()], page + 1)
}

fn weighted_pct(page: usize) -> &'static str {
    const PCTS: [&str; 4] = ["4%", "12.5%", "-2.5%", "8,5%"];
    PCTS[page % PCTS.len()]
}

fn weighted_body(page: usize) -> String {
    format!("{} makes household appliances and supplies independent retailers.", weighted_label(page))
}

fn weighted_ratio_rows() -> Vec<Vec<String>> {
    vec![
        vec!["PE Ratio".into(), "PB Ratio".into(), "Dividend yield".into()],
        vec!["42.50".into(), "5.20".into(), "0.50%".into()],
    ]
}

fn bordered_heading(page: usize) -> String {
    format!("{} Heading {}", LABELS[(page + 2) % LABELS.len()], page + 1)
}

/// Rows of a multi-section segmented-subtotal table: section A items, subtotal A, section B items,
/// subtotal B, and grand total (with detached currency signs on the grand total row).
fn segmented_subtotal_rows(page: usize, cols: u8, rows_a: u8, rows_b: u8) -> (Vec<Vec<String>>, Vec<Vec<f64>>) {
    let nc = cols as usize;
    let mut rows = Vec::new();
    let mut nums = Vec::new();
    let mut sub_a = vec![0i64; nc];
    for r in 0..rows_a as usize {
        let mut row = vec![format!("Line A{} p{}", r + 1, page + 1)];
        let mut nv = Vec::with_capacity(nc);
        for c in 0..nc {
            let v = ((page + 1) * 100 + (r + 1) * 37 + (c + 1) * 19) as i64;
            sub_a[c] += v;
            row.push(v.to_string());
            nv.push(v as f64);
        }
        rows.push(row);
        nums.push(nv);
    }
    let mut sub_a_row = vec!["Subtotal A".to_string()];
    let mut sub_a_nums = Vec::with_capacity(nc);
    for &v in &sub_a {
        sub_a_row.push(v.to_string());
        sub_a_nums.push(v as f64);
    }
    rows.push(sub_a_row);
    nums.push(sub_a_nums);

    let mut sub_b = vec![0i64; nc];
    for r in 0..rows_b as usize {
        let mut row = vec![format!("Line B{} p{}", r + 1, page + 1)];
        let mut nv = Vec::with_capacity(nc);
        for c in 0..nc {
            let v = ((page + 1) * 130 + (r + 1) * 41 + (c + 1) * 23) as i64;
            sub_b[c] += v;
            row.push(v.to_string());
            nv.push(v as f64);
        }
        rows.push(row);
        nums.push(nv);
    }
    let mut sub_b_row = vec!["Subtotal B".to_string()];
    let mut sub_b_nums = Vec::with_capacity(nc);
    for &v in &sub_b {
        sub_b_row.push(v.to_string());
        sub_b_nums.push(v as f64);
    }
    rows.push(sub_b_row);
    nums.push(sub_b_nums);

    let mut grand_row = vec!["Grand total".to_string()];
    let mut grand_nums = Vec::with_capacity(nc);
    for c in 0..nc {
        let v = sub_a[c] + sub_b[c];
        grand_row.push(format!("$ {v}"));
        grand_nums.push(v as f64);
    }
    rows.push(grand_row);
    nums.push(grand_nums);
    (rows, nums)
}
fn draw_row3(c: &mut String, y: u32, row: &[String]) {
    text_at(c, 40, y, &row[0]);
    text_at(c, 240, y, &row[1]);
    text_at(c, 430, y, &row[2]);
}

/// Helvetica advance width in points at 7.5 pt for the multi-level heading labels, so each flush
/// right label's right edge says which columns it heads.
fn multilevel_width(s: &str) -> f32 {
    let em: f32 = s
        .chars()
        .map(|ch| match ch {
            'i' | 'l' | 'j' => 0.222,
            ' ' | 't' | 'f' | 'I' | '.' | ',' | '/' => 0.278,
            '(' | ')' | 'r' | '-' => 0.333,
            's' | 'c' | 'k' | 'v' | 'x' | 'y' | 'z' => 0.5,
            'F' | 'T' => 0.611,
            'S' => 0.667,
            'N' | 'D' => 0.722,
            'O' => 0.778,
            'm' => 0.833,
            _ => 0.556,
        })
        .sum();
    em * 7.5
}

fn flush_right(c: &mut String, right: f32, y: f32, s: &str) {
    text_at_f(c, 7.5, right - multilevel_width(s), y, s);
}

fn multilevel_headers(variant: u8) -> Vec<String> {
    MULTILEVEL_HEADERS[usize::from(variant.min(2))].iter().map(|s| (*s).to_string()).collect()
}

fn multilevel_rows(variant: u8) -> Vec<Vec<String>> {
    let mut head = vec![String::new()];
    head.extend(multilevel_headers(variant));
    let mut out = vec![head];
    for (label, values) in [
        ("Opening", ["240", "170", "486", "664", "726", "834"]),
        ("Additions", ["54", "48", "107", "123", "161", "171"]),
        ("Closing", ["294", "218", "593", "787", "887", "1,005"]),
    ] {
        let mut row = vec![label.to_string()];
        row.extend(values.iter().map(|s| (*s).to_string()));
        out.push(row);
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LastTable {
    Ledger(Side),
    Section(Section),
    Summary { earlier: Section },
}

/// The document of `pages`, each US Letter, with optional planted host bugs.
fn document(pages: &[Page], bug: Option<&str>) -> Vec<u8> {
    let drop_rule = bug == Some(BUG);
    let join_sections = bug == Some(BUG_SECTIONS);
    let separate_weight = bug == Some(BUG_WEIGHT);
    let cover_border = bug == Some(BUG_BORDER);
    let merge_tight = bug == Some(BUG_TIGHT_MERGE);
    let shift_currency = bug == Some(BUG_TIGHT_CURRENCY);
    let merge_rf_footnotes = bug == Some(BUG_ROLLFORWARD_FOOTNOTES);
    let drop_seg_right = bug == Some(BUG_SEGMENTED_SUBTOTALS);
    let drop_multilevel = bug == Some(BUG_MULTILEVEL_HEADINGS);
    let n = pages.len();
    let mut objs = vec!["<< /Type /Catalog /Pages 2 0 R >>".to_string()];
    let kids: Vec<String> = (0..n).map(|i| format!("{} 0 R", 4 + 2 * i)).collect();
    objs.push(format!("<< /Type /Pages /Kids [{}] /Count {n} /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> >>", kids.join(" ")));
    objs.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into());
    let mut last: Option<LastTable> = None;
    for (p, page) in pages.iter().enumerate() {
        let mut c = String::new();
        match *page {
            Page::Pair { left, right, at } => {
                if !drop_rule {
                    let longest = left.max(right);
                    c += &format!("250 {} m 250 {} l S\n", TOP - longest as u32 * STEP - 10, TOP + 25);
                }
                for (side, body) in page.ledgers() {
                    let x = if side == Side::Left { 40 } else { at };
                    for (r, row) in rows(p, side, body).iter().enumerate() {
                        text_at(&mut c, x, TOP - r as u32 * STEP, &row[0]);
                        text_at(&mut c, x + 110, TOP - r as u32 * STEP, &row[1]);
                    }
                    last = Some(LastTable::Ledger(side));
                }
            }
            Page::Alone { side, rows: body, at } => {
                let x = if side == Side::Left { 40 } else { at };
                for (r, row) in rows(p, side, body).iter().enumerate() {
                    text_at(&mut c, x, TOP - r as u32 * STEP, &row[0]);
                    text_at(&mut c, x + 110, TOP - r as u32 * STEP, &row[1]);
                }
                last = Some(LastTable::Ledger(side));
            }
            Page::Section { start, rows: count } => {
                let prev_sec = match last {
                    Some(LastTable::Section(s)) => Some(s),
                    _ => None,
                };
                let mut table = section_rows(p, start, count, prev_sec);
                if join_sections
                    && let SectionStart::Heading(sec) = start
                {
                    match last {
                        Some(LastTable::Section(prev)) if prev != sec => {
                            let h = prev.head();
                            table[0] = vec![format!("{} (continued)", h[0]), h[1].to_string(), h[2].to_string()];
                        }
                        Some(LastTable::Summary { earlier }) if earlier == sec => {
                            table[0] = vec![format!("{} (continued)", SUMMARY_HEAD[0]), SUMMARY_HEAD[1].to_string(), SUMMARY_HEAD[2].to_string()];
                        }
                        _ => {}
                    }
                }
                for (r, row) in table.iter().enumerate() {
                    draw_row3(&mut c, TOP - r as u32 * STEP, row);
                }
                last = Some(LastTable::Section(match start {
                    SectionStart::Heading(s) => s,
                    SectionStart::Continued | SectionStart::Data { .. } => prev_sec.unwrap_or(Section::Added),
                }));
            }
            Page::Stacked { first, rows_first, rows_second } => {
                let mut t1 = section_rows(p, SectionStart::Heading(first), rows_first, None);
                if join_sections
                    && let Some(LastTable::Section(prev)) = last
                    && prev != first
                {
                    let h = prev.head();
                    t1[0] = vec![format!("{} (continued)", h[0]), h[1].to_string(), h[2].to_string()];
                }
                let mut y = TOP;
                for row in &t1 {
                    draw_row3(&mut c, y, row);
                    y -= STEP;
                }
                y -= STEP;
                text_at(&mut c, 40, y, "Regional overview for the quarter.");
                y -= STEP * 2;
                for row in summary_rows(p, rows_second) {
                    draw_row3(&mut c, y, &row);
                    y -= STEP;
                }
                last = Some(LastTable::Summary { earlier: first });
            }
            Page::Weighted { divided, body_first, body_lines } => {
                let lead = format!("{} Holdings {}", LABELS[(p + 3) % LABELS.len()], p + 1);
                text_at_size(&mut c, 10, 40, 750, &lead);
                text_at_size(&mut c, 10, 40, 700, "PE Ratio");
                text_at_size(&mut c, 10, 205, 700, "PB Ratio");
                text_at_size(&mut c, 10, 370, 700, "Dividend yield");
                text_at_size(&mut c, 10, 40, 682, "42.50");
                text_at_size(&mut c, 10, 205, 682, "5.20");
                text_at_size(&mut c, 10, 370, 682, "0.50%");
                c += "0.7 G 40 662 m 435 662 l S 0 G\n";
                if divided || (separate_weight && !divided) {
                    c += "395 580 m 395 650 l S\n";
                }
                let label = weighted_label(p);
                let pct = weighted_pct(p);
                let body = weighted_body(p);
                if body_first {
                    text_at_size(&mut c, 10, 40, 620, &body);
                    if body_lines >= 2 {
                        text_at_size(&mut c, 10, 40, 606, "It distributes spare parts nationwide through partner stores.");
                    }
                    text_at_size(&mut c, 10, 40, 640, &label);
                    text_at_size(&mut c, 10, 408, 640, pct);
                } else {
                    text_at_size(&mut c, 10, 40, 640, &label);
                    text_at_size(&mut c, 10, 408, 640, pct);
                    text_at_size(&mut c, 10, 40, 620, &body);
                    if body_lines >= 2 {
                        text_at_size(&mut c, 10, 40, 606, "It distributes spare parts nationwide through partner stores.");
                    }
                }
                last = None;
            }
            Page::Bordered { kind, close } => {
                let heading = bordered_heading(p);
                text_at(&mut c, 72, 720, &heading);
                let h = if close { " h" } else { "" };
                let (shape, op) = if cover_border && kind != BorderKind::SolidCover {
                    ("50 690 m 260 690 l 260 750 l 50 750 l", "f")
                } else {
                    match kind {
                        BorderKind::OpenBevel => ("68 700 m 64 696 l 64 740 l 260 740 l 256 736 l 68 736 l", "f"),
                        BorderKind::OpenFive => ("64 700 m 64 740 l 260 740 l 260 736 l 68 736 l", "f"),
                        BorderKind::SplitLines => ("64 700 m 64 740 l 64 740 m 260 740 l", "f"),
                        BorderKind::EvenOddFrame => ("50 690 m 260 690 l 260 750 l 50 750 l 60 700 m 250 700 l 250 740 l 60 740 l", "f*"),
                        BorderKind::SolidCover => ("50 690 m 260 690 l 260 750 l 50 750 l", "f"),
                    }
                };
                c += &format!("0 g {shape}{h} {op}\n");
                text_at_size(&mut c, 10, 40, 675, &format!("Summary for item {}.", p + 1));
                text_at_size(&mut c, 10, 40, 650, "PE Ratio");
                text_at_size(&mut c, 10, 205, 650, "PB Ratio");
                text_at_size(&mut c, 10, 370, 650, "Dividend yield");
                text_at_size(&mut c, 10, 40, 632, "42.50");
                text_at_size(&mut c, 10, 205, 632, "5.20");
                text_at_size(&mut c, 10, 370, 632, "0.50%");
                text_at_size(&mut c, 10, 40, 600, &format!("Notes for item {}.", p + 1));
                last = None;
            }
            Page::TightNumeric { cols, gap_pct, currency, style, group_row, trailing_prose } => {
                let lead = format!("{} schedule for {} division.", LABELS[p % LABELS.len()], CATEGORIES[p % CATEGORIES.len()]);
                text_at_f(&mut c, TIGHT_SIZE, TIGHT_LABEL_X, 725.0, &lead);
                let (head, body) = tight_spec(p, cols, currency, group_row);
                let bounds = tight_col_bounds(&head, &body, gap_pct);
                let nc = cols as usize;
                let y_head = 695.0f32;
                let step = 16.0f32;
                text_at_f(&mut c, TIGHT_SIZE, TIGHT_LABEL_X, y_head, &head[0]);
                for k in 0..nc {
                    let h = &head[k + 1];
                    let x = if merge_tight && k + 1 == nc && nc >= 2 {
                        bounds[k - 1].1 + 1.5
                    } else {
                        bounds[k].1 - helv_width(TIGHT_SIZE, h)
                    };
                    text_at_f(&mut c, TIGHT_SIZE, x, y_head, h);
                }
                let mut y = y_head - 18.0;
                let mut y_total = y;
                for (ri, row) in body.iter().enumerate() {
                    let lx = if row.indent { TIGHT_LABEL_X + 6.0 } else { TIGHT_LABEL_X };
                    text_at_f(&mut c, TIGHT_SIZE, lx, y, &row.label);
                    for (k, val) in row.values.iter().enumerate() {
                        let vw = helv_width(TIGHT_SIZE, val);
                        let collapsed = merge_tight && k + 1 == nc && nc >= 2;
                        if let Some(sign) = row.sign {
                            let sw = helv_width(TIGHT_SIZE, sign);
                            if collapsed {
                                let sx = bounds[k - 1].1 + 1.5;
                                text_at_f(&mut c, TIGHT_SIZE, sx, y, sign);
                                text_at_f(&mut c, TIGHT_SIZE, sx + sw + TIGHT_SIGN_GAP, y, val);
                            } else {
                                let ax = bounds[k].1 - vw;
                                let sx = if shift_currency && k > 0 {
                                    bounds[k - 1].1 + 0.4
                                } else {
                                    ax - TIGHT_SIGN_GAP - sw
                                };
                                text_at_f(&mut c, TIGHT_SIZE, sx, y, sign);
                                text_at_f(&mut c, TIGHT_SIZE, ax, y, val);
                            }
                        } else {
                            let x = if collapsed { bounds[k - 1].1 + 1.5 } else { bounds[k].1 - vw };
                            text_at_f(&mut c, TIGHT_SIZE, x, y, val);
                        }
                    }
                    if ri + 1 == body.len() {
                        y_total = y;
                    }
                    y -= step;
                }
                let rule_start = match style {
                    TightStyle::Borderless => None,
                    TightStyle::TrailingRules => Some(0),
                    TightStyle::HalfRules => Some(nc / 2),
                };
                if let Some(start_col) = rule_start {
                    let x0 = bounds[start_col].0 - 2.0;
                    let x1 = bounds[nc - 1].1 + 2.0;
                    for ry in [y_head - 5.0, y_total + 11.0, y_total - 4.0] {
                        c += &format!("{x0:.2} {ry:.2} m {x1:.2} {ry:.2} l S\n");
                    }
                }
                if trailing_prose {
                    text_at_f(&mut c, TIGHT_SIZE, TIGHT_LABEL_X, y_total - 28.0, &tight_prose(p));
                }
                last = None;
            }
            Page::BooktabsPair { cols_a, cols_b, gap_pct, trailing_prose } => {
                let lead = format!("Table {}: {} baseline metrics for {}.", 2 * p + 1, LABELS[(p + 5) % LABELS.len()], CATEGORIES[(p + 1) % CATEGORIES.len()]);
                text_at_f(&mut c, TIGHT_SIZE, TIGHT_LABEL_X, 725.0, &lead);
                let ta = booktabs_rows(p, false, cols_a);
                let tb = booktabs_rows(p, true, cols_b);
                let rule_right = booktabs_width(&ta, gap_pct).max(booktabs_width(&tb, gap_pct)) + 8.0;
                let bot_a = draw_booktabs_table(&mut c, 690.0, &ta, gap_pct, rule_right, merge_tight);
                let cap_y = bot_a - 22.0;
                text_at_f(&mut c, TIGHT_SIZE, TIGHT_LABEL_X, cap_y, &booktabs_caption(p));
                let bot_b = draw_booktabs_table(&mut c, cap_y - 34.0, &tb, gap_pct, rule_right, merge_tight);
                if trailing_prose {
                    text_at_f(&mut c, TIGHT_SIZE, TIGHT_LABEL_X, bot_b - 24.0, &booktabs_prose(p));
                }
                last = None;
            }
            Page::Headerless { style, cols, rows: count } => {
                let lead = format!("Schedule {} for {} balances.", p + 1, CATEGORIES[p % CATEGORIES.len()]);
                text_at_f(&mut c, TIGHT_SIZE, 40.0, 745.0, &lead);
                let table = headerless_rows(p, cols, count);
                let nc = cols as usize;
                let nr = table.len();
                let x_label = 40.0_f32;
                let col_w = 82.0_f32;
                let x_first = 210.0_f32;
                let right = x_first + col_w * nc as f32;
                let top_y = 720.0_f32;
                let step = 20.0_f32;
                let bot_y = top_y - step * nr as f32;
                if matches!(style, HeaderlessStyle::Lattice | HeaderlessStyle::Hybrid) {
                    for r in 0..=nr {
                        let y = top_y - step * r as f32;
                        c += &format!("{x_label:.2} {y:.2} m {right:.2} {y:.2} l S\n");
                    }
                }
                if style == HeaderlessStyle::Lattice {
                    c += &format!("{x_label:.2} {bot_y:.2} m {x_label:.2} {top_y:.2} l S\n");
                    for k in 0..=nc {
                        let x = x_first + col_w * k as f32;
                        c += &format!("{x:.2} {bot_y:.2} m {x:.2} {top_y:.2} l S\n");
                    }
                }
                for (r, row) in table.iter().enumerate() {
                    let y = top_y - step * r as f32 - 14.0;
                    text_at_f(&mut c, TIGHT_SIZE, x_label + 6.0, y, &row[0]);
                    for k in 0..nc {
                        let val = &row[k + 1];
                        let rx = x_first + col_w * (k + 1) as f32 - 6.0;
                        text_at_f(&mut c, TIGHT_SIZE, rx - helv_width(TIGHT_SIZE, val), y, val);
                    }
                }
                last = None;
            }
            Page::RollforwardPair { cols, rows_a, rows_b, footnotes } => {
                let nc = cols as usize;
                let x0 = 40.0_f32;
                let x_first = 200.0_f32;
                let col_w = 78.0_f32;
                let right = x_first + col_w * nc as f32;
                let col_right: Vec<f32> = (0..nc).map(|k| x_first + col_w * (k + 1) as f32 - 6.0).collect();
                let draw_rf = |out: &mut String, start_y: f32, title: &str, data: &[Vec<String>]| -> f32 {
                    let sz = 7.5_f32;
                    text_at_f(out, 8.0, x0 + 4.0, start_y + 4.0, title);
                    *out += &format!("{x0:.2} {start_y:.2} m {right:.2} {start_y:.2} l S\n");
                    // Group heading band (right-aligned over pairs of columns).
                    for g in 0..(nc / 2) {
                        let lbl = format!("Group {}", g + 1);
                        let rx = col_right[g * 2 + 1];
                        text_at_f(out, sz, rx - helv_width(sz, &lbl), start_y - 10.0, &lbl);
                    }
                    let y1 = start_y - 14.0;
                    *out += &format!("{x0:.2} {y1:.2} m {right:.2} {y1:.2} l S\n");
                    // Year band.
                    for (k, &rx) in col_right.iter().enumerate() {
                        let yr = if k % 2 == 0 { "2024" } else { "2023" };
                        text_at_f(out, sz, rx - helv_width(sz, yr), y1 - 10.0, yr);
                    }
                    let y2 = y1 - 12.0;
                    *out += &format!("{x0:.2} {y2:.2} m {right:.2} {y2:.2} l S\n");
                    // Units band.
                    text_at_f(out, sz, x0 + 4.0, y2 - 10.0, "In units");
                    let y3 = y2 - 12.0;
                    *out += &format!("{x0:.2} {y3:.2} m {right:.2} {y3:.2} l S\n");
                    // 12pt empty spacer band.
                    let mut y = y3 - 12.0;
                    *out += &format!("{x0:.2} {y:.2} m {right:.2} {y:.2} l S\n");
                    for row in data {
                        text_at_f(out, sz, x0 + 4.0, y - 10.0, &row[0]);
                        for (k, &rx) in col_right.iter().enumerate() {
                            let val = &row[k + 1];
                            text_at_f(out, sz, rx - helv_width(sz, val), y - 10.0, val);
                        }
                        y -= 12.0;
                        *out += &format!("{x0:.2} {y:.2} m {right:.2} {y:.2} l S\n");
                    }
                    y
                };
                let da = headerless_rows(p, cols, rows_a);
                let db = headerless_rows(p + 11, cols, rows_b);
                let bot_a = draw_rf(&mut c, 744.0, &format!("Allowance rollforward schedule {}", p + 1), &da);
                let start_b = if footnotes {
                    let fsz = if merge_rf_footnotes { 7.5_f32 } else { 5.5_f32 };
                    text_at_f(&mut c, fsz, x0 + 4.0, bot_a - 10.0, "1");
                    text_at_f(&mut c, fsz, x0 + 11.0, bot_a - 10.0, "Including investor-level adjustments.");
                    text_at_f(&mut c, fsz, x0 + 4.0, bot_a - 18.0, "2");
                    text_at_f(&mut c, fsz, x0 + 11.0, bot_a - 18.0, "Impairments of 526 million are included.");
                    text_at_f(&mut c, fsz, x0 + 11.0, bot_a - 26.0, "The first segment accounts for 485 million.");
                    bot_a - 58.0
                } else {
                    bot_a - 30.0
                };
                let bot_b = draw_rf(&mut c, start_b, &rollforward_title_b(p), &db);
                text_at_f(&mut c, 7.0, x0 + 4.0, bot_b - 16.0, &format!("Note: Figures on page {} are in reporting currency.", p + 1));
                last = None;
            }
            Page::SegmentedSubtotals { cols, rows_a, rows_b, gap_tenths } => {
                let lead = format!("Statement {} for {} segments.", p + 1, CATEGORIES[p % CATEGORIES.len()]);
                text_at_f(&mut c, 10.0, 44.0, 745.0, &lead);
                let nc = cols as usize;
                let gap = gap_tenths as f32 / 10.0;
                let x0 = 44.0_f32;
                let col_w = 72.0_f32;
                let x_first = 564.0 - nc as f32 * col_w - (nc.saturating_sub(1)) as f32 * gap;
                let col_spans: Vec<(f32, f32)> = (0..nc)
                    .map(|k| {
                        let a = x_first + k as f32 * (col_w + gap);
                        (a, a + col_w)
                    })
                    .collect();
                let seg_rule = |out: &mut String, ry: f32, skip_last: bool| {
                    // Label cell rule touches column 0's rule; later columns are separated by `gap`.
                    *out += &format!("{x0:.2} {ry:.2} m {:.2} {ry:.2} l S\n", col_spans[0].0);
                    let limit = if skip_last { nc.saturating_sub(1) } else { nc };
                    for &(a, b) in &col_spans[..limit] {
                        *out += &format!("{a:.2} {ry:.2} m {b:.2} {ry:.2} l S\n");
                    }
                };
                let double_trailing_rule = |out: &mut String, ry: f32, skip_last: bool| {
                    let limit = if skip_last { nc.saturating_sub(1) } else { nc };
                    for off in [0.0_f32, 2.2] {
                        let yy = ry - off;
                        for &(a, b) in &col_spans[..limit] {
                            *out += &format!("{a:.2} {yy:.2} m {b:.2} {yy:.2} l S\n");
                        }
                    }
                };
                let (data, _) = segmented_subtotal_rows(p, cols, rows_a, rows_b);
                let sz = 9.0_f32;
                let mut y = 710.0_f32;
                seg_rule(&mut c, y + 10.0, drop_seg_right);
                let sub_a_idx = rows_a as usize;
                let sub_b_idx = rows_a as usize + 1 + rows_b as usize;
                let grand_idx = data.len() - 1;
                for (ri, row) in data.iter().enumerate() {
                    if ri == sub_a_idx || ri == sub_b_idx || ri == grand_idx {
                        seg_rule(&mut c, y + 10.0, drop_seg_right);
                    }
                    text_at_f(&mut c, sz, x0 + 6.0, y, &row[0]);
                    for (k, &(a, b)) in col_spans.iter().enumerate() {
                        let cell = &row[k + 1];
                        if let Some(num) = cell.strip_prefix("$ ") {
                            text_at_f(&mut c, sz, a + 3.0, y, "$");
                            text_at_f(&mut c, sz, b - 2.0 - helv_width(sz, num), y, num);
                        } else {
                            text_at_f(&mut c, sz, b - 2.0 - helv_width(sz, cell), y, cell);
                        }
                    }
                    if ri == grand_idx {
                        double_trailing_rule(&mut c, y - 3.5, drop_seg_right);
                    }
                    y -= 16.0;
                }
                last = None;
            }
            Page::MultiLevelHeadings { variant } => {
                let v = usize::from(variant.min(2));
                let lead = format!("Exposure schedule {} for {} portfolio.", p + 1, CATEGORIES[p % CATEGORIES.len()]);
                let note = format!("Figures for {} portfolio on page {} are in millions.", LABELS[p % LABELS.len()], p + 1);
                text_at_f(&mut c, 8.0, 40.0, 746.0, &lead);
                let mut y = 740.0_f32;
                let rule = |c: &mut String, y: f32| *c += &format!("40 {y:.2} m 560 {y:.2} l S\n");
                rule(&mut c, y);
                for level in MULTILEVEL_LEVELS[v] {
                    for &(x, text) in *level {
                        // On the planted bug, draw the parent heading inside column 5 so it collides
                        // with the right-hand group heading: group recognition fails and the raw
                        // grid keeps it on that one column instead of spreading it over its group.
                        let x = if drop_multilevel {
                            match (v, text) {
                                (0, "Lifetime loss") | (1, "Financial") | (2, "2024") => 495.0,
                                _ => x,
                            }
                        } else {
                            x
                        };
                        flush_right(&mut c, x, y - 9.0, text);
                    }
                    y -= 12.0;
                }
                rule(&mut c, y);
                for (x, label) in MULTILEVEL_COL_RIGHT.iter().zip(MULTILEVEL_YEARS[v]) {
                    flush_right(&mut c, *x, y - 9.0, label);
                }
                y -= 12.0;
                rule(&mut c, y);
                let rows = multilevel_rows(variant);
                for row in &rows[1..] {
                    text_at_f(&mut c, 7.5, 44.0, y - 9.0, &row[0]);
                    for (x, val) in MULTILEVEL_COL_RIGHT.iter().zip(&row[1..]) {
                        flush_right(&mut c, *x, y - 9.0, val);
                    }
                    y -= 12.0;
                    rule(&mut c, y);
                }
                text_at_f(&mut c, 8.0, 40.0, y - 24.0, &note);
                last = None;
            }
        }
        objs.push(format!("<< /Type /Page /Parent 2 0 R /Contents {} 0 R >>", 5 + 2 * p));
        objs.push(format!("<< /Length {} >>\nstream\n{c}endstream", c.len()));
    }
    common::pdf(&objs)
}

/// Markdown's tables: each its rows' cells, the header's rule left out.
fn md_tables(md: &str) -> Vec<Vec<Vec<String>>> {
    let mut out: Vec<Vec<Vec<String>>> = Vec::new();
    let mut open = false;
    for line in md.lines() {
        let Some(inner) = line.trim().strip_prefix('|').and_then(|l| l.strip_suffix('|')) else {
            open = false;
            continue;
        };
        let cells: Vec<String> = inner.split('|').map(|c| c.trim().to_string()).collect();
        if cells.iter().all(|c| !c.is_empty() && c.chars().all(|ch| matches!(ch, '-' | ':'))) {
            continue;
        }
        if !open {
            out.push(Vec::new());
            open = true;
        }
        out.last_mut().unwrap().push(cells);
    }
    out
}

/// The tables as Markdown should give them, page by page.
fn want_md(pages: &[Page]) -> Vec<Vec<Vec<String>>> {
    let mut out = Vec::new();
    let mut last_sec: Option<Section> = None;
    for (p, page) in pages.iter().enumerate() {
        match *page {
            Page::Pair { .. } | Page::Alone { .. } => {
                for (side, body) in page.ledgers() {
                    out.push(rows(p, side, body));
                }
                last_sec = None;
            }
            Page::Section { start, rows: count } => {
                out.push(section_rows(p, start, count, last_sec));
                last_sec = Some(match start {
                    SectionStart::Heading(s) => s,
                    SectionStart::Continued | SectionStart::Data { .. } => last_sec.unwrap_or(Section::Added),
                });
            }
            Page::Stacked { first, rows_first, rows_second } => {
                out.push(section_rows(p, SectionStart::Heading(first), rows_first, None));
                out.push(summary_rows(p, rows_second));
                last_sec = None;
            }
            Page::Weighted { .. } | Page::Bordered { .. } => {
                out.push(weighted_ratio_rows());
                last_sec = None;
            }
            Page::TightNumeric { cols, currency, group_row, .. } => {
                out.push(tight_rows(p, cols, currency, group_row));
                last_sec = None;
            }
            Page::BooktabsPair { cols_a, cols_b, .. } => {
                out.push(booktabs_rows(p, false, cols_a));
                out.push(booktabs_rows(p, true, cols_b));
                last_sec = None;
            }
            Page::Headerless { cols, rows: count, .. } => {
                out.push(headerless_rows(p, cols, count));
                last_sec = None;
            }
            Page::RollforwardPair { cols, rows_a, rows_b, .. } => {
                out.push(rollforward_pair_rows(p, false, cols, rows_a));
                out.push(rollforward_pair_rows(p, true, cols, rows_b));
                last_sec = None;
            }
            Page::SegmentedSubtotals { cols, rows_a, rows_b, .. } => {
                out.push(segmented_subtotal_rows(p, cols, rows_a, rows_b).0);
                last_sec = None;
            }
            Page::MultiLevelHeadings { variant } => {
                out.push(multilevel_rows(variant));
                last_sec = None;
            }
        }
    }
    out
}

/// Expected column count of each table on `page` for `page_tables().xs` checks.
fn want_page_cols(page: Page) -> Vec<usize> {
    match page {
        Page::Pair { .. } => vec![2, 2],
        Page::Alone { .. } => vec![2],
        Page::Section { .. } => vec![3],
        Page::Stacked { .. } => vec![3, 3],
        Page::Weighted { .. } | Page::Bordered { .. } => vec![3],
        Page::TightNumeric { cols, .. } => vec![cols as usize + 1],
        Page::BooktabsPair { cols_a, cols_b, .. } => vec![cols_a as usize + 1, cols_b as usize + 1],
        Page::Headerless { cols, .. } => vec![cols as usize + 1],
        Page::RollforwardPair { cols, .. } => vec![cols as usize + 1, cols as usize + 1],
        Page::SegmentedSubtotals { cols, .. } => vec![cols as usize + 1],
        Page::MultiLevelHeadings { .. } => vec![7],
    }
}

/// Excel's sheets as rows each: a ledger runs on from the page before when that page's last ledger
/// is on the same side as this page's first (the same columns, nothing between), its repeated
/// header dropped; ledgers on opposite sides never join. A three-column section continues only for
/// an exact or "(continued)" repeated header (dropped) or bare data rows (kept), and
/// splits when the section name changes or matches an earlier table on the preceding page.
fn want_sheets(pages: &[Page]) -> Vec<usize> {
    let mut out: Vec<usize> = Vec::new();
    let mut last: Option<LastTable> = None;
    for page in pages {
        match *page {
            Page::Pair { .. } | Page::Alone { .. } => {
                for (k, (side, body)) in page.ledgers().into_iter().enumerate() {
                    if k == 0 && last == Some(LastTable::Ledger(side)) && let Some(n) = out.last_mut() {
                        *n += body;
                    } else {
                        out.push(body + 1);
                    }
                    last = Some(LastTable::Ledger(side));
                }
            }
            Page::Section { start, rows: count } => match start {
                SectionStart::Heading(sec) => {
                    if last == Some(LastTable::Section(sec)) && let Some(n) = out.last_mut() {
                        *n += count;
                    } else {
                        out.push(count + 1);
                    }
                    last = Some(LastTable::Section(sec));
                }
                SectionStart::Continued => {
                    let Some(LastTable::Section(sec)) = last else { unreachable!("Continued only follows a Section") };
                    *out.last_mut().unwrap() += count;
                    last = Some(LastTable::Section(sec));
                }
                SectionStart::Data { .. } => {
                    let Some(LastTable::Section(sec)) = last else { unreachable!("Data only follows a Section") };
                    *out.last_mut().unwrap() += count;
                    last = Some(LastTable::Section(sec));
                }
            },
            Page::Stacked { first, rows_first, rows_second } => {
                if last == Some(LastTable::Section(first)) && let Some(n) = out.last_mut() {
                    *n += rows_first;
                } else {
                    out.push(rows_first + 1);
                }
                out.push(rows_second + 1);
                last = Some(LastTable::Summary { earlier: first });
            }
            Page::Weighted { .. } | Page::Bordered { .. } => {
                out.push(2);
                last = None;
            }
            Page::TightNumeric { currency, group_row, .. } => {
                let extra = usize::from(currency != Currency::None) + usize::from(group_row);
                out.push(5 + extra);
                last = None;
            }
            Page::BooktabsPair { .. } => {
                out.push(4);
                out.push(4);
                last = None;
            }
            Page::Headerless { rows: count, .. } => {
                out.push(count as usize);
                last = None;
            }
            Page::RollforwardPair { rows_a, rows_b, .. } => {
                out.push(rows_a as usize + 1);
                out.push(rows_b as usize + 1);
                last = None;
            }
            Page::SegmentedSubtotals { rows_a, rows_b, .. } => {
                out.push(rows_a as usize + rows_b as usize + 3);
                last = None;
            }
            Page::MultiLevelHeadings { .. } => {
                out.push(4);
                last = None;
            }
        }
    }
    out
}

/// A page table's grid shape and merged cells, checked for valid, non-overlapping spans.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct PageSpans {
    rows: usize,
    cols: usize,
    spans: Vec<[usize; 4]>,
}

/// Summary of one exported Excel sheet: row count, whether row 1/2 value cells are numeric, and
/// whether opening + deltas numerically reconcile to closing in every value column.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct SheetSummary {
    rows: usize,
    /// For each 1-based row index present, the parsed numeric values in value columns (col >= B),
    /// where `None` means the cell was stored as a shared string or missing.
    row_nums: Vec<Vec<Option<f64>>>,
    frozen: bool,
}

/// What the host saw: Markdown's tables found automatically and from alignment only, each page's
/// `page_tables()` column-edge `xs` arrays and span geometry, flow `header_rows` per table, and
/// each Excel sheet's row count and numeric cell summary.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Exported {
    auto: Vec<Vec<Vec<String>>>,
    stream: Vec<Vec<Vec<String>>>,
    stream_non_rf: Vec<Vec<Vec<String>>>,
    auto_md: String,
    stream_md: String,
    sheets: Vec<usize>,
    sheet_details: Vec<SheetSummary>,
    header_rows: Vec<usize>,
    page_xs: Vec<Vec<Vec<f64>>>,
    page_spans: Vec<Vec<PageSpans>>,
    json_flow: Value,
    sheet_headers: Vec<Vec<String>>,
}

fn run(doc: &Document, pages: usize, opts: Options) -> Result<Vec<u8>, Failure> {
    let mut buf = Vec::new();
    let all: Vec<usize> = (0..pages).collect();
    common::ok("export", export(doc, &all, &opts, None, &CancelToken::new(), &mut buf))?;
    Ok(buf)
}

/// Planted-bug XML mutator: converts row-1 numeric cells on unfrozen (headerless) sheets into
/// `t="s"` text cells so `sheets()` observes the exact symptom of forcing `header_rows = 1`.
fn force_row1_text_in_xlsx(xlsx: Vec<u8>) -> Result<Vec<u8>, Failure> {
    use std::io::Write;
    let mut zin = common::ok("xlsx-zip-in", zip::ZipArchive::new(std::io::Cursor::new(xlsx)))?;
    let mut out = Vec::new();
    {
        let mut zout = zip::ZipWriter::new(std::io::Cursor::new(&mut out));
        for idx in 0..zin.len() {
            let mut f = common::ok("xlsx-entry", zin.by_index(idx))?;
            let name = common::ok("xlsx-name", f.name())?.into_owned();
            let mut data = Vec::new();
            common::ok("xlsx-read", f.read_to_end(&mut data))?;
            if name.starts_with("xl/worksheets/sheet") && name.ends_with(".xml") {
                let xml = String::from_utf8_lossy(&data);
                if !xml.contains("state=\"frozen\"") {
                    let mut mutated = String::with_capacity(xml.len() + 64);
                    let mut rest = xml.as_ref();
                    while let Some(pos) = rest.find("<c r=\"") {
                        mutated.push_str(&rest[..pos]);
                        rest = &rest[pos..];
                        let Some(gt) = rest.find('>') else {
                            break;
                        };
                        let open = &rest[..gt + 1];
                        let cell_ref = open
                            .strip_prefix("<c r=\"")
                            .and_then(|s| s.split('"').next())
                            .unwrap_or("");
                        let col_len = cell_ref.bytes().take_while(|b| b.is_ascii_uppercase()).count();
                        let row_is_1 = &cell_ref[col_len..] == "1";
                        let is_value_col = col_len > 0 && &cell_ref[..col_len] != "A";
                        if row_is_1 && is_value_col && !open.contains(" t=") && !open.ends_with("/>") {
                            mutated.push_str(&open[..open.len() - 1]);
                            mutated.push_str(" t=\"s\">");
                        } else {
                            mutated.push_str(open);
                        }
                        rest = &rest[gt + 1..];
                    }
                    mutated.push_str(rest);
                    data = mutated.into_bytes();
                }
            }
            let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            common::ok("xlsx-start", zout.start_file(&name, opts))?;
            common::ok("xlsx-write", zout.write_all(&data))?;
        }
        common::ok("xlsx-finish", zout.finish())?;
    }
    Ok(out)
}

fn sheets(xlsx: Vec<u8>) -> Result<(Vec<usize>, Vec<SheetSummary>), Failure> {
    let mut zip = common::ok("xlsx-zip", zip::ZipArchive::new(std::io::Cursor::new(xlsx)))?;
    let mut counts = Vec::new();
    let mut details = Vec::new();
    for i in 1.. {
        let Ok(mut f) = zip.by_name(&format!("xl/worksheets/sheet{i}.xml")) else { break };
        let mut xml = String::new();
        common::ok("xlsx-sheet", f.read_to_string(&mut xml))?;
        let row_count = xml.matches("<row ").count();
        let frozen = xml.contains("state=\"frozen\"");
        let mut row_nums: Vec<Vec<Option<f64>>> = vec![Vec::new(); row_count];
        for seg in xml.split("<c r=\"").skip(1) {
            let Some(end_ref) = seg.find('"') else { continue };
            let cell_ref = &seg[..end_ref];
            let col_str: String = cell_ref.chars().take_while(|c| c.is_ascii_uppercase()).collect();
            let row_1: usize = cell_ref[col_str.len()..].parse().unwrap_or(0);
            if col_str.is_empty() || row_1 == 0 || row_1 > row_count || col_str == "A" {
                continue;
            }
            let col_idx = col_str.bytes().fold(0usize, |acc, b| acc * 26 + (b - b'A' + 1) as usize).saturating_sub(2);
            let Some(open_end) = seg.find('>') else { continue };
            let open = &seg[..open_end];
            let is_str = open.contains(" t=\"s\"") || open.contains(" t=\"str\"") || open.contains(" t=\"inlineStr\"");
            let val = if open.ends_with('/') || is_str {
                None
            } else {
                let body = &seg[open_end + 1..];
                body.find("</c>").and_then(|close| {
                    let inner = &body[..close];
                    let v0 = inner.find("<v>")? + 3;
                    let v1 = inner[v0..].find("</v>")? + v0;
                    inner[v0..v1].parse::<f64>().ok()
                })
            };
            let entry = &mut row_nums[row_1 - 1];
            if entry.len() <= col_idx {
                entry.resize(col_idx + 1, None);
            }
            entry[col_idx] = val;
        }
        counts.push(row_count);
        details.push(SheetSummary { rows: row_count, row_nums, frozen });
    }
    Ok((counts, details))
}

/// The first row's cell strings, by column, of each exported worksheet.
fn sheet_header_rows(xlsx: &[u8]) -> Result<Vec<Vec<String>>, Failure> {
    let mut zip = common::ok("xlsx-headers-zip", zip::ZipArchive::new(std::io::Cursor::new(xlsx)))?;
    let mut shared = Vec::new();
    if let Ok(mut f) = zip.by_name("xl/sharedStrings.xml") {
        let mut xml = String::new();
        common::ok("xlsx-shared-strings", f.read_to_string(&mut xml))?;
        let doc = common::ok("xlsx-shared-strings-xml", roxmltree::Document::parse(&xml))?;
        for si in doc.descendants().filter(|n| n.has_tag_name("si")) {
            let mut text = String::new();
            for t in si.descendants().filter(|n| n.has_tag_name("t")) {
                if let Some(s) = t.text() {
                    text.push_str(s);
                }
            }
            shared.push(text);
        }
    }
    let mut out = Vec::new();
    for i in 1.. {
        let Ok(mut f) = zip.by_name(&format!("xl/worksheets/sheet{i}.xml")) else { break };
        let mut xml = String::new();
        common::ok("xlsx-headers-sheet", f.read_to_string(&mut xml))?;
        let doc = common::ok("xlsx-headers-sheet-xml", roxmltree::Document::parse(&xml))?;
        let mut cells: Vec<String> = Vec::new();
        for c in doc.descendants().filter(|n| n.has_tag_name("c")) {
            let Some(cell_ref) = c.attribute("r") else { continue };
            let col_str: String = cell_ref.chars().take_while(|ch| ch.is_ascii_uppercase()).collect();
            let row: usize = cell_ref[col_str.len()..].parse().unwrap_or(0);
            if row != 1 || col_str.is_empty() {
                continue;
            }
            let col_idx = col_str.bytes().fold(0usize, |acc, b| acc * 26 + (b - b'A' + 1) as usize).saturating_sub(1);
            let value = match c.attribute("t") {
                Some("s") => c
                    .children()
                    .find(|n| n.is_element() && n.has_tag_name("v"))
                    .and_then(|v| v.text())
                    .and_then(|raw| raw.trim().parse::<usize>().ok())
                    .and_then(|idx| shared.get(idx))
                    .cloned()
                    .unwrap_or_default(),
                Some("inlineStr") => {
                    let mut text = String::new();
                    for t in c.descendants().filter(|n| n.has_tag_name("t")) {
                        if let Some(s) = t.text() {
                            text.push_str(s);
                        }
                    }
                    text
                }
                _ => c
                    .children()
                    .find(|n| n.is_element() && n.has_tag_name("v"))
                    .and_then(|v| v.text())
                    .unwrap_or("")
                    .to_string(),
            };
            if cells.len() <= col_idx {
                cells.resize(col_idx + 1, String::new());
            }
            cells[col_idx] = value;
        }
        out.push(cells);
    }
    Ok(out)
}

/// The 1-based page a JSON flow block came from, by its region or its source lines.
fn json_block_page(block: &Value) -> Option<usize> {
    block
        .get("region")
        .and_then(|r| r.get("page"))
        .and_then(Value::as_u64)
        .or_else(|| {
            block
                .get("source")
                .and_then(Value::as_array)
                .and_then(|s| s.first())
                .and_then(|e| e.get("page"))
                .and_then(Value::as_u64)
        })
        .map(|p| p as usize)
}

/// Data-column headers (row 0 after the label column) of the JSON table on `page`.
fn json_page_headers(json: &Value, page: usize) -> Result<Vec<String>, Failure> {
    let blocks = json["blocks"].as_array().ok_or_else(|| Failure::assert("multilevel-json", "JSON flow has no blocks".to_string()))?;
    let tables: Vec<&Value> = blocks.iter().filter(|b| b["kind"] == "table" && json_block_page(b) == Some(page)).collect();
    if tables.len() != 1 {
        return Err(Failure::assert("multilevel-json-table", format!("page {page}: expected 1 JSON table, got {}", tables.len())));
    }
    let rows = tables[0]["rows"].as_array().ok_or_else(|| Failure::assert("multilevel-json-rows", format!("page {page}: table has no rows")))?;
    let header = rows
        .first()
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::assert("multilevel-json-header", format!("page {page}: table has no header row")))?;
    header
        .iter()
        .skip(1)
        .map(|v| v.as_str().map(str::to_string).ok_or_else(|| Failure::assert("multilevel-json-cell", format!("page {page}: header cell is not a string"))))
        .collect()
}

pub struct ExportHost;

pub struct Trial {
    dir: std::path::PathBuf,
}

impl Host for ExportHost {
    type App = Trial;
    type Action = Vec<Page>;
    type Reply = Exported;
    type Snap = ();

    fn open(&self, ctx: &HostCtx) -> Result<Trial, Failure> {
        Ok(Trial { dir: common::trial_dir(ctx, HOST)? })
    }

    fn act(&self, t: &mut Trial, pages: Vec<Page>, ctx: &HostCtx) -> Result<Exported, Failure> {
        let bug = ctx.bug.as_deref();
        let md_bug = bug.filter(|b| {
            matches!(
                *b,
                BUG | BUG_WEIGHT
                    | BUG_BORDER
                    | BUG_TIGHT_MERGE
                    | BUG_TIGHT_CURRENCY
                    | BUG_ROLLFORWARD_FOOTNOTES
                    | BUG_SEGMENTED_SUBTOTALS
                    | BUG_MULTILEVEL_HEADINGS
            )
        });
        let path = t.dir.join("doc.pdf");
        common::ok("write", std::fs::write(&path, document(&pages, md_bug)))?;
        let doc = common::ok("open", Document::open(&path))?;
        let md_raw = |tables| -> Result<String, Failure> { Ok(String::from_utf8_lossy(&run(&doc, pages.len(), Options { tables, ..Default::default() })?).into_owned()) };
        let auto_md = md_raw(Tables::Auto)?;
        let stream_md = md_raw(Tables::Stream)?;
        let cancel = CancelToken::new();
        let mut page_xs = Vec::with_capacity(pages.len());
        let mut page_spans = Vec::with_capacity(pages.len());
        for p in 0..pages.len() {
            let geoms = common::ok("page-tables", page_tables(&doc, p, &cancel))?;
            let mut xs = Vec::new();
            let mut spans = Vec::new();
            for g in geoms {
                spans.push(PageSpans {
                    rows: g.ys.len().saturating_sub(1),
                    cols: g.xs.len().saturating_sub(1),
                    spans: g.spans.iter().map(|s| [s.row, s.col, s.rows, s.cols]).collect(),
                });
                xs.push(g.xs);
            }
            page_xs.push(xs);
            page_spans.push(spans);
        }
        let xlsx_doc = if bug == Some(BUG_SECTIONS) {
            let xp = t.dir.join("xlsx.pdf");
            common::ok("write", std::fs::write(&xp, document(&pages, bug)))?;
            Some(common::ok("open", Document::open(&xp))?)
        } else {
            None
        };
        let xdoc = xlsx_doc.as_ref().unwrap_or(&doc);
        let all_pages: Vec<usize> = (0..pages.len()).collect();
        let pass = common::ok("pass", reader_export::Pass::sample(&doc, &cancel))?;
        let flowed = common::ok("flow", reader_export::flow(&doc, &all_pages, &pass, &cancel))?;
        let header_rows: Vec<usize> = flowed
            .blocks
            .iter()
            .filter_map(|b| match &b.block {
                reader_export::Block::Table { header_rows, .. } => Some(*header_rows),
                _ => None,
            })
            .collect();
        let json_bytes = common::ok("json", serde_json::to_vec(&flowed.to_json()))?;
        let json_flow: Value = serde_json::from_slice(&json_bytes).map_err(|e| Failure::assert("json-parse", e.to_string()))?;
        let mut xlsx_bytes = run(xdoc, pages.len(), Options { format: Format::Xlsx, ..Default::default() })?;
        if bug == Some(BUG_HEADERLESS_HEADER) {
            xlsx_bytes = force_row1_text_in_xlsx(xlsx_bytes)?;
        }
        let sheet_headers = sheet_header_rows(&xlsx_bytes)?;
        let (sheet_counts, sheet_details) = sheets(xlsx_bytes)?;
        let non_rf_pages: Vec<usize> = pages
            .iter()
            .enumerate()
            .filter_map(|(idx, p)| {
                (!matches!(
                    p,
                    Page::RollforwardPair { .. } | Page::SegmentedSubtotals { .. } | Page::MultiLevelHeadings { .. }
                ))
                .then_some(idx)
            })
            .collect();
        let stream_non_rf = if non_rf_pages.len() == pages.len() {
            md_tables(&stream_md)
        } else if non_rf_pages.is_empty() {
            Vec::new()
        } else {
            let mut buf = Vec::new();
            let opts = Options { tables: Tables::Stream, ..Default::default() };
            common::ok("export-stream-non-rf", export(&doc, &non_rf_pages, &opts, None, &cancel, &mut buf))?;
            md_tables(&String::from_utf8_lossy(&buf))
        };
        Ok(Exported {
            auto: md_tables(&auto_md),
            stream: md_tables(&stream_md),
            stream_non_rf,
            auto_md,
            stream_md,
            sheets: sheet_counts,
            sheet_details,
            header_rows,
            page_xs,
            page_spans,
            json_flow,
            sheet_headers,
        })
    }

    fn observe(&self, _: &Trial, _: &HostCtx) -> Option<()> {
        None
    }

    fn close(&self, t: Trial, _: &HostCtx) {
        let _ = std::fs::remove_dir_all(&t.dir);
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct State {
    pages: Vec<Page>,
}

pub struct ExportTables;

impl Test for ExportTables {
    type State = State;
    type Action = Page;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some("Side-by-side ledgers and cross-page sections exported to Markdown and Excel: each whole and distinct sections separate".into()),
            max_steps: Some(6),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, ExportHost)
    }

    fn state(&self) -> State {
        State::default()
    }

    fn choices(&self, w: &World<'_, State>) -> Vec<Choice<Page>> {
        let mut c = Vec::new();
        for at in RIGHT_AT {
            for left in 2..=6 {
                for right in (2..=6).filter(|r| *r != left) {
                    c.push(Choice::exact(Page::Pair { left, right, at }));
                }
            }
            for rows in 2..=6 {
                for side in [Side::Left, Side::Right] {
                    c.push(Choice::exact(Page::Alone { side, rows, at }).weight(2));
                }
            }
        }
        let prev = w.state.pages.last().copied();
        match prev {
            Some(Page::Stacked { first, .. }) => {
                // Repeat the earlier table's heading on the preceding page to exercise Branch 1.
                for rows in 2..=4 {
                    c.push(Choice::exact(Page::Section { start: SectionStart::Heading(first), rows }).weight(12));
                }
            }
            Some(Page::Section { .. }) => {
                for sec in [Section::Added, Section::Reduced, Section::Kept] {
                    for rows in 2..=4 {
                        c.push(Choice::exact(Page::Section { start: SectionStart::Heading(sec), rows }).weight(6));
                    }
                }
                for rows in 2..=4 {
                    c.push(Choice::exact(Page::Section { start: SectionStart::Continued, rows }).weight(6));
                }
                for words in [false, true] {
                    for rows in 3..=4 {
                        c.push(Choice::exact(Page::Section { start: SectionStart::Data { words }, rows }).weight(6));
                    }
                }
                for first in [Section::Added, Section::Reduced] {
                    c.push(Choice::exact(Page::Stacked { first, rows_first: 2, rows_second: 2 }).weight(6));
                }
            }
            _ => {
                for sec in [Section::Added, Section::Reduced, Section::Kept] {
                    for rows in 2..=4 {
                        c.push(Choice::exact(Page::Section { start: SectionStart::Heading(sec), rows }).weight(6));
                    }
                }
                for first in [Section::Added, Section::Reduced] {
                    c.push(Choice::exact(Page::Stacked { first, rows_first: 2, rows_second: 2 }).weight(6));
                }
            }
        }
        for divided in [false, true] {
            for body_first in [false, true] {
                for body_lines in [1, 2] {
                    c.push(Choice::exact(Page::Weighted { divided, body_first, body_lines }).weight(6));
                }
            }
        }
        for kind in [BorderKind::OpenBevel, BorderKind::OpenFive, BorderKind::SplitLines, BorderKind::EvenOddFrame, BorderKind::SolidCover] {
            for close in [false, true] {
                c.push(Choice::exact(Page::Bordered { kind, close }).weight(6));
            }
        }
        for variant in 0..=2 {
            c.push(Choice::exact(Page::MultiLevelHeadings { variant }).weight(30));
        }
        c.push(
            Choice::generated(
                "tight-numeric",
                g::object([(
                    "TightNumeric",
                    g::object([
                        ("cols", g::int(4, 8)),
                        ("gap_pct", g::int(60, 115)),
                        (
                            "currency",
                            g::frequency(vec![
                                (2, g::constant(Currency::None)),
                                (2, g::constant(Currency::Dollar)),
                                (1, g::constant(Currency::Euro)),
                                (1, g::constant(Currency::Pound)),
                            ]),
                        ),
                        (
                            "style",
                            g::frequency(vec![
                                (2, g::constant(TightStyle::Borderless)),
                                (1, g::constant(TightStyle::TrailingRules)),
                                (1, g::constant(TightStyle::HalfRules)),
                            ]),
                        ),
                        ("group_row", g::boolean()),
                        ("trailing_prose", g::boolean()),
                    ]),
                )]),
            )
            .weight(140),
        );
        c.push(
            Choice::generated(
                "booktabs-pair",
                g::object([(
                    "BooktabsPair",
                    g::object([
                        ("cols_a", g::int(4, 6)),
                        ("cols_b", g::int(4, 6)),
                        ("gap_pct", g::int(60, 115)),
                        ("trailing_prose", g::boolean()),
                    ]),
                )]),
            )
            .weight(60),
        );
        c.push(
            Choice::generated(
                "headerless",
                g::object([(
                    "Headerless",
                    g::object([
                        (
                            "style",
                            g::frequency(vec![
                                (1, g::constant(HeaderlessStyle::Lattice)),
                                (1, g::constant(HeaderlessStyle::Hybrid)),
                                (1, g::constant(HeaderlessStyle::Stream)),
                            ]),
                        ),
                        ("cols", g::int(2, 4)),
                        ("rows", g::int(3, 5)),
                    ]),
                )]),
            )
            .weight(80),
        );
        c.push(
            Choice::generated(
                "rollforward-pair",
                g::object([(
                    "RollforwardPair",
                    g::object([
                        ("cols", g::frequency(vec![(1, g::constant(2u8)), (1, g::constant(4u8))])),
                        ("rows_a", g::int(3, 5)),
                        ("rows_b", g::int(3, 4)),
                        ("footnotes", g::boolean()),
                    ]),
                )]),
            )
            .weight(70),
        );
        c.push(
            Choice::generated(
                "segmented-subtotals",
                g::object([(
                    "SegmentedSubtotals",
                    g::object([
                        ("cols", g::int(2, 4)),
                        ("rows_a", g::int(2, 3)),
                        ("rows_b", g::int(2, 3)),
                        ("gap_tenths", g::frequency(vec![(1, g::constant(35u8)), (1, g::constant(45u8)), (1, g::constant(65u8))])),
                    ]),
                )]),
            )
            .weight(70),
        );
        c
    }

    fn act(&self, w: &mut World<'_, State>, page: Page) -> Result<(), Failure> {
        w.state.pages.push(page);
        w.send(HOST, w.state.pages.clone());
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, State>, _: &Sent, reply: Value) -> Result<(), Failure> {
        let got: Exported = serde_json::from_value(reply).map_err(|e| Failure::assert("reply", e.to_string()))?;
        let pages = &w.state.pages;
        let want = want_md(pages);
        expect_eq!("markdown-ledgers-whole-and-alone", got.auto, want);
        if pages.iter().any(|p| matches!(p, Page::RollforwardPair { .. } | Page::SegmentedSubtotals { .. } | Page::MultiLevelHeadings { .. })) {
            let want_non_rf: Vec<Vec<Vec<String>>> = pages
                .iter()
                .enumerate()
                .filter(|(_, p)| !matches!(p, Page::RollforwardPair { .. } | Page::SegmentedSubtotals { .. } | Page::MultiLevelHeadings { .. }))
                .flat_map(|(p, page)| {
                    let mut single = Vec::new();
                    let all = want_md(&pages[..=p]);
                    let prev = if p == 0 { 0 } else { want_md(&pages[..p]).len() };
                    single.extend_from_slice(&all[prev..]);
                    let _ = page;
                    single
                })
                .collect();
            expect_eq!("markdown-stream-non-rollforward", got.stream_non_rf, want_non_rf);
        } else {
            expect_eq!("markdown-stream-ledgers-whole-and-alone", got.stream, want);
        }
        expect_eq!("excel-sheets-join-same-side-only", got.sheets, want_sheets(pages));
        // Check header_rows and numeric XLSX reconciliation for headerless and rollforward tables.
        let mut table_cursor = 0usize;
        let mut sheet_cursor = 0usize;
        let mut last_join: Option<LastTable> = None;
        for (p, page) in pages.iter().enumerate() {
            match *page {
                Page::Pair { .. } | Page::Alone { .. } => {
                    for (k, (side, _)) in page.ledgers().into_iter().enumerate() {
                        table_cursor += 1;
                        if !(k == 0 && last_join == Some(LastTable::Ledger(side))) {
                            sheet_cursor += 1;
                        }
                        last_join = Some(LastTable::Ledger(side));
                    }
                }
                Page::Section { start, .. } => {
                    let hr = got.header_rows.get(table_cursor).copied();
                    if matches!(start, SectionStart::Data { words: false }) {
                        expect_eq!("section-data-header-rows", hr, Some(0));
                    }
                    table_cursor += 1;
                    match start {
                        SectionStart::Heading(sec) => {
                            if last_join != Some(LastTable::Section(sec)) {
                                sheet_cursor += 1;
                            }
                            last_join = Some(LastTable::Section(sec));
                        }
                        SectionStart::Continued | SectionStart::Data { .. } => {}
                    }
                }
                Page::Stacked { first, .. } => {
                    table_cursor += 2;
                    if last_join != Some(LastTable::Section(first)) {
                        sheet_cursor += 1;
                    }
                    sheet_cursor += 1;
                    last_join = Some(LastTable::Summary { earlier: first });
                }
                Page::Weighted { .. } | Page::Bordered { .. } | Page::TightNumeric { .. } => {
                    table_cursor += 1;
                    sheet_cursor += 1;
                    last_join = None;
                }
                Page::BooktabsPair { .. } => {
                    table_cursor += 2;
                    sheet_cursor += 2;
                    last_join = None;
                }
                Page::Headerless { cols, rows: count, .. } => {
                    let hr = got.header_rows.get(table_cursor).copied();
                    expect_eq!("headerless-header-rows", hr, Some(0));
                    let sheet = got
                        .sheet_details
                        .get(sheet_cursor)
                        .ok_or_else(|| Failure::assert("headerless-sheet", format!("missing sheet {sheet_cursor} for page {}", p + 1)))?;
                    if sheet.frozen {
                        return Err(Failure::assert("headerless-not-frozen", format!("page {}: headerless sheet froze row 1", p + 1)));
                    }
                    let nr = count as usize;
                    for col in 0..cols as usize {
                        let open = sheet.row_nums.first().and_then(|r| r.get(col)).copied().flatten();
                        if open.is_none() {
                            return Err(Failure::assert(
                                "headerless-row0-numeric",
                                format!("page {} col {col}: row 1 opening balance stored as text", p + 1),
                            ));
                        }
                        let mut sum = 0.0;
                        for r in 0..nr - 1 {
                            let v = sheet
                                .row_nums
                                .get(r)
                                .and_then(|row| row.get(col))
                                .copied()
                                .flatten()
                                .ok_or_else(|| Failure::assert("headerless-body-numeric", format!("page {} row {r} col {col} non-numeric", p + 1)))?;
                            sum += v;
                        }
                        let close = sheet
                            .row_nums
                            .get(nr - 1)
                            .and_then(|row| row.get(col))
                            .copied()
                            .flatten()
                            .ok_or_else(|| Failure::assert("headerless-close-numeric", format!("page {} closing col {col} non-numeric", p + 1)))?;
                        if (sum - close).abs() > 1e-6 {
                            return Err(Failure::assert(
                                "headerless-sum-reconciles",
                                format!("page {} col {col}: sum {sum} != closing {close}", p + 1),
                            ));
                        }
                    }
                    table_cursor += 1;
                    sheet_cursor += 1;
                    last_join = None;
                }
                Page::RollforwardPair { cols, rows_a, rows_b, footnotes } => {
                    let title_b = rollforward_title_b(p);
                    if !has_standalone_line(&got.auto_md, &title_b) {
                        return Err(Failure::assert(
                            "rollforward-title-kept",
                            format!("page {}: title {title_b:?} missing outside tables:\n{}", p + 1, got.auto_md),
                        ));
                    }
                    if footnotes {
                        let non_table: String = got
                            .auto_md
                            .lines()
                            .filter(|l| !l.trim_start().starts_with('|'))
                            .collect::<Vec<_>>()
                            .join("\n");
                        for kept in ["investor-level adjustments", "Impairments of 526 million", "485 million"] {
                            if !non_table.contains(kept) {
                                return Err(Failure::assert(
                                    "rollforward-footnotes-kept",
                                    format!("page {}: footnote {kept:?} missing outside tables:\n{}", p + 1, got.auto_md),
                                ));
                            }
                        }
                    }
                    for (sub, count) in [(0usize, rows_a as usize), (1usize, rows_b as usize)] {
                        let hr = got.header_rows.get(table_cursor + sub).copied();
                        expect_eq!("rollforward-header-rows", hr, Some(1));
                        let sheet = got
                            .sheet_details
                            .get(sheet_cursor + sub)
                            .ok_or_else(|| Failure::assert("rollforward-sheet", format!("missing sheet for page {} sub {sub}", p + 1)))?;
                        for col in 0..cols as usize {
                            let open = sheet.row_nums.get(1).and_then(|r| r.get(col)).copied().flatten();
                            if open.is_none() {
                                return Err(Failure::assert(
                                    "rollforward-row1-numeric",
                                    format!("page {} sub {sub} col {col}: opening balance row non-numeric", p + 1),
                                ));
                            }
                            let mut sum = 0.0;
                            for r in 1..count {
                                let v = sheet
                                    .row_nums
                                    .get(r)
                                    .and_then(|row| row.get(col))
                                    .copied()
                                    .flatten()
                                    .ok_or_else(|| Failure::assert("rollforward-body-numeric", format!("page {} sub {sub} row {r} col {col} non-numeric", p + 1)))?;
                                sum += v;
                            }
                            let close = sheet
                                .row_nums
                                .get(count)
                                .and_then(|row| row.get(col))
                                .copied()
                                .flatten()
                                .ok_or_else(|| Failure::assert("rollforward-close-numeric", format!("page {} sub {sub} close col {col} non-numeric", p + 1)))?;
                            if (sum - close).abs() > 1e-6 {
                                return Err(Failure::assert(
                                    "rollforward-sum-reconciles",
                                    format!("page {} sub {sub} col {col}: sum {sum} != close {close}", p + 1),
                                ));
                            }
                        }
                    }
                    table_cursor += 2;
                    sheet_cursor += 2;
                    last_join = None;
                }
                Page::SegmentedSubtotals { cols, rows_a, rows_b, .. } => {
                    let hr = got.header_rows.get(table_cursor).copied();
                    expect_eq!("segmented-subtotals-header-rows", hr, Some(0));
                    let sheet = got
                        .sheet_details
                        .get(sheet_cursor)
                        .ok_or_else(|| Failure::assert("segmented-subtotals-sheet", format!("missing sheet for page {}", p + 1)))?;
                    let (_, want_nums) = segmented_subtotal_rows(p, cols, rows_a, rows_b);
                    let ra = rows_a as usize;
                    let rb = rows_b as usize;
                    for col in 0..cols as usize {
                        for (ri, want_row) in want_nums.iter().enumerate() {
                            let got_v = sheet
                                .row_nums
                                .get(ri)
                                .and_then(|r| r.get(col))
                                .copied()
                                .flatten()
                                .ok_or_else(|| {
                                    Failure::assert(
                                        "segmented-subtotals-numeric",
                                        format!("page {} row {ri} col {col}: missing or non-numeric cell", p + 1),
                                    )
                                })?;
                            if (got_v - want_row[col]).abs() > 1e-6 {
                                return Err(Failure::assert(
                                    "segmented-subtotals-value",
                                    format!("page {} row {ri} col {col}: got {got_v}, want {}", p + 1, want_row[col]),
                                ));
                            }
                        }
                        let sum_a: f64 = (0..ra).map(|r| sheet.row_nums[r][col].unwrap()).sum();
                        let sub_a = sheet.row_nums[ra][col].unwrap();
                        let sum_b: f64 = (ra + 1..ra + 1 + rb).map(|r| sheet.row_nums[r][col].unwrap()).sum();
                        let sub_b = sheet.row_nums[ra + 1 + rb][col].unwrap();
                        let grand = sheet.row_nums[ra + rb + 2][col].unwrap();
                        if (sum_a - sub_a).abs() > 1e-6 || (sum_b - sub_b).abs() > 1e-6 || (sub_a + sub_b - grand).abs() > 1e-6 {
                            return Err(Failure::assert(
                                "segmented-subtotals-reconcile",
                                format!("page {} col {col}: subtotals do not reconcile", p + 1),
                            ));
                        }
                    }
                    table_cursor += 1;
                    sheet_cursor += 1;
                    last_join = None;
                }
                Page::MultiLevelHeadings { variant } => {
                    let hr = got.header_rows.get(table_cursor).copied();
                    expect_eq!("multilevel-header-rows", hr, Some(1));
                    let want = multilevel_headers(variant);
                    let got_json = json_page_headers(&got.json_flow, p + 1)?;
                    expect_eq!("multilevel-json-headers", got_json, want.clone());
                    let sheet = got
                        .sheet_headers
                        .get(sheet_cursor)
                        .ok_or_else(|| Failure::assert("multilevel-xlsx-sheet", format!("missing sheet {sheet_cursor} for page {}", p + 1)))?;
                    let got_xlsx: Vec<String> = sheet.get(1..).map(|cells| cells.to_vec()).unwrap_or_default();
                    expect_eq!("multilevel-xlsx-headers", got_xlsx, want);
                    table_cursor += 1;
                    sheet_cursor += 1;
                    last_join = None;
                }
            }
        }
        expect_eq!("page-tables-spans-pages", got.page_spans.len(), pages.len());
        for (p, tables) in got.page_spans.iter().enumerate() {
            let xs = got.page_xs.get(p).ok_or_else(|| Failure::assert("page-tables-len", format!("missing page {}", p + 1)))?;
            expect_eq!("page-tables-spans-tables", tables.len(), xs.len());
            for (ti, t) in tables.iter().enumerate() {
                let Some(cells) = t.rows.checked_mul(t.cols) else {
                    return Err(Failure::assert("page-tables-spans-grid", format!("page {} table {ti}: grid overflows", p + 1)));
                };
                let mut occupied = vec![false; cells];
                for &[row, col, rows, cols] in &t.spans {
                    let in_bounds = rows > 0
                        && cols > 0
                        && row.checked_add(rows).is_some_and(|end| end <= t.rows)
                        && col.checked_add(cols).is_some_and(|end| end <= t.cols);
                    if !in_bounds {
                        return Err(Failure::assert(
                            "page-tables-span-bounds",
                            format!("page {} table {ti}: span ({row},{col}) {rows}x{cols} outside {}x{}", p + 1, t.rows, t.cols),
                        ));
                    }
                    for r in row..row + rows {
                        for c in col..col + cols {
                            let k = r * t.cols + c;
                            if occupied[k] {
                                return Err(Failure::assert(
                                    "page-tables-span-overlap",
                                    format!("page {} table {ti}: span ({row},{col}) {rows}x{cols} overlaps cell ({r},{c})", p + 1),
                                ));
                            }
                            occupied[k] = true;
                        }
                    }
                }
            }
        }
        for (p, page) in pages.iter().enumerate() {
            if let Page::Weighted { divided, .. } = *page {
                let label = weighted_label(p);
                let pct = weighted_pct(p);
                let body = weighted_body(p);
                let paired = format!("{label} {pct}\n\n{body}");
                let merged = format!("{label} {pct}");
                for (mode, md) in [("auto", &got.auto_md), ("stream", &got.stream_md)] {
                    if divided {
                        if md.contains(&merged) || !md.contains(&label) || !md.contains(pct) {
                            return Err(Failure::assert("inline-weight-divider", format!("{mode} merged across vertical divider on page {}: {md}", p + 1)));
                        }
                    } else if !md.contains(&paired) {
                        return Err(Failure::assert("inline-weight-order", format!("{mode} separated {merged:?} from its paragraph on page {}: {md}", p + 1)));
                    }
                }
            }
            if let Page::Bordered { kind, .. } = *page {
                let heading = bordered_heading(p);
                let expect_present = kind != BorderKind::SolidCover;
                for (mode, md) in [("auto", &got.auto_md), ("stream", &got.stream_md)] {
                    if md.contains(&heading) != expect_present {
                        return Err(Failure::assert(
                            "open-border-heading",
                            format!("{mode} heading {heading:?} visibility mismatch for {kind:?} on page {}: {md}", p + 1),
                        ));
                    }
                }
            }
            let geoms = got.page_xs.get(p).ok_or_else(|| Failure::assert("page-tables-len", format!("missing page {}", p + 1)))?;
            let want_cols = want_page_cols(*page);
            expect_eq!("page-tables-count", geoms.len(), want_cols.len());
            for (ti, (xs, &cols)) in geoms.iter().zip(&want_cols).enumerate() {
                if xs.len() != cols + 1 {
                    return Err(Failure::assert(
                        "page-tables-xs-len",
                        format!("page {} table {ti}: expected {} edges for {cols} cols, got {}: {xs:?}", p + 1, cols + 1, xs.len()),
                    ));
                }
                if !xs.windows(2).all(|pair| pair[0] < pair[1]) {
                    return Err(Failure::assert(
                        "page-tables-xs-monotonic",
                        format!("page {} table {ti}: xs not strictly increasing: {xs:?}", p + 1),
                    ));
                }
            }
            if let Page::TightNumeric { cols, gap_pct, currency, group_row, trailing_prose, .. } = *page {
                if let Some(sign) = currency.sign() {
                    let (head, body) = tight_spec(p, cols, currency, group_row);
                    let bounds = tight_col_bounds(&head, &body, gap_pct);
                    let xs = &geoms[0];
                    let sw = helv_width(TIGHT_SIZE, sign) as f64;
                    for row in body.iter().filter(|r| r.sign.is_some()) {
                        for (k, val) in row.values.iter().enumerate() {
                            let ax = (bounds[k].1 - helv_width(TIGHT_SIZE, val)) as f64;
                            let sx = ax - TIGHT_SIGN_GAP as f64 - sw;
                            let col = k + 1;
                            if xs[col] > sx + 0.5 || sx + sw > xs[col + 1] + 0.5 {
                                return Err(Failure::assert(
                                    "detached-currency-column-edge",
                                    format!("page {} col {col}: sign {sign:?} at {sx:.2}..{:.2} outside [{:.2}, {:.2}]", p + 1, sx + sw, xs[col], xs[col + 1]),
                                ));
                            }
                        }
                    }
                }
                if trailing_prose {
                    let note = tight_prose(p);
                    for (mode, md) in [("auto", &got.auto_md), ("stream", &got.stream_md)] {
                        if !has_standalone_line(md, &note) {
                            return Err(Failure::assert(
                                "tight-trailing-prose-kept",
                                format!("{mode} dropped or absorbed trailing prose {note:?} on page {}: {md}", p + 1),
                            ));
                        }
                    }
                }
            }
            if let Page::BooktabsPair { trailing_prose, .. } = *page {
                let cap = booktabs_caption(p);
                for (mode, md) in [("auto", &got.auto_md), ("stream", &got.stream_md)] {
                    if !has_standalone_line(md, &cap) {
                        return Err(Failure::assert(
                            "booktabs-caption-kept",
                            format!("{mode} dropped or absorbed caption {cap:?} on page {}: {md}", p + 1),
                        ));
                    }
                }
                if trailing_prose {
                    let note = booktabs_prose(p);
                    for (mode, md) in [("auto", &got.auto_md), ("stream", &got.stream_md)] {
                        if !has_standalone_line(md, &note) {
                            return Err(Failure::assert(
                                "booktabs-trailing-prose-kept",
                                format!("{mode} dropped or absorbed trailing prose {note:?} on page {}: {md}", p + 1),
                            ));
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(ExportTables)]
}