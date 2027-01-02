//! Black-box Tear property suite for parallel export classification and full-page draft reuse:
//! - Multi-page PDFs spanning parallel classification (>= 8 pages) and sample-reuse (> 24 pages)
//!   thresholds exported to Markdown and plain text (`Paragraphs`, `Lines`, `Layout`) across
//!   `threads = 1`, `2`, `4`, `8`, and `0` (auto): output bytes and report counts must match
//!   serial execution identically, every page's unique content token must appear in strict page
//!   order, footnotes across worker chunk boundaries must receive contiguous non-colliding IDs,
//!   and repeating running headers must be stripped consistently.
//! - Partial page windows (`full == false`, exercising `Pass::from_sample` + `flow_edges`) must
//!   also match serial execution byte-for-byte across worker counts.
//! - Pre-cancelled exports must return `ErrorKind::Cancelled` without writing any bytes.
//!
//! Planted bug (mutates only the host's parallel export request, never the invariant checks):
//! - `export-parallel-page-order`: swaps the last two pages in the parallel export call when
//!   `page_count >= 8`, simulating out-of-order parallel chunk merging; caught by both byte-parity
//!   and page-order invariants and shrunk to a minimal counterexample.

use crate::common;
use reader_core::{CancelToken, Document, ErrorKind};
use reader_export::{Format, Options, Report, TextMode, export};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Test, TestInfo, World, expect_eq};

const HOST: &str = "export-parallel";
const BUG_PAGE_ORDER: &str = "export-parallel-page-order";
const MAX_STEPS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Mode {
    Markdown,
    TextParagraphs,
    TextLines,
    TextLayout,
}

impl Mode {
    fn options(self, threads: usize, page_markers: bool) -> Options {
        match self {
            Self::Markdown => Options { format: Format::Markdown, page_markers, threads, ..Default::default() },
            Self::TextParagraphs => Options { format: Format::Text, text_mode: TextMode::Paragraphs, page_breaks: page_markers, threads, ..Default::default() },
            Self::TextLines => Options { format: Format::Text, text_mode: TextMode::Lines, page_breaks: page_markers, threads, ..Default::default() },
            Self::TextLayout => Options { format: Format::Text, text_mode: TextMode::Layout, page_breaks: page_markers, threads, ..Default::default() },
        }
    }

    fn is_structured(self) -> bool {
        matches!(self, Self::Markdown | Self::TextParagraphs)
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
enum Action {
    Full {
        page_count: usize,
        threads: usize,
        mode: Mode,
        footnotes: bool,
        furniture: bool,
        page_markers: bool,
    },
    Partial {
        page_count: usize,
        start: usize,
        len: usize,
        threads: usize,
        mode: Mode,
    },
    Cancelled {
        page_count: usize,
        threads: usize,
        mode: Mode,
    },
}

struct Trial {
    dir: PathBuf,
    seq: usize,
}

fn pdf_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' | '(' | ')' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

fn page_token(page_one_based: usize) -> String {
    format!("PGTOKEN{:03}", page_one_based)
}

fn note_token(page_one_based: usize, idx: usize) -> String {
    format!("FNTEXT{:03}N{}", page_one_based, idx)
}

fn build_pdf(page_count: usize, footnotes: bool, furniture: bool) -> Vec<u8> {
    // Minimal multi-page PDF with Helvetica Type1 font, headings, unique per-page body tokens,
    // optional running headers/footers, and optional superscript footnote references + definitions.
    let mut objects: Vec<Vec<u8>> = Vec::with_capacity(3 + page_count * 2);
    // 1: Catalog, 2: Pages, 3: Font Helvetica
    objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    let kids: String = (0..page_count).map(|i| format!("{} 0 R", 4 + i * 2)).collect::<Vec<_>>().join(" ");
    objects.push(format!("<< /Type /Pages /Kids [ {kids} ] /Count {page_count} >>").into_bytes());
    objects.push(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec());

    for p in 0..page_count {
        let p1 = p + 1;
        let mut s = String::new();
        if furniture {
            // Running header in top 10% and page number in bottom 10% (y from bottom, 792pt page).
            s.push_str("BT /F1 9 Tf 1 0 0 1 72 760 Tm (Running Header Quarterly Report) Tj ET\n");
            s.push_str(&format!("BT /F1 9 Tf 1 0 0 1 290 30 Tm ({p1}) Tj ET\n"));
        }
        // Section heading on every 4th page (16pt vs 10pt body).
        if p % 4 == 0 {
            let sec = p / 4 + 1;
            let title = pdf_escape(&format!("{sec}. Chapter Title Number {sec}"));
            s.push_str(&format!("BT /F1 16 Tf 1 0 0 1 72 700 Tm ({title}) Tj ET\n"));
        }
        // Body paragraph with unique page token.
        let tok = page_token(p1);
        let body1 = pdf_escape(&format!("Body paragraph on page {p1} carries marker {tok} for ordering."));
        s.push_str(&format!("BT /F1 10 Tf 1 0 0 1 72 650 Tm ({body1}) Tj ET\n"));

        // Optional superscript footnote references and matching footnote definitions low on page.
        // Vary counts across pages (0, 1, 2) so chunk boundaries see diverse note totals.
        let fn_count = if footnotes { p % 3 } else { 0 };
        if fn_count == 0 {
            let body2 = pdf_escape(&format!("Second sentence on page {p1} concludes cleanly."));
            s.push_str(&format!("BT /F1 10 Tf 1 0 0 1 72 634 Tm ({body2}) Tj ET\n"));
        } else if fn_count == 1 {
            let pre = pdf_escape(&format!("Reference note on page {p1} appears here"));
            s.push_str(&format!("BT /F1 10 Tf 1 0 0 1 72 634 Tm ({pre}) Tj /F1 6.5 Tf 3.5 Ts (1) Tj /F1 10 Tf 0 Ts ( in running prose.) Tj ET\n"));
            let fn_line = pdf_escape(&format!("Explanation {} clarifies the first remark on page {p1}.", note_token(p1, 1)));
            s.push_str(&format!("BT /F1 6 Tf 1 0 0 1 72 120 Tm (1) Tj /F1 8 Tf 1 0 0 1 80 118 Tm ({fn_line}) Tj ET\n"));
        } else {
            let pre = pdf_escape(&format!("Two remarks on page {p1} appear first"));
            s.push_str(&format!("BT /F1 10 Tf 1 0 0 1 72 634 Tm ({pre}) Tj /F1 6.5 Tf 3.5 Ts (1) Tj /F1 10 Tf 0 Ts ( and second) Tj /F1 6.5 Tf 3.5 Ts (2) Tj /F1 10 Tf 0 Ts ( in prose.) Tj ET\n"));
            let fn1 = pdf_escape(&format!("First detail {} explains claim one on page {p1}.", note_token(p1, 1)));
            let fn2 = pdf_escape(&format!("Second detail {} explains claim two on page {p1}.", note_token(p1, 2)));
            s.push_str(&format!("BT /F1 6 Tf 1 0 0 1 72 132 Tm (1) Tj /F1 8 Tf 1 0 0 1 80 130 Tm ({fn1}) Tj ET\n"));
            s.push_str(&format!("BT /F1 6 Tf 1 0 0 1 72 114 Tm (2) Tj /F1 8 Tf 1 0 0 1 80 112 Tm ({fn2}) Tj ET\n"));
        }

        let content_id = 4 + p * 2 + 1;
        objects.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents {content_id} 0 R >>").into_bytes());
        objects.push(format!("<< /Length {} >>\nstream\n{s}endstream", s.len()).into_bytes());
    }

    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n");
    let mut offsets = Vec::with_capacity(objects.len() + 1);
    offsets.push(0usize);
    for (idx, obj) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n", idx + 1).as_bytes());
        pdf.extend_from_slice(obj);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let xref_pos = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
    for &off in &offsets[1..] {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n", objects.len() + 1).as_bytes());
    pdf
}

fn assert_report_parity(label: &str, serial: &Report, parallel: &Report) -> Result<(), Failure> {
    let check = |field: &str, eq: bool, detail: String| -> Result<(), Failure> {
        if eq { Ok(()) } else { Err(Failure::assert(format!("{label}-{field}"), detail)) }
    };
    check("pages", parallel.pages == serial.pages, format!("{:?} != {:?}", parallel.pages, serial.pages))?;
    check("failed", parallel.failed_pages == serial.failed_pages, format!("{:?} != {:?}", parallel.failed_pages, serial.failed_pages))?;
    check("furniture", parallel.furniture_lines == serial.furniture_lines, format!("{} != {}", parallel.furniture_lines, serial.furniture_lines))?;
    check("heading-source", parallel.heading_source == serial.heading_source, format!("{:?} != {:?}", parallel.heading_source, serial.heading_source))?;
    check("chars", parallel.chars == serial.chars, format!("{} != {}", parallel.chars, serial.chars))?;
    check("headings", parallel.blocks.headings == serial.blocks.headings, format!("{} != {}", parallel.blocks.headings, serial.blocks.headings))?;
    check("paragraphs", parallel.blocks.paragraphs == serial.blocks.paragraphs, format!("{} != {}", parallel.blocks.paragraphs, serial.blocks.paragraphs))?;
    check("lists", parallel.blocks.lists == serial.blocks.lists, format!("{} != {}", parallel.blocks.lists, serial.blocks.lists))?;
    check("footnotes", parallel.blocks.footnotes == serial.blocks.footnotes, format!("{} != {}", parallel.blocks.footnotes, serial.blocks.footnotes))?;
    Ok(())
}

fn assert_page_order(label: &str, text: &str, pages: &[usize]) -> Result<(), Failure> {
    let mut prev: Option<usize> = None;
    for &p in pages {
        let tok = page_token(p + 1);
        let pos = text
            .find(&tok)
            .ok_or_else(|| Failure::assert(format!("{label}-missing-token"), format!("missing {tok} in output")))?;
        if let Some(prev_pos) = prev
            && pos <= prev_pos
        {
            return Err(Failure::assert(
                format!("{label}-page-order"),
                format!("token {tok} at byte {pos} appeared before previous page token at byte {prev_pos}"),
            ));
        }
        prev = Some(pos);
    }
    Ok(())
}

struct ParallelHost;

impl Host for ParallelHost {
    type App = Trial;
    type Action = Action;
    type Reply = ();
    type Snap = ();

    fn open(&self, ctx: &HostCtx) -> Result<Trial, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        Ok(Trial { dir, seq: 0 })
    }

    fn act(&self, trial: &mut Trial, action: Action, ctx: &HostCtx) -> Result<(), Failure> {
        let bug = ctx.bug.as_deref();
        trial.seq += 1;
        match action {
            Action::Full { page_count, threads, mode, footnotes, furniture, page_markers } => {
                let path = trial.dir.join(format!("full-{}.pdf", trial.seq));
                common::ok("write-pdf", std::fs::write(&path, build_pdf(page_count, footnotes, furniture)))?;
                let doc = common::ok("open-pdf", Document::open(&path))?;
                let pages: Vec<usize> = (0..page_count).collect();
                let cancel = CancelToken::new();

                let mut serial_bytes = Vec::new();
                let serial_rep = common::ok(
                    "export-serial",
                    export(&doc, &pages, &mode.options(1, page_markers), None, &cancel, &mut serial_bytes),
                )?;

                // Planted bug: mutate the parallel request's page ordering on >= 8 page docs.
                let mut par_pages = pages.clone();
                if bug == Some(BUG_PAGE_ORDER) && page_count >= 8 {
                    let n = par_pages.len();
                    par_pages.swap(n - 2, n - 1);
                }

                let mut par_bytes = Vec::new();
                let par_rep = common::ok(
                    "export-parallel",
                    export(&doc, &par_pages, &mode.options(threads, page_markers), None, &cancel, &mut par_bytes),
                )?;

                let par_text = String::from_utf8(par_bytes.clone())
                    .map_err(|e| Failure::assert("utf8", e.to_string()))?;
                assert_page_order("full-parallel", &par_text, &pages)?;
                expect_eq!("full-parallel-byte-parity", par_bytes, serial_bytes);
                assert_report_parity("full-parallel", &serial_rep, &par_rep)?;

                // Auto thread selection (`threads = 0`) must also match serial identically.
                let mut auto_bytes = Vec::new();
                let auto_rep = common::ok(
                    "export-auto",
                    export(&doc, &pages, &mode.options(0, page_markers), None, &cancel, &mut auto_bytes),
                )?;
                expect_eq!("full-auto-byte-parity", auto_bytes, serial_bytes);
                assert_report_parity("full-auto", &serial_rep, &auto_rep)?;

                if furniture && page_count >= 3 && mode.is_structured() && par_text.contains("Running Header Quarterly Report") {
                    return Err(Failure::assert("furniture-stripped", "running header leaked into structured export"));
                }
                if footnotes && mode == Mode::Markdown {
                    for p in 0..page_count {
                        let fn_count = p % 3;
                        for idx in 1..=fn_count {
                            let marker = note_token(p + 1, idx);
                            if !par_text.contains(&marker) {
                                return Err(Failure::assert("footnote-present", format!("missing footnote text {marker}")));
                            }
                        }
                    }
                }
                Ok(())
            }
            Action::Partial { page_count, start, len, threads, mode } => {
                let path = trial.dir.join(format!("partial-{}.pdf", trial.seq));
                common::ok("write-pdf", std::fs::write(&path, build_pdf(page_count, true, true)))?;
                let doc = common::ok("open-pdf", Document::open(&path))?;
                let end = (start + len).min(page_count);
                let pages: Vec<usize> = (start..end).collect();
                let cancel = CancelToken::new();

                let mut serial_bytes = Vec::new();
                let serial_rep = common::ok(
                    "partial-serial",
                    export(&doc, &pages, &mode.options(1, true), None, &cancel, &mut serial_bytes),
                )?;

                let mut par_pages = pages.clone();
                if bug == Some(BUG_PAGE_ORDER) && par_pages.len() >= 8 {
                    let n = par_pages.len();
                    par_pages.swap(n - 2, n - 1);
                }

                let mut par_bytes = Vec::new();
                let par_rep = common::ok(
                    "partial-parallel",
                    export(&doc, &par_pages, &mode.options(threads, true), None, &cancel, &mut par_bytes),
                )?;

                let par_text = String::from_utf8(par_bytes.clone())
                    .map_err(|e| Failure::assert("utf8", e.to_string()))?;
                assert_page_order("partial-parallel", &par_text, &pages)?;
                expect_eq!("partial-parallel-byte-parity", par_bytes, serial_bytes);
                assert_report_parity("partial-parallel", &serial_rep, &par_rep)?;
                Ok(())
            }
            Action::Cancelled { page_count, threads, mode } => {
                let path = trial.dir.join(format!("cancel-{}.pdf", trial.seq));
                common::ok("write-pdf", std::fs::write(&path, build_pdf(page_count, false, true)))?;
                let doc = common::ok("open-pdf", Document::open(&path))?;
                let pages: Vec<usize> = (0..page_count).collect();
                let cancel = CancelToken::new();
                cancel.cancel();

                let mut out = Vec::new();
                let err = match export(&doc, &pages, &mode.options(threads, false), None, &cancel, &mut out) {
                    Ok(_) => return Err(Failure::assert("cancel-expected", "pre-cancelled export succeeded")),
                    Err(e) => e,
                };
                if err.kind != ErrorKind::Cancelled {
                    return Err(Failure::assert("cancel-kind", format!("expected Cancelled, got {:?}", err.kind)));
                }
                if !out.is_empty() {
                    return Err(Failure::assert("cancel-no-output", format!("cancelled export wrote {} bytes", out.len())));
                }
                Ok(())
            }
        }
    }

    fn close(&self, trial: Trial, _ctx: &HostCtx) {
        let _ = std::fs::remove_dir_all(&trial.dir);
    }
}

struct ExportParallel;

impl Test for ExportParallel {
    type State = usize;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some("Parallel export classification and full-page draft reuse: byte-identical parity, strict page order, footnote offsets, and cancellation across thread counts".into()),
            max_steps: Some(MAX_STEPS as u32),
            bug: Some(BUG_PAGE_ORDER.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, ParallelHost)
    }

    fn state(&self) -> usize {
        0
    }

    fn choices(&self, w: &World<'_, usize>) -> Vec<Choice<Action>> {
        if *w.state >= MAX_STEPS {
            return Vec::new();
        }
        let mut c = Vec::new();
        for page_count in [1usize, 7, 8, 9, 16, 24, 25, 32] {
            for threads in [2usize, 4, 8] {
                for mode in [Mode::Markdown, Mode::TextParagraphs, Mode::TextLines, Mode::TextLayout] {
                    let weight = if page_count >= 8 && mode.is_structured() { 4 } else { 1 };
                    c.push(
                        Choice::exact(Action::Full {
                            page_count,
                            threads,
                            mode,
                            footnotes: page_count >= 8,
                            furniture: page_count >= 3,
                            page_markers: page_count % 2 == 0,
                        })
                        .weight(weight),
                    );
                }
            }
        }
        for (page_count, start, len) in [(26usize, 0, 10), (26, 8, 12), (26, 18, 8), (12, 2, 5)] {
            for threads in [2usize, 4] {
                for mode in [Mode::Markdown, Mode::TextParagraphs] {
                    c.push(Choice::exact(Action::Partial { page_count, start, len, threads, mode }).weight(2));
                }
            }
        }
        for page_count in [8usize, 25] {
            for threads in [1usize, 4] {
                for mode in [Mode::Markdown, Mode::TextParagraphs, Mode::TextLines] {
                    c.push(Choice::exact(Action::Cancelled { page_count, threads, mode }).weight(2));
                }
            }
        }
        c
    }

    fn act(&self, w: &mut World<'_, usize>, action: Action) -> Result<(), Failure> {
        *w.state += 1;
        w.send(HOST, action);
        Ok(())
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(ExportParallel)]
}