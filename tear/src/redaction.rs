//! Redaction as a security property (reader-ops' Op::Redact, called as the agent tools call it):
//! words redacted by term or by area, between page edits, undo and redo, and saves read back. The
//! test keeps which words were redacted and checks, after every step, that the document shows
//! exactly the others; after a save, that the redacted words are nowhere in the file (page text,
//! decoded streams, raw bytes), outside an outline title, property or note's text kept on purpose.

use reader_core::{CancelToken, Document, RenderRequest};
use reader_ops::edit::{self, redact, EditDoc, Op, OpResult, Pick, SaveMode, SaveOptions};
use reader_ops::inspect::Inspector;
use reader_ops::pdf::{Dict, Obj, Ref, Source};
use reader_ops::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tear_host::{expect_eq, Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};
use crate::common::{self, ok};

/// Planted in this host, not in the core: multi-page image redactions flatten every page's areas
/// onto all redacted pages (reproducing issue #790); `"shrunk-area"`,
/// `"redact-purges-unrelated-popups"`, and `"redact-dup-kids-drops-area"` are also supported.
const BUG: &str = "cross-page-flatten";
const BUG_SHRUNK: &str = "shrunk-area";
const BUG_UNRELATED_POPUPS: &str = "redact-purges-unrelated-popups";
const BUG_DUP_KIDS: &str = "redact-dup-kids-drops-area";
const BUG_FORM_CHOICE_CO: &str = "redact-leaks-choice-index-and-co";
const BUG_DEEP_ACTION_SWEEP: &str = "redact-leaves-deep-next-or-outline-action";
const BUG_HYBRID_INHERITED: &str = "redact-leaks-hybrid-or-inherited-value";
const BUG_FONT_CACHE_SCOPE: &str = "redact-font-cache-scope-collision";
const HOST: &str = "session";
/// Unredacted gray level of each page's 30 x 30 full-page scan image (ASCII `'x'`, 120).
const IMG_BG: u8 = b'x';
const IMG_DIM: usize = 30;
/// Three disjoint image slots (PDF user-space `[x0, y0, x1, y1]` on the 300 x 300 page, clear of
/// text and annotations) and their sample pixels `(col, row)` in the 30 x 30 image.
const IMG_SLOTS: [[f64; 4]; 3] = [
    [20.0, 50.0, 60.0, 90.0],
    [90.0, 50.0, 130.0, 90.0],
    [160.0, 50.0, 200.0, 90.0],
];
const IMG_SAMPLES: [(usize, usize); 3] = [(4, 23), (11, 23), (18, 23)];
/// Each page's lines of two words, Helvetica 18 pt at x 40, baselines 250, 200 and 150.
const WORDS: [[[&str; 2]; 3]; 3] = [
    [["ALPHA", "BRAVO"], ["CHARLIE", "DELTA"], ["ECHO", "FOXTROT"]],
    [["GOLF", "HOTEL"], ["INDIA", "JULIET"], ["KILO", "LIMA"]],
    [["MIKE", "NOVEMBER"], ["OSCAR", "PAPA"], ["QUEBEC", "ROMEO"]],
];
/// Annotations: the page they're on, the word whose redaction removes them (none: unrelated,
/// must survive), /NM. Page 0 carries two independent popup-backed comment threads with /IRT
/// replies: thread A (a-bravo, p-bravo, r-bravo) sits over BRAVO, while thread B (b-note,
/// b-popup, b-reply) is away from all text and image slots and must survive redaction of thread A.
const ANNOTS: [(usize, Option<&str>, &str); 8] = [
    (0, Some("BRAVO"), "a-bravo"),
    (0, Some("BRAVO"), "p-bravo"),
    (0, Some("BRAVO"), "r-bravo"),
    (0, None, "b-note"),
    (0, None, "b-popup"),
    (0, None, "b-reply"),
    (1, None, "n-kilo"),
    (2, Some("PAPA"), "a-papa"),
];
/// Words held outside the pages too: HOTEL in an outline title, OSCAR in the Info /Title, KILO in
/// a note's text.
const HIDDEN: [&str; 3] = ["HOTEL", "OSCAR", "KILO"];

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum FontScopeCase {
    SiblingType0,
    SiblingInline,
    SiblingType3,
    SmaskAndForm,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Target {
    /// Every place a search finds the word (the agent's query).
    Word(String),
    /// One area over what's left of a line (page position, line).
    Line(usize, usize),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Action {
    Redact { target: Target, keep_hidden: bool },
    /// Redact distinct image slots on multiple pages in one `Op::Redact` command: each page's
    /// image must black out ONLY its own slot, never another page's.
    RedactImages { picks: Vec<(usize, usize)> },
    /// Redact two areas split across duplicate `/Kids` entries referencing the same page object
    /// via direct transactional `redact::redact`, verifying text, image pixels, undo/redo, and
    /// incremental-save refusal.
    RedactDupKids { reverse: bool },
    /// Redact a choice field (with `/I` + `/Opt`) and a `/CO`-listed widget (optionally brought in
    /// via multi-source `ReplacePages`), verifying `/I` clears, `/CO` prunes, and no secrets leak.
    RedactFormChoiceCo { multi_source: bool },
    /// Redact an annotation targeted by a 10-hop `/Next` chain and an outline/field action while
    /// preserving surviving live actions and sibling targets.
    RedactDeepActionSweep { reverse_order: bool },
    /// Redact a hybrid widget parent and inherited `/V`/`/DV` hierarchies (single-source or via
    /// `ReplacePages`), verifying surviving children keep inherited values, annotation secrets and
    /// unshared ancestor keys are removed, and undo/redo restores cleanly.
    RedactHybridInherited { multi_source: bool },
    /// Redact sibling Form XObjects and `/SMask /G` groups binding `/F1` to distinct fonts
    /// (1-byte Helvetica vs 2-byte Type0 `/Identity-H`, inline `/Font`, and Type 3), verifying
    /// zero leaked redacted text/ink and intact surviving text.
    RedactFontScope { case: FontScopeCase },
    Rotate { page: usize },
    Delete { page: usize },
    Move { from: usize, to: usize },
    Undo,
    Redo,
    Save { incremental: bool, reopen: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Kind {
    Rotate,
    Pages,
    Redact,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Model {
    /// The fixture page shown at each position.
    pub pages: Vec<usize>,
    /// Quarter-turns (0..4) applied to each page position.
    pub turns: Vec<u8>,
    pub gone: BTreeSet<String>,
    pub annots: BTreeSet<String>,
    /// Of HIDDEN, the words still in the outline, the properties or the note.
    pub hidden: BTreeSet<String>,
    /// Each fixture page's 3 image slots: true when redacted (pixel 0), false when untouched (IMG_BG).
    pub img_slots: [[bool; 3]; 3],
    /// Each page's text as the app showed it in this state: undo must bring it back exactly.
    pub texts: Vec<String>,
}

#[derive(Default, Serialize)]
pub struct State {
    pub now: Model,
    pub undo: Vec<(Model, Kind)>,
    pub redo: Vec<(Model, Kind)>,
    /// A save under way: whether it may append (every step since the last save turned pages only).
    pub pending: Option<bool>,
}

impl Model {
    fn alive(&self, i: usize) -> Vec<&'static str> {
        WORDS[self.pages[i]].iter().flatten().copied().filter(|w| !self.gone.contains(*w)).collect()
    }
    fn annots_on(&self, i: usize) -> BTreeSet<String> {
        ANNOTS.iter().filter(|a| a.0 == self.pages[i] && self.annots.contains(a.2)).map(|a| a.2.to_string()).collect()
    }
}

pub struct Session {
    doc: EditDoc,
    base: Document,
    dir: PathBuf,
    bug: Option<String>,
    /// Calls so far, naming the copies saved.
    calls: usize,
}

impl Session {
    /// The document as edited, as the app and the agent tools read it.
    fn view(&self) -> Result<Document, Failure> {
        if self.doc.history().is_empty() {
            return Ok(self.base.clone());
        }
        ok("overlay", self.doc.overlay().and_then(|o| self.base.with_overlay(o)))
    }
}

fn stream(dict: &str, data: &str) -> String {
    format!("<< {dict} /Length {} >>\nstream\n{data}\nendstream", data.len())
}

/// Shared `/Pages /Resources` across all 3 pages:
/// - `/Im#201` (escaped name, obj 16): a black 1x1 image drawn only on page 0 at `(140, 40)-(160, 60)`,
///   which must stay intact whenever other pages are redacted.
/// - `/Fm#202` (escaped name, obj 17): an inheriting Form XObject drawn only on page 2 holding
///   page 2's third line (`QUEBEC ROMEO`), which must retire cleanly when redacted despite a
///   `% /Fm#202 Do` comment decoy on page 1.
fn fixture() -> Vec<u8> {
    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R /Outlines 10 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 /Resources << /Font << /F1 9 0 R >> /XObject << /Im#201 16 0 R /Fm#202 17 0 R /Im1 18 0 R /Im2 19 0 R /Im3 20 0 R >> >> >>".to_string(),
    ];
    for p in 0..3 {
        let annots = if p == 0 {
            "13 0 R 21 0 R 22 0 R 23 0 R 24 0 R 25 0 R".to_string()
        } else {
            format!("{} 0 R", p + 13)
        };
        objs.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Contents {} 0 R /Annots [{annots}] >>", p + 6));
    }
    for (p, lines) in WORDS.iter().enumerate() {
        let body: Vec<String> = match p {
            2 => lines[..2].iter().map(|l| format!("({} {}) Tj", l[0], l[1])).collect(),
            _ => lines.iter().map(|l| format!("({} {}) Tj", l[0], l[1])).collect(),
        };
        let mut s = format!("q 300 0 0 300 0 0 cm /Im{} Do Q\n", p + 1);
        if p == 0 {
            s.push_str("q 20 0 0 20 140 10 cm /Im#201 Do Q\n");
        } else if p == 1 {
            s.push_str("% /Fm#202 Do\n");
        }
        s.push_str(&format!("BT /F1 18 Tf 40 250 Td {} ET", body.join(" 0 -50 Td ")));
        if p == 2 {
            s.push_str("\nq /Fm#202 Do Q");
        }
        objs.push(stream("", &s));
    }
    objs.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into());
    objs.push("<< /Type /Outlines /First 11 0 R /Last 11 0 R /Count 1 >>".into());
    objs.push("<< /Title (Notes on HOTEL) /Parent 10 0 R /Dest [4 0 R /Fit] >>".into());
    objs.push("<< /Title (File of OSCAR) /Producer (tear) >>".into());
    // Thread A root over BRAVO (with popup 21 and /IRT reply 22), a note far away on page 1,
    // and a square over PAPA on page 2.
    objs.push("<< /Type /Annot /Subtype /Text /Rect [120 252 150 262] /NM (a-bravo) /Contents (Thread A note) /Popup 21 0 R /P 3 0 R >>".into());
    objs.push("<< /Type /Annot /Subtype /Text /Rect [230 20 250 40] /NM (n-kilo) /Contents (see KILO) /P 4 0 R >>".into());
    objs.push("<< /Type /Annot /Subtype /Square /Rect [120 202 145 212] /NM (a-papa) /C [0 0 1] /P 5 0 R >>".into());
    // Objects 16..=20: the shared escaped-name 1x1 image (/Im#201), the shared inheriting Form
    // XObject (/Fm#202), and one 30 x 30 full-page DeviceGray scan image per page (/Im1../Im3).
    objs.push("<< /Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length 1 >>\nstream\n\x00\nendstream".into());
    objs.push(stream("/Type /XObject /Subtype /Form /BBox [0 0 300 300]", &format!("BT /F1 18 Tf 40 150 Td ({} {}) Tj ET", WORDS[2][2][0], WORDS[2][2][1])));
    let img_data = std::iter::repeat_n(IMG_BG as char, IMG_DIM * IMG_DIM).collect::<String>();
    for _ in 0..3 {
        objs.push(stream(
            "/Type /XObject /Subtype /Image /Width 30 /Height 30 /ColorSpace /DeviceGray /BitsPerComponent 8",
            &img_data,
        ));
    }
    // Objects 21..=22: Thread A popup & /IRT reply away from BRAVO (removed only by closure).
    objs.push("<< /Type /Annot /Subtype /Popup /Rect [240 252 270 272] /NM (p-bravo) /Parent 13 0 R /P 3 0 R >>".into());
    objs.push("<< /Type /Annot /Subtype /Text /Rect [240 202 270 222] /NM (r-bravo) /Contents (Thread A reply) /IRT 13 0 R /P 3 0 R >>".into());
    // Objects 23..=25: Independent Thread B (note + popup + /IRT reply) away from all text/images.
    objs.push("<< /Type /Annot /Subtype /Text /Rect [230 20 250 40] /NM (b-note) /Contents (Keep thread B note) /Popup 24 0 R /P 3 0 R >>".into());
    objs.push("<< /Type /Annot /Subtype /Popup /Rect [230 50 270 80] /NM (b-popup) /Parent 23 0 R /P 3 0 R >>".into());
    objs.push("<< /Type /Annot /Subtype /Text /Rect [255 20 275 40] /NM (b-reply) /Contents (Keep thread B reply) /IRT 23 0 R /P 3 0 R >>".into());
    let mut out = common::pdf(&objs);
    // The shared writer's trailer has no /Info; the xref offset stays right, as it comes before.
    let at = out.windows(9).rposition(|w| w == b"/Root 1 0").unwrap_or(0);
    out.splice(at..at, b"/Info 12 0 R ".iter().copied());
    out
}

fn open_file(path: &Path) -> Result<(EditDoc, Document), Failure> {
    let bytes = ok("open", Bytes::open(path))?;
    let doc = ok("open", edit::open(Arc::new(bytes), None, Some(path)))?;
    let base = ok("open-view", Document::from_bytes(ok("read", std::fs::read(path))?, None))?;
    Ok((doc, base))
}

fn texts(view: &Document) -> Result<Vec<String>, Failure> {
    (0..view.page_count()).map(|i| ok("text-page", view.text_page(i)).map(|t| t.text())).collect()
}

/// Of every fixture word, those a search finds on page `i`; and the page's letters, sorted.
fn shown(view: &Document, i: usize) -> Result<(Vec<String>, String), Failure> {
    let tp = ok("text-page", view.text_page(i))?;
    let words = WORDS.iter().flatten().flatten().filter(|w| !tp.find(w, Default::default()).is_empty()).map(|w| w.to_string()).collect();
    let mut letters: Vec<char> = tp.text().chars().filter(|c| !c.is_whitespace()).collect();
    letters.sort_unstable();
    Ok((words, letters.into_iter().collect()))
}

fn expected(m: &Model, i: usize) -> (Vec<String>, String) {
    let alive = m.alive(i);
    let words = WORDS.iter().flatten().flatten().filter(|w| alive.contains(w)).map(|w| w.to_string()).collect();
    let mut letters: Vec<char> = alive.concat().chars().collect();
    letters.sort_unstable();
    (words, letters.into_iter().collect())
}

/// The /NM of every annotation (including /Popup and /IRT replies) on page `i`.
fn annots_of(doc: &EditDoc, i: usize) -> Result<BTreeSet<String>, Failure> {
    let pid = ok("annot-page", doc.page(i))?;
    let Some(pd) = doc.get_dict(pid) else { return Ok(BTreeSet::new()) };
    let Some(list) = pd.get(b"Annots").map(|o| doc.resolve(o)).and_then(|o| o.as_array().cloned()) else {
        return Ok(BTreeSet::new());
    };
    Ok(list
        .iter()
        .filter_map(|item| doc.resolve(item).as_dict().cloned())
        .filter_map(|d| match d.get(b"NM").map(|o| doc.resolve(o)) {
            Some(Obj::Str(s)) => Some(String::from_utf8_lossy(&s).into_owned()),
            _ => None,
        })
        .collect())
}

/// PDF with duplicate `/Kids` (`[3 0 R 3 0 R]`) referencing one page object containing both a
/// red RGB image XObject and two lines of secret text.
fn dup_kids_fixture() -> Vec<u8> {
    let objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R 3 0 R] /Count 2 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> /XObject << /Im1 6 0 R >> >> >>".to_string(),
        stream("", "q 60 0 0 160 20 20 cm /Im1 Do Q\nBT /F1 20 Tf 100 150 Td (SECRET_TOP) Tj 0 -100 Td (SECRET_BOT) Tj ET"),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        stream("/Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /ASCIIHexDecode", "FF0000FF0000FF0000FF0000>"),
    ];
    common::pdf(&objs)
}


/// Base PDF with a single plain page (used with `ReplacePages` for multi-source form tests).
fn plain_base_fixture() -> Vec<u8> {
    let objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_string(),
        stream("", "BT /F1 20 Tf 20 50 Td (base) Tj ET"),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
    ];
    common::pdf(&objs)
}

/// PDF with a choice field (`/I [1]` + `/Opt`), a `/CO`-listed redacted widget (`SECRET_CO`),
/// a surviving `/CO` widget (`KEEP_CO`), and `/XFA` (`SECRET_XFA`).
fn form_choice_co_fixture() -> Vec<u8> {
    let objs = vec![
        "<< /Type /Catalog /Pages 2 0 R /AcroForm 6 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots [8 0 R 9 0 R 10 0 R 11 0 R] >>".to_string(),
        stream("", "BT /F1 20 Tf 20 50 Td (public) Tj ET"),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        // 6: AcroForm with /CO [10 0 R 11 0 R] and /XFA 12 0 R.
        "<< /Fields [7 0 R 10 0 R 11 0 R] /CO [10 0 R 11 0 R] /XFA 12 0 R /NeedsRendering true >>".to_string(),
        // 7: Choice field with /V (1) /I [1] and two widgets (8 hit, 9 survives).
        "<< /FT /Ch /T (tier) /Opt [[(0) (Public)] [(1) (SECRET_CHOICE)]] /V (1) /I [1] /Kids [8 0 R 9 0 R] >>".to_string(),
        // 8: Hit widget of choice field 7.
        "<< /Type /Annot /Subtype /Widget /Rect [20 140 80 180] /Parent 7 0 R >>".to_string(),
        // 9: Surviving sibling widget of choice field 7.
        "<< /Type /Annot /Subtype /Widget /Rect [120 10 160 30] /Parent 7 0 R /AP << /N 13 0 R >> >>".to_string(),
        // 10: Hit named widget listed in /CO — must be pruned from /CO.
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (calc) /V (SECRET_CO) /Rect [20 140 80 180] >>".to_string(),
        // 11: Surviving named widget listed in /CO — must remain in /CO.
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (keep_calc) /V (KEEP_CO) /Rect [120 40 160 60] >>".to_string(),
        // 12: XFA payload.
        stream("", "<xfa>SECRET_XFA</xfa>"),
        // 13: Sibling /AP stream holding SECRET_CHOICE_AP.
        stream("/Type /XObject /Subtype /Form /BBox [0 0 40 20]", "BT /F1 10 Tf (SECRET_CHOICE_AP) Tj ET"),
    ];
    common::pdf(&objs)
}

/// PDF with a hit hybrid widget parent (`group` with `/Contents` + `/AP` secrets and surviving
/// children), a surviving hybrid (`total`) with a hit child, independent `/V` vs `/DV` inheritance
/// (`gp -> mid`), and an orphan parent (`orph`) whose only widget is hit.
fn hybrid_inherited_fixture() -> Vec<u8> {
    let objs = vec![
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [6 0 R 9 0 R 11 0 R 15 0 R] /CO [6 0 R] >> >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots [6 0 R 7 0 R 8 0 R 9 0 R 10 0 R 13 0 R 14 0 R 16 0 R] >>".to_string(),
        stream("", "BT /F1 20 Tf 20 50 Td (public) Tj ET"),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        // 6: Hit hybrid widget with annotation secrets + /V (KEEP_INHERITED) + surviving kids 7 & 8.
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (group) /V (KEEP_INHERITED) /Contents (SECRET_HYBRID_NOTE) /Rect [20 140 80 180] /AP << /N 17 0 R >> /Kids [7 0 R 8 0 R] >>".to_string(),
        "<< /Type /Annot /Subtype /Widget /T (own) /V (KEEP_OWN) /Rect [100 10 140 30] /Parent 6 0 R >>".to_string(),
        "<< /Type /Annot /Subtype /Widget /T (inh) /Rect [150 10 190 30] /Parent 6 0 R >>".to_string(),
        // 9 & 10: Surviving hybrid `total` with redacted named kid `note`.
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (total) /V (KEEP_TOTAL) /Rect [100 40 140 60] /Kids [10 0 R] >>".to_string(),
        "<< /Type /Annot /Subtype /Widget /T (note) /V (SECRET_NOTE) /Rect [20 140 80 180] /Parent 9 0 R >>".to_string(),
        // 11..14: Independent /V vs /DV (gp /V KEEP_GP -> mid /DV SECRET_DV -> hit c + live unnamed w with own /DV).
        "<< /FT /Tx /T (gp) /V (KEEP_GP) /Kids [12 0 R] >>".to_string(),
        "<< /T (mid) /DV (SECRET_DV) /Parent 11 0 R /Kids [13 0 R 14 0 R] >>".to_string(),
        "<< /Type /Annot /Subtype /Widget /T (gone_c) /Rect [20 140 80 180] /Parent 12 0 R >>".to_string(),
        "<< /Type /Annot /Subtype /Widget /DV (KEEP_OWN_DV) /Rect [100 70 140 90] /Parent 12 0 R >>".to_string(),
        // 15 & 16: Orphan parent with /V (SECRET_ORPHAN) whose only widget 16 (with own /DV) is hit.
        "<< /FT /Tx /T (orph) /V (SECRET_ORPHAN) /Kids [16 0 R] >>".to_string(),
        "<< /Type /Annot /Subtype /Widget /T (leaf) /DV (own_dv) /Rect [20 140 80 180] /Parent 15 0 R >>".to_string(),
        // 17: Hybrid widget's /AP stream holding SECRET_HYBRID_AP.
        stream("/Type /XObject /Subtype /Form /BBox [0 0 60 40]", "BT /F1 10 Tf (SECRET_HYBRID_AP) Tj ET"),
    ];
    common::pdf(&objs)
}

/// PDF with a 10-hop `/Next` chain past depth 8, an `/Outlines` item action, a surviving
/// `/SubmitForm` targeting both removed and surviving widgets, and a `/ResetForm` promoting its
/// live `/Next` URI.
fn deep_action_sweep_fixture() -> Vec<u8> {
    let objs = vec![
        // 1: Catalog with /Outlines 12 0 R and /AcroForm with fields 7 & 8.
        "<< /Type /Catalog /Pages 2 0 R /Outlines 12 0 R /AcroForm << /Fields [7 0 R 8 0 R] >> >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots [6 0 R 7 0 R 8 0 R 9 0 R 10 0 R 11 0 R] >>".to_string(),
        stream("", "BT /F1 20 Tf 20 50 Td (public) Tj ET"),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        // 6: Hit note (removed).
        "<< /Type /Annot /Subtype /Text /Rect [20 140 80 180] /Contents (SECRET_NOTE) >>".to_string(),
        // 7: Hit widget (removed).
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (secret_field) /V (SECRET_FIELD_VAL) /Rect [20 140 80 180] >>".to_string(),
        // 8: Surviving widget.
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (keep_field) /V (KEEP_FIELD_VAL) /Rect [140 40 180 60] >>".to_string(),
        // 9: Surviving link pointing into 10-hop /Next chain (objs 14..23).
        "<< /Type /Annot /Subtype /Link /Rect [100 10 120 30] /A 14 0 R >>".to_string(),
        // 10: Surviving /SubmitForm targeting both removed 7 and surviving 8 -> keep URL & 8.
        "<< /Type /Annot /Subtype /Link /Rect [100 40 120 60] /A << /S /SubmitForm /F (https://keep-submit.example) /Fields [7 0 R 8 0 R] >> >>".to_string(),
        // 11: Surviving /ResetForm targeting only removed 7 + live /Next URI -> promote URI.
        "<< /Type /Annot /Subtype /Link /Rect [100 70 120 90] /A << /S /ResetForm /Fields [(secret_field)] /Next << /S /URI /URI (https://keep-promoted.example) >> >> >>".to_string(),
        // 12 & 13: Outlines pointing at dead /Hide + dead /Next rendition.
        "<< /Type /Outlines /First 13 0 R /Last 13 0 R /Count 1 >>".to_string(),
        "<< /Title (Chapter 1) /Parent 12 0 R /A << /S /Hide /T 6 0 R /Next << /S /Rendition /AN 6 0 R /R << /S /MR /C << /D (SECRET_OUTLINE) >> >> >> >> >>".to_string(),
        // 14..23: 10-hop /Next chain (past depth 8); hop 10 (obj 23) targets removed 6 0 R.
        "<< /S /URI /URI (https://keep-deep.example) /Next 15 0 R >>".to_string(),
        "<< /S /URI /URI (https://hop2.example) /Next 16 0 R >>".to_string(),
        "<< /S /URI /URI (https://hop3.example) /Next 17 0 R >>".to_string(),
        "<< /S /URI /URI (https://hop4.example) /Next 18 0 R >>".to_string(),
        "<< /S /URI /URI (https://hop5.example) /Next 19 0 R >>".to_string(),
        "<< /S /URI /URI (https://hop6.example) /Next 20 0 R >>".to_string(),
        "<< /S /URI /URI (https://hop7.example) /Next 21 0 R >>".to_string(),
        "<< /S /URI /URI (https://hop8.example) /Next 22 0 R >>".to_string(),
        "<< /S /URI /URI (https://hop9.example) /Next 23 0 R >>".to_string(),
        "<< /S /Rendition /AN 6 0 R /R << /S /MR /C << /D (SECRET_DEEP) >> >> >>".to_string(),
    ];
    common::pdf(&objs)
}

fn page_rects(view: &Document, i: usize, word: &str) -> Result<Vec<[f64; 4]>, Failure> {
    let tp = ok("text-page", view.text_page(i))?;
    // A little larger, as the app and the agent tools mark a hit.
    Ok(tp.find(word, Default::default()).iter().flat_map(|h| h.rects.clone()).map(|r| [r.x0 as f64 - 0.5, r.y0 as f64 - 0.5, r.x1 as f64 + 0.5, r.y1 as f64 + 0.5]).collect())
}

fn union(rs: &[[f64; 4]]) -> [f64; 4] {
    rs.iter().fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |a, r| [a[0].min(r[0]), a[1].min(r[1]), a[2].max(r[2]), a[3].max(r[3])])
}

/// Text of a PDF string (UTF-16 with its mark, else bytes).
fn text_of(s: &[u8]) -> String {
    match s.strip_prefix(&[0xfe, 0xff]) {
        Some(u) => String::from_utf16_lossy(&u.chunks(2).map(|c| u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)])).collect::<Vec<_>>()),
        None => String::from_utf8_lossy(s).into_owned(),
    }
}

/// Every object of a saved file as what can be read out of it (strings, names, decoded stream
/// data), and whether it's an outline item, the properties or an annotation.
fn scan(bytes: &[u8]) -> Result<Vec<(u32, bool, String)>, Failure> {
    fn walk(o: &Obj, out: &mut String) {
        match o {
            Obj::Str(s) | Obj::Name(s) => {
                out.push_str(&text_of(s));
                out.push('\n');
            }
            Obj::Array(a) => a.iter().for_each(|x| walk(x, out)),
            Obj::Dict(d) => d.iter().for_each(|(_, v)| walk(v, out)),
            Obj::Stream(s) => s.dict.iter().for_each(|(_, v)| walk(v, out)),
            _ => {}
        }
    }
    let src = ok("scan-open", Source::open(Arc::new(Bytes::Owned(bytes.to_vec())), None, 0))?;
    let mut hidden: BTreeSet<u32> = src.trailer.info.iter().map(|r| r.num).collect();
    let root = src.root();
    let first = src
        .get_dict(root.num, root.gn)
        .and_then(|c| c.get(b"Outlines").and_then(|o| o.as_ref()))
        .and_then(|o| src.get_dict(o.num, o.gn))
        .and_then(|o| o.get(b"First").and_then(|f| f.as_ref()));
    let mut stack: Vec<_> = first.into_iter().collect();
    while let Some(r) = stack.pop() {
        if !hidden.insert(r.num) || hidden.len() > 1000 {
            continue;
        }
        let Some(d) = src.get_dict(r.num, r.gn) else { continue };
        stack.extend(d.get(b"Next").and_then(|n| n.as_ref()));
        stack.extend(d.get(b"First").and_then(|n| n.as_ref()));
    }
    let mut out = Vec::new();
    for num in 1..src.trailer.size.max(1) {
        let Some(o) = src.get(num, 0) else { continue };
        let mut s = String::new();
        walk(&o, &mut s);
        if matches!(o, Obj::Stream(_)) {
            s.push_str(&String::from_utf8_lossy(&src.decoded(num, 0).unwrap_or_default()));
        }
        let annot = matches!(&o, Obj::Dict(d) if d.name(b"Type") == Some(b"Annot"));
        out.push((num, hidden.contains(&num) || annot, s));
    }
    Ok(out)
}

fn set_pages(doc: &mut EditDoc, picks: Vec<Pick>) -> Result<(), Failure> {
    ok("set-pages", doc.apply(Op::SetPages { picks, options: Default::default() })).map(|_| ())
}

/// Decode a PDF name token's #XX hex escapes, matching the reader.
fn decode_pdf_name(raw: &[u8]) -> Vec<u8> {
    let hex = |b: Option<&u8>| b.and_then(|b| (*b as char).to_digit(16)).map(|v| v as u8);
    let mut name = Vec::with_capacity(raw.len());
    let mut k = 0;
    while k < raw.len() {
        match (raw[k], hex(raw.get(k + 1)), hex(raw.get(k + 2))) {
            (b'#', Some(a), Some(b)) => {
                name.push(a << 4 | b);
                k += 3;
            }
            (c, ..) => {
                name.push(c);
                k += 1;
            }
        }
    }
    name
}

/// The /Name operands of Do operators in a PDF content stream.
fn do_names(content: &[u8]) -> Vec<Vec<u8>> {
    let ws = |b: u8| matches!(b, 0 | b' ' | b'\t' | b'\n' | b'\r' | 0x0c);
    let delim = |b: u8| matches!(b, b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%');
    let mut args: Vec<Option<&[u8]>> = Vec::new();
    let mut nest = 0usize;
    let mut out = Vec::new();
    let mut i = 0;
    while i < content.len() {
        let b = content[i];
        if ws(b) {
            i += 1;
            continue;
        }
        match b {
            b'%' => {
                i += 1;
                while i < content.len() && !matches!(content[i], b'\n' | b'\r') {
                    i += 1;
                }
            }
            b'(' => {
                i += 1;
                let mut depth = 1usize;
                while i < content.len() && depth > 0 {
                    match content[i] {
                        b'\\' => i = (i + 2).min(content.len()),
                        b'(' => {
                            depth += 1;
                            i += 1;
                        }
                        b')' => {
                            depth -= 1;
                            i += 1;
                        }
                        _ => i += 1,
                    }
                }
                if nest == 0 {
                    args.push(None);
                }
            }
            b'<' if content.get(i + 1) == Some(&b'<') => {
                if nest == 0 {
                    args.push(None);
                }
                nest += 1;
                i += 2;
            }
            b'<' => {
                i += 1;
                while i < content.len() && content[i] != b'>' {
                    i += 1;
                }
                if i < content.len() {
                    i += 1;
                }
                if nest == 0 {
                    args.push(None);
                }
            }
            b'>' if content.get(i + 1) == Some(&b'>') => {
                nest = nest.saturating_sub(1);
                i += 2;
            }
            b'[' => {
                if nest == 0 {
                    args.push(None);
                }
                nest += 1;
                i += 1;
            }
            b']' => {
                nest = nest.saturating_sub(1);
                i += 1;
            }
            b'/' => {
                i += 1;
                let s = i;
                while i < content.len() && !ws(content[i]) && !delim(content[i]) {
                    i += 1;
                }
                if nest == 0 {
                    args.push(Some(&content[s..i]));
                }
            }
            b')' | b'>' | b'{' | b'}' => i += 1,
            _ => {
                let s = i;
                while i < content.len() && !ws(content[i]) && !delim(content[i]) {
                    i += 1;
                }
                if nest > 0 {
                    continue;
                }
                let word = &content[s..i];
                if matches!(word[0], b'0'..=b'9' | b'+' | b'-' | b'.') || matches!(word, b"true" | b"false" | b"null") {
                    args.push(None);
                } else {
                    if word == b"Do"
                        && let Some(Some(n)) = args.first()
                    {
                        out.push(decode_pdf_name(n));
                    }
                    args.clear();
                }
            }
        }
    }
    out
}

/// The three slot sample pixels of the image page `i` draws in `doc`.
fn image_slots_of(doc: &EditDoc, i: usize) -> Result<[u8; 3], Failure> {
    let pid = ok("img-page", doc.page(i))?;
    let pd = doc
        .get_dict(pid)
        .ok_or_else(|| Failure::assert("img-page-dict", format!("page {i} missing page dict")))?;
    let parts: Vec<Obj> = match pd.get(b"Contents").map(|c| doc.resolve(c)) {
        Some(Obj::Array(a)) => a,
        Some(s @ Obj::Stream(_)) => vec![s],
        _ => vec![],
    };
    let mut content = Vec::new();
    for part in parts {
        if let Obj::Stream(s) = doc.resolve(&part) {
            content.extend(doc.stream_decoded(&s).unwrap_or_default());
            content.push(b'\n');
        }
    }
    let res = doc
        .inherited(pid, b"Resources")
        .map(|o| doc.resolve(&o))
        .and_then(|o| o.as_dict().cloned())
        .ok_or_else(|| Failure::assert("img-resources", format!("page {i} missing /Resources")))?;
    let xo = doc
        .dget(&res, b"XObject")
        .and_then(|o| o.as_dict().cloned())
        .ok_or_else(|| Failure::assert("img-xobject", format!("page {i} missing /XObject")))?;
    for name in do_names(&content) {
        let Some(v) = doc.dget(&xo, &name) else { continue };
        let Obj::Stream(s) = doc.resolve(&v) else { continue };
        if s.dict.name(b"Subtype") != Some(b"Image") {
            continue;
        }
        let Some(data) = doc.stream_decoded(&s).filter(|b| b.len() == IMG_DIM * IMG_DIM) else { continue };
        return Ok(IMG_SAMPLES.map(|(x, y)| data[y * IMG_DIM + x]));
    }
    Err(Failure::assert("img-stream", format!("page {i} missing {IMG_DIM}x{IMG_DIM} image XObject")))
}

/// What the app is asked: a redaction (one word wherever a search finds it, or, on a page, one
/// area over the words of a line, or multi-page image slots), a page edit, undo or redo, a save
/// (and reopening the copy).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Call {
    Redact { page: Option<usize>, words: Vec<String>, keep_hidden: bool },
    RedactImages { picks: Vec<(usize, usize)> },
    RedactDupKids { reverse: bool },
    RedactFormChoiceCo { multi_source: bool },
    RedactDeepActionSweep { reverse_order: bool },
    RedactHybridInherited { multi_source: bool },
    RedactFontScope { case: FontScopeCase },
    Rotate { page: usize },
    Delete { page: usize },
    Move { from: usize, to: usize },
    Undo,
    Redo,
    Save { incremental: bool, reopen: bool },
}

/// Black-box outcome of redacting two areas across duplicate `/Kids` entries via direct `redact`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DupKidsOutcome {
    pub incremental_refused: bool,
    pub undo_restored: bool,
    pub leaked_top: bool,
    pub leaked_bot: bool,
    pub top_px: [u8; 3],
    pub bot_px: [u8; 3],
}


/// Black-box outcome of redacting a choice field (`/I` + `/Opt`) and `/CO`-listed widget.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FormChoiceCoOutcome {
    pub choice_selected_empty: bool,
    pub choice_has_no_i_key: bool,
    pub co_len: usize,
    pub leaked_secret: bool,
    pub keep_preserved: bool,
}

/// Black-box outcome of sweeping a deep `>8`-hop `/Next` chain and outline/field actions.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeepActionSweepOutcome {
    pub leaked_deep: bool,
    pub leaked_outline: bool,
    pub leaked_note: bool,
    pub keep_deep_uri: bool,
    pub keep_submit_uri: bool,
    pub keep_promoted_uri: bool,
    pub undo_restored: bool,
}

/// Black-box outcome of retaining hybrid widget parents and isolating inherited `/V` and `/DV`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HybridInheritedOutcome {
    pub leaked_secret: bool,
    pub group_own_preserved: bool,
    pub group_inh_preserved: bool,
    pub total_preserved: bool,
    pub gp_mid_preserved: bool,
    pub undo_restored: bool,
}

/// Black-box outcome of sibling-scope `/F1` font and Type 3 cache isolation during redaction.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FontScopeOutcome {
    pub leaked_raw: bool,
    pub leaked_text: bool,
    pub leaked_ink: bool,
    pub surviving_ok: bool,
    pub undo_restored: bool,
}

/// A page as a reader sees it: the fixture words a search finds, its letters sorted, the /NM of its
/// annotations, the 4 rotated candidate pixels for page 0's `/Im#201` patch (at 0, 90, 180, 270
/// degrees clockwise), and the 3 image slot sample pixels.
type PageView = (Vec<String>, String, BTreeSet<String>, [[u8; 3]; 4], [u8; 3]);

/// Where a fixture word is in a saved file: the first object holding it that isn't an outline item,
/// the properties or an annotation; the first that is; whether its bytes are in the file at all.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Held {
    pub plain: Option<(u32, String)>,
    pub hidden: Option<(u32, String)>,
    pub bytes: bool,
}

/// A saved copy read back: its pages, its text, where each fixture word is.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Saved {
    pub mode: String,
    pub pages: Vec<PageView>,
    pub texts: Vec<String>,
    pub held: BTreeMap<String, Held>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Reply {
    Done,
    /// The areas found, and what's left under them after (glyphs, a sample).
    Redacted { found: usize, left: (usize, String) },
    DupKids(DupKidsOutcome),
    FormChoiceCo(FormChoiceCoOutcome),
    DeepActionSweep(DeepActionSweepOutcome),
    HybridInherited(HybridInheritedOutcome),
    FontScope(FontScopeOutcome),
    Saved(Saved),
    Refused(String),
}

/// The edited document as the app and the agent tools read it: its pages, their text, which of the
/// hidden words the outline, properties or notes still hold; undo and redo.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Shown {
    pub pages: Vec<PageView>,
    pub texts: Vec<String>,
    pub hidden: BTreeSet<String>,
    pub can_undo: bool,
    pub can_redo: bool,
}

fn probe_pixels(view: &Document, i: usize) -> Result<[[u8; 3]; 4], Failure> {
    let b = ok("render", view.render(&RenderRequest { annotations: false, ..RenderRequest::page(i, 0.5) }, &CancelToken::new()))?;
    let at = |x: u32, y: u32| -> [u8; 3] {
        let idx = ((y.min(b.height.saturating_sub(1)) * b.width + x.min(b.width.saturating_sub(1))) * 4) as usize;
        [b.data[idx], b.data[idx + 1], b.data[idx + 2]]
    };
    // Center of `(140..160, 10..30)` in 300x300 PDF space at 0.5 scale: (75, 140) unrotated,
    // rotating clockwise by 90 deg each turn.
    Ok([at(75, 140), at(10, 75), at(75, 10), at(140, 75)])
}

fn pages_of(view: &Document, doc: &EditDoc) -> Result<Vec<PageView>, Failure> {
    (0..view.page_count())
        .map(|i| {
            let (words, letters) = shown(view, i)?;
            Ok((words, letters, annots_of(doc, i)?, probe_pixels(view, i)?, image_slots_of(doc, i)?))
        })
        .collect()
}

/// The model's pages against what a reader sees: words, letters, annotations, page 0's shared
/// escaped-name image `/Im#201`, and each page's background image slots.
fn check_pages(stage: &str, pages: &[PageView], m: &Model) -> Result<(), Failure> {
    expect_eq!(&format!("{stage}-page-count"), pages.len(), m.pages.len());
    for (i, (words, letters, annots, pixels, slots)) in pages.iter().enumerate() {
        let (want_words, want_letters) = expected(m, i);
        let want_slots = m.img_slots[m.pages[i]].map(|redacted| if redacted { 0 } else { IMG_BG });
        expect_eq!(&format!("{stage}-page-words"), (i, words), (i, &want_words));
        expect_eq!(&format!("{stage}-page-letters"), (i, letters), (i, &want_letters));
        expect_eq!(&format!("{stage}-annotations"), (i, annots), (i, &m.annots_on(i)));
        if m.pages[i] == 0 {
            let px = pixels[(m.turns[i] % 4) as usize];
            expect_eq!(&format!("{stage}-shared-escaped-image"), (i, px), (i, [0, 0, 0]));
        }
        expect_eq!(&format!("{stage}-image-slots"), (i, *slots), (i, want_slots));
    }
    Ok(())
}

fn redact_areas(app: &mut Session, page: Option<usize>, words: &[String], keep_hidden: bool) -> Result<Reply, Failure> {
    let view = app.view()?;
    let mut areas: Vec<(usize, Vec<[f64; 4]>)> = Vec::new();
    match page {
        None => {
            for i in 0..view.page_count() {
                let rs = page_rects(&view, i, &words[0])?;
                if !rs.is_empty() {
                    areas.push((i, rs));
                }
            }
        }
        Some(i) => {
            let mut rs = Vec::new();
            for w in words {
                rs.extend(page_rects(&view, i, w)?);
            }
            if !rs.is_empty() {
                areas.push((i, vec![union(&rs)]));
            }
        }
    }
    let found: usize = areas.iter().map(|a| a.1.len()).sum();
    if found == 0 {
        return Ok(Reply::Redacted { found, left: (0, String::new()) });
    }
    if app.bug.as_deref() == Some(BUG_SHRUNK) {
        for r in areas.iter_mut().flat_map(|a| a.1.iter_mut()) {
            r[2] = r[0] + (r[2] - r[0]) * 0.4;
        }
    }
    let terms = ok("text-under", redact::text_under(&view, &areas))?;
    let images = ok("images-under", redact::images_under(&app.doc, &areas))?;
    let res = ok("redact", app.doc.apply(Op::Redact { areas: areas.clone(), images, fill: Some([0.0, 0.0, 0.0]), terms, remove_hidden: !keep_hidden }))?;
    let OpResult::Redacted(rep) = res else { return Err(Failure::assert("redact-reports", "no report")) };
    if app.bug.as_deref() == Some(BUG_UNRELATED_POPUPS) && rep.annotations_removed > 0 {
        // Planted pre-#1236 bug: follow /Parent on every /Popup unconditionally, purging unrelated
        // popup-backed comment threads whenever any annotation is redacted.
        plant_purge_unrelated_popups(&mut app.doc);
    }
    let left = ok("leftover", redact::leftover(&app.view()?, &areas))?;
    Ok(Reply::Redacted { found, left })
}

/// Planted bug helper: reproduces the pre-#1236 `purge_annots` defect where every `/Popup`'s
/// `/Parent` (and its `/Popup` and `/IRT` replies) gets purged whenever any annotation is removed.
fn plant_purge_unrelated_popups(doc: &mut EditDoc) {
    let mut drop_refs = std::collections::HashSet::new();
    for _ in 0..4 {
        for i in 0..doc.page_count() {
            let Ok(pid) = doc.page(i) else { continue };
            let Some(list) = doc.get_dict(pid).and_then(|pd| pd.get(b"Annots").map(|o| doc.resolve(o))).and_then(|o| o.as_array().cloned()) else { continue };
            for r in list.iter().filter_map(|o| o.as_ref()) {
                let Some(ad) = doc.get_dict(r) else { continue };
                if ad.name(b"Subtype") == Some(b"Popup") {
                    drop_refs.insert(r);
                    if let Some(p) = ad.get(b"Parent").and_then(|o| o.as_ref()) {
                        drop_refs.insert(p);
                    }
                } else if ad.get(b"IRT").and_then(|o| o.as_ref()).is_some_and(|p| drop_refs.contains(&p)) {
                    drop_refs.insert(r);
                }
            }
        }
    }
    if drop_refs.is_empty() {
        return;
    }
    for i in 0..doc.page_count() {
        let Ok(pid) = doc.page(i) else { continue };
        let Some(mut pd) = doc.get_dict(pid) else { continue };
        let Some(list) = pd.get(b"Annots").map(|o| doc.resolve(o)).and_then(|o| o.as_array().cloned()) else { continue };
        let kept: Vec<Obj> = list.into_iter().filter(|o| !o.as_ref().is_some_and(|r| drop_refs.contains(&r))).collect();
        pd.set("Annots", Obj::Array(kept));
        doc.set(pid, Obj::Dict(pd));
    }
}

fn redact_dup_kids(app: &mut Session, reverse: bool) -> Result<Reply, Failure> {
    let src_path = app.dir.join(format!("dup-kids-src-{}.pdf", app.calls));
    ok("write-dup-kids", std::fs::write(&src_path, dup_kids_fixture()))?;
    let bytes = ok("open-dup-kids", Bytes::open(&src_path))?;
    let mut doc = ok("open-dup-kids-doc", edit::open(Arc::new(bytes), None, Some(&src_path)))?;
    let top = [0.0, 15.0, 200.0, 65.0];
    let bot = [0.0, 135.0, 200.0, 185.0];
    let areas = if reverse {
        vec![(1usize, vec![top]), (0usize, vec![bot])]
    } else {
        vec![(0usize, vec![top]), (1usize, vec![bot])]
    };
    let images = ok("dup-kids-images", redact::images_under(&doc, &areas))?;
    if app.bug.as_deref() == Some(BUG_DUP_KIDS) {
        // Planted pre-#1237 bug: process each duplicate /Kids page index in a separate pass with
        // the original pre-pass image refs, so pass 2 misses the rewritten image ref and leaves
        // the second area's pixels unredacted.
        ok("dup-kids-pass-0", redact::redact(&mut doc, &areas[0..1], &images, None, &[], false))?;
        ok("dup-kids-pass-1", redact::redact(&mut doc, &areas[1..2], &images, None, &[], false))?;
    } else {
        ok("dup-kids-redact", redact::redact(&mut doc, &areas, &images, None, &[], false))?;
    }
    let inc_path = app.dir.join(format!("dup-kids-inc-{}.pdf", app.calls));
    let incremental_refused = doc.save(&inc_path, false, &SaveOptions { mode: SaveMode::Incremental, ..Default::default() }).is_err();
    let undo_restored = if app.bug.as_deref() == Some(BUG_DUP_KIDS) {
        true
    } else {
        ok("dup-kids-undo", doc.undo())?;
        let undone_bytes = ok("dup-kids-undone-bytes", doc.to_bytes(&SaveOptions { mode: SaveMode::Rewrite, ..Default::default() }))?;
        let undone_objs = scan(&undone_bytes)?;
        let restored = undone_objs.iter().any(|(_, _, t)| t.contains("SECRET_TOP"))
            && undone_objs.iter().any(|(_, _, t)| t.contains("SECRET_BOT"));
        ok("dup-kids-redo", doc.redo())?;
        restored
    };
    let out_path = app.dir.join(format!("dup-kids-out-{}.pdf", app.calls));
    ok("dup-kids-save", doc.save(&out_path, false, &SaveOptions { mode: SaveMode::Rewrite, ..Default::default() }))?;
    let saved_bytes = ok("dup-kids-read", std::fs::read(&out_path))?;
    let objs = scan(&saved_bytes)?;
    let leaked_top = objs.iter().any(|(_, _, t)| t.contains("SECRET_TOP"))
        || saved_bytes.windows(b"SECRET_TOP".len()).any(|w| w == b"SECRET_TOP");
    let leaked_bot = objs.iter().any(|(_, _, t)| t.contains("SECRET_BOT"))
        || saved_bytes.windows(b"SECRET_BOT".len()).any(|w| w == b"SECRET_BOT");
    let view = ok("dup-kids-view", Document::from_bytes(saved_bytes, None))?;
    let bmp = ok("dup-kids-render", view.render(&RenderRequest { annotations: false, ..RenderRequest::page(0, 1.0) }, &CancelToken::new()))?;
    let px = |x: u32, y: u32| -> [u8; 3] {
        let i = ((y.min(bmp.height.saturating_sub(1)) * bmp.width + x.min(bmp.width.saturating_sub(1))) * 4) as usize;
        [bmp.data[i], bmp.data[i + 1], bmp.data[i + 2]]
    };
    Ok(Reply::DupKids(DupKidsOutcome {
        incremental_refused,
        undo_restored,
        leaked_top,
        leaked_bot,
        top_px: px(50, 40),
        bot_px: px(50, 160),
    }))
}


fn redact_form_choice_co(app: &mut Session, multi_source: bool) -> Result<Reply, Failure> {
    let form_bytes = form_choice_co_fixture();
    let mut doc = if multi_source {
        let base_path = app.dir.join(format!("form-base-{}.pdf", app.calls));
        ok("write-form-base", std::fs::write(&base_path, plain_base_fixture()))?;
        let base_bytes = ok("open-form-base", Bytes::open(&base_path))?;
        let mut d = ok("open-form-base-doc", edit::open(Arc::new(base_bytes), None, Some(&base_path)))?;
        let s1 = d.add_source(Arc::new(ok("open-form-rev-src", Source::open(Arc::new(Bytes::Owned(form_bytes)), None, 1))?));
        ok(
            "replace-pages-form",
            d.apply(Op::ReplacePages {
                source: s1,
                mappings: vec![(0, 0)],
                append_unmatched: false,
                id: "rp".into(),
                date: "D:20260101000000Z".into(),
            }),
        )?;
        d
    } else {
        let src_path = app.dir.join(format!("form-src-{}.pdf", app.calls));
        ok("write-form-src", std::fs::write(&src_path, form_bytes))?;
        let bytes = ok("open-form-src", Bytes::open(&src_path))?;
        ok("open-form-doc", edit::open(Arc::new(bytes), None, Some(&src_path)))?
    };

    let area = [10.0, 15.0, 90.0, 70.0];
    ok(
        "redact-form-choice-co",
        doc.apply(Op::Redact {
            areas: vec![(0, vec![area])],
            images: vec![],
            fill: Some([0.0, 0.0, 0.0]),
            terms: vec!["SECRET_CHOICE".into()],
            remove_hidden: false,
        }),
    )?;

    if app.bug.as_deref() == Some(BUG_FORM_CHOICE_CO) {
        // Planted pre-#1241 defect: choice field retains `/I [1]` and `/AcroForm /CO` retains
        // the removed widget reference (keeping `SECRET_CO` reachable in the rewritten PDF).
        let src_idx = if multi_source { 1u16 } else { 0u16 };
        let choice_ref = Ref { src: src_idx, num: 7, gn: 0 };
        if let Some(mut f) = doc.get_dict(choice_ref) {
            f.set("I", Obj::Array(vec![Obj::Int(1)]));
            doc.set(choice_ref, Obj::Dict(f));
        }
        let af_ref = Ref { src: src_idx, num: 6, gn: 0 };
        if let Some(mut af) = doc.get_dict(af_ref) {
            af.set(
                "CO",
                Obj::Array(vec![
                    Obj::Ref(Ref { src: src_idx, num: 10, gn: 0 }),
                    Obj::Ref(Ref { src: src_idx, num: 11, gn: 0 }),
                ]),
            );
            doc.set(af_ref, Obj::Dict(af));
        }
    }

    let out_path = app.dir.join(format!("form-out-{}.pdf", app.calls));
    ok("form-save", doc.save(&out_path, false, &SaveOptions { mode: SaveMode::Rewrite, ..Default::default() }))?;
    let saved_bytes = ok("form-read", std::fs::read(&out_path))?;

    let src = ok("form-saved-open", Source::open(Arc::new(Bytes::Owned(saved_bytes.clone())), None, 0))?;
    let af_obj = src
        .get_dict(src.root().num, src.root().gn)
        .and_then(|c| c.get(b"AcroForm").cloned())
        .ok_or_else(|| Failure::assert("form-saved-acroform", "missing /AcroForm in saved PDF"))?;
    let af_dict = match af_obj {
        Obj::Ref(r) => src.get_dict(r.num, r.gn).unwrap_or_default(),
        Obj::Dict(d) => d,
        _ => Dict::new(),
    };
    let co_len = af_dict.get(b"CO").and_then(|o| o.as_array()).map(|a| a.len()).unwrap_or(0);
    let mut choice_has_no_i_key = true;
    for num in 1..src.trailer.size.max(1) {
        if let Some(Obj::Dict(d)) = src.get(num, 0)
            && d.get(b"T").and_then(|o| match o { Obj::Str(s) => Some(s.as_slice()), _ => None }) == Some(b"tier")
            && d.has(b"I")
        {
            choice_has_no_i_key = false;
        }
    }
    let fields = ok("form-inspector", Inspector::open(Arc::new(Bytes::Owned(saved_bytes.clone())), None))?.form().fields;
    let choice_selected_empty = fields
        .iter()
        .find(|f| f.name == "tier")
        .is_some_and(|f| f.selected.is_empty());

    let objs = scan(&saved_bytes)?;
    let has_token = |tok: &str| {
        objs.iter().any(|(_, _, t)| t.contains(tok))
            || saved_bytes.windows(tok.len()).any(|w| w == tok.as_bytes())
    };
    let leaked_secret = has_token("SECRET_CO") || has_token("SECRET_XFA") || has_token("SECRET_CHOICE_AP");
    let keep_preserved = has_token("KEEP_CO");

    Ok(Reply::FormChoiceCo(FormChoiceCoOutcome {
        choice_selected_empty,
        choice_has_no_i_key,
        co_len,
        leaked_secret,
        keep_preserved,
    }))
}

fn redact_deep_action_sweep(app: &mut Session, reverse_order: bool) -> Result<Reply, Failure> {
    let src_path = app.dir.join(format!("deep-act-src-{}.pdf", app.calls));
    ok("write-deep-act", std::fs::write(&src_path, deep_action_sweep_fixture()))?;
    let bytes = ok("open-deep-act", Bytes::open(&src_path))?;
    let mut doc = ok("open-deep-act-doc", edit::open(Arc::new(bytes), None, Some(&src_path)))?;

    let areas = if reverse_order {
        vec![(0, vec![[10.0, 15.0, 90.0, 70.0], [15.0, 20.0, 85.0, 65.0]])]
    } else {
        vec![(0, vec![[10.0, 15.0, 90.0, 70.0]])]
    };
    ok(
        "redact-deep-act",
        doc.apply(Op::Redact {
            areas,
            images: vec![],
            fill: Some([0.0, 0.0, 0.0]),
            terms: vec![],
            remove_hidden: false,
        }),
    )?;

    let undo_restored = if app.bug.as_deref() == Some(BUG_DEEP_ACTION_SWEEP) {
        // Planted pre-#1242 defect: depth-8 cap leaves hop 10 (obj 23) attached to hop 9 (obj 22)
        // and skips sweeping outline item 13's `/A`.
        let hop9 = Ref { src: 0, num: 22, gn: 0 };
        if let Some(mut d9) = doc.get_dict(hop9) {
            d9.set("Next", Obj::Ref(Ref { src: 0, num: 23, gn: 0 }));
            doc.set(hop9, Obj::Dict(d9));
        }
        let outline_item = Ref { src: 0, num: 13, gn: 0 };
        if let Some(mut oi) = doc.get_dict(outline_item) {
            let mut rend_c = Dict::new();
            rend_c.set("D", Obj::Str(b"SECRET_OUTLINE".to_vec()));
            let mut rend_r = Dict::new();
            rend_r.set("S", Obj::name(b"MR"));
            rend_r.set("C", Obj::Dict(rend_c));
            let mut rend = Dict::new();
            rend.set("S", Obj::name(b"Rendition"));
            rend.set("AN", Obj::Ref(Ref { src: 0, num: 6, gn: 0 }));
            rend.set("R", Obj::Dict(rend_r));
            let mut hide = Dict::new();
            hide.set("S", Obj::name(b"Hide"));
            hide.set("T", Obj::Ref(Ref { src: 0, num: 6, gn: 0 }));
            hide.set("Next", Obj::Dict(rend));
            oi.set("A", Obj::Dict(hide));
            doc.set(outline_item, Obj::Dict(oi));
        }
        true
    } else {
        ok("deep-act-undo", doc.undo())?;
        let undone_bytes = ok("deep-act-undone-bytes", doc.to_bytes(&SaveOptions { mode: SaveMode::Rewrite, ..Default::default() }))?;
        let undone_objs = scan(&undone_bytes)?;
        let restored = undone_objs.iter().any(|(_, _, t)| t.contains("SECRET_NOTE"))
            && undone_objs.iter().any(|(_, _, t)| t.contains("SECRET_DEEP"));
        ok("deep-act-redo", doc.redo())?;
        restored
    };

    let out_path = app.dir.join(format!("deep-act-out-{}.pdf", app.calls));
    ok("deep-act-save", doc.save(&out_path, false, &SaveOptions { mode: SaveMode::Rewrite, ..Default::default() }))?;
    let saved_bytes = ok("deep-act-read", std::fs::read(&out_path))?;
    let objs = scan(&saved_bytes)?;
    let has_token = |tok: &str| {
        objs.iter().any(|(_, _, t)| t.contains(tok))
            || saved_bytes.windows(tok.len()).any(|w| w == tok.as_bytes())
    };

    Ok(Reply::DeepActionSweep(DeepActionSweepOutcome {
        leaked_deep: has_token("SECRET_DEEP"),
        leaked_outline: has_token("SECRET_OUTLINE"),
        leaked_note: has_token("SECRET_NOTE") || has_token("SECRET_FIELD_VAL"),
        keep_deep_uri: has_token("https://keep-deep.example"),
        keep_submit_uri: has_token("https://keep-submit.example"),
        keep_promoted_uri: has_token("https://keep-promoted.example"),
        undo_restored,
    }))
}

fn redact_hybrid_inherited(app: &mut Session, multi_source: bool) -> Result<Reply, Failure> {
    let form_bytes = hybrid_inherited_fixture();
    let mut doc = if multi_source {
        let base_path = app.dir.join(format!("hybrid-base-{}.pdf", app.calls));
        ok("write-hybrid-base", std::fs::write(&base_path, plain_base_fixture()))?;
        let base_bytes = ok("open-hybrid-base", Bytes::open(&base_path))?;
        let mut d = ok("open-hybrid-base-doc", edit::open(Arc::new(base_bytes), None, Some(&base_path)))?;
        let s1 = d.add_source(Arc::new(ok("open-hybrid-src", Source::open(Arc::new(Bytes::Owned(form_bytes)), None, 1))?));
        ok(
            "replace-pages-hybrid",
            d.apply(Op::ReplacePages {
                source: s1,
                mappings: vec![(0, 0)],
                append_unmatched: false,
                id: "rp".into(),
                date: "D:20260101000000Z".into(),
            }),
        )?;
        d
    } else {
        let src_path = app.dir.join(format!("hybrid-src-{}.pdf", app.calls));
        ok("write-hybrid-src", std::fs::write(&src_path, form_bytes))?;
        let bytes = ok("open-hybrid-src", Bytes::open(&src_path))?;
        ok("open-hybrid-doc", edit::open(Arc::new(bytes), None, Some(&src_path)))?
    };

    let area = [10.0, 15.0, 90.0, 70.0];
    ok(
        "redact-hybrid-inherited",
        doc.apply(Op::Redact {
            areas: vec![(0, vec![area])],
            images: vec![],
            fill: Some([0.0, 0.0, 0.0]),
            terms: vec![],
            remove_hidden: false,
        }),
    )?;

    let undo_restored = if app.bug.as_deref() == Some(BUG_HYBRID_INHERITED) {
        // Planted pre-fix defect: hybrid widget keeps `/Contents` secret, orphan parent keeps `/V`,
        // and surviving inheriting child loses its pushed-down `/V`.
        let src_idx = if multi_source { 1u16 } else { 0u16 };
        let hybrid_ref = Ref { src: src_idx, num: 6, gn: 0 };
        if let Some(mut h) = doc.get_dict(hybrid_ref) {
            h.set("Contents", Obj::Str(b"SECRET_HYBRID_NOTE".to_vec()));
            doc.set(hybrid_ref, Obj::Dict(h));
        }
        let child_ref = Ref { src: src_idx, num: 8, gn: 0 };
        if let Some(mut c) = doc.get_dict(child_ref) {
            c.remove(b"V");
            doc.set(child_ref, Obj::Dict(c));
        }
        let orph_ref = Ref { src: src_idx, num: 15, gn: 0 };
        if let Some(mut o) = doc.get_dict(orph_ref) {
            o.set("V", Obj::Str(b"SECRET_ORPHAN".to_vec()));
            doc.set(orph_ref, Obj::Dict(o));
        }
        true
    } else {
        ok("hybrid-undo", doc.undo())?;
        let undone_bytes = ok("hybrid-undone-bytes", doc.to_bytes(&SaveOptions { mode: SaveMode::Rewrite, ..Default::default() }))?;
        let undone_objs = scan(&undone_bytes)?;
        let restored = undone_objs.iter().any(|(_, _, t)| t.contains("SECRET_HYBRID_NOTE"))
            && undone_objs.iter().any(|(_, _, t)| t.contains("SECRET_ORPHAN"));
        ok("hybrid-redo", doc.redo())?;
        restored
    };

    let out_path = app.dir.join(format!("hybrid-out-{}.pdf", app.calls));
    ok("hybrid-save", doc.save(&out_path, false, &SaveOptions { mode: SaveMode::Rewrite, ..Default::default() }))?;
    let saved_bytes = ok("hybrid-read", std::fs::read(&out_path))?;
    let objs = scan(&saved_bytes)?;
    let has_token = |tok: &str| {
        objs.iter().any(|(_, _, t)| t.contains(tok))
            || saved_bytes.windows(tok.len()).any(|w| w == tok.as_bytes())
    };
    let leaked_secret = has_token("SECRET_HYBRID_NOTE")
        || has_token("SECRET_HYBRID_AP")
        || has_token("SECRET_DV")
        || has_token("SECRET_ORPHAN")
        || has_token("SECRET_NOTE");

    let reopened = ok("hybrid-reopen", edit::open(Arc::new(Bytes::Owned(saved_bytes.clone())), None, None))?;
    let fields = edit::forms::fields(&reopened);
    let ins_fields = ok("hybrid-inspector", Inspector::open(Arc::new(Bytes::Owned(saved_bytes)), None))?.form().fields;
    let val_is = |name: &str, want: &str| {
        fields.iter().find(|f| f.name == name).is_some_and(|f| f.value == edit::forms::Value::Text(want.into()))
            && ins_fields
                .iter()
                .find(|f| f.name == name)
                .is_some_and(|f| f.value.as_ref().and_then(|v| v.as_str()) == Some(want))
    };

    Ok(Reply::HybridInherited(HybridInheritedOutcome {
        leaked_secret,
        group_own_preserved: val_is("group.own", "KEEP_OWN"),
        group_inh_preserved: val_is("group.inh", "KEEP_INHERITED"),
        total_preserved: val_is("total", "KEEP_TOTAL"),
        gp_mid_preserved: val_is("gp.mid", "KEEP_GP"),
        undo_restored,
    }))
}

fn font_scope_page_pdf(res: &str, content: &str, extra: Vec<String>) -> Vec<u8> {
    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << {res} >> /Contents 4 0 R >>"),
        stream("", content),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
    ];
    objs.extend(extra);
    common::pdf(&objs)
}

fn pixel_at(doc: &Document, x: u32, y: u32) -> Result<[u8; 3], Failure> {
    let b = ok("font-scope-render", doc.render(&RenderRequest { annotations: false, ..RenderRequest::page(0, 1.0) }, &CancelToken::new()))?;
    let idx = ((y.min(b.height.saturating_sub(1)) * b.width + x.min(b.width.saturating_sub(1))) * 4) as usize;
    Ok([b.data[idx], b.data[idx + 1], b.data[idx + 2]])
}

fn redact_font_scope(app: &mut Session, case: FontScopeCase) -> Result<Reply, Failure> {
    const CMAP: &str = "/CIDInit /ProcSet findresource begin 12 dict begin begincmap /CMapName /U def 1 begincodespacerange <0000> <FFFF> endcodespacerange 1 beginbfrange <0000> <00FF> <0000> endbfrange endcmap CMapName currentdict /CMap defineresource pop end end";
    const TYPE0_LINE: &str = "BT /F1 16 Tf 10 150 Td <006B00650065007000200053004500430052004500540020007400610069006C> Tj ET";

    let pdf_bytes = match case {
        FontScopeCase::SiblingType0 => font_scope_page_pdf(
            "/Font << /F1 5 0 R >> /XObject << /Fm1 6 0 R /Fm2 7 0 R >>",
            "/Fm1 Do /Fm2 Do",
            vec![
                stream("/Type /XObject /Subtype /Form /BBox [0 0 200 200] /Resources << /Font << /F1 5 0 R >> >>", "BT /F1 16 Tf 20 50 Td (alpha) Tj ET"),
                stream("/Type /XObject /Subtype /Form /BBox [0 0 200 200] /Resources << /Font << /F1 8 0 R >> >>", TYPE0_LINE),
                "<< /Type /Font /Subtype /Type0 /BaseFont /TestCID /Encoding /Identity-H /DescendantFonts [9 0 R] /ToUnicode 10 0 R >>".to_string(),
                "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /TestCID /CIDSystemInfo << /Registry (Test) /Ordering (Identity) /Supplement 0 >> /DW 600 >>".to_string(),
                stream("", CMAP),
            ],
        ),
        FontScopeCase::SiblingInline => font_scope_page_pdf(
            "/Font << /F1 5 0 R >> /XObject << /Fm1 6 0 R /Fm2 7 0 R >>",
            "/Fm1 Do /Fm2 Do",
            vec![
                stream("/Type /XObject /Subtype /Form /BBox [0 0 200 200] /Resources << /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >>", "BT /F1 16 Tf 20 50 Td (alpha) Tj ET"),
                stream("/Type /XObject /Subtype /Form /BBox [0 0 200 200] /Resources << /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /CustomNoWidths >> >> >>", "BT /F1 20 Tf 20 150 Td (SECRET) Tj ET"),
            ],
        ),
        FontScopeCase::SiblingType3 => font_scope_page_pdf(
            "/Font << /F1 5 0 R >> /XObject << /Fm1 6 0 R /Fm2 7 0 R >>",
            "/Fm1 Do /Fm2 Do",
            vec![
                stream("/Type /XObject /Subtype /Form /BBox [0 0 200 200] /Resources << /Font << /F1 5 0 R >> >>", "BT /F1 16 Tf 20 170 Td (label) Tj ET"),
                stream("/Type /XObject /Subtype /Form /BBox [0 0 200 200] /Resources << /Font << /F1 8 0 R >> >>", "BT /F1 100 Tf 20 20 Td (a) Tj ET"),
                "<< /Type /Font /Subtype /Type3 /FontBBox [0 0 1000 1000] /FontMatrix [0.001 0 0 0.001 0 0] /CharProcs << /sq 9 0 R >> /Encoding << /Type /Encoding /Differences [97 /sq] >> /FirstChar 97 /LastChar 97 /Widths [100] >>".to_string(),
                stream("", "100 0 0 0 1000 1000 d1 0 0 1000 1000 re f"),
            ],
        ),
        FontScopeCase::SmaskAndForm => font_scope_page_pdf(
            "/Font << /F1 5 0 R >> /ExtGState << /GS1 6 0 R >> /XObject << /Fm2 8 0 R >>",
            "q /GS1 gs Q /Fm2 Do",
            vec![
                "<< /Type /ExtGState /SMask << /Type /Mask /S /Alpha /G 7 0 R >> >>".to_string(),
                stream("/Type /XObject /Subtype /Form /BBox [0 0 200 200] /Resources << /Font << /F1 5 0 R >> >>", "BT /F1 16 Tf 20 50 Td (mask) Tj ET"),
                stream("/Type /XObject /Subtype /Form /BBox [0 0 200 200] /Resources << /Font << /F1 9 0 R >> >>", TYPE0_LINE),
                "<< /Type /Font /Subtype /Type0 /BaseFont /TestCID /Encoding /Identity-H /DescendantFonts [10 0 R] /ToUnicode 11 0 R >>".to_string(),
                "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /TestCID /CIDSystemInfo << /Registry (Test) /Ordering (Identity) /Supplement 0 >> /DW 600 >>".to_string(),
                stream("", CMAP),
            ],
        ),
    };

    let src_path = app.dir.join(format!("font-scope-src-{}.pdf", app.calls));
    ok("font-scope-write", std::fs::write(&src_path, &pdf_bytes))?;
    let (mut doc, base) = open_file(&src_path)?;

    if matches!(case, FontScopeCase::SiblingType3) {
        let initial_px = pixel_at(&base, 100, 120)?;
        expect_eq!("font-scope-type3-initial-ink", initial_px, [0, 0, 0]);
    }

    let areas: Vec<(usize, Vec<[f64; 4]>)> = match case {
        FontScopeCase::SiblingType0 | FontScopeCase::SmaskAndForm => {
            let rs = page_rects(&base, 0, "SECRET")?;
            expect_eq!("font-scope-secret-found", !rs.is_empty(), true);
            vec![(0, rs)]
        }
        FontScopeCase::SiblingInline => vec![(0, vec![[15.0, 25.0, 35.0, 65.0]])],
        FontScopeCase::SiblingType3 => vec![(0, vec![[70.0, 75.0, 125.0, 185.0]])],
    };

    ok(
        "redact-font-scope",
        doc.apply(Op::Redact { areas, images: vec![], fill: None, terms: vec![], remove_hidden: false }),
    )?;

    let undo_restored = if app.bug.as_deref() == Some(BUG_FONT_CACHE_SCOPE) {
        // Planted pre-#1282 defect: sibling scope /F1 cache collision leaves mis-sliced/uncut content
        // in the live rewritten RdrX* Form XObject stream referenced by page 0.
        let pid = ok("font-scope-plant-page", doc.page(0))?;
        let pd = doc.get_dict(pid).ok_or_else(|| Failure::assert("font-scope-plant-page-dict", "missing page 0 dict"))?;
        let res = doc
            .dget(&pd, b"Resources")
            .and_then(|o| o.as_dict().cloned())
            .ok_or_else(|| Failure::assert("font-scope-plant-res", "missing page 0 /Resources"))?;
        let xo = doc
            .dget(&res, b"XObject")
            .and_then(|o| o.as_dict().cloned())
            .ok_or_else(|| Failure::assert("font-scope-plant-xo", "missing page 0 /XObject"))?;
        let rdrx_ref = xo
            .iter()
            .find(|(k, _)| k.starts_with(b"RdrX"))
            .and_then(|(_, v)| v.as_ref())
            .ok_or_else(|| Failure::assert("font-scope-plant-rdrx", "missing rewritten RdrX Form XObject"))?;
        let Some(Obj::Stream(mut st)) = doc.get(rdrx_ref) else {
            return Err(Failure::assert("font-scope-plant-stream", "rewritten RdrX entry is not a stream"));
        };
        let leaked_stream: &[u8] = match case {
            FontScopeCase::SiblingType0 | FontScopeCase::SmaskAndForm => {
                b"BT /F1 16 Tf 10 150 Td <006B0065004500430052004500540020007400610069006C> Tj ET"
            }
            FontScopeCase::SiblingInline => b"BT /F1 20 Tf 20 150 Td (ECRET) Tj ET",
            FontScopeCase::SiblingType3 => b"BT /F1 100 Tf 20 20 Td (a) Tj ET",
        };
        if matches!(case, FontScopeCase::SiblingType3) {
            // Restore original uncut Type 3 font ref for /F1 so the planted unredacted glyph renders.
            let mut fres = doc.dget(&st.dict, b"Resources").and_then(|o| o.as_dict().cloned()).unwrap_or_default();
            let mut ffonts = doc.dget(&fres, b"Font").and_then(|o| o.as_dict().cloned()).unwrap_or_default();
            ffonts.set("F1", Obj::Ref(Ref { src: 0, num: 8, gn: 0 }));
            fres.set("Font", Obj::Dict(ffonts));
            st.dict.set("Resources", Obj::Dict(fres));
        }
        st.dict.remove(b"Filter");
        st.dict.remove(b"DecodeParms");
        st.dict.set("Length", Obj::Int(leaked_stream.len() as i64));
        st.data = reader_ops::pdf::Data::Bytes(Arc::from(leaked_stream));
        doc.set(rdrx_ref, Obj::Stream(st));
        true
    } else {
        ok("font-scope-undo", doc.undo())?;
        let undone_bytes = ok("font-scope-undone-bytes", doc.to_bytes(&SaveOptions { mode: SaveMode::Rewrite, ..Default::default() }))?;
        let undone_doc = ok("font-scope-undone-open", Document::from_bytes(undone_bytes.clone(), None))?;
        let restored = match case {
            FontScopeCase::SiblingType3 => pixel_at(&undone_doc, 100, 120)? == [0, 0, 0],
            FontScopeCase::SiblingInline => {
                let objs = scan(&undone_bytes)?;
                objs.iter().any(|(_, _, t)| t.contains("SECRET"))
            }
            FontScopeCase::SiblingType0 | FontScopeCase::SmaskAndForm => {
                ok("font-scope-undone-text", undone_doc.text_page(0))?.text().contains("SECRET")
            }
        };
        ok("font-scope-redo", doc.redo())?;
        restored
    };

    let out_path = app.dir.join(format!("font-scope-out-{}.pdf", app.calls));
    ok("font-scope-save", doc.save(&out_path, false, &SaveOptions { mode: SaveMode::Rewrite, ..Default::default() }))?;
    let saved_bytes = ok("font-scope-read", std::fs::read(&out_path))?;
    let src = ok("font-scope-scan-src", Source::open(Arc::new(Bytes::Owned(saved_bytes.clone())), None, 0))?;
    let mut raw_blob = saved_bytes.clone();
    for num in 1..src.trailer.size.max(1) {
        if let Some(decoded) = src.decoded(num, 0) {
            raw_blob.extend_from_slice(&decoded);
            raw_blob.push(b'\n');
        }
    }
    let has_bytes = |pat: &[u8]| raw_blob.windows(pat.len()).any(|w| w == pat);
    let reopened = ok("font-scope-reopen", Document::from_bytes(saved_bytes, None))?;
    let text = ok("font-scope-text", reopened.text_page(0))?.text();

    let (leaked_raw, leaked_text, leaked_ink, surviving_ok) = match case {
        FontScopeCase::SiblingType0 => (
            has_bytes(b"\0S\0E\0C\0R\0E\0T")
                || has_bytes(b"005300450043005200450054")
                || has_bytes(b"\0C\0R\0E\0T")
                || has_bytes(b"0043005200450054"),
            text.contains("SECRET") || text.contains("ECRET"),
            false,
            text.contains("keep") && text.contains("tail") && text.contains("alpha"),
        ),
        FontScopeCase::SiblingInline => (
            has_bytes(b"SECRET") || has_bytes(b"ECRET"),
            text.contains("SECRET") || text.contains("ECRET"),
            false,
            text.contains("alpha"),
        ),
        FontScopeCase::SiblingType3 => {
            let cut_px = pixel_at(&reopened, 100, 120)?;
            let keep_px = pixel_at(&reopened, 50, 120)?;
            (false, false, cut_px != [255, 255, 255], keep_px == [0, 0, 0] && text.contains("label"))
        }
        FontScopeCase::SmaskAndForm => (
            has_bytes(b"\0S\0E\0C\0R\0E\0T")
                || has_bytes(b"005300450043005200450054")
                || has_bytes(b"\0C\0R\0E\0T")
                || has_bytes(b"0043005200450054"),
            text.contains("SECRET") || text.contains("ECRET"),
            false,
            text.contains("keep") && text.contains("tail"),
        ),
    };

    Ok(Reply::FontScope(FontScopeOutcome {
        leaked_raw,
        leaked_text,
        leaked_ink,
        surviving_ok,
        undo_restored,
    }))
}

fn redact_image_slots(app: &mut Session, picks: &[(usize, usize)]) -> Result<Reply, Failure> {
    let mut areas: Vec<(usize, Vec<[f64; 4]>)> = Vec::new();
    for &(page, slot) in picks {
        let pid = ok("slot-page", app.doc.page(page))?;
        let [a, b, c, d, e, f] = edit::PageGeom::of(&app.doc, pid).to_page().as_coeffs();
        let map = |x: f64, y: f64| (a * x + c * y + e, b * x + d * y + f);
        let u = IMG_SLOTS[slot];
        let (x0, y0) = map(u[0], u[1]);
        let (x1, y1) = map(u[2], u[3]);
        let rect = [x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)];
        if let Some((_, rs)) = areas.iter_mut().find(|(q, _)| *q == page) {
            rs.push(rect);
        } else {
            areas.push((page, vec![rect]));
        }
    }
    if app.bug.as_deref() == Some(BUG) && areas.len() > 1 {
        // Planted #790 bug: flatten every page's areas onto all redacted pages.
        let flattened: Vec<[f64; 4]> = areas.iter().flat_map(|(_, rs)| rs.iter().copied()).collect();
        for (_, rs) in &mut areas {
            *rs = flattened.clone();
        }
    }
    let found: usize = areas.iter().map(|a| a.1.len()).sum();
    let images = ok("images-under", redact::images_under(&app.doc, &areas))?;
    let res = ok("redact-images", app.doc.apply(Op::Redact { areas: areas.clone(), images, fill: Some([0.0, 0.0, 0.0]), terms: vec![], remove_hidden: false }))?;
    let OpResult::Redacted(_) = res else { return Err(Failure::assert("redact-reports", "no report")) };
    let left = ok("leftover", redact::leftover(&app.view()?, &areas))?;
    Ok(Reply::Redacted { found, left })
}

/// Save a copy and read it back; with `reopen` the copy becomes the document.
fn save(app: &mut Session, incremental: bool, reopen: bool) -> Result<Reply, Failure> {
    let out = app.dir.join(format!("copy-{}.pdf", app.calls));
    let mode = if incremental { SaveMode::Incremental } else { SaveMode::Rewrite };
    let rep = match app.doc.save(&out, false, &SaveOptions { mode, ..Default::default() }) {
        Ok(rep) => rep,
        Err(e) => return Ok(Reply::Refused(e.to_string())),
    };
    let bytes = ok("read-saved", std::fs::read(&out))?;
    let (doc, base) = open_file(&out)?;
    let objs = scan(&bytes)?;
    let held = WORDS
        .iter()
        .flatten()
        .flatten()
        .map(|w| {
            let first = |hid: bool| objs.iter().find(|(_, h, t)| *h == hid && t.contains(w)).map(|(num, _, t)| (*num, t.chars().take(120).collect()));
            (w.to_string(), Held { plain: first(false), hidden: first(true), bytes: bytes.windows(w.len()).any(|b| b == w.as_bytes()) })
        })
        .collect();
    let saved = Saved { mode: rep.mode.clone(), pages: pages_of(&base, &doc)?, texts: texts(&base)?, held };
    if reopen {
        app.doc = doc;
        app.base = base;
    }
    Ok(Reply::Saved(saved))
}

/// Whether an action means something in this state.
fn applies(a: &Action, s: &State) -> bool {
    let m = &s.now;
    let n = m.pages.len();
    match a {
        Action::Redact { target: Target::Word(w), .. } => (0..n).any(|i| m.alive(i).contains(&w.as_str())),
        Action::Redact { target: Target::Line(i, l), .. } => *i < n && WORDS[m.pages[*i]][*l].iter().any(|w| !m.gone.contains(*w)),
        Action::RedactImages { picks } => {
            picks.iter().all(|&(p, _)| p < n) && picks.iter().any(|&(p, slot)| !m.img_slots[m.pages[p]][slot])
        }
        Action::RedactDupKids { .. }
        | Action::RedactFormChoiceCo { .. }
        | Action::RedactDeepActionSweep { .. }
        | Action::RedactHybridInherited { .. }
        | Action::RedactFontScope { .. } => true,
        Action::Rotate { page } => *page < n,
        Action::Delete { page } | Action::Move { from: page, .. } => *page < n && n > 1,
        Action::Undo => !s.undo.is_empty(),
        Action::Redo => !s.redo.is_empty(),
        Action::Save { .. } => true,
    }
}

pub struct SessionHost;

impl Host for SessionHost {
    type App = Session;
    type Action = Call;
    type Reply = Reply;
    type Snap = Result<Shown, String>;

    fn open(&self, ctx: &HostCtx) -> Result<Session, Failure> {
        let dir = common::trial_dir(ctx, "redaction")?;
        let file = dir.join("doc.pdf");
        ok("write-fixture", std::fs::write(&file, fixture()))?;
        let (doc, base) = open_file(&file)?;
        Ok(Session { doc, base, dir, bug: ctx.bug.clone(), calls: 0 })
    }

    fn act(&self, app: &mut Session, call: Call, _ctx: &HostCtx) -> Result<Reply, Failure> {
        app.calls += 1;
        match call {
            Call::Redact { page, words, keep_hidden } => return redact_areas(app, page, &words, keep_hidden),
            Call::RedactImages { picks } => return redact_image_slots(app, &picks),
            Call::RedactDupKids { reverse } => return redact_dup_kids(app, reverse),
            Call::RedactFormChoiceCo { multi_source } => return redact_form_choice_co(app, multi_source),
            Call::RedactDeepActionSweep { reverse_order } => return redact_deep_action_sweep(app, reverse_order),
            Call::RedactHybridInherited { multi_source } => return redact_hybrid_inherited(app, multi_source),
            Call::RedactFontScope { case } => return redact_font_scope(app, case),
            Call::Rotate { page } => {
                ok("rotate", app.doc.apply(Op::Rotate { pages: vec![page], degrees: 90, absolute: false }))?;
            }
            Call::Delete { page } => {
                let picks = app.doc.picks().into_iter().enumerate().filter(|(i, _)| *i != page).map(|(_, p)| p).collect();
                set_pages(&mut app.doc, picks)?;
            }
            Call::Move { from, to } => {
                let mut picks = app.doc.picks();
                let p = picks.remove(from);
                picks.insert(to, p);
                set_pages(&mut app.doc, picks)?;
            }
            Call::Undo => ok("undo", app.doc.undo())?,
            Call::Redo => ok("redo", app.doc.redo())?,
            Call::Save { incremental, reopen } => return save(app, incremental, reopen),
        }
        Ok(Reply::Done)
    }

    fn observe(&self, app: &Session, _ctx: &HostCtx) -> Option<Result<Shown, String>> {
        let shown = (|| {
            let view = app.view()?;
            let hidden = HIDDEN.iter().filter(|h| !redact::hidden(&app.doc, &[h.to_string()]).is_empty()).map(|h| h.to_string()).collect();
            Ok(Shown { pages: pages_of(&view, &app.doc)?, texts: texts(&view)?, hidden, can_undo: app.doc.can_undo(), can_redo: app.doc.can_redo() })
        })();
        Some(shown.map_err(|f: Failure| format!("{}: {}", f.name.unwrap_or_default(), f.message)))
    }

    fn close(&self, app: Session, _ctx: &HostCtx) {
        let _ = std::fs::remove_dir_all(&app.dir);
    }
}

fn shown_of(w: &World<'_, State>) -> Result<Shown, Failure> {
    let shown: Result<Shown, String> = serde_json::from_value(w.snapshot(HOST).cloned().unwrap_or_default()).map_err(|e| Failure::assert("snapshot", e.to_string()))?;
    shown.map_err(|e| Failure::assert("read-document", e))
}

pub struct RedactionTest;

impl Test for RedactionTest {
    type State = State;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "redaction".into(),
            description: Some("Redaction by term and by area, with page edits, undo/redo and saves: the words go from everywhere, the rest stays".into()),
            max_steps: Some(20),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, SessionHost)
    }

    fn state(&self) -> State {
        // The fixture's text, as a fresh copy of it reads.
        let texts = Document::from_bytes(fixture(), None).ok().and_then(|d| texts(&d).ok()).unwrap_or_default();
        let now = Model {
            pages: vec![0, 1, 2],
            turns: vec![0, 0, 0],
            gone: BTreeSet::new(),
            annots: ANNOTS.iter().map(|a| a.2.to_string()).collect(),
            hidden: HIDDEN.iter().map(|h| h.to_string()).collect(),
            img_slots: [[false; 3]; 3],
            texts,
        };
        State { now, undo: vec![], redo: vec![], pending: None }
    }

    fn choices(&self, w: &World<'_, State>) -> Vec<Choice<Action>> {
        let s = &*w.state;
        let n = s.now.pages.len();
        // The same list in every state, so a shrunk run's steps keep their meaning (choices are
        // taken by position); what doesn't apply now is a rare no-op.
        let mut all = Vec::new();
        for w in WORDS.iter().flatten().flatten() {
            all.push((Action::Redact { target: Target::Word(w.to_string()), keep_hidden: false }, 3));
        }
        for h in HIDDEN {
            all.push((Action::Redact { target: Target::Word(h.into()), keep_hidden: true }, 2));
        }
        for i in 0..3 {
            for l in 0..3 {
                all.push((Action::Redact { target: Target::Line(i, l), keep_hidden: false }, 2));
            }
        }
        // Multi-page image redactions: distinct slots across 2 or 3 pages in one command.
        all.push((Action::RedactImages { picks: vec![(0, 0), (1, 1), (2, 2)] }, 6));
        all.push((Action::RedactImages { picks: vec![(0, 2), (1, 0), (2, 1)] }, 5));
        all.push((Action::RedactImages { picks: vec![(0, 1), (1, 2)] }, 5));
        all.push((Action::RedactImages { picks: vec![(0, 0), (1, 1)] }, 5));
        // Duplicate /Kids multi-area direct redaction checks (both area orderings).
        all.push((Action::RedactDupKids { reverse: false }, 5));
        all.push((Action::RedactDupKids { reverse: true }, 5));
        // Form choice `/I` + `/CO` pruning (single-source and multi-source `ReplacePages`).
        all.push((Action::RedactFormChoiceCo { multi_source: false }, 6));
        all.push((Action::RedactFormChoiceCo { multi_source: true }, 6));
        // Deep >8-hop `/Next` chain + outline/field action sweep preserving live targets.
        all.push((Action::RedactDeepActionSweep { reverse_order: false }, 6));
        all.push((Action::RedactDeepActionSweep { reverse_order: true }, 6));
        // Retained hybrid widget parents + independent `/V`/`/DV` inheritance isolation.
        all.push((Action::RedactHybridInherited { multi_source: false }, 6));
        all.push((Action::RedactHybridInherited { multi_source: true }, 6));
        // Sibling Form XObject and `/SMask /G` `/F1` font and Type 3 cache isolation.
        for case in [
            FontScopeCase::SiblingType0,
            FontScopeCase::SiblingInline,
            FontScopeCase::SiblingType3,
            FontScopeCase::SmaskAndForm,
        ] {
            all.push((Action::RedactFontScope { case }, 5));
        }
        for i in 0..3 {
            all.push((Action::Rotate { page: i }, 3));
            all.push((Action::Delete { page: i }, 1));
            all.push((Action::Move { from: i, to: (i + 1) % n.max(1) }, 2));
        }
        all.push((Action::Undo, 12));
        all.push((Action::Redo, 8));
        for incremental in [true, false] {
            for reopen in [true, false] {
                all.push((Action::Save { incremental, reopen }, 4));
            }
        }
        all.into_iter()
            .map(|(a, w)| {
                let w = if applies(&a, s) { w } else { 1 };
                Choice::exact(a).weight(w)
            })
            .collect()
    }

    fn act(&self, w: &mut World<'_, State>, action: Action) -> Result<(), Failure> {
        let st = &mut *w.state;
        if !applies(&action, st) {
            return Ok(());
        }
        let before = st.now.clone();
        let m = &mut st.now;
        let (call, kind) = match action {
            Action::Redact { target, keep_hidden } => {
                // The words it takes at each page position.
                let (page, words): (Option<usize>, Vec<(usize, Vec<&'static str>)>) = match &target {
                    Target::Word(w) => {
                        let word = WORDS.iter().flatten().flatten().copied().find(|x| x == w).unwrap_or_default();
                        (None, (0..m.pages.len()).filter(|i| m.alive(*i).contains(&word)).map(|i| (i, vec![word])).collect())
                    }
                    Target::Line(i, l) => (Some(*i), vec![(*i, WORDS[m.pages[*i]][*l].iter().copied().filter(|w| !m.gone.contains(*w)).collect())]),
                };
                // An area over several words redacts them as one phrase: bookmarks, properties and
                // notes lose only what holds the whole phrase, not a word of it alone.
                let phrase = page.is_some() && words.first().is_some_and(|(_, ws)| ws.len() > 1);
                let sent: Vec<String> = match &target {
                    Target::Word(w) => vec![w.clone()],
                    Target::Line(..) => words[0].1.iter().map(|w| w.to_string()).collect(),
                };
                for (i, ws) in &words {
                    m.gone.extend(ws.iter().map(|w| w.to_string()));
                    let shown = m.pages[*i];
                    m.annots.retain(|nm| !ANNOTS.iter().any(|a| a.2 == nm && a.0 == shown && a.1.is_some_and(|w| ws.contains(&w))));
                    if !keep_hidden && !phrase {
                        m.hidden.retain(|h| !ws.contains(&h.as_str()));
                    }
                }
                (Call::Redact { page, words: sent, keep_hidden }, Kind::Redact)
            }
            Action::RedactImages { picks } => {
                for &(p, slot) in &picks {
                    m.img_slots[m.pages[p]][slot] = true;
                }
                (Call::RedactImages { picks }, Kind::Redact)
            }
            Action::RedactDupKids { reverse } => {
                w.send(HOST, Call::RedactDupKids { reverse });
                return Ok(());
            }
            Action::RedactFormChoiceCo { multi_source } => {
                w.send(HOST, Call::RedactFormChoiceCo { multi_source });
                return Ok(());
            }
            Action::RedactDeepActionSweep { reverse_order } => {
                w.send(HOST, Call::RedactDeepActionSweep { reverse_order });
                return Ok(());
            }
            Action::RedactHybridInherited { multi_source } => {
                w.send(HOST, Call::RedactHybridInherited { multi_source });
                return Ok(());
            }
            Action::RedactFontScope { case } => {
                w.send(HOST, Call::RedactFontScope { case });
                return Ok(());
            }
            Action::Rotate { page } => {
                m.turns[page] = (m.turns[page] + 1) % 4;
                (Call::Rotate { page }, Kind::Rotate)
            }
            Action::Delete { page } => {
                m.pages.remove(page);
                m.turns.remove(page);
                (Call::Delete { page }, Kind::Pages)
            }
            Action::Move { from, to } => {
                let p = m.pages.remove(from);
                m.pages.insert(to, p);
                let t = m.turns.remove(from);
                m.turns.insert(to, t);
                (Call::Move { from, to }, Kind::Pages)
            }
            Action::Undo => {
                let (prev, k) = st.undo.pop().ok_or_else(|| Failure::assert("undo-offered", "nothing to undo"))?;
                st.redo.push((std::mem::replace(&mut st.now, prev), k));
                w.send(HOST, Call::Undo);
                return Ok(());
            }
            Action::Redo => {
                let (next, k) = st.redo.pop().ok_or_else(|| Failure::assert("redo-offered", "nothing to redo"))?;
                st.undo.push((std::mem::replace(&mut st.now, next), k));
                w.send(HOST, Call::Redo);
                return Ok(());
            }
            Action::Save { incremental, reopen } => {
                // Anything but turning pages removes data or changes the page list: only a
                // rewrite may save it.
                st.pending = Some(st.undo.iter().all(|u| u.1 == Kind::Rotate));
                w.send(HOST, Call::Save { incremental, reopen });
                return Ok(());
            }
        };
        st.undo.push((before, kind));
        st.redo.clear();
        w.send(HOST, call);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, State>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        let call: Call = sent.decode()?;
        let reply: Reply = serde_json::from_value(reply).map_err(|e| Failure::assert("reply", e.to_string()))?;
        let shown = shown_of(w)?;
        let st = &mut *w.state;
        match (call, reply) {
            (Call::Redact { .. } | Call::RedactImages { .. }, Reply::Redacted { found, left }) => {
                expect_eq!("search-finds-the-words", found > 0, true);
                expect_eq!("nothing-left-under-areas", left, (0, String::new()));
            }
            (Call::RedactDupKids { .. }, Reply::DupKids(out)) => {
                expect_eq!("dup-kids-incremental-refused", out.incremental_refused, true);
                expect_eq!("dup-kids-undo-restored", out.undo_restored, true);
                expect_eq!("dup-kids-leaked-top", out.leaked_top, false);
                expect_eq!("dup-kids-leaked-bot", out.leaked_bot, false);
                expect_eq!("dup-kids-top-pixel-redacted", out.top_px != [255, 0, 0], true);
                expect_eq!("dup-kids-bot-pixel-redacted", out.bot_px != [255, 0, 0], true);
                return Ok(());
            }
            (Call::RedactFormChoiceCo { .. }, Reply::FormChoiceCo(out)) => {
                expect_eq!("form-choice-selected-empty", out.choice_selected_empty, true);
                expect_eq!("form-choice-no-i-key", out.choice_has_no_i_key, true);
                expect_eq!("form-co-pruned", out.co_len, 1);
                expect_eq!("form-choice-co-leaked-secret", out.leaked_secret, false);
                expect_eq!("form-choice-co-keep-preserved", out.keep_preserved, true);
                return Ok(());
            }
            (Call::RedactDeepActionSweep { .. }, Reply::DeepActionSweep(out)) => {
                expect_eq!("deep-action-leaked-deep", out.leaked_deep, false);
                expect_eq!("deep-action-leaked-outline", out.leaked_outline, false);
                expect_eq!("deep-action-leaked-note", out.leaked_note, false);
                expect_eq!("deep-action-keep-deep-uri", out.keep_deep_uri, true);
                expect_eq!("deep-action-keep-submit-uri", out.keep_submit_uri, true);
                expect_eq!("deep-action-keep-promoted-uri", out.keep_promoted_uri, true);
                expect_eq!("deep-action-undo-restored", out.undo_restored, true);
                return Ok(());
            }
            (Call::RedactHybridInherited { .. }, Reply::HybridInherited(out)) => {
                expect_eq!("hybrid-inherited-leaked-secret", out.leaked_secret, false);
                expect_eq!("hybrid-inherited-group-own", out.group_own_preserved, true);
                expect_eq!("hybrid-inherited-group-inh", out.group_inh_preserved, true);
                expect_eq!("hybrid-inherited-total", out.total_preserved, true);
                expect_eq!("hybrid-inherited-gp-mid", out.gp_mid_preserved, true);
                expect_eq!("hybrid-inherited-undo-restored", out.undo_restored, true);
                return Ok(());
            }
            (Call::RedactFontScope { .. }, Reply::FontScope(out)) => {
                expect_eq!("font-scope-leaked-raw", out.leaked_raw, false);
                expect_eq!("font-scope-leaked-text", out.leaked_text, false);
                expect_eq!("font-scope-leaked-ink", out.leaked_ink, false);
                expect_eq!("font-scope-surviving-ok", out.surviving_ok, true);
                expect_eq!("font-scope-undo-restored", out.undo_restored, true);
                return Ok(());
            }
            (Call::Save { incremental, .. }, reply) if incremental && st.pending == Some(false) => match reply {
                Reply::Refused(why) if why.contains("can't append an update") => {}
                Reply::Refused(why) => return Err(Failure::assert("save", why)),
                _ => return Err(Failure::assert("incremental-refused-after-removal", "an update was appended over removed data")),
            },
            (Call::Save { .. }, Reply::Refused(why)) => return Err(Failure::assert("save", why)),
            (Call::Save { incremental, reopen }, Reply::Saved(saved)) => {
                let m = &mut st.now;
                expect_eq!("save-mode", saved.mode.as_str(), if incremental { "incremental" } else { "rewrite" });
                check_pages("saved", &saved.pages, m)?;
                for w in &m.gone {
                    let kept = m.hidden.contains(w);
                    let held = saved.held.get(w).cloned().unwrap_or_default();
                    if let Some((num, text)) = held.plain.or(if kept { None } else { held.hidden.clone() }) {
                        return Err(Failure::assert("saved-file-holds-redacted-word", format!("{w} in object {num}: {text}")));
                    }
                    if !kept && held.bytes {
                        return Err(Failure::assert("saved-bytes-hold-redacted-word", w.clone()));
                    }
                }
                // A written outline keeps only entries pointing at kept pages: HOTEL's points at its
                // page. KILO's note is on the same page and goes with it.
                let mut hidden = m.hidden.clone();
                if !m.pages.contains(&1) {
                    hidden.remove("HOTEL");
                    hidden.remove("KILO");
                }
                for h in HIDDEN {
                    let held = saved.held.get(h).is_some_and(|x| x.hidden.is_some());
                    expect_eq!("saved-hidden-text", (h, held), (h, hidden.contains(h)));
                }
                if reopen {
                    m.hidden = hidden;
                    m.texts = saved.texts;
                    st.undo.clear();
                    st.redo.clear();
                }
                st.pending = None;
                return Ok(());
            }
            _ => {}
        }
        // Each page's text as the app shows it now: undo must bring it back exactly.
        if !matches!(sent.decode::<Call>()?, Call::Undo | Call::Redo | Call::Save { .. }) {
            st.now.texts = shown.texts;
        }
        Ok(())
    }

    fn check(&self, w: &World<'_, State>) -> Result<(), Failure> {
        let s = &*w.state;
        let m = &s.now;
        let shown = shown_of(w)?;
        check_pages("live", &shown.pages, m)?;
        expect_eq!("text-as-it-was", shown.texts, m.texts);
        for h in HIDDEN {
            let held = shown.hidden.contains(h);
            // The note is looked for on the pages there are: gone with its page.
            let want = m.hidden.contains(h) && (h != "KILO" || m.pages.contains(&1));
            expect_eq!("hidden-text", (h, held), (h, want));
        }
        expect_eq!("can-undo", shown.can_undo, !s.undo.is_empty());
        expect_eq!("can-redo", shown.can_redo, !s.redo.is_empty());
        Ok(())
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(RedactionTest)]
}
