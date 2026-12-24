//! The markups list drawer, through the real desktop app on Rune's headless Runtime: a two-page
//! PDF whose first page is calibrated (1:1 inches) and second is not, opened with the drawer
//! toggled, closed, reopened and resized past both ends; scaled and unscaled measurements, a
//! highlight and a reply annotation (with `/IRT`) added; review status, subject and contents set
//! through `Op::SetAnnotMeta`; undo and redo across the metadata, the reply and the measurements;
//! the summary PDF exported. After every step the drawer's shown state and clamped height, the
//! document's top-level markup rows (never counting replies), the calibrated and unscaled totals,
//! the metadata on the measured markup, the history's Undo and Redo, and at the export step the
//! exported `%PDF-` bytes are checked against the model.
//!
//! --plant-bug counts replies as top-level markups by dropping their `/IRT`. By --bug-name,
//! `markups-list-status-lost` drops the review status set through `Op::SetAnnotMeta`;
//! `markups-list-mixes-unscaled` makes an unscaled measurement calibrated so its length is
//! added to the calibrated totals.

use super::{Pdf, Rt, settle, stream};
use crate::common;
use reader_core::measure::{AnnotStatus, MeasureData, MeasureKind, Scale, Unit};
use reader_desktop::edit::{self, markups_list};
use reader_ops::edit::Op;
use reader_ops::edit::annots::{self, LineEnding, Markup, Shape};
use reader_ops::edit::markup_summary::{MarkupRow, export_markup_summary_pdf, extract_all_markups, summarize};
use reader_ops::pdf::Ref;
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "desktop-ui-markups-list";
const BUG: &str = "markups-list-replies-counted";
const BUG_STATUS: &str = "markups-list-status-lost";
const BUG_TOTALS: &str = "markups-list-mixes-unscaled";
const NAME: &str = "markups.pdf";
/// A 1:1 inch scale on page 1: 72 points on the page are one inch.
const INCH_PER_PT: f64 = 1.0 / 72.0;
const MIN_HEIGHT: f32 = 124.0;
const MAX_HEIGHT: f32 = 520.0;
const SUBJECT: &str = "Checked";
const CONTENTS: &str = "Reviewed note";

/// Two pages, 600 by 800 points; the first carries a named Page Scale viewport of 1:1 inches.
fn fixture() -> Vec<u8> {
    let mut p = Pdf::new();
    p.str(1, "<< /Type /Catalog /Pages 2 0 R >>");
    p.str(2, "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>");
    p.str(
        3,
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Resources << /Font << /F1 8 0 R >> >> /Contents 5 0 R /VP [<< /Type /Viewport /Name (Page Scale) /BBox [0 0 600 800] /Measure << /Type /Measure /Subtype /RL /R (1:1) /X [<< /C 0.013888888888888888 /D 0 /U (in) >>] /D [<< /C 0.013888888888888888 /D 0 /U (in) >>] >> >>] >>",
    );
    p.str(
        4,
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Resources << /Font << /F1 8 0 R >> >> /Contents 6 0 R >>",
    );
    p.str(5, stream("0.2 0.3 0.5 rg BT /F1 18 Tf 40 720 Td (Page one) Tj ET\n", ""));
    p.str(6, stream("0.2 0.3 0.5 rg BT /F1 18 Tf 40 720 Td (Page two) Tj ET\n", ""));
    p.str(8, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    p.finish()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) enum Action {
    Toggle,
    Open,
    Close,
    SetHeight(f32),
    AddScaledLine,
    AddUnscaledLine,
    AddHighlight,
    AddReply,
    EditMeta,
    Undo,
    Redo,
    Export,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Doc {
    /// Top-level rows the markups list should hold (replies excluded).
    top: usize,
    replies: usize,
    /// Total calibrated length in inches, and how many measurements are unscaled.
    scaled: f64,
    unscaled: usize,
    meta: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Model {
    step: usize,
    open: bool,
    height: Option<f32>,
    doc: Doc,
    undo: Vec<Doc>,
    redo: Vec<Doc>,
}

impl Model {
    fn edit(&mut self, f: impl FnOnce(&mut Doc)) {
        self.undo.push(self.doc.clone());
        self.redo.clear();
        f(&mut self.doc);
    }

    fn undo(&mut self) -> Result<(), Failure> {
        let before = self.undo.pop().ok_or_else(|| Failure::assert("undo", "nothing to undo"))?;
        let now = std::mem::replace(&mut self.doc, before);
        self.redo.push(now);
        Ok(())
    }

    fn redo(&mut self) -> Result<(), Failure> {
        let after = self.redo.pop().ok_or_else(|| Failure::assert("redo", "nothing to redo"))?;
        let now = std::mem::replace(&mut self.doc, after);
        self.undo.push(now);
        Ok(())
    }
}

/// The steps this test takes, in order: twenty-four, inside the budget of twenty-five.
fn plan(step: usize) -> Option<Action> {
    use Action::*;
    Some(match step {
        0 => Toggle,
        1 => Close,
        2 => Open,
        3 => Toggle,
        4 => Toggle,
        5 => SetHeight(9999.0),
        6 => SetHeight(1.0),
        7 => SetHeight(240.0),
        8 => AddScaledLine,
        9 => AddUnscaledLine,
        10 => AddHighlight,
        11 => AddReply,
        12 => EditMeta,
        13 => Undo,
        14 => Undo,
        15 => Redo,
        16 => Redo,
        17 => Export,
        18 => Undo,
        19 => Undo,
        20 => Undo,
        21 => Undo,
        22 => Redo,
        23 => Close,
        _ => return None,
    })
}

fn rows(rt: &Rt) -> Result<Vec<MarkupRow>, String> {
    let Some(ed) = rt.state.tab().and_then(|t| t.edit.editor.as_ref()) else {
        return Ok(Vec::new());
    };
    extract_all_markups(&ed.doc).map_err(|e| format!("markup list: {e}"))
}

fn reply_refs(rt: &Rt) -> Result<Vec<Ref>, String> {
    let Some(ed) = rt.state.tab().and_then(|t| t.edit.editor.as_ref()) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for page in 0..ed.doc.page_count() {
        for a in annots::list(&ed.doc, page).map_err(|e| e.to_string())? {
            if a.markup.as_ref().is_some_and(|m| m.in_reply_to.is_some()) {
                out.push(a.annot);
            }
        }
    }
    Ok(out)
}

/// The measured markup on the calibrated first page.
fn measured(rows: &[MarkupRow]) -> Option<&MarkupRow> {
    rows.iter().find(|r| r.page == 0 && r.is_measurement && r.measure_kind == Some(MeasureKind::Length))
}

fn add_markup(rt: &mut Rt, page: usize, markup: Markup, what: &str) -> Result<(), String> {
    let (id, date) = annots::stamp();
    if edit::apply(&mut rt.state, Op::AddMarkup { page, markup, id, date }).is_none() {
        return Err(format!("adding {what} failed: {:?}", rt.state.edit.error));
    }
    settle(rt);
    Ok(())
}

fn measured_markup(scale: Option<Scale>) -> Markup {
    Markup {
        shape: Shape::Line { from: [72.0, 120.0], to: [144.0, 120.0], start_end: LineEnding::None, end_end: LineEnding::None },
        measure: Some(MeasureData { kind: MeasureKind::Length, scale, unit: Unit::In, depth: None, label: None, count_index: None }),
        ..Default::default()
    }
}

fn perform(rt: &mut Rt, action: Action, replies_counted: bool, status_lost: bool, mixes_unscaled: bool) -> Result<(), String> {
    match action {
        Action::Toggle => {
            markups_list::toggle(&mut rt.state);
            settle(rt);
        }
        Action::Open => {
            markups_list::open(&mut rt.state);
            settle(rt);
        }
        Action::Close => {
            markups_list::close(&mut rt.state);
            settle(rt);
        }
        Action::SetHeight(h) => {
            rt.state.edit.ml.height = h;
            settle(rt);
        }
        Action::AddScaledLine => {
            add_markup(rt, 0, measured_markup(None), "a calibrated length")?;
        }
        Action::AddUnscaledLine => {
            let scale = mixes_unscaled.then(|| Scale { units_per_pt: INCH_PER_PT, unit: Unit::In, ratio_label: "1:1".into() });
            add_markup(rt, 1, measured_markup(scale), "an unscaled length")?;
        }
        Action::AddHighlight => {
            let markup = Markup {
                shape: Shape::Highlight(vec![[40.0, 300.0, 300.0, 320.0]]),
                contents: Some("Please review".into()),
                ..Default::default()
            };
            add_markup(rt, 0, markup, "a highlight")?;
        }
        Action::AddReply => {
            let list = rows(rt)?;
            let target = list.iter().find(|r| r.is_measurement).or_else(|| list.first()).ok_or("no markup to reply to")?;
            let page = target.page;
            let annot = target.annot;
            let markup = Markup {
                shape: Shape::Note([220.0, 220.0]),
                contents: Some("Reply text".into()),
                in_reply_to: (!replies_counted).then_some(annot),
                ..Default::default()
            };
            add_markup(rt, page, markup, "a reply")?;
        }
        Action::EditMeta => {
            let list = rows(rt)?;
            let target = measured(&list).ok_or("no measured markup to edit")?;
            let (page, annot) = (target.page, target.annot);
            let (_, date) = annots::stamp();
            let status = (!status_lost).then_some(AnnotStatus::Accepted);
            let op = Op::SetAnnotMeta {
                page,
                annot,
                status,
                subject: Some(SUBJECT.into()),
                contents: Some(CONTENTS.into()),
                date,
            };
            if edit::apply(&mut rt.state, op).is_none() {
                return Err(format!("setting annotation metadata failed: {:?}", rt.state.edit.error));
            }
            settle(rt);
        }
        Action::Undo => {
            if !edit::can_undo(&rt.state) {
                return Err("Undo is offered with nothing to take back".into());
            }
            edit::undo(&mut rt.state);
            settle(rt);
        }
        Action::Redo => {
            if !edit::can_redo(&rt.state) {
                return Err("Redo is offered with nothing to redo".into());
            }
            edit::redo(&mut rt.state);
            settle(rt);
        }
        Action::Export => {
            let list = rows(rt)?;
            let pdf = export_markup_summary_pdf(&list, "Markups").map_err(|e| format!("exporting the markup summary failed: {e}"))?;
            if !pdf.starts_with(b"%PDF-") {
                return Err(format!("the markup summary isn't a PDF ({} bytes, starts {:?})", pdf.len(), pdf.get(..8)));
            }
            if !pdf.windows(5).any(|w| w == b"%%EOF") {
                return Err("the markup summary PDF has no end-of-file marker".into());
            }
            let opened = reader_ops::edit::open(std::sync::Arc::new(reader_ops::Bytes::Owned(pdf)), None, None).map_err(|e| format!("the markup summary PDF doesn't open: {e}"))?;
            if opened.page_count() == 0 {
                return Err("the markup summary PDF has no pages".into());
            }
            settle(rt);
        }
    }
    Ok(())
}

fn check(rt: &Rt, m: &Model) -> Result<(), String> {
    let state = &rt.state;
    if state.edit.ml.open != m.open || markups_list::shown(state) != m.open {
        return Err(format!(
            "the markups drawer is open {}, shown {}, expected {}",
            state.edit.ml.open,
            markups_list::shown(state),
            m.open
        ));
    }
    let h = markups_list::effective_height(state, super::WINDOW.1);
    if !m.open {
        if h != 0.0 {
            return Err(format!("the markups drawer is {h} high while closed"));
        }
    } else {
        if !(MIN_HEIGHT..=MAX_HEIGHT).contains(&h) {
            return Err(format!("the markups drawer is {h} high, outside {MIN_HEIGHT}..={MAX_HEIGHT}"));
        }
        if let Some(want) = m.height {
            let want = want.clamp(MIN_HEIGHT, MAX_HEIGHT);
            if (h - want).abs() > 0.01 {
                return Err(format!("the markups drawer is {h} high, expected {want}"));
            }
        }
    }
    let list = rows(rt)?;
    let replies = reply_refs(rt)?;
    if replies.len() != m.doc.replies {
        return Err(format!("{} reply annotations, expected {}", replies.len(), m.doc.replies));
    }
    if list.len() != m.doc.top {
        return Err(format!("{} top-level markups listed, expected {} (replies excluded)", list.len(), m.doc.top));
    }
    if let Some(row) = list.iter().find(|r| replies.contains(&r.annot)) {
        return Err(format!("the markups list included reply annotation page {} {:?}", row.page, row.annot));
    }
    if m.doc.meta {
        let row = measured(&list).ok_or("the measured markup to check metadata on is gone")?;
        if row.subject != SUBJECT || row.contents != CONTENTS || row.status != AnnotStatus::Accepted {
            return Err(format!(
                "the measured markup has subject {:?}, contents {:?}, status {:?}; expected {SUBJECT:?}, {CONTENTS:?}, Accepted",
                row.subject, row.contents, row.status
            ));
        }
    } else if let Some(row) = measured(&list) {
        if !row.subject.is_empty() || !row.contents.is_empty() || row.status != AnnotStatus::None {
            return Err(format!(
                "the unedited measured markup has subject {:?}, contents {:?}, status {:?}",
                row.subject, row.contents, row.status
            ));
        }
    }
    let totals = summarize(&list);
    if totals.unscaled != m.doc.unscaled {
        return Err(format!("{} unscaled measurements totalled, expected {}", totals.unscaled, m.doc.unscaled));
    }
    if totals.counts != 0 || !totals.areas.is_empty() || !totals.volumes.is_empty() {
        return Err(format!("unexpected non-length totals: {:?}", totals));
    }
    match totals.lengths.as_slice() {
        [] => {
            if m.doc.scaled != 0.0 {
                return Err(format!("no calibrated length total, expected {} in", m.doc.scaled));
            }
        }
        [(unit, value)] => {
            if *unit != Unit::In || (m.doc.scaled - *value).abs() > 1e-6 {
                return Err(format!(
                    "calibrated length total is {} {}; expected {} in",
                    value,
                    unit.as_str(),
                    m.doc.scaled
                ));
            }
        }
        other => return Err(format!("calibrated length totals are {other:?}, expected one in inches")),
    }
    if edit::can_undo(state) != !m.undo.is_empty() || edit::can_redo(state) != !m.redo.is_empty() {
        return Err(format!(
            "Undo/Redo are available {}/{}, expected {}/{}",
            edit::can_undo(state),
            edit::can_redo(state),
            !m.undo.is_empty(),
            !m.redo.is_empty()
        ));
    }
    if let Some(e) = &state.edit.error {
        return Err(format!("an action failed: {e}"));
    }
    Ok(())
}

pub(super) struct MarkupsListHost;

impl Host for MarkupsListHost {
    type App = super::Desktop;
    type Action = (Action, Model);
    type Reply = ();
    type Snap = ();

    fn open(&self, ctx: &HostCtx) -> Result<super::Desktop, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        let path = dir.join(NAME);
        common::ok(HOST, std::fs::write(&path, fixture()))?;
        let desktop = super::Desktop::start(dir)?;
        common::ok(
            HOST,
            desktop.run(move |rt| {
                rt.state.hide_labels = true;
                rt.state.open_path(path);
                settle(rt);
                markups_list::close(&mut rt.state);
                settle(rt);
                Ok(super::Snap::default())
            }),
        )?;
        Ok(desktop)
    }

    fn act(&self, app: &mut super::Desktop, (action, m): Self::Action, ctx: &HostCtx) -> Result<(), Failure> {
        let replies_counted = ctx.bug.as_deref() == Some(BUG);
        let status_lost = ctx.bug.as_deref() == Some(BUG_STATUS);
        let mixes_unscaled = ctx.bug.as_deref() == Some(BUG_TOTALS);
        let label = format!("{HOST}/{action:?}");
        app.run(move |rt| {
            perform(rt, action, replies_counted, status_lost, mixes_unscaled)?;
            check(rt, &m)?;
            Ok(super::Snap::default())
        })
        .map(|_| ())
        .map_err(|e| Failure::assert(label, e))
    }
}

pub(super) struct MarkupsList;

impl Test for MarkupsList {
    type State = Model;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some("The markups list drawer: toggling and clamping its height, listing markups and measurements, excluding replies, editing annotation metadata with undo and redo, calibrated versus unscaled totals, and the exported summary PDF".into()),
            max_steps: Some(25),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, MarkupsListHost)
    }

    fn state(&self) -> Model {
        Model::default()
    }

    fn choices(&self, w: &World<'_, Model>) -> Vec<Choice<Action>> {
        match plan(w.state.step) {
            Some(a) => vec![Choice::exact(a)],
            None => Vec::new(),
        }
    }

    fn act(&self, w: &mut World<'_, Model>, action: Action) -> Result<(), Failure> {
        let m = &mut *w.state;
        match &action {
            Action::Toggle => m.open = !m.open,
            Action::Open => m.open = true,
            Action::Close => m.open = false,
            Action::SetHeight(h) => m.height = Some(*h),
            Action::AddScaledLine => m.edit(|d| {
                d.top += 1;
                d.scaled += 1.0;
            }),
            Action::AddUnscaledLine => m.edit(|d| {
                d.top += 1;
                d.unscaled += 1;
            }),
            Action::AddHighlight => m.edit(|d| d.top += 1),
            Action::AddReply => m.edit(|d| d.replies += 1),
            Action::EditMeta => m.edit(|d| d.meta = true),
            Action::Undo => m.undo()?,
            Action::Redo => m.redo()?,
            Action::Export => {}
        }
        m.step += 1;
        let after = m.clone();
        w.send(HOST, (action, after));
        Ok(())
    }
}
