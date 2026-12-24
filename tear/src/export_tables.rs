//! Side-by-side tables and cross-page sections in structured exports: pages of two-column ledgers
//! without borders (one on each side of a rule down a wide gutter or one alone on a side) and
//! three-column section tables (distinct headings sharing column labels, headings matching an
//! earlier table on the preceding page, and genuine continuations with exact headers, "(continued)"
//! headers or bare data rows), exported to Markdown (automatic and stream-only) and Excel after
//! each page is added. Every table must come out whole and on its own, and Excel must join across a
//! page break only for genuine continuations on the same side and within the same section.

use crate::common;
use reader_core::{CancelToken, Document};
use reader_export::{Format, Options, Tables, export};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Read;
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World, expect_eq};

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
/// Row labels: words, as a ledger's are (a column of amounts beside one isn't a ledger of its own).
const LABELS: [&str; 12] = ["North", "South", "East", "West", "Online", "Store", "Retail", "Export", "Import", "Direct", "Partner", "Mail"];
const HEADS: [[&str; 2]; 2] = [["Region", "Sales"], ["Channel", "Orders"]];
const CATEGORIES: [&str; 4] = ["Retail", "Energy", "Health", "Media"];
const SUMMARY_HEAD: [&str; 3] = ["Summary", "Region", "Total"];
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

/// A page: two side-by-side ledgers with a rule between them, one ledger alone on a side, a
/// three-column section table (new section or continuation), two stacked sections separated by
/// prose, a weighted holdings summary, or a heading beside an open cell border / frame above a
/// small table. Lengths are body rows under a header (or total rows for `Data`).
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum Page {
    Pair { left: usize, right: usize, at: u32 },
    Alone { side: Side, rows: usize, at: u32 },
    Section { start: SectionStart, rows: usize },
    Stacked { first: Section, rows_first: usize, rows_second: usize },
    Weighted { divided: bool, body_first: bool, body_lines: usize },
    Bordered { kind: BorderKind, close: bool },
}

impl Page {
    /// Its two-column ledgers in reading order: side, body rows.
    fn ledgers(&self) -> Vec<(Side, usize)> {
        match *self {
            Page::Pair { left, right, .. } => vec![(Side::Left, left), (Side::Right, right)],
            Page::Alone { side, rows, .. } => vec![(side, rows)],
            Page::Section { .. } | Page::Stacked { .. } | Page::Weighted { .. } | Page::Bordered { .. } => Vec::new(),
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

fn text_at_size(c: &mut String, size: u32, x: u32, y: u32, s: &str) {
    let escaped = s.replace('\\', "\\\\").replace('(', "\\(").replace(')', "\\)");
    *c += &format!("BT /F1 {size} Tf {x} {y} Td ({escaped}) Tj ET\n");
}

fn text_at(c: &mut String, x: u32, y: u32, s: &str) {
    text_at_size(c, 12, x, y, s);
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

fn draw_row3(c: &mut String, y: u32, row: &[String]) {
    text_at(c, 40, y, &row[0]);
    text_at(c, 240, y, &row[1]);
    text_at(c, 430, y, &row[2]);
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
    let n = pages.len();
    let mut objs = vec!["<< /Type /Catalog /Pages 2 0 R >>".to_string()];
    let kids: Vec<String> = (0..n).map(|i| format!("{} 0 R", 4 + 2 * i)).collect();
    objs.push(format!("<< /Type /Pages /Kids [{}] /Count {n} /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> >>", kids.join(" ")));
    objs.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into());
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
        }
    }
    out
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
        }
    }
    out
}

/// What the host saw: Markdown's tables found automatically and from alignment only, and each
/// Excel sheet's row count.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Exported {
    auto: Vec<Vec<Vec<String>>>,
    stream: Vec<Vec<Vec<String>>>,
    auto_md: String,
    stream_md: String,
    sheets: Vec<usize>,
}

fn run(doc: &Document, pages: usize, opts: Options) -> Result<Vec<u8>, Failure> {
    let mut buf = Vec::new();
    let all: Vec<usize> = (0..pages).collect();
    common::ok("export", export(doc, &all, &opts, None, &CancelToken::new(), &mut buf))?;
    Ok(buf)
}

fn sheets(xlsx: Vec<u8>) -> Result<Vec<usize>, Failure> {
    let mut zip = common::ok("xlsx-zip", zip::ZipArchive::new(std::io::Cursor::new(xlsx)))?;
    let mut out = Vec::new();
    for i in 1.. {
        let Ok(mut f) = zip.by_name(&format!("xl/worksheets/sheet{i}.xml")) else { break };
        let mut xml = String::new();
        common::ok("xlsx-sheet", f.read_to_string(&mut xml))?;
        out.push(xml.matches("<row ").count());
    }
    Ok(out)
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
        let md_bug = bug.filter(|b| *b == BUG || *b == BUG_WEIGHT || *b == BUG_BORDER);
        let path = t.dir.join("doc.pdf");
        common::ok("write", std::fs::write(&path, document(&pages, md_bug)))?;
        let doc = common::ok("open", Document::open(&path))?;
        let md_raw = |tables| -> Result<String, Failure> { Ok(String::from_utf8_lossy(&run(&doc, pages.len(), Options { tables, ..Default::default() })?).into_owned()) };
        let auto_md = md_raw(Tables::Auto)?;
        let stream_md = md_raw(Tables::Stream)?;
        let xlsx_doc = if bug == Some(BUG_SECTIONS) {
            let xp = t.dir.join("xlsx.pdf");
            common::ok("write", std::fs::write(&xp, document(&pages, bug)))?;
            Some(common::ok("open", Document::open(&xp))?)
        } else {
            None
        };
        let xdoc = xlsx_doc.as_ref().unwrap_or(&doc);
        Ok(Exported {
            auto: md_tables(&auto_md),
            stream: md_tables(&stream_md),
            auto_md,
            stream_md,
            sheets: sheets(run(xdoc, pages.len(), Options { format: Format::Xlsx, ..Default::default() })?)?,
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
        expect_eq!("markdown-stream-ledgers-whole-and-alone", got.stream, want);
        expect_eq!("excel-sheets-join-same-side-only", got.sheets, want_sheets(pages));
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
        }
        Ok(())
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(ExportTables)]
}