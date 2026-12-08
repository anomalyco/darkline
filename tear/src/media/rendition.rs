//! `media_rendition`: seeded `/SR`/`/MR` trees read by the real selector, with every `/MH` and
//! `/BE` rule, the media criteria under two platform profiles, and `/MCS` range folding. The
//! same document is selected twice under one profile to prove nothing is cached on it.

use super::{payload, Container, Pdf};
use reader_core::media::rendition::{select, Capabilities, ViableRendition};
use reader_core::media::{MediaKind, MediaSource, MediaWindow, ObjId};
use reader_core::Document;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tear_host::{g, expect_eq, Choice, ErasedTest, Failure, GenDesc, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "selector-ignores-mh";
const HOST: &str = "media-rendition";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Recipe {
    /// 0 normal, 1 empty, 2 self-cycle, 3 two-cycle, 4 shared DAG.
    pub shape: u8,
    pub leaves: Vec<u8>,
    pub mcs: bool,
}

/// The leaf recipes. Every one is authored to be viable or not for the two profiles; the test's
/// expectation is this table, not a second parse of the file.
const LEAVES: usize = 27;

fn leaf_viable(id: u8, caps: u8) -> bool {
    match id % LEAVES as u8 {
        0 | 1 => true,
        2 => false,
        3 => caps == 1,
        4 => caps == 0,
        5 => false,
        6..=8 => true,
        9 => caps == 0,
        10 => false,
        11 | 12 => caps == 0,
        13..=17 => false,
        18 | 19 => true,
        20 => caps == 0,
        21 => true,
        22 => caps == 0,
        23 => true,
        24 => false,
        25 => false,
        26 => true,
        _ => false,
    }
}

fn leaf_container(id: u8) -> Container {
    if id % LEAVES as u8 == 1 { Container::Mp3 } else { Container::Mp4 }
}

/// The `/C`, `/MH` and `/BE` entries that leaf id carries, appended after `/P`.
fn leaf_extra(id: u8) -> &'static str {
    match id % LEAVES as u8 {
        2 => " /MH << /C << /P [/1.7] >> >>",
        3 => " /MH << /C << /L [(fr)] >> >>",
        4 => " /MH << /C << /R 10000000 >> >>",
        5 => " /MH << /X 1 >>",
        6 => " /BE << /X 1 >>",
        7 => " /MH << /C << /R 1 >> >>",
        8 => " /BE << /C << /R 1 >> >>",
        9 => " /BE << /C << /R 10000000 >> >>",
        10 => " /MH << /C << /V (Player 9) >> >>",
        11 => " /MH << /C << /D << /V 30 >> >> >>",
        12 => " /MH << /C << /Z << /V [1600 900] >> >> >>",
        13 => " /MH << /C << /A true >> >>",
        14 => " /MH << /C << /C true >> >>",
        15 => " /MH << /C << /O true >> >>",
        16 => " /MH << /C << /S true >> >>",
        17 => " /MH << /C << /P [/1.7] >> >> /BE << /C << /P [/1.5] >> >>",
        18 => " /MH << /C << /P [/1.5] >> >> /BE << /C << /P [/1.7] >> >>",
        19 => " /MH << /C << /P [/1.5] >> >>",
        20 => " /MH << /C << /L [(en-US)] >> >>",
        21 => " /MH << /C << /R 1000000 >> >>",
        22 => " /MH << /C << /R 3000000 >> >>",
        23 => " /MH << /C << /P [/1.5 /1.6] >> >>",
        24 => " /MH << /C << /P [/1.6 /1.7] >> >>",
        _ => "",
    }
}

/// A media clip's range: the nested `/MCS` pair folds innermost first, to [3, 4].
fn mcs_layers(pdf: &mut Pdf, mcd: usize, id: u8) -> usize {
    match id % LEAVES as u8 {
        25 => {
            // A frame offset in `/MH` needs a demuxer: non-viable.
            return pdf.dict(format!("<< /S /MCS /D {mcd} 0 R /MH << /B << /S /F /F 1 >> >> >>"));
        }
        26 => {
            // A frame offset in `/BE` is best effort, ignored.
            return pdf.dict(format!("<< /S /MCS /D {mcd} 0 R /BE << /B << /S /F /F 1 >> >> >>"));
        }
        _ => {}
    }
    let inner = pdf.dict(format!(
        "<< /S /MCS /D {mcd} 0 R /MH << /B << /S /T /T << /S /S /V 2 >> >> /E << /S /T /T << /S /S /V 5 >> >> >> >>"
    ));
    pdf.dict(format!(
        "<< /S /MCS /D {inner} 0 R /MH << /B << /S /T /T << /S /S /V 1 >> >> /E << /S /T /T << /S /S /V 2 >> >> >> >>"
    ))
}

fn media_rendition(pdf: &mut Pdf, id: u8, mcs: bool) -> usize {
    let c = leaf_container(id);
    let data = payload(c, id as u64 + 1, 64);
    let sub = c.mime().replace('/', "#2F");
    let stream = pdf.stream(&format!("<< /Type /EmbeddedFile /Subtype /{sub} >>"), &data);
    let fs = pdf.dict(format!("<< /Type /Filespec /F ({}) /UF ({}) /EF << /F {stream} 0 R >> >>", c.name(), c.name()));
    let mcd = pdf.dict(format!("<< /S /MCD /D {fs} 0 R /CT ({}) >>", c.mime()));
    let clip = if mcs || matches!(id % LEAVES as u8, 25 | 26) { mcs_layers(pdf, mcd, id) } else { mcd };
    let extra = leaf_extra(id);
    pdf.dict(format!("<< /S /MR /C {clip} 0 R /P << /V 50 >>{extra} >>"))
}

fn selector(pdf: &mut Pdf, children: &[usize]) -> usize {
    let refs = children.iter().map(|n| format!("{n} 0 R")).collect::<Vec<_>>().join(" ");
    pdf.dict(format!("<< /S /SR /R [{refs}] >>"))
}

/// The document and the root selector's object number.
fn build(recipe: &Recipe) -> (Vec<u8>, ObjId, usize) {
    let mut pdf = Pdf::new();
    let leaves: Vec<usize> = recipe.leaves.iter().map(|id| media_rendition(&mut pdf, *id, recipe.mcs)).collect();
    let root = match recipe.shape % 5 {
        0 => {
            let count = leaves.len().clamp(1, 3);
            let children: Vec<usize> = leaves.iter().copied().take(count).collect();
            selector(&mut pdf, &children)
        }
        1 => selector(&mut pdf, &[]),
        2 => {
            let me = pdf.next();
            pdf.dict(format!("<< /S /SR /R [{me} 0 R] >>"))
        }
        3 => {
            let a = pdf.next();
            let b = pdf.next();
            pdf.dict(format!("<< /S /SR /R [{b} 0 R] >>"));
            pdf.dict(format!("<< /S /SR /R [{a} 0 R] >>"));
            a
        }
        _ => {
            // A legal shared DAG: both branches reach the same leaf object.
            let leaf = leaves.first().copied().unwrap_or_else(|| media_rendition(&mut pdf, 0, false));
            let a = selector(&mut pdf, &[leaf]);
            let b = selector(&mut pdf, &[leaf]);
            selector(&mut pdf, &[a, b])
        }
    };
    let page = pdf.next();
    pdf.dict(format!("<< /Type /Page /Parent {} 0 R /MediaBox [0 0 400 600] >>", page + 1));
    let pages = pdf.next();
    pdf.dict(format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"));
    let catalog = pdf.next();
    pdf.dict(format!("<< /Type /Catalog /Pages {pages} 0 R >>"));
    (pdf.finish(catalog), ObjId::new(root as u32, 0), root)
}

fn caps(which: u8) -> Capabilities {
    match which % 2 {
        0 => Capabilities { languages: vec!["en".into()], ..Capabilities::default() },
        _ => Capabilities { languages: vec!["fr".into()], bandwidth: Some(2_000_000), display_depth: 24, display_size: (1280, 720), ..Capabilities::default() },
    }
}

fn mm(v: f64) -> i32 {
    (v * 1000.0).round() as i32
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Selected {
    pub kind: String,
    pub mime: String,
    pub start: Option<i32>,
    pub end: Option<i32>,
    pub window: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Got {
    pub a: Option<Selected>,
    pub a2: Option<Selected>,
    pub b: Option<Selected>,
    pub visited: usize,
    pub max_depth: usize,
}

fn summarized(v: Option<ViableRendition>) -> Option<Selected> {
    let v = v?;
    let (mime, kind) = match &v.source {
        MediaSource::Embedded { mime, .. } => (mime.as_deref().unwrap_or(""), v.kind),
        _ => ("", v.kind),
    };
    Some(Selected {
        kind: match kind {
            MediaKind::Video => "video",
            MediaKind::Audio => "audio",
            MediaKind::ThreeD => "three_d",
            MediaKind::Unsupported => "unsupported",
        }
        .to_string(),
        mime: match mime {
            "video/mp4" => "video/mp4",
            "audio/mpeg" => "audio/mpeg",
            _ => "other",
        }
        .to_string(),
        start: v.play.start_sec.map(mm),
        end: v.play.end_sec.map(mm),
        window: match v.window {
            MediaWindow::Inline => "inline",
            MediaWindow::Floating { .. } => "floating",
            MediaWindow::Fullscreen => "fullscreen",
            MediaWindow::Hidden => "hidden",
        }
        .to_string(),
    })
}

fn expected(recipe: &Recipe, caps: u8) -> Option<Selected> {
    let id = match recipe.shape % 5 {
        1..=3 => return None,
        4 => *recipe.leaves.first()?,
        0 => *recipe.leaves.iter().take(3).find(|id| leaf_viable(**id, caps))?,
        _ => return None,
    };
    if !leaf_viable(id, caps) {
        return None;
    }
    let c = leaf_container(id);
    let id = id % LEAVES as u8;
    Some(Selected {
        kind: if c.kind() == MediaKind::Audio { "audio".to_string() } else { "video".to_string() },
        mime: match c {
            Container::Mp3 => "audio/mpeg".to_string(),
            _ => "video/mp4".to_string(),
        },
        start: Some(if recipe.mcs && !matches!(id, 25 | 26) { 3000 } else { 0 }),
        end: if recipe.mcs && !matches!(id, 25 | 26) { Some(4000) } else { None },
        window: "inline".into(),
    })
}

pub struct RenditionHost;

impl Host for RenditionHost {
    type App = ();
    type Action = Recipe;
    type Reply = Got;
    type Snap = Value;

    fn open(&self, _ctx: &HostCtx) -> Result<(), Failure> {
        Ok(())
    }

    fn act(&self, _app: &mut (), recipe: Recipe, ctx: &HostCtx) -> Result<Got, Failure> {
        let (bytes, root, _) = build(&recipe);
        let doc = common_open(&bytes)?;
        let pdf = doc.engine_pdf().ok_or_else(|| Failure::assert("engine", "no pdf"))?;
        let a = select(&pdf, root, &caps(0));
        let a2 = select(&pdf, root, &caps(0));
        let b = select(&pdf, root, &caps(1));
        let (visited, max_depth) = (a.as_ref().map_or(0, |s| s.visited), a.as_ref().map_or(0, |s| s.max_depth));
        let mut got = Got { a: summarized(a.and_then(|s| s.rendition)), a2: summarized(a2.and_then(|s| s.rendition)), b: summarized(b.and_then(|s| s.rendition)), visited, max_depth };
        if ctx.bug.as_deref() == Some(BUG) && recipe.leaves.iter().any(|id| matches!(id % LEAVES as u8, 5 | 10 | 13 | 14 | 15 | 16 | 17 | 24 | 25)) {
            // The planted bug: a leaf the /MH rules must reject is taken anyway. The selection is
            // made impossible to confuse with any real one, so it diverges whether the expected
            // selection is a viable leaf or none at all.
            let fake = Selected { kind: "unsupported".into(), mime: "other".into(), start: Some(-1), end: Some(-1), window: "hidden".into() };
            got.a = Some(fake.clone());
            got.b = Some(fake);
        }
        Ok(got)
    }
}

fn common_open(bytes: &[u8]) -> Result<Document, Failure> {
    Document::from_bytes(bytes.to_vec(), None).map_err(|e| Failure::assert("open", e.to_string()))
}

fn recipe_gen() -> GenDesc {
    g::object([
        ("shape", g::int(0, 4)),
        ("leaves", g::array(g::int(0, LEAVES as i64 - 1)).min_len(1).max_len(3)),
        ("mcs", g::boolean()),
    ])
}

pub struct RenditionTest;

impl Test for RenditionTest {
    type State = ();
    type Action = Recipe;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "media_rendition".into(),
            description: Some("Rendition selection: /SR and /MR trees, cycles, a shared DAG, every /MH and /BE rule, criteria under two platform profiles, and /MCS range folding".into()),
            max_steps: Some(3),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, RenditionHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Recipe>> {
        let mut c = vec![Choice::generated("select", recipe_gen()).weight(20)];
        // Every leaf, every shape, the MCS fold: hand-authored extremes at weight 1.
        for id in 0..LEAVES as u8 {
            for shape in 0..5u8 {
                c.push(Choice::exact(Recipe { shape, leaves: vec![id], mcs: id % 3 == 0 }).weight(1));
            }
        }
        for (shape, leaves) in [(3u8, vec![0u8, 1, 2]), (4, vec![3, 4, 5]), (0, vec![2, 5, 0]), (0, vec![3, 4, 1])] {
            c.push(Choice::exact(Recipe { shape, leaves, mcs: true }).weight(1));
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Recipe) -> Result<(), Failure> {
        w.send(HOST, action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        let recipe: Recipe = sent.decode()?;
        let got: Got = serde_json::from_value(reply).map_err(|e| Failure::assert("reply", e.to_string()))?;
        let a = expected(&recipe, 0);
        let b = expected(&recipe, 1);
        expect_eq!("media-rendition/determinism", got.a, got.a2);
        expect_eq!("media-rendition/select", got.a, a);
        expect_eq!("media-rendition/caps", got.b, b);
        if matches!(recipe.shape % 5, 2 | 3) {
            expect_eq!("media-rendition/cycle", got.a, None::<Selected>);
        }
        if got.visited > 1000 + 2 {
            return Err(Failure::assert("media-rendition/bounds", format!("visited {}", got.visited)));
        }
        if got.max_depth > 32 {
            return Err(Failure::assert("media-rendition/depth", format!("depth {}", got.max_depth)));
        }
        Ok(())
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(RenditionTest)]
}