//! Layers (`/OCProperties`): the groups a document declares, the state a viewer shows, and the
//! changes a person, a link or an outline item makes to it.
//!
//! The fixtures are synthetic PDFs built in memory: a cell per layer and per membership fixture
//! (`/P` in all four policies, `/VE` by hand, a deep and a cyclic `/VE`), a Form XObject that
//! leaves a marked-content frame open, an image XObject and an annotation appearance, each in its
//! own cell of a 4x4 grid, so a rendered pixel names the layers that were on. The document under
//! test is a real `reader_core::Document`: no bridge, every step is a call into the core.

use crate::common;
use reader_core::layers::{FlatLayerKind, LayerCatalog, LayerId, LayerToggleResult, OcgStateOp, SetOcgStateAction, flatten_order};
use reader_core::{Bitmap, CancelToken, Document, LinkTarget, PixelRect, RenderRequest};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::Instant;
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World, expect_eq, g};

/// Planted in this host, not in the core: the layers panel moves a `/Locked` group.
const BUG: &str = "layers-locked-toggle";
/// The other scripted faults, tried with `--bug-name`.
const BUGS: [&str; 2] = ["layers-preserve-rb-ignored", "layers-hidden-link-applied"];
const HOST: &str = "layers";
const MAX_STEPS: usize = 22;

// ---- The fixture's grid -----------------------------------------------------------------------

const PAGE: f64 = 400.0;
const CELL: f64 = 100.0;
const SCALE: f32 = 1.0;

const A: usize = 0;
const B: usize = 1;
const C: usize = 2;
const D: usize = 3;
const E: usize = 4;

const NAMES: [&str; 5] = ["Layer A", "Layer B", "Layer C", "Layer D", "Layer E"];
/// What the main fixture's `/D` makes each group at open: `/OFF` turns C and D off.
const DEFAULT_ON: [bool; 5] = [true, true, false, false, true];
const LOCKED: [bool; 5] = [false, false, false, false, true];
/// `/RBGroups`: B and C are exclusive, and so are C and D.
const RB: [[usize; 2]; 2] = [[B, C], [C, D]];

type Rgb = [u8; 3];
const WHITE: Rgb = [255, 255, 255];
const RED: Rgb = [255, 0, 0];
const GREEN: Rgb = [0, 255, 0];
const BLUE: Rgb = [0, 0, 255];
const YELLOW: Rgb = [255, 255, 0];
const CYAN: Rgb = [0, 255, 255];
const MAGENTA: Rgb = [255, 0, 255];
const ORANGE: Rgb = [255, 128, 0];
const PURPLE: Rgb = [128, 0, 255];
const TEAL: Rgb = [0, 128, 128];
const BROWN: Rgb = [128, 64, 0];
const NAVY: Rgb = [0, 0, 128];
const OLIVE: Rgb = [128, 128, 0];
const PINK: Rgb = [255, 128, 128];
const GRAY: Rgb = [128, 128, 128];
const SKY: Rgb = [64, 128, 255];
const BLACK: Rgb = [0, 0, 0];

/// Cells in row-major order: A, B, C, D / E, nested A and D, `/P /AllOn`, `/P /AnyOn` /
/// `/P /AnyOff`, `/P /AllOff`, `/VE /And`, `/VE /Or` / deep `/VE`, cyclic `/VE`, inline `/OCMD`,
/// and the ungated baseline.
const CELL_COLORS: [Rgb; 16] = [RED, GREEN, BLUE, YELLOW, CYAN, MAGENTA, ORANGE, PURPLE, TEAL, BROWN, NAVY, OLIVE, PINK, GRAY, SKY, BLACK];

fn cell(col: usize, row: usize) -> (f64, f64) {
    (col as f64 * CELL, PAGE - (row as f64 + 1.0) * CELL)
}

/// Whether cell `i` is drawn with `on` (layer A to E) on.
fn cell_on(i: usize, on: &[bool]) -> bool {
    let (a, b, c, d, e) = (on[A], on[B], on[C], on[D], on[E]);
    match i {
        0 => a,
        1 => b,
        2 => c,
        3 => d,
        4 => e,
        // `/OC /MC_A BDC` around `/OC /MC_D BDC`: both must be on.
        5 | 6 => a && d,
        7 => b || c,
        8 => !(a && e),
        9 => !(c || d),
        10 => a && !c,
        11 => c || (b && e),
        // The deep and the cyclic `/VE` fail open; the last cell has no `/OC` at all.
        12 | 13 | 15 => true,
        14 => c || e,
        _ => false,
    }
}

fn cells_of(on: &[bool]) -> Vec<Rgb> {
    (0..16).map(|i| if cell_on(i, on) { CELL_COLORS[i] } else { WHITE }).collect()
}

// ---- The reference model ----------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Model {
    pub on: Vec<bool>,
    pub generation: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Ui {
    Changed,
    Unchanged,
    Locked,
}

impl Model {
    fn boot() -> Self {
        Self { on: DEFAULT_ON.to_vec(), generation: 0 }
    }

    fn is_default(&self) -> bool {
        self.on == DEFAULT_ON.to_vec()
    }

    fn turn_on(&mut self, layer: usize, preserve_rb: bool) {
        self.on[layer] = true;
        if !preserve_rb {
            return;
        }
        for group in RB {
            if group.contains(&layer) {
                for &sibling in &group {
                    if sibling != layer {
                        self.on[sibling] = false;
                    }
                }
            }
        }
    }

    /// Take a change the way `LayerRuntime::commit` does: the generation moves only when the set
    /// of off groups did.
    fn commit(&mut self, before: &[bool]) -> bool {
        if self.on == before {
            return false;
        }
        self.generation += 1;
        true
    }

    fn ui(&mut self, layer: usize, visible: bool) -> Ui {
        if LOCKED[layer] {
            return Ui::Locked;
        }
        let before = self.on.clone();
        if visible {
            self.turn_on(layer, true);
        } else {
            self.on[layer] = false;
        }
        if self.commit(&before) { Ui::Changed } else { Ui::Unchanged }
    }

    fn reset(&mut self) -> bool {
        let before = self.on.clone();
        self.on = DEFAULT_ON.to_vec();
        self.commit(&before)
    }

    fn apply(&mut self, spec: &[(&'static str, Vec<usize>)], preserve_rb: bool) -> bool {
        let before = self.on.clone();
        for (op, ids) in spec {
            for &id in ids {
                if id >= 5 {
                    continue;
                }
                match *op {
                    "on" => self.turn_on(id, preserve_rb),
                    "off" => self.on[id] = false,
                    _ => {
                        if self.on[id] {
                            self.on[id] = false;
                        } else {
                            self.turn_on(id, preserve_rb);
                        }
                    }
                }
            }
        }
        self.commit(&before)
    }
}

impl Default for Model {
    fn default() -> Self {
        Self::boot()
    }
}

/// What `render_with_layers` draws: the default state, `turn_on` left to right, then `turn_off`.
fn override_model(on_mask: u8, off_mask: u8, preserve_rb: bool) -> Model {
    let mut m = Model::boot();
    for l in 0..5 {
        if on_mask & (1u8 << l) != 0 {
            m.turn_on(l, preserve_rb);
        }
    }
    for l in 0..5 {
        if off_mask & (1u8 << l) != 0 {
            m.on[l] = false;
        }
    }
    m
}

// ---- Actions the fixture carries --------------------------------------------------------------

fn lid(ix: usize) -> LayerId {
    LayerId::new(10 + ix as u32, 0)
}

fn layer_letter(id: LayerId) -> String {
    match id.obj_num {
        10 => "a".into(),
        11 => "b".into(),
        12 => "c".into(),
        13 => "d".into(),
        14 => "e".into(),
        n => format!("#{n}"),
    }
}

fn action_label(action: &SetOcgStateAction) -> String {
    let mut parts = Vec::new();
    for op in &action.ops {
        let (name, ids) = match op {
            OcgStateOp::On(ids) => ("on", ids),
            OcgStateOp::Off(ids) => ("off", ids),
            OcgStateOp::Toggle(ids) => ("toggle", ids),
        };
        let list: Vec<String> = ids.iter().map(|id| layer_letter(*id)).collect();
        parts.push(format!("{name}:{}", list.join(",")));
    }
    if !action.preserve_rb {
        parts.push("keep-rb".into());
    }
    parts.join(" ")
}

fn real_action(spec: &[(&str, Vec<usize>)], preserve_rb: bool) -> SetOcgStateAction {
    let ops = spec
        .iter()
        .map(|(op, ids)| {
            let list: Vec<LayerId> = ids.iter().map(|&id| lid(id)).collect();
            match *op {
                "on" => OcgStateOp::On(list),
                "off" => OcgStateOp::Off(list),
                _ => OcgStateOp::Toggle(list),
            }
        })
        .collect();
    SetOcgStateAction { ops, preserve_rb }
}

fn state_array(spec: &[(&str, Vec<usize>)]) -> String {
    let mut out: Vec<String> = Vec::new();
    for (op, ids) in spec {
        out.push(match *op {
            "on" => "/ON".into(),
            "off" => "/OFF".into(),
            _ => "/Toggle".into(),
        });
        for id in ids {
            out.push(format!("{} 0 R", 10 + id));
        }
    }
    out.join(" ")
}

/// The ten links, in `/Annots` order. Tag 9 carries `/OC /MC_A`, so it is only clickable while A
/// is on. Tag 8 chains its `SetOCGState` to a `GoTo`.
fn link_spec(tag: usize) -> (Vec<(&'static str, Vec<usize>)>, bool) {
    match tag {
        0 => (vec![("on", vec![C])], true),
        1 => (vec![("off", vec![A])], true),
        2 => (vec![("toggle", vec![D])], true),
        3 => (vec![("on", vec![B])], true),
        4 => (vec![("on", vec![B])], false),
        5 => (vec![("on", vec![C, D])], true),
        6 => (vec![("on", vec![D, C])], true),
        7 => (vec![("off", vec![E])], true),
        8 => (vec![("on", vec![D])], true),
        _ => (vec![("on", vec![A, C])], true),
    }
}

fn link_label(tag: usize) -> String {
    let (spec, preserve) = link_spec(tag);
    action_label(&real_action(&spec, preserve))
}

fn outline_spec() -> Vec<(&'static str, Vec<usize>)> {
    vec![("off", vec![E]), ("on", vec![C])]
}

fn outline_label() -> String {
    action_label(&real_action(&outline_spec(), true))
}

/// The `SetOCGState` actions applied directly, without a link: an empty one, an unknown group,
/// and one that ends where it started.
fn direct_spec(which: u8) -> (Vec<(&'static str, Vec<usize>)>, bool) {
    match which {
        0 => (vec![("on", vec![A])], true),
        1 => (vec![("off", vec![B])], true),
        2 => (vec![("toggle", vec![C, D])], true),
        3 => (vec![("on", vec![B, C])], false),
        4 => (vec![("on", vec![C, D])], true),
        5 => (vec![("off", vec![E])], true),
        6 => (vec![("on", vec![A, E])], true),
        7 => (vec![("toggle", vec![A, B, C, D, E])], false),
        8 => (Vec::new(), true),
        9 => (vec![("on", vec![99, A])], true),
        10 => (vec![("off", vec![A]), ("on", vec![A])], true),
        _ => (vec![("off", vec![C])], true),
    }
}

// ---- The synthetic PDF ------------------------------------------------------------------------

fn rgb_op(c: Rgb) -> String {
    format!("{:.6} {:.6} {:.6}", f64::from(c[0]) / 255.0, f64::from(c[1]) / 255.0, f64::from(c[2]) / 255.0)
}

fn fill(c: Rgb, col: usize, row: usize) -> String {
    let (x, y) = cell(col, row);
    format!("{} rg {x} {y} {CELL} {CELL} re f\n", rgb_op(c))
}

fn word(text: &str, col: usize, row: usize) -> String {
    let (x, y) = cell(col, row);
    format!("BT /F1 9 Tf 0 g {} {} Td ({text}) Tj ET\n", x + 4.0, y + 84.0)
}

fn oc(name: &str, body: &str) -> String {
    format!("/OC /{name} BDC\n{body}EMC\n")
}

struct Pdf {
    objs: BTreeMap<usize, Vec<u8>>,
}

impl Pdf {
    fn new() -> Self {
        Self { objs: BTreeMap::new() }
    }

    fn set(&mut self, n: usize, body: impl Into<Vec<u8>>) {
        self.objs.insert(n, body.into());
    }

    fn finish(&self) -> Vec<u8> {
        let max = self.objs.keys().copied().max().unwrap_or(0);
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for n in 1..=max {
            offsets.push(out.len());
            out.extend_from_slice(format!("{n} 0 obj\n").as_bytes());
            match self.objs.get(&n) {
                Some(body) => out.extend_from_slice(body),
                None => out.extend_from_slice(b"null"),
            }
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", max + 1).as_bytes());
        for offset in offsets {
            out.extend_from_slice(format!("{offset:010} 00000 n\r\n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", max + 1).as_bytes());
        out
    }
}

fn stream(data: &[u8], dict: &str) -> Vec<u8> {
    let mut out = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    out.extend_from_slice(data);
    out.extend_from_slice(b"\nendstream");
    out
}

fn content() -> String {
    let mut c = String::new();
    // A: red with a word, drawn in a marked-content sequence.
    c.push_str(&oc("MC_A", &format!("{}{}", fill(RED, 0, 0), word("ALPHA", 0, 0))));
    // D: yellow with a word.
    c.push_str(&oc("MC_D", &format!("{}{}", fill(YELLOW, 3, 0), word("DELTA", 3, 0))));
    // B: a Form XObject carrying `/OC`, whose stream opens a frame it never closes. A form's
    // content and BBox are in form space: the cm only places it on the page.
    c.push_str("q 1 0 0 1 100 300 cm /FmB Do Q\n");
    // C: an image XObject carrying `/OC`.
    c.push_str(&format!("q {CELL} 0 0 {CELL} 200 300 cm /ImC Do Q\n"));
    // A and D: marked content inside marked content.
    c.push_str("/OC /MC_A BDC\n/OC /MC_D BDC\n");
    c.push_str(&fill(MAGENTA, 1, 1));
    c.push_str(&word("NESTED", 1, 1));
    c.push_str("EMC\nEMC\n");
    for (name, color, col, row) in [
        ("MC_ALLON", ORANGE, 2, 1),
        ("MC_ANYON", PURPLE, 3, 1),
        ("MC_ANYOFF", TEAL, 0, 2),
        ("MC_ALLOFF", BROWN, 1, 2),
        ("MC_VEAND", NAVY, 2, 2),
        ("MC_VEOR", OLIVE, 3, 2),
        ("MC_DEEP", PINK, 0, 3),
        ("MC_CYCLE", GRAY, 1, 3),
    ] {
        c.push_str(&oc(name, &fill(color, col, row)));
    }
    // An inline membership dictionary, not one named in `/Properties`.
    c.push_str("/OC << /Type /OCMD /OCGs [12 0 R 14 0 R] /P /AnyOn >> BDC\n");
    c.push_str(&fill(SKY, 2, 3));
    c.push_str("EMC\n");
    // The page's own mark: never gated, so a wrong state can't blank the whole sheet.
    c.push_str(&fill(BLACK, 3, 3));
    c
}

fn main_pdf() -> Vec<u8> {
    let mut p = Pdf::new();
    p.set(1, "<< /Type /Catalog /Pages 2 0 R /OCProperties 20 0 R /Outlines 90 0 R >>");
    p.set(2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    let links: Vec<String> = (0..10).map(|i| format!("{} 0 R", 30 + i)).collect();
    p.set(3, format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {PAGE} {PAGE}] /Resources 4 0 R /Contents 5 0 R /Annots [41 0 R {}] >>", links.join(" ")));
    p.set(4, "<< /Font << /F1 6 0 R >> /XObject << /FmB 25 0 R /ImC 26 0 R >> /Properties << /MC_A 10 0 R /MC_D 13 0 R /MC_ALLON 50 0 R /MC_ANYON 51 0 R /MC_ANYOFF 52 0 R /MC_ALLOFF 53 0 R /MC_VEAND 54 0 R /MC_VEOR 55 0 R /MC_DEEP 56 0 R /MC_CYCLE 57 0 R >> >>");
    p.set(5, stream(content().as_bytes(), ""));
    p.set(6, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>");
    for (i, name) in NAMES.iter().enumerate() {
        let usage = if i == E { " /Usage << /View << /ViewState /ON >> >>" } else { "" };
        p.set(10 + i, format!("<< /Type /OCG /Name ({name}){usage} >>"));
    }
    p.set(
        20,
        "<< /OCGs [10 0 R 11 0 R 12 0 R 13 0 R 14 0 R] /D << /BaseState /ON /OFF [12 0 R 13 0 R] /Locked [14 0 R] /RBGroups [[11 0 R 12 0 R] [12 0 R 13 0 R]] /AS [<< /Event /View /Category [/View] /OCGs [14 0 R] >>] /Order [ (Layers) [10 0 R [13 0 R] 11 0 R] (Extras) [12 0 R 14 0 R] ] /ListMode /AllPages >> >>",
    );
    // The form draws green, then a stray `EMC` (it must pop its own `/OC` frame, never the page's)
    // and a `/OC /MC_D` frame it never closes: the barrier drops it when the form ends.
    p.set(25, stream(b"0 1 0 rg 0 0 100 100 re f\nEMC\n/OC /MC_D BDC\n", "/Type /XObject /Subtype /Form /BBox [0 0 100 100] /OC 11 0 R /Resources << /Properties << /MC_D 13 0 R >> >>"));
    let mut image = Vec::new();
    for _ in 0..4 {
        image.extend_from_slice(&[0, 0, 255]);
    }
    p.set(26, stream(&image, "/Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceRGB /BitsPerComponent 8 /OC 12 0 R"));
    for i in 0..10 {
        let y = 4.0 + i as f64 * 9.0;
        let gated = if i == 9 { " /OC 10 0 R" } else { "" };
        p.set(30 + i, format!("<< /Type /Annot /Subtype /Link /Rect [310 {y} 390 {}] /A {} 0 R{gated} >>", y + 7.0, 60 + i));
        let (spec, _) = link_spec(i);
        let extra = match i {
            3 => " /PreserveRB true",
            4 => " /PreserveRB false",
            _ => "",
        };
        let next = if i == 8 { " /Next 80 0 R" } else { "" };
        p.set(60 + i, format!("<< /S /SetOCGState /State [{}]{extra}{next} >>", state_array(&spec)));
    }
    p.set(80, "<< /S /GoTo /D [3 0 R /Fit] >>");
    p.set(50, "<< /Type /OCMD /OCGs [10 0 R 13 0 R] /P /AllOn >>");
    p.set(51, "<< /Type /OCMD /OCGs [11 0 R 12 0 R] /P /AnyOn >>");
    p.set(52, "<< /Type /OCMD /OCGs [10 0 R 14 0 R] /P /AnyOff >>");
    p.set(53, "<< /Type /OCMD /OCGs [12 0 R 13 0 R] /P /AllOff >>");
    p.set(54, "<< /Type /OCMD /VE [/And 10 0 R [/Not 12 0 R]] >>");
    p.set(55, "<< /Type /OCMD /VE [/Or 12 0 R [/And 11 0 R 14 0 R]] >>");
    let mut deep = "10 0 R".to_string();
    for _ in 0..40 {
        deep = format!("[/And {deep}]");
    }
    p.set(56, format!("<< /Type /OCMD /VE {deep} >>"));
    // A `/VE` that names itself: resolution stops at the depth bound (fail-open), no stack.
    p.set(57, "<< /Type /OCMD /VE [/Or 70 0 R 12 0 R] >>");
    p.set(70, "[/Or 70 0 R]");
    p.set(40, stream(b"0 1 1 rg 0 0 100 100 re f\n", "/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Resources << >>"));
    p.set(41, "<< /Type /Annot /Subtype /Square /Rect [0 200 100 300] /OC 14 0 R /AP << /N 40 0 R >> /F 4 >>");
    p.set(90, "<< /Type /Outlines /First 91 0 R /Last 91 0 R /Count 1 >>");
    p.set(91, "<< /Title (Layers) /Parent 90 0 R /A 92 0 R >>");
    p.set(92, format!("<< /S /SetOCGState /State [{}] >>", state_array(&outline_spec())));
    p.finish()
}

// ---- `/D` configurations opened at boot -------------------------------------------------------

struct ConfigSpec {
    name: &'static str,
    base: &'static str,
    on: &'static [usize],
    off: &'static [usize],
    locked: &'static [usize],
    rb: bool,
    order: Option<&'static str>,
    as_layers: &'static [usize],
    usage: &'static [(usize, bool)],
    visible_pages: bool,
    d_array: bool,
}

const MAIN_ORDER: &str = "[ (Layers) [10 0 R [13 0 R] 11 0 R] (Extras) [12 0 R 14 0 R] ]";

const CONFIGS: [ConfigSpec; 5] = [
    ConfigSpec { name: "base-on", base: "ON", on: &[], off: &[C, D], locked: &[E], rb: true, order: Some(MAIN_ORDER), as_layers: &[E], usage: &[(E, true)], visible_pages: false, d_array: false },
    ConfigSpec { name: "base-off", base: "OFF", on: &[A, B], off: &[], locked: &[E], rb: true, order: None, as_layers: &[E], usage: &[(E, true)], visible_pages: true, d_array: false },
    ConfigSpec { name: "base-unchanged", base: "Unchanged", on: &[], off: &[C, D], locked: &[E], rb: false, order: None, as_layers: &[], usage: &[], visible_pages: false, d_array: true },
    ConfigSpec { name: "as-off", base: "Unchanged", on: &[A, C, E], off: &[], locked: &[], rb: true, order: None, as_layers: &[A, C, E], usage: &[(A, false), (C, true), (E, false)], visible_pages: false, d_array: false },
    ConfigSpec { name: "flat-fallback", base: "ON", on: &[B], off: &[A], locked: &[], rb: false, order: None, as_layers: &[], usage: &[], visible_pages: false, d_array: false },
];

fn refs(ids: &[usize]) -> String {
    ids.iter().map(|id| format!("{} 0 R", 10 + id)).collect::<Vec<_>>().join(" ")
}

fn config_pdf(spec: &ConfigSpec) -> Vec<u8> {
    let mut p = Pdf::new();
    p.set(1, "<< /Type /Catalog /Pages 2 0 R /OCProperties 20 0 R >>");
    p.set(2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    p.set(3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 5 0 R >>");
    p.set(5, stream(b"", ""));
    for (i, name) in NAMES.iter().enumerate() {
        let usage = spec.usage.iter().find(|(l, _)| *l == i).map(|(_, on)| if *on { " /Usage << /View << /ViewState /ON >> >>" } else { " /Usage << /View << /ViewState /OFF >> >>" }).unwrap_or("");
        p.set(10 + i, format!("<< /Type /OCG /Name ({name}){usage} >>"));
    }
    let mut d = format!("<< /BaseState /{} ", spec.base);
    if !spec.on.is_empty() {
        d.push_str(&format!("/ON [{}] ", refs(spec.on)));
    }
    if !spec.off.is_empty() {
        d.push_str(&format!("/OFF [{}] ", refs(spec.off)));
    }
    if !spec.locked.is_empty() {
        d.push_str(&format!("/Locked [{}] ", refs(spec.locked)));
    }
    if spec.rb {
        d.push_str("/RBGroups [[11 0 R 12 0 R] [12 0 R 13 0 R]] ");
    }
    if !spec.as_layers.is_empty() {
        d.push_str(&format!("/AS [<< /Event /View /Category [/View] /OCGs [{}] >>] ", refs(spec.as_layers)));
    }
    if let Some(order) = spec.order {
        d.push_str(&format!("/Order {order} "));
    }
    if spec.visible_pages {
        d.push_str("/ListMode /VisiblePages ");
    }
    d.push_str(">>");
    let config = if spec.d_array { format!("/D [{d}]") } else { format!("/D {d}") };
    p.set(20, format!("<< /OCGs [10 0 R 11 0 R 12 0 R 13 0 R 14 0 R] {config} >>"));
    p.finish()
}

// ---- What the host reports --------------------------------------------------------------------

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ConfigGot {
    pub name: String,
    pub names: Vec<String>,
    pub base_state: String,
    pub default_on: Vec<bool>,
    pub locked: Vec<bool>,
    pub rb: Vec<Vec<String>>,
    pub usage_view: Vec<Option<bool>>,
    pub rows: Vec<String>,
    pub list_mode: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Boot {
    pub build_us: u64,
    pub page_px: Vec<u32>,
    pub page_count: usize,
    pub has_ocgs: bool,
    pub has_layers: bool,
    pub main: ConfigGot,
    pub link_count: usize,
    pub link_actions: Vec<String>,
    pub link_next: Vec<Vec<String>>,
    pub outline_action: Option<String>,
    pub annot_rect: Vec<f32>,
    pub configs: Vec<ConfigGot>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Inv {
    pub gen_monotone: bool,
    pub default_consistent: bool,
    pub boot_ok: bool,
    pub build_fast: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Got {
    pub on: Vec<bool>,
    pub generation: u64,
    pub is_default: bool,
    pub toggle: Option<String>,
    pub changed: Option<bool>,
    pub cells: Vec<Rgb>,
    pub cells_cached: Vec<Rgb>,
    pub cells_tile: Vec<Rgb>,
    pub rapid: Vec<Vec<Rgb>>,
    pub rapid_gen: Vec<u64>,
    pub text: String,
    pub links: Vec<String>,
    pub link_next: Vec<Vec<String>>,
    pub annots: usize,
    pub annot_at: bool,
    pub live_after: Vec<bool>,
    pub before_generation: u64,
    pub override_cells: Vec<Rgb>,
    pub boot: Boot,
    pub inv: Inv,
}

// ---- The app under test -----------------------------------------------------------------------

pub struct App {
    doc: Document,
    ids: [LayerId; 5],
    bug: Option<String>,
    boot: Boot,
    last_generation: u64,
    gen_monotone: bool,
    boot_ok: bool,
    build_us: u64,
}

impl App {
    fn bug_is(&self, name: &str) -> bool {
        self.bug.as_deref() == Some(name)
    }

    /// PreserveRB, unless the planted bug drops the flag: radio-button siblings then stay on.
    fn preserve_rb(&self, preserve: bool) -> bool {
        preserve && !self.bug_is("layers-preserve-rb-ignored")
    }

    fn visible(&self) -> Result<Vec<bool>, Failure> {
        let snap = self.doc.layer_snapshot().ok_or_else(|| Failure::assert("layers/snapshot", "the document has no layer state"))?;
        Ok(self.ids.iter().map(|id| snap.is_visible(*id)).collect())
    }

    fn state(&self) -> Result<(Vec<bool>, u64, bool), Failure> {
        let snap = self.doc.layer_snapshot().ok_or_else(|| Failure::assert("layers/snapshot", "the document has no layer state"))?;
        let on: Vec<bool> = self.ids.iter().map(|id| snap.is_visible(*id)).collect();
        Ok((on, snap.generation, snap.is_default))
    }

    fn mark(&mut self) {
        let generation = self.doc.layer_generation();
        if generation < self.last_generation {
            self.gen_monotone = false;
        }
        self.last_generation = generation;
    }

    fn inv(&self) -> Inv {
        let snap = self.doc.layer_snapshot();
        let on: Vec<bool> = self.ids.iter().map(|id| snap.as_ref().is_some_and(|s| s.is_visible(*id))).collect();
        let default_consistent = snap.as_ref().is_some_and(|s| s.is_default == (on == DEFAULT_ON.to_vec()));
        Inv { gen_monotone: self.gen_monotone, default_consistent, boot_ok: self.boot_ok, build_fast: self.build_us < 1000 }
    }

    fn snapshot(&self) -> Got {
        match self.state() {
            Ok((on, generation, is_default)) => Got { on, generation, is_default, before_generation: generation, boot: self.boot.clone(), inv: self.inv(), ..Default::default() },
            Err(_) => Got { boot: self.boot.clone(), inv: self.inv(), ..Default::default() },
        }
    }
}

fn rows_of(catalog: &LayerCatalog) -> Vec<String> {
    flatten_order(&catalog.order)
        .into_iter()
        .map(|row| {
            let (kind, name) = match &row.kind {
                FlatLayerKind::Group(id) => ("group", catalog.group(*id).map(|g| g.name.clone()).unwrap_or_default()),
                FlatLayerKind::Label(title) => ("label", title.clone()),
            };
            format!("{}|{kind}|{name}|{}", row.depth, row.has_children)
        })
        .collect()
}

fn rb_of(catalog: &LayerCatalog) -> Vec<Vec<String>> {
    catalog.rb_groups.iter().map(|group| group.iter().map(|id| catalog.group(*id).map(|g| g.name.clone()).unwrap_or_default()).collect()).collect()
}

fn config_got(name: &str, catalog: &LayerCatalog) -> ConfigGot {
    ConfigGot {
        name: name.into(),
        names: catalog.groups.iter().map(|g| g.name.clone()).collect(),
        base_state: format!("{:?}", catalog.base_state).to_lowercase(),
        default_on: catalog.groups.iter().map(|g| g.default_visible).collect(),
        locked: catalog.groups.iter().map(|g| g.locked).collect(),
        rb: rb_of(catalog),
        usage_view: catalog.groups.iter().map(|g| g.usage_view).collect(),
        rows: rows_of(catalog),
        list_mode: format!("{:?}", catalog.list_mode).to_lowercase(),
    }
}

fn target_label(target: &LinkTarget) -> String {
    match target {
        LinkTarget::Page { page, .. } => format!("page:{page}"),
        LinkTarget::SetOcgState(action) => format!("set:{}", action_label(action)),
        LinkTarget::Uri(uri) => format!("uri:{uri}"),
        other => format!("{other:?}"),
    }
}

fn sample(bitmap: &Bitmap) -> Vec<Rgb> {
    (0..16)
        .map(|i| {
            let (col, row) = (i % 4, i / 4);
            let x = col * 100 + 50;
            let y = row * 100 + 50;
            let at = (y * bitmap.width as usize + x) * 4;
            [bitmap.data[at], bitmap.data[at + 1], bitmap.data[at + 2]]
        })
        .collect()
}

/// A direct render, a whole-page render from the recorded display list, and a second tile: the
/// three must agree, so a stale cache has nowhere to hide.
fn render_probe(doc: &Document) -> Result<(Vec<Rgb>, Vec<Rgb>, Vec<Rgb>), Failure> {
    let cancel = CancelToken::new();
    let direct = RenderRequest { display_list: false, ..RenderRequest::page(0, SCALE) };
    let drawn = common::ok("layers/render", doc.render(&direct, &cancel))?;
    let tile = RenderRequest::page(0, SCALE).region(PixelRect::new(0, 0, 399, 400));
    // The first tile records the page's display list at this scale; the whole page and the second
    // tile replay it.
    let _recording = common::ok("layers/render-tile", doc.render(&tile, &cancel))?;
    let whole = RenderRequest::page(0, SCALE);
    let cached = common::ok("layers/render-cached", doc.render(&whole, &cancel))?;
    let second = common::ok("layers/render-tile", doc.render(&tile, &cancel))?;
    Ok((sample(&drawn), sample(&cached), sample(&second)))
}

fn text_of(doc: &Document) -> Result<String, Failure> {
    let page = common::ok("layers/text", doc.text_page(0))?;
    Ok(page.chars.iter().map(|c| c.c).collect())
}

fn probe_data(doc: &Document, got: &mut Got) -> Result<(), Failure> {
    got.text = text_of(doc)?;
    let links = doc.links(0);
    got.links = links.iter().map(|l| target_label(&l.target)).collect();
    got.link_next = links.iter().map(|l| l.next.iter().map(target_label).collect()).collect();
    got.annots = doc.annots(0).len();
    got.annot_at = doc.annot_at(0, [50.0, 150.0]).is_some();
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Action {
    Boot,
    Toggle { layer: u8, on: bool },
    Reset,
    Direct { which: u8 },
    Link { tag: u8 },
    Outline,
    Render,
    Probe,
    Rapid,
    Override { on_mask: u8, off_mask: u8, preserve_rb: bool },
}

impl Action {
    fn kind(&self) -> &'static str {
        match self {
            Self::Boot => "boot",
            Self::Toggle { .. } => "toggle",
            Self::Reset => "reset",
            Self::Direct { .. } => "direct",
            Self::Link { .. } => "link",
            Self::Outline => "outline",
            Self::Render => "render",
            Self::Probe => "probe",
            Self::Rapid => "rapid",
            Self::Override { .. } => "override",
        }
    }
}

pub struct LayersHost;

impl Host for LayersHost {
    type App = App;
    type Action = Action;
    type Reply = Got;
    type Snap = Got;

    fn open(&self, ctx: &HostCtx) -> Result<App, Failure> {
        let started = Instant::now();
        let bytes = main_pdf();
        let build_us = started.elapsed().as_micros() as u64;
        let doc = common::ok("layers/open", Document::from_bytes(bytes, None))?;
        let catalog = doc.layers().ok_or_else(|| Failure::assert("layers/catalog", "the fixture declared no /OCProperties"))?;
        let mut ids = [LayerId::new(10, 0); 5];
        for (i, name) in NAMES.iter().enumerate() {
            ids[i] = catalog.resolve_name_or_id(name).ok_or_else(|| Failure::assert("layers/names", format!("{name} is not a group")))?;
        }
        let size = common::ok("layers/page-size", doc.page_size(0))?;
        let links = doc.links(0);
        let outline = doc.outline();
        let mut configs = Vec::new();
        for spec in &CONFIGS {
            let config_doc = common::ok("layers/config-open", Document::from_bytes(config_pdf(spec), None))?;
            let config_catalog = config_doc.layers().ok_or_else(|| Failure::assert("layers/config", format!("{} has no layers", spec.name)))?;
            configs.push(config_got(spec.name, &config_catalog));
        }
        let boot_ok = doc.page_count() == 1
            && doc.has_ocgs()
            && doc.has_layers()
            && catalog.groups.len() == 5
            && links.len() == 10
            && links.iter().filter(|l| matches!(l.target, LinkTarget::SetOcgState(_))).count() == 10
            && outline.len() == 1
            && matches!(outline[0].action, Some(LinkTarget::SetOcgState(_)));
        let boot = Boot {
            build_us,
            page_px: vec![size.w as u32, size.h as u32],
            page_count: doc.page_count(),
            has_ocgs: doc.has_ocgs(),
            has_layers: doc.has_layers(),
            main: config_got("main", &catalog),
            link_count: links.len(),
            link_actions: links.iter().map(|l| target_label(&l.target)).collect(),
            link_next: links.iter().map(|l| l.next.iter().map(target_label).collect()).collect(),
            outline_action: outline.first().and_then(|i| match &i.action {
                Some(LinkTarget::SetOcgState(action)) => Some(action_label(action)),
                _ => None,
            }),
            annot_rect: doc.annots(0).first().map(|a| a.rect.to_vec()).unwrap_or_default(),
            configs,
        };
        let generation = doc.layer_generation();
        let bug = ctx.bug.as_deref().filter(|b| *b == BUG || BUGS.contains(b)).map(str::to_string);
        Ok(App { doc, ids, bug, boot, last_generation: generation, gen_monotone: true, boot_ok, build_us })
    }

    fn act(&self, app: &mut App, action: Action, _ctx: &HostCtx) -> Result<Got, Failure> {
        let mut got = app.snapshot();
        let (before, before_generation, _) = app.state()?;
        got.live_after = before;
        got.before_generation = before_generation;
        match action {
            Action::Boot => {}
            Action::Toggle { layer, on } => {
                let index = layer as usize;
                if index >= 5 {
                    got.toggle = Some("not-found".into());
                    got.changed = Some(false);
                } else {
                    let id = app.ids[index];
                    let mut result = app.doc.set_layer_visible(id, on);
                    if app.bug_is(BUG) && matches!(result, LayerToggleResult::Locked) {
                        // The planted bug: a panel toggle moves a locked group after all.
                        let ops = vec![if on { OcgStateOp::On(vec![id]) } else { OcgStateOp::Off(vec![id]) }];
                        app.doc.apply_set_ocg_state(&SetOcgStateAction { ops, preserve_rb: true });
                        result = LayerToggleResult::Changed { generation: app.doc.layer_generation() };
                    }
                    let (name, changed) = match result {
                        LayerToggleResult::Changed { .. } => ("changed", true),
                        LayerToggleResult::Unchanged => ("unchanged", false),
                        LayerToggleResult::Locked => ("locked", false),
                        LayerToggleResult::NotFound => ("not-found", false),
                    };
                    got.toggle = Some(name.into());
                    got.changed = Some(changed);
                }
            }
            Action::Reset => got.changed = Some(app.doc.reset_layers()),
            Action::Direct { which } => {
                let (spec, preserve) = direct_spec(which);
                let action = real_action(&spec, app.preserve_rb(preserve));
                got.changed = Some(app.doc.apply_set_ocg_state(&action));
            }
            Action::Link { tag } => {
                let tag = tag as usize;
                let want = link_label(tag);
                let links = app.doc.links(0);
                let found = links.iter().find(|l| matches!(&l.target, LinkTarget::SetOcgState(action) if action_label(action) == want));
                match found {
                    Some(link) => {
                        let LinkTarget::SetOcgState(action) = link.target.clone() else {
                            return Err(Failure::assert("layers/link", format!("tag {tag} is {want} but parsed as {:?}", link.target)));
                        };
                        let action = SetOcgStateAction { ops: action.ops.clone(), preserve_rb: app.preserve_rb(action.preserve_rb) };
                        got.changed = Some(app.doc.apply_set_ocg_state(&action));
                        got.link_next = vec![link.next.iter().map(target_label).collect()];
                    }
                    None => {
                        if app.bug_is("layers-hidden-link-applied") {
                            // The planted bug: a link whose `/OC` is off still runs.
                            let (spec, preserve) = link_spec(tag);
                            got.changed = Some(app.doc.apply_set_ocg_state(&real_action(&spec, preserve)));
                        } else {
                            got.changed = Some(false);
                        }
                        got.link_next = vec![Vec::new()];
                    }
                }
            }
            Action::Outline => {
                let outline = app.doc.outline();
                let action = outline.iter().find_map(|item| match &item.action {
                    Some(LinkTarget::SetOcgState(action)) => Some(action.clone()),
                    _ => None,
                });
                let action = action.ok_or_else(|| Failure::assert("layers/outline", "the outline item carries no SetOCGState"))?;
                let action = SetOcgStateAction { ops: action.ops.clone(), preserve_rb: app.preserve_rb(action.preserve_rb) };
                got.changed = Some(app.doc.apply_set_ocg_state(&action));
            }
            Action::Render => {
                let (direct, cached, tile) = render_probe(&app.doc)?;
                got.cells = direct;
                got.cells_cached = cached;
                got.cells_tile = tile;
                got.live_after = app.visible()?;
            }
            Action::Probe => probe_data(&app.doc, &mut got)?,
            Action::Rapid => {
                for step in 0..3 {
                    let layer = [A, B, A][step];
                    let visible = !app.visible()?[layer];
                    let result = app.doc.set_layer_visible(app.ids[layer], visible);
                    if !matches!(result, LayerToggleResult::Changed { .. }) {
                        return Err(Failure::assert("layers/rapid-toggle", format!("{result:?}")));
                    }
                    let (direct, cached, tile) = render_probe(&app.doc)?;
                    got.rapid.push(direct);
                    got.rapid.push(cached);
                    got.rapid.push(tile);
                    got.rapid_gen.push(app.doc.layer_generation());
                }
                got.live_after = app.visible()?;
            }
            Action::Override { on_mask, off_mask, preserve_rb } => {
                let turn_on: Vec<LayerId> = (0..5usize).filter(|&l| on_mask & (1u8 << l) != 0).map(|l| app.ids[l]).collect();
                let turn_off: Vec<LayerId> = (0..5usize).filter(|&l| off_mask & (1u8 << l) != 0).map(|l| app.ids[l]).collect();
                let request = RenderRequest::page(0, SCALE);
                let bitmap = common::ok("layers/override", app.doc.render_with_layers(&request, &turn_on, &turn_off, preserve_rb, &CancelToken::new()))?;
                got.override_cells = sample(&bitmap);
                got.live_after = app.visible()?;
            }
        }
        app.mark();
        let (on, generation, is_default) = app.state()?;
        got.on = on;
        got.generation = generation;
        got.is_default = is_default;
        got.inv = app.inv();
        Ok(got)
    }

    fn observe(&self, app: &App, _ctx: &HostCtx) -> Option<Got> {
        Some(app.snapshot())
    }
}

// ---- The test ---------------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Pending {
    pub kind: String,
    pub on: Vec<bool>,
    pub generation: u64,
    pub is_default: bool,
    pub toggle: Option<String>,
    pub changed: Option<bool>,
    pub render: bool,
    pub probe: bool,
    pub rapid: Vec<(Vec<bool>, u64)>,
    pub override_on: Vec<bool>,
    pub override_render: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct LayersState {
    pub booted: bool,
    pub steps: u32,
    pub model: Model,
    pub pending: Option<Pending>,
}

pub struct LayersTest;

impl Test for LayersTest {
    type State = LayersState;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "layers".into(),
            description: Some("Layers: a synthetic /OCProperties with /P and /VE membership, a locked group, radio buttons, /AS, a nested /Order, SetOCGState links and an outline action; the state, the rendered cells, the text, the links and the annotations after every change".into()),
            max_steps: Some(MAX_STEPS as u32),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, LayersHost)
    }

    fn state(&self) -> LayersState {
        LayersState::default()
    }

    fn choices(&self, w: &World<'_, LayersState>) -> Vec<Choice<Action>> {
        if !w.state.booted {
            return vec![Choice::exact(Action::Boot)];
        }
        let mut c = Vec::new();
        for layer in 0..5u8 {
            let weight = if layer as usize == E { 12 } else { 6 };
            c.push(Choice::exact(Action::Toggle { layer, on: true }).weight(weight));
            c.push(Choice::exact(Action::Toggle { layer, on: false }).weight(weight));
        }
        c.push(Choice::generated("toggle", g::object([("Toggle", g::object([("layer", g::int(0, 4)), ("on", g::boolean())]))])).weight(8));
        c.push(Choice::exact(Action::Reset).weight(5));
        for which in 0..11u8 {
            c.push(Choice::exact(Action::Direct { which }).weight(2));
        }
        for tag in 0..10u8 {
            c.push(Choice::exact(Action::Link { tag }).weight(3));
        }
        c.push(Choice::exact(Action::Outline).weight(3));
        c.push(Choice::exact(Action::Probe).weight(6));
        c.push(Choice::exact(Action::Render).weight(7));
        c.push(Choice::exact(Action::Rapid).weight(3));
        for (on_mask, off_mask, preserve_rb) in [(0b10001u8, 0u8, true), (0b00100, 0, true), (0b00100, 0, false), (0, 0b01100, true), (0b00110, 0, false)] {
            c.push(Choice::exact(Action::Override { on_mask, off_mask, preserve_rb }).weight(3));
        }
        c
    }

    fn act(&self, w: &mut World<'_, LayersState>, action: Action) -> Result<(), Failure> {
        let mut model = w.state.model.clone();
        let mut pending = Pending { kind: action.kind().into(), ..Default::default() };
        match action {
            Action::Boot => w.state.booted = true,
            Action::Toggle { layer, on } => {
                let index = layer as usize;
                if index >= 5 {
                    pending.toggle = Some("not-found".into());
                    pending.changed = Some(false);
                } else {
                    let (name, changed) = match model.ui(index, on) {
                        Ui::Changed => ("changed", true),
                        Ui::Unchanged => ("unchanged", false),
                        Ui::Locked => ("locked", false),
                    };
                    pending.toggle = Some(name.into());
                    pending.changed = Some(changed);
                }
            }
            Action::Reset => pending.changed = Some(model.reset()),
            Action::Direct { which } => {
                let (spec, preserve) = direct_spec(which);
                pending.changed = Some(model.apply(&spec, preserve));
            }
            Action::Link { tag } => {
                let visible = tag != 9 || model.on[A];
                pending.changed = Some(if visible {
                    let (spec, preserve) = link_spec(tag as usize);
                    model.apply(&spec, preserve)
                } else {
                    false
                });
            }
            Action::Outline => pending.changed = Some(model.apply(&outline_spec(), true)),
            Action::Render => pending.render = true,
            Action::Probe => pending.probe = true,
            Action::Rapid => {
                for layer in [A, B, A] {
                    let visible = !model.on[layer];
                    let _ = model.ui(layer, visible);
                    pending.rapid.push((model.on.clone(), model.generation));
                }
            }
            Action::Override { on_mask, off_mask, preserve_rb } => {
                pending.override_on = override_model(on_mask, off_mask, preserve_rb).on;
                pending.override_render = true;
            }
        }
        pending.on = model.on.clone();
        pending.generation = model.generation;
        pending.is_default = model.is_default();
        w.state.model = model;
        w.state.pending = Some(pending);
        w.state.steps += 1;
        w.send(HOST, action);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, LayersState>, _sent: &Sent, reply: Value) -> Result<(), Failure> {
        let got: Got = serde_json::from_value(reply).map_err(|e| Failure::assert("layers/reply", e.to_string()))?;
        let pending = w.state.pending.take().ok_or_else(|| Failure::assert("layers/reply", "a reply arrived with no expectation"))?;
        expect_eq!("layers/state", got.on, pending.on);
        expect_eq!("layers/generation", got.generation, pending.generation);
        expect_eq!("layers/is-default", got.is_default, pending.is_default);
        if let Some(toggle) = &pending.toggle {
            expect_eq!("layers/toggle", got.toggle.as_deref(), Some(toggle.as_str()));
        }
        if let Some(changed) = pending.changed {
            expect_eq!("layers/changed", got.changed, Some(changed));
        }
        if pending.kind == "boot" {
            boot_checks(&got)?;
        }
        if pending.render {
            let want = cells_of(&pending.on);
            expect_eq!("layers/render", got.cells, want);
            expect_eq!("layers/render-cached", got.cells_cached, want);
            expect_eq!("layers/render-tile", got.cells_tile, want);
            expect_eq!("layers/render-live", got.live_after, pending.on);
            expect_eq!("layers/render-generation", got.generation, got.before_generation);
        }
        if pending.override_render {
            let want = cells_of(&pending.override_on);
            expect_eq!("layers/override", got.override_cells, want);
            expect_eq!("layers/override-untouched", got.live_after, pending.on);
            expect_eq!("layers/override-generation", got.generation, got.before_generation);
        }
        if pending.probe {
            probe_checks(&got, &pending.on)?;
        }
        for (step, (on, generation)) in pending.rapid.iter().enumerate() {
            let want = cells_of(on);
            for part in 0..3 {
                let index = step * 3 + part;
                expect_eq!("layers/rapid-render", got.rapid.get(index).cloned().unwrap_or_default(), want);
            }
            expect_eq!("layers/rapid-generation", got.rapid_gen.get(step).copied().unwrap_or(u64::MAX), *generation);
        }
        Ok(())
    }

    fn check(&self, w: &World<'_, LayersState>) -> Result<(), Failure> {
        let Some(value) = w.snapshot(HOST) else { return Ok(()) };
        let got: Got = serde_json::from_value(value.clone()).map_err(|e| Failure::assert("layers/snapshot", e.to_string()))?;
        for (name, ok) in [("layers/boot", got.inv.boot_ok), ("layers/generation", got.inv.gen_monotone), ("layers/is-default", got.inv.default_consistent), ("layers/fixture-build", got.inv.build_fast)] {
            if !ok {
                return Err(Failure::assert(name, format!("step {}, generation {}, state {:?}", w.state.steps, got.generation, got.on)));
            }
        }
        if w.state.booted {
            expect_eq!("layers/check-state", got.on, w.state.model.on);
            expect_eq!("layers/check-generation", got.generation, w.state.model.generation);
        }
        Ok(())
    }
}

fn boot_checks(got: &Got) -> Result<(), Failure> {
    let boot = &got.boot;
    expect_eq!("layers/boot-build-us", boot.build_us < 1000, true);
    expect_eq!("layers/boot-page", boot.page_px, vec![400, 400]);
    expect_eq!("layers/boot-page-count", boot.page_count, 1);
    expect_eq!("layers/boot-ocgs", (boot.has_ocgs, boot.has_layers), (true, true));
    expect_eq!("layers/boot-names", boot.main.names, NAMES.to_vec());
    expect_eq!("layers/boot-base", boot.main.base_state.as_str(), "on");
    expect_eq!("layers/boot-defaults", boot.main.default_on, DEFAULT_ON.to_vec());
    expect_eq!("layers/boot-locked", boot.main.locked, LOCKED.to_vec());
    expect_eq!("layers/boot-rb", boot.main.rb, rb_names());
    expect_eq!("layers/boot-usage", boot.main.usage_view, MAIN_USAGE.to_vec());
    expect_eq!("layers/boot-list-mode", boot.main.list_mode.as_str(), "allpages");
    expect_eq!("layers/boot-rows", boot.main.rows, MAIN_ROWS.to_vec());
    expect_eq!("layers/boot-links", boot.link_count, 10);
    expect_eq!("layers/boot-link-actions", boot.link_actions, (0..10).map(|tag| format!("set:{}", link_label(tag))).collect::<Vec<_>>());
    expect_eq!("layers/boot-link-next", boot.link_next.get(8).cloned().unwrap_or_default(), vec!["page:0".to_string()]);
    let outline = outline_label();
    expect_eq!("layers/boot-outline", boot.outline_action.as_deref(), Some(outline.as_str()));
    expect_eq!("layers/boot-annot", boot.annot_rect, vec![0.0, 100.0, 100.0, 200.0]);
    expect_eq!("layers/boot-config-count", boot.configs.len(), CONFIG_EXPECT.len());
    for (got_config, expect) in boot.configs.iter().zip(CONFIG_EXPECT.iter()) {
        expect_eq!("layers/config-name", got_config.name.as_str(), expect.name);
        expect_eq!("layers/config-base", got_config.base_state.as_str(), expect.base_state);
        expect_eq!("layers/config-defaults", got_config.default_on, expect.default_on.to_vec());
        expect_eq!("layers/config-locked", got_config.locked, expect.locked.to_vec());
        expect_eq!("layers/config-usage", got_config.usage_view, expect.usage.to_vec());
        expect_eq!("layers/config-rb", got_config.rb, if expect.rb { rb_names() } else { Vec::new() });
        expect_eq!("layers/config-rows", got_config.rows, expect.rows.to_vec());
        expect_eq!("layers/config-list-mode", got_config.list_mode.as_str(), expect.list_mode);
    }
    Ok(())
}

fn probe_checks(got: &Got, on: &[bool]) -> Result<(), Failure> {
    let mut want_links: Vec<String> = (0..9).map(|tag| format!("set:{}", link_label(tag))).collect();
    if on[A] {
        want_links.push(format!("set:{}", link_label(9)));
    }
    let text = got.text.as_str();
    expect_eq!("layers/text-alpha", text.contains("ALPHA"), on[A]);
    expect_eq!("layers/text-delta", text.contains("DELTA"), on[D]);
    expect_eq!("layers/text-nested", text.contains("NESTED"), on[A] && on[D]);
    expect_eq!("layers/links", got.links, want_links);
    expect_eq!("layers/link-next", got.link_next.get(8).cloned().unwrap_or_default(), vec!["page:0".to_string()]);
    expect_eq!("layers/annots", got.annots, usize::from(on[E]));
    expect_eq!("layers/annot-hit", got.annot_at, on[E]);
    Ok(())
}

fn rb_names() -> Vec<Vec<String>> {
    RB.iter().map(|group| group.iter().map(|&i| NAMES[i].to_string()).collect()).collect()
}

// ---- The `/D` fixtures' expectations ----------------------------------------------------------

const MAIN_ROWS: [&str; 7] = ["0|label|Layers|true", "1|group|Layer A|true", "2|group|Layer D|false", "1|group|Layer B|false", "0|label|Extras|true", "1|group|Layer C|false", "1|group|Layer E|false"];
const FLAT_ROWS: [&str; 5] = ["0|group|Layer A|false", "0|group|Layer B|false", "0|group|Layer C|false", "0|group|Layer D|false", "0|group|Layer E|false"];
const MAIN_USAGE: [Option<bool>; 5] = [None, None, None, None, Some(true)];
const NONE_USAGE: [Option<bool>; 5] = [None, None, None, None, None];

struct ConfigExpect {
    name: &'static str,
    base_state: &'static str,
    default_on: [bool; 5],
    locked: [bool; 5],
    usage: [Option<bool>; 5],
    rb: bool,
    rows: &'static [&'static str],
    list_mode: &'static str,
}

const CONFIG_EXPECT: [ConfigExpect; 5] = [
    ConfigExpect { name: "base-on", base_state: "on", default_on: [true, true, false, false, true], locked: [false, false, false, false, true], usage: MAIN_USAGE, rb: true, rows: &MAIN_ROWS, list_mode: "allpages" },
    ConfigExpect { name: "base-off", base_state: "off", default_on: [true, true, false, false, true], locked: [false, false, false, false, true], usage: MAIN_USAGE, rb: true, rows: &FLAT_ROWS, list_mode: "visiblepages" },
    ConfigExpect { name: "base-unchanged", base_state: "unchanged", default_on: [true, true, false, false, true], locked: [false, false, false, false, true], usage: NONE_USAGE, rb: false, rows: &FLAT_ROWS, list_mode: "allpages" },
    ConfigExpect { name: "as-off", base_state: "unchanged", default_on: [false, true, true, true, false], locked: [false, false, false, false, false], usage: [Some(false), None, Some(true), None, Some(false)], rb: true, rows: &FLAT_ROWS, list_mode: "allpages" },
    ConfigExpect { name: "flat-fallback", base_state: "on", default_on: [false, true, true, true, true], locked: [false, false, false, false, false], usage: NONE_USAGE, rb: false, rows: &FLAT_ROWS, list_mode: "allpages" },
];

// ---------------------------------------------------------------------------------------------

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(LayersTest)]
}