//! Local plugins, driven through the real confined engine, the native Instance transport and the
//! desktop app's plugin surface on Rune's headless Runtime: explicit enable, capability denial
//! with and without grants, script fuel and heap limits, runtime throws, invalid WGSL, a controls
//! flood, straight-alpha PNG surfaces, seeded pointer storms coalesced to the latest snapshot,
//! placement of a plugin signature through reader-ops' EditDoc and its undo, reload and close
//! while a worker is in flight, and the app's scoped storage across runs.
//!
//! --plant-bug (plugins-retain-authority) grants an omitted permission and skips revocation on
//! disable. Both the API and the app must detect the retained authority.

use crate::common;
use reader_desktop::app::App;
use reader_desktop::plugins as hp;
use reader_desktop::rune::{Env, Runtime};
use reader_ops::edit::sign::Ink;
use reader_ops::edit::{Op, annots};
use reader_plugins::{Capability, Control, Event, Fault, Frame, Instance, Package, Snapshot, Storage};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World, expect_eq};

const APP_HOST: &str = "plugins-app";
const API_HOST: &str = "plugins-api";
const BUG: &str = "plugins-retain-authority";
const WINDOW: (f32, f32) = (1180.0, 860.0);
const FRAME: f64 = 1.0 / 60.0;
const MAX_STEPS: usize = 12;
const TIMEOUT: Duration = Duration::from_secs(20);

const LIQUID: usize = 0;
const INSPECTOR: usize = 1;
const PROBE: usize = 2;
const FAULTS: usize = 3;
const BOMB: usize = 4;
const BAD_SHADER: usize = 5;
const DENY_STORAGE: usize = 6;
const PRIVATE: usize = 7;

const SHADER_OK: &str =
    "fn shade(h: f32, s: f32, d: f32, g: f32) -> f32 { return 0.46 + h * 0.45 + d * 0.28 + s * g * 1.2; }";
const SHADER_BAD: &str = "fn shade(h: f32, s: f32, d: f32, g: f32) -> f32 { loop { } }";

const PROBE_MANIFEST: &str = r#"api_version = 1
id = "tear-probe"
name = "Tear probe"
version = "1.0.0"
entry = "main.js"
capabilities = ["document.read", "document.edit", "ui.surface", "canvas.shader", "storage.local"]

[contributes]
signature_styles = ["tear-probe"]
"#;

const PROBE_SOURCE: &str = r#"const base = event.storage.runs || "0";
const n = +base + 1;
const doc = event.document ? event.document.pages : 0;
return {
  controls: [
    { kind: "label", text: "Runs " + n + " " + event.action },
    { kind: "label", text: "Doc " + doc },
    { kind: "button", id: "ping", label: "Ping" }
  ],
  canvas: { color: 0xffffff, radius: 1, gloss: 1, drip: 0 },
  edit: "signature",
  storage: { runs: "" + n, last: event.action }
};"#;

const FAULTS_MANIFEST: &str = r#"api_version = 1
id = "tear-faults"
name = "Tear faults"
version = "1.0.0"
entry = "main.js"
capabilities = ["storage.local"]
"#;

const FAULTS_SOURCE: &str = r#"if (event.action === "flood") {
  return { controls: [
    { kind: "label", text: "1" },
    { kind: "label", text: "2" },
    { kind: "label", text: "3" },
    { kind: "label", text: "4" },
    { kind: "label", text: "5" },
    { kind: "label", text: "6" },
    { kind: "label", text: "7" },
    { kind: "label", text: "8" },
    { kind: "label", text: "9" }
  ] };
}
if (event.action === "deny") {
  return { controls: [{ kind: "label", text: "hidden" }] };
}
if (event.action === "loop") {
  while (true) {}
}
if (event.action === "throw") {
  const missing = event.values.none;
  return { controls: missing.text };
}
return {};"#;

const BOMB_MANIFEST: &str = r#"api_version = 1
id = "tear-bomb"
name = "Tear bomb"
version = "1.0.0"
entry = "main.js"
capabilities = ["ui.surface"]
"#;

const BOMB_SOURCE: &str = "const a = new Array(1e9); return { controls: [] };";

const BAD_SHADER_MANIFEST: &str = r#"api_version = 1
id = "tear-bad-shader"
name = "Tear bad shader"
version = "1.0.0"
entry = "main.js"
capabilities = ["canvas.shader"]
"#;

const DENY_STORAGE_MANIFEST: &str = r#"api_version = 1
id = "tear-deny-storage"
name = "Tear deny storage"
version = "1.0.0"
entry = "main.js"
capabilities = ["ui.surface"]
"#;

const DENY_STORAGE_SOURCE: &str = r#"return { controls: [{ kind: "label", text: "ok" }], storage: { key: "value" } };"#;

const PRIVATE_MANIFEST: &str = r#"api_version = 1
id = "tear-private"
name = "Tear private"
version = "1.0.0"
entry = "main.js"
capabilities = ["ui.surface"]
"#;

const OUTPUT_MANIFEST: &str = r#"api_version = 1
id = "tear-output"
name = "Tear output"
version = "1.0.0"
entry = "main.js"
capabilities = ["output.text"]
"#;

const DENY_OUTPUT_MANIFEST: &str = r#"api_version = 1
id = "tear-deny-output"
name = "Tear deny output"
version = "1.0.0"
entry = "main.js"
capabilities = ["ui.surface"]
"#;

const PRIVATE_SOURCE: &str = r#"const hidden = event.document === null && event.storage === null;
return { controls: [{ kind: "label", text: hidden ? "hidden" : "leaked" }] };"#;

fn probe_package() -> Package {
    Package::new(PROBE_MANIFEST, PROBE_SOURCE, Some(SHADER_OK)).expect("probe package")
}

fn faults_package() -> Package {
    Package::new(FAULTS_MANIFEST, FAULTS_SOURCE, None).expect("faults package")
}

fn bomb_package() -> Package {
    Package::new(BOMB_MANIFEST, BOMB_SOURCE, None).expect("bomb package")
}

fn bad_shader_package() -> Package {
    Package::new(BAD_SHADER_MANIFEST, "return {};", Some(SHADER_BAD)).expect("bad shader package")
}

fn deny_storage_package() -> Package {
    Package::new(DENY_STORAGE_MANIFEST, DENY_STORAGE_SOURCE, None).expect("deny storage package")
}

fn private_package() -> Package {
    Package::new(PRIVATE_MANIFEST, PRIVATE_SOURCE, None).expect("private package")
}

fn inspector_package() -> Package {
    reader_plugins::bundled()
        .into_iter()
        .find(|p| p.manifest.id == "inspector")
        .expect("bundled inspector package")
}

fn deny_output_package() -> Package {
    Package::new(DENY_OUTPUT_MANIFEST, r#"return { output: "secret" };"#, None).expect("deny output package")
}

fn bad_output_type_package() -> Package {
    Package::new(OUTPUT_MANIFEST, "return { output: 7 };", None).expect("bad output type package")
}

fn oversize_output_package() -> Package {
    let source = format!(r#"return {{ output: "{}" }};"#, "x".repeat(5000));
    Package::new(OUTPUT_MANIFEST, &source, None).expect("oversize output package")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum ApiKind {
    Flow,
    DenyMissingGrant,
    DenyExtraGrant,
    Coalesce,
    Loop,
    Throw,
    Bomb,
    Shader,
    Flood,
    DenyUi,
    DenyStorage,
    DenyEdit,
    DenyCanvas,
    MalformedShader,
    Private,
    DropBusy,
    Inspector,
    RejectCamel,
    RejectUnknown,
    RejectDuplicate,
    RejectLegacyJson,
    ParseSelfContained,
    SelectionWithoutRead,
    DenyOutput,
    BadOutputType,
    OversizeOutput,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum Action {
    Enable { idx: u8 },
    Disable { idx: u8 },
    Reload { idx: u8 },
    RunProbe { cmd: u8 },
    RunInspector { which: u8 },
    RunFault { which: u8 },
    Change { value: u8 },
    Draw { idx: u8, points: u8 },
    Clear { idx: u8 },
    Place { idx: u8 },
    Undo,
    BusyReload { idx: u8 },
    BusyDisable { idx: u8 },
    CloseBusy,
    LeaveBusy { idx: u8 },
    InstallInvalid,
    Api { kind: ApiKind },
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct PngFact {
    dims: Option<(u32, u32)>,
    decoded: bool,
    matches: bool,
    semi_alpha: usize,
    straight_alpha: bool,
    nonzero_alpha: usize,
    rgba_len: usize,
    png_len: usize,
    signature: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct FrameFact {
    label: Option<String>,
    controls: usize,
    edit: bool,
    texture: Option<(u32, u32)>,
    png: PngFact,
    storage_runs: Option<String>,
    storage_last: Option<String>,
    output: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct ParsedFact {
    id: String,
    source: String,
    shader: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct ApiReport {
    start_fault: Option<Fault>,
    faults: Vec<Fault>,
    sticky: Option<Fault>,
    frames: Vec<FrameFact>,
    storage: Option<Storage>,
    poll_empty: Option<bool>,
    busy_after_submits: Option<bool>,
    schema_faults: Vec<(String, Option<Fault>)>,
    parsed: Option<ParsedFact>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum Reply {
    Ack,
    Draw(PngFact),
    Signature {
        got: bool,
        ink_image: bool,
        size: Option<[f32; 2]>,
        png: PngFact,
        placed: bool,
    },
    Install {
        error: bool,
    },
    Inspector {
        output: Option<String>,
    },
    Api(ApiReport),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct EntrySnap {
    enabled: bool,
    fault: Option<Fault>,
    strokes: usize,
    points: usize,
    label: Option<String>,
    pixels: Option<(u32, u32)>,
    texture: Option<(u32, u32)>,
    png: bool,
    values: BTreeMap<String, f64>,
    busy: bool,
    output: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct AppSnap {
    entries: Vec<EntrySnap>,
    placements: usize,
    history: usize,
    can_undo: bool,
    error: bool,
    tab: bool,
}

fn decode_png(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let mut reader = png::Decoder::new(std::io::Cursor::new(bytes)).read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        return None;
    }
    buf.truncate(info.buffer_size());
    Some((info.width, info.height, buf))
}

fn pixel_stats(rgba: &[u8]) -> (usize, usize, bool) {
    let mut semi_alpha = 0usize;
    let mut nonzero_alpha = 0usize;
    let mut straight_pixel = false;
    for px in rgba.chunks_exact(4) {
        let a = px[3];
        if a > 0 {
            nonzero_alpha += 1;
        }
        if a > 0 && a < 255 {
            semi_alpha += 1;
            let max = u32::from(px[0]).max(u32::from(px[1])).max(u32::from(px[2]));
            if max > u32::from(a) + 2 {
                straight_pixel = true;
            }
        }
    }
    (semi_alpha, nonzero_alpha, straight_pixel)
}

/// The texture's full RGBA preview and its cropped straight-alpha PNG: decode the PNG, check that
/// it is exactly the tight non-transparent bounds plus a 4 px margin of the full rgba, and check
/// the straight-alpha encoding on its semi-transparent edge pixels.
fn png_fact(rgba: &[u8], png: &[u8], source: Option<(u32, u32)>) -> PngFact {
    let signature = png.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]);
    let decoded = decode_png(png);
    let dims = decoded.as_ref().map(|(w, h, _)| (*w, *h));
    let matches = match (&decoded, source) {
        (Some((w, h, data)), Some((fw, fh))) => {
            let fw = fw as usize;
            let fh = fh as usize;
            if rgba.len() != fw * fh * 4 || *w == 0 || *h == 0 || *w as usize > fw || *h as usize > fh {
                false
            } else {
                let (mut min_x, mut min_y, mut max_x, mut max_y) = (fw, fh, 0usize, 0usize);
                let mut found = false;
                for y in 0..fh {
                    for x in 0..fw {
                        if rgba[(y * fw + x) * 4 + 3] != 0 {
                            found = true;
                            min_x = min_x.min(x);
                            max_x = max_x.max(x);
                            min_y = min_y.min(y);
                            max_y = max_y.max(y);
                        }
                    }
                }
                if !found {
                    false
                } else {
                    let x0 = min_x.saturating_sub(4);
                    let y0 = min_y.saturating_sub(4);
                    let x1 = (max_x + 4).min(fw - 1);
                    let y1 = (max_y + 4).min(fh - 1);
                    let cw = x1 - x0 + 1;
                    let ch = y1 - y0 + 1;
                    if *w as usize != cw || *h as usize != ch {
                        false
                    } else {
                        let mut crop = Vec::with_capacity(cw * ch * 4);
                        for y in y0..=y1 {
                            let start = (y * fw + x0) * 4;
                            crop.extend_from_slice(&rgba[start..start + cw * 4]);
                        }
                        data.as_slice() == crop.as_slice()
                    }
                }
            }
        }
        _ => false,
    };
    let stats = decoded.as_ref().map_or((0, 0, false), |(_, _, data)| pixel_stats(data));
    PngFact {
        dims,
        decoded: decoded.is_some(),
        matches,
        semi_alpha: stats.0,
        straight_alpha: stats.2,
        nonzero_alpha: stats.1,
        rgba_len: rgba.len(),
        png_len: png.len(),
        signature,
    }
}

fn signature_png_fact(png: &[u8]) -> PngFact {
    let signature = png.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]);
    let decoded = decode_png(png);
    let dims = decoded.as_ref().map(|(w, h, _)| (*w, *h));
    let stats = decoded.as_ref().map_or((0, 0, false), |(_, _, data)| pixel_stats(data));
    PngFact {
        dims,
        decoded: decoded.is_some(),
        matches: decoded.is_some(),
        semi_alpha: stats.0,
        straight_alpha: stats.2,
        nonzero_alpha: stats.1,
        png_len: png.len(),
        signature,
        ..PngFact::default()
    }
}

fn control_label(control: &Control) -> Option<String> {
    match control {
        Control::Label { text } => Some(text.clone()),
        Control::Slider { label, .. }
        | Control::Toggle { label, .. }
        | Control::Swatches { label, .. }
        | Control::Button { label, .. } => Some(label.clone()),
    }
}

fn snapshot_frame(frame: &Frame) -> FrameFact {
    let label = frame.controls.iter().find_map(control_label);
    let storage_runs = frame.storage.as_ref().and_then(|s| s.get("runs").cloned());
    let storage_last = frame.storage.as_ref().and_then(|s| s.get("last").cloned());
    let (texture, png) = match &frame.texture {
        Some(tex) => (
            Some((tex.width, tex.height)),
            png_fact(&tex.rgba, &tex.png, Some((tex.width, tex.height))),
        ),
        None => (None, PngFact::default()),
    };
    FrameFact {
        label,
        controls: frame.controls.len(),
        edit: frame.edit.is_some(),
        texture,
        png,
        storage_runs,
        storage_last,
        output: frame.output.clone(),
    }
}

fn document() -> Option<Snapshot> {
    Some(Snapshot {
        pages: 1,
        page: 1,
        width: 612.0,
        height: 792.0,
        title: "probe.pdf".into(),
        selection: String::new(),
    })
}

fn event(action: &str) -> Event {
    Event {
        action: action.into(),
        document: document(),
        ..Event::default()
    }
}

fn poll_instance(inst: &mut Instance) -> Result<Result<Frame, Fault>, Failure> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Some(result) = inst.poll() {
            return Ok(result);
        }
        if Instant::now() >= deadline {
            return Err(Failure::assert("api-timeout", "plugin instance did not answer"));
        }
        std::thread::yield_now();
    }
}

fn start_instance(package: &Package, grants: &[Capability]) -> Result<Result<Instance, Fault>, Failure> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match Instance::start(package.clone(), grants) {
            Ok(inst) => return Ok(Ok(inst)),
            Err(Fault::Unavailable) if Instant::now() < deadline => std::thread::yield_now(),
            Err(fault) => return Ok(Err(fault)),
        }
    }
}

fn submit_wait(inst: &mut Instance, event: Event) -> Result<Result<Frame, Fault>, Failure> {
    if let Err(fault) = inst.submit(event) {
        return Ok(Err(fault));
    }
    poll_instance(inst)
}

fn full_caps(package: &Package) -> Vec<Capability> {
    package.manifest.capabilities.clone()
}

fn schema_scenario(kind: ApiKind) -> ApiReport {
    let mut report = ApiReport::default();
    match kind {
        ApiKind::RejectCamel => {
            let top = r#"apiVersion = 1
id = "camel-top"
name = "Camel top"
version = "1.0.0"
entry = "main.js"
capabilities = []
"#;
            let contributes = r#"api_version = 1
id = "camel-style"
name = "Camel style"
version = "1.0.0"
entry = "main.js"
capabilities = ["ui.surface"]

[contributes]
signatureStyles = ["camel-style"]
"#;
            report
                .schema_faults
                .push(("top-apiVersion".into(), Package::new(top, "return {};", None).err()));
            report.schema_faults.push((
                "contributes-signatureStyles".into(),
                Package::new(contributes, "return {};", None).err(),
            ));
        }
        ApiKind::RejectUnknown => {
            let top = r#"api_version = 1
id = "unknown-top"
name = "Unknown top"
version = "1.0.0"
entry = "main.js"
capabilities = []
unknown_key = true
"#;
            let contributes = r#"api_version = 1
id = "unknown-contributes"
name = "Unknown contributes"
version = "1.0.0"
entry = "main.js"
capabilities = ["ui.surface"]

[contributes]
widgets = ["x"]
"#;
            report
                .schema_faults
                .push(("unknown-top".into(), Package::new(top, "return {};", None).err()));
            report.schema_faults.push((
                "unknown-contributes".into(),
                Package::new(contributes, "return {};", None).err(),
            ));
        }
        ApiKind::RejectDuplicate => {
            let across = r#"api_version = 1
id = "dupe-across"
name = "Dupe across"
version = "1.0.0"
entry = "main.js"
capabilities = ["document.read", "ui.surface"]

[contributes]
commands = ["same"]
panels = ["same"]
"#;
            let within = r#"api_version = 1
id = "dupe-within"
name = "Dupe within"
version = "1.0.0"
entry = "main.js"
capabilities = ["ui.surface"]

[contributes]
commands = ["same", "same"]
"#;
            report.schema_faults.push((
                "duplicate-across".into(),
                Package::new(across, "return {};", None).err(),
            ));
            report.schema_faults.push((
                "duplicate-within".into(),
                Package::new(within, "return {};", None).err(),
            ));
        }
        ApiKind::RejectLegacyJson => {
            let manifest = r#"{"apiVersion":1,"id":"legacy-json","name":"Legacy JSON","version":"1.0.0","entry":"main.js","capabilities":[],"contributes":{}}"#;
            let package = r#"{"manifest":{"apiVersion":1,"id":"legacy-json","name":"Legacy JSON","version":"1.0.0","entry":"main.js","capabilities":[],"contributes":{}},"source":"return {};"}"#;
            report.schema_faults.push((
                "new-legacy-json".into(),
                Package::new(manifest, "return {};", None).err(),
            ));
            report
                .schema_faults
                .push(("parse-legacy-json".into(), Package::parse(package.as_bytes()).err()));
        }
        ApiKind::ParseSelfContained => {
            let manifest_only = r#"api_version = 1
id = "tear-parsed"
name = "Tear parsed"
version = "1.0.0"
entry = "main.js"
capabilities = ["canvas.shader"]
"#;
            let valid = format!(
                r#"{manifest_only}source = "return {{}};"
shader = "{}"
"#,
                SHADER_OK
            );
            match Package::parse(valid.as_bytes()) {
                Ok(package) => {
                    report.parsed = Some(ParsedFact {
                        id: package.manifest.id,
                        source: package.source,
                        shader: package.shader,
                    });
                }
                Err(fault) => report.schema_faults.push(("parse-valid".into(), Some(fault))),
            }
            report.schema_faults.push((
                "parse-missing-source".into(),
                Package::parse(manifest_only.as_bytes()).err(),
            ));
            let unknown_root = format!("{manifest_only}source = \"return {{}};\"\nunknown_root = 1\n");
            report.schema_faults.push((
                "parse-unknown-root".into(),
                Package::parse(unknown_root.as_bytes()).err(),
            ));
            report.schema_faults.push((
                "new-manifest-only".into(),
                Package::new(&valid, "return {};", Some(SHADER_OK)).err(),
            ));
        }
        ApiKind::SelectionWithoutRead => {
            let missing = r#"api_version = 1
id = "selection-missing"
name = "Selection missing"
version = "1.0.0"
entry = "main.js"
capabilities = ["ui.surface"]

[contributes]
selection_actions = ["quote-selection"]
"#;
            let ready = r#"api_version = 1
id = "selection-ready"
name = "Selection ready"
version = "1.0.0"
entry = "main.js"
capabilities = ["document.read", "ui.surface"]

[contributes]
selection_actions = ["quote-selection"]
"#;
            report.schema_faults.push((
                "selection-without-read".into(),
                Package::new(missing, "return {};", None).err(),
            ));
            report.schema_faults.push((
                "selection-with-read".into(),
                Package::new(ready, "return {};", None).err(),
            ));
        }
        _ => {}
    }
    report
}

fn api_scenario(kind: ApiKind, bug: bool) -> Result<ApiReport, Failure> {
    let mut report = ApiReport::default();
    match kind {
        ApiKind::RejectCamel
        | ApiKind::RejectUnknown
        | ApiKind::RejectDuplicate
        | ApiKind::RejectLegacyJson
        | ApiKind::ParseSelfContained
        | ApiKind::SelectionWithoutRead => return Ok(schema_scenario(kind)),
        ApiKind::Flow => {
            let package = probe_package();
            let caps = full_caps(&package);
            let mut inst = match start_instance(&package, &caps)? {
                Ok(inst) => inst,
                Err(fault) => {
                    report.start_fault = Some(fault);
                    return Ok(report);
                }
            };
            match submit_wait(&mut inst, event("open"))? {
                Ok(frame) => report.frames.push(snapshot_frame(&frame)),
                Err(fault) => report.faults.push(fault),
            }
            let draw = Event {
                action: "draw".into(),
                values: BTreeMap::from([("tag".into(), 2.0)]),
                strokes: vec![vec![[0.2, 0.3], [0.4, 0.5], [0.6, 0.7]]],
                document: document(),
            };
            match submit_wait(&mut inst, draw)? {
                Ok(frame) => report.frames.push(snapshot_frame(&frame)),
                Err(fault) => report.faults.push(fault),
            }
            report.storage = Some(inst.storage().clone());
            report.poll_empty = Some(inst.poll().is_none());
            drop(inst);
        }
        ApiKind::DenyMissingGrant => {
            let package = probe_package();
            let mut caps = full_caps(&package);
            if !bug {
                caps.pop();
            }
            match start_instance(&package, &caps)? {
                Ok(_) => {}
                Err(fault) => report.start_fault = Some(fault),
            }
        }
        ApiKind::DenyExtraGrant => {
            let package = private_package();
            let mut caps = full_caps(&package);
            caps.push(Capability::StorageLocal);
            match start_instance(&package, &caps)? {
                Ok(_) => {}
                Err(fault) => report.start_fault = Some(fault),
            }
        }
        ApiKind::Coalesce => {
            let package = probe_package();
            let caps = full_caps(&package);
            let mut inst = match start_instance(&package, &caps)? {
                Ok(inst) => inst,
                Err(fault) => {
                    report.start_fault = Some(fault);
                    return Ok(report);
                }
            };
            match submit_wait(&mut inst, event("open"))? {
                Ok(frame) => report.frames.push(snapshot_frame(&frame)),
                Err(fault) => report.faults.push(fault),
            }
            let first = Event {
                action: "draw".into(),
                values: BTreeMap::new(),
                strokes: vec![vec![[0.2, 0.3], [0.3, 0.4]]],
                document: document(),
            };
            if let Err(fault) = inst.submit(first) {
                report.faults.push(fault);
            }
            for i in 0..4096 {
                let queued = if i == 4095 {
                    Event {
                        action: "pong".into(),
                        values: BTreeMap::new(),
                        strokes: vec![vec![[0.15, 0.25], [0.45, 0.55], [0.75, 0.35]]],
                        document: document(),
                    }
                } else {
                    Event {
                        action: "clear".into(),
                        values: BTreeMap::new(),
                        strokes: Vec::new(),
                        document: document(),
                    }
                };
                if let Err(fault) = inst.submit(queued) {
                    report.faults.push(fault);
                }
            }
            report.busy_after_submits = Some(inst.busy());
            for _ in 0..2 {
                match poll_instance(&mut inst)? {
                    Ok(frame) => report.frames.push(snapshot_frame(&frame)),
                    Err(fault) => report.faults.push(fault),
                }
            }
            report.storage = Some(inst.storage().clone());
            report.poll_empty = Some(inst.poll().is_none());
            drop(inst);
        }
        ApiKind::Loop | ApiKind::Throw | ApiKind::Flood | ApiKind::DenyUi => {
            let package = faults_package();
            let caps = full_caps(&package);
            let mut inst = match start_instance(&package, &caps)? {
                Ok(inst) => inst,
                Err(fault) => {
                    report.start_fault = Some(fault);
                    return Ok(report);
                }
            };
            match submit_wait(&mut inst, event("open"))? {
                Ok(frame) => report.frames.push(snapshot_frame(&frame)),
                Err(fault) => report.faults.push(fault),
            }
            let cmd = match kind {
                ApiKind::Loop => "loop",
                ApiKind::Throw => "throw",
                ApiKind::Flood => "flood",
                ApiKind::DenyUi => "deny",
                _ => unreachable!(),
            };
            match submit_wait(&mut inst, event(cmd))? {
                Ok(frame) => report.frames.push(snapshot_frame(&frame)),
                Err(fault) => report.faults.push(fault),
            }
            report.sticky = inst.submit(event("open")).err();
            report.poll_empty = Some(inst.poll().is_none());
            report.storage = Some(inst.storage().clone());
            drop(inst);
        }
        ApiKind::Bomb
        | ApiKind::Shader
        | ApiKind::MalformedShader
        | ApiKind::DenyEdit
        | ApiKind::DenyCanvas
        | ApiKind::DenyStorage
        | ApiKind::DenyOutput
        | ApiKind::BadOutputType
        | ApiKind::OversizeOutput => {
            let package = match kind {
                ApiKind::Bomb => bomb_package(),
                ApiKind::Shader => bad_shader_package(),
                ApiKind::DenyOutput => deny_output_package(),
                ApiKind::BadOutputType => bad_output_type_package(),
                ApiKind::OversizeOutput => oversize_output_package(),
                ApiKind::MalformedShader => {
                    let too_big = " ".repeat(reader_plugins::MAX_SHADER_BYTES + 1);
                    if !matches!(
                        Package::new(BAD_SHADER_MANIFEST, "return {};", Some(&too_big)),
                        Err(Fault::Limit)
                    ) {
                        return Err(Failure::assert("shader-size", "accepted oversized shader"));
                    }
                    Package {
                        shader: Some(format!("{SHADER_OK} @compute")),
                        ..bad_shader_package()
                    }
                }
                ApiKind::DenyEdit => Package {
                    source: "return {edit:'signature'};".into(),
                    ..private_package()
                },
                ApiKind::DenyCanvas => Package {
                    source: "return {canvas:{color:1,radius:1,gloss:1,drip:0}};".into(),
                    ..private_package()
                },
                _ => deny_storage_package(),
            };
            let mut inst = start_instance(&package, &full_caps(&package))?
                .map_err(|e| Failure::assert("api-start", e.to_string()))?;
            match submit_wait(&mut inst, event("open"))? {
                Ok(frame) => report.frames.push(snapshot_frame(&frame)),
                Err(fault) => report.faults.push(fault),
            }
            report.sticky = inst.submit(event("open")).err();
            report.poll_empty = Some(inst.poll().is_none());
            report.storage = Some(inst.storage().clone());
        }
        ApiKind::Private => {
            let package = private_package();
            let caps = full_caps(&package);
            let mut inst = match start_instance(&package, &caps)? {
                Ok(inst) => inst,
                Err(fault) => {
                    report.start_fault = Some(fault);
                    return Ok(report);
                }
            };
            match submit_wait(&mut inst, event("open"))? {
                Ok(frame) => report.frames.push(snapshot_frame(&frame)),
                Err(fault) => report.faults.push(fault),
            }
            report.storage = Some(inst.storage().clone());
            report.poll_empty = Some(inst.poll().is_none());
            drop(inst);
        }
        ApiKind::Inspector => {
            let package = inspector_package();
            let caps = full_caps(&package);
            let mut inst = match start_instance(&package, &caps)? {
                Ok(inst) => inst,
                Err(fault) => {
                    report.start_fault = Some(fault);
                    return Ok(report);
                }
            };
            let document = Snapshot {
                pages: 7,
                page: 3,
                width: 612.0,
                height: 792.0,
                title: "Field Notes.pdf".into(),
                selection: "Curious hedgehogs crossed the quiet meadow".into(),
            };
            for action in ["quote-selection", "export-summary"] {
                let event = Event {
                    action: action.into(),
                    document: Some(document.clone()),
                    ..Event::default()
                };
                match submit_wait(&mut inst, event)? {
                    Ok(frame) => report.frames.push(snapshot_frame(&frame)),
                    Err(fault) => report.faults.push(fault),
                }
            }
            report.storage = Some(inst.storage().clone());
            report.poll_empty = Some(inst.poll().is_none());
            drop(inst);
        }
        ApiKind::DropBusy => {
            let package = probe_package();
            let caps = full_caps(&package);
            let mut first = match start_instance(&package, &caps)? {
                Ok(inst) => inst,
                Err(fault) => {
                    report.start_fault = Some(fault);
                    return Ok(report);
                }
            };
            match submit_wait(&mut first, event("open"))? {
                Ok(_) => {}
                Err(fault) => report.faults.push(fault),
            }
            let draw = Event {
                action: "draw".into(),
                values: BTreeMap::new(),
                strokes: vec![vec![[0.25, 0.35], [0.55, 0.65]]],
                document: document(),
            };
            if let Err(fault) = first.submit(draw) {
                report.faults.push(fault);
            }
            report.busy_after_submits = Some(first.busy());
            drop(first);
            let mut recovered = match start_instance(&package, &caps)? {
                Ok(inst) => inst,
                Err(fault) => {
                    report.start_fault = Some(fault);
                    return Ok(report);
                }
            };
            match submit_wait(&mut recovered, event("open"))? {
                Ok(frame) => report.frames.push(snapshot_frame(&frame)),
                Err(fault) => report.faults.push(fault),
            }
            report.storage = Some(recovered.storage().clone());
            report.poll_empty = Some(recovered.poll().is_none());
            drop(recovered);
        }
    }
    Ok(report)
}

struct ApiHost;

impl Host for ApiHost {
    type App = ();
    type Action = Action;
    type Reply = Reply;
    type Snap = ();

    fn open(&self, _ctx: &HostCtx) -> Result<(), Failure> {
        Ok(())
    }

    fn act(&self, _app: &mut (), action: Action, ctx: &HostCtx) -> Result<Reply, Failure> {
        let Action::Api { kind } = action else {
            return Err(Failure::assert("api-host", "an app action reached the API host"));
        };
        Ok(Reply::Api(api_scenario(kind, ctx.bug.as_deref() == Some(BUG))?))
    }
}

type Rt = Runtime<App>;
type Job = Box<dyn FnOnce(&mut Rt) -> Result<Reply, String> + Send>;

enum Cmd {
    Run(Job, Sender<Result<Reply, String>>),
    Snap(Sender<AppSnap>),
    Close(Sender<()>),
}

struct AppRunner {
    tx: Sender<Cmd>,
    join: Option<std::thread::JoinHandle<()>>,
    bug: bool,
}

impl AppRunner {
    fn start(dir: PathBuf, bug: bool) -> Result<Self, Failure> {
        let pdf = dir.join("blank.pdf");
        std::fs::write(&pdf, common::pages_by_width(&[612]))
            .map_err(|e| Failure::assert("plugins/fixture", e.to_string()))?;
        let (tx, rx) = channel();
        let (ready, built) = channel();
        let join = std::thread::Builder::new()
            .name("plugins-app".into())
            .spawn(move || owner(pdf, rx, ready))
            .map_err(|e| Failure::assert("plugins-app/thread", e.to_string()))?;
        built
            .recv()
            .map_err(|_| Failure::assert("plugins-app/start", "app thread stopped"))?
            .map_err(|e| Failure::assert("plugins-app/start", e))?;
        Ok(Self {
            tx,
            join: Some(join),
            bug,
        })
    }

    fn run<F>(&self, f: F) -> Result<Reply, String>
    where
        F: FnOnce(&mut Rt) -> Result<Reply, String> + Send + 'static,
    {
        let (out, reply) = channel();
        self.tx
            .send(Cmd::Run(Box::new(f), out))
            .map_err(|_| "runtime closed".to_string())?;
        reply.recv().map_err(|_| "runtime stopped".to_string())?
    }

    fn snap(&self) -> Result<AppSnap, String> {
        let (out, reply) = channel();
        self.tx.send(Cmd::Snap(out)).map_err(|_| "runtime closed".to_string())?;
        reply.recv().map_err(|_| "runtime stopped".to_string())
    }
}

impl Drop for AppRunner {
    fn drop(&mut self) {
        if let Some(join) = self.join.take() {
            let (out, ack) = channel();
            let _ = self.tx.send(Cmd::Close(out));
            let _ = ack.recv();
            let _ = join.join();
        }
    }
}

fn owner(pdf: PathBuf, rx: Receiver<Cmd>, ready: Sender<Result<(), String>>) {
    reader_desktop::init_headless_process();
    let built: Result<Rt, String> = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<Rt, String> {
        let app = reader_desktop::build_headless_app(WINDOW);
        let mut rt = app.headless_runtime(WINDOW, Env::new(false, 1.0));
        rt.frame(FRAME);
        rt.state.open_path(pdf);
        wait_document(&mut rt)?;
        install_fixtures(&mut rt)?;
        Ok(rt)
    }))
    .unwrap_or_else(|_| Err("panic starting app".into()));
    let mut rt = match built {
        Ok(rt) => rt,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    if ready.send(Ok(())).is_err() {
        return;
    }
    while let Ok(cmd) = rx.recv() {
        match cmd {
            Cmd::Run(job, out) => {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(&mut rt)))
                    .unwrap_or_else(|_| Err("panic in step".into()));
                let _ = out.send(res);
            }
            Cmd::Snap(out) => {
                let _ = out.send(snapshot(&rt));
            }
            Cmd::Close(out) => {
                drop(rt);
                let _ = out.send(());
                return;
            }
        }
    }
}

fn wait_document(rt: &mut Rt) -> Result<(), String> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if rt.state.tab().and_then(|t| t.doc.as_ref()).is_some() {
            rt.invalidate();
            for _ in 0..3 {
                rt.frame(FRAME);
            }
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("document did not open".into());
        }
        rt.invalidate();
        rt.frame(FRAME);
        std::thread::yield_now();
    }
}

fn install_fixtures(rt: &mut Rt) -> Result<(), String> {
    let packages = [
        probe_package(),
        faults_package(),
        bomb_package(),
        bad_shader_package(),
        deny_storage_package(),
        private_package(),
    ];
    for package in packages {
        hp::install(&mut rt.state, Ok(package));
        if rt.state.plugins.error.is_some() {
            return Err("fixture package was rejected".into());
        }
    }
    if rt.state.plugins.entries.len() != 8 {
        return Err(format!("expected 8 entries, got {}", rt.state.plugins.entries.len()));
    }
    Ok(())
}

fn settle_plugins(rt: &mut Rt) -> Result<(), String> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if !rt.state.plugins.entries.iter().any(|e| e.busy()) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("plugin worker did not settle".into());
        }
        rt.frame(FRAME);
        std::thread::yield_now();
    }
}

fn gesture(rt: &mut Rt, idx: usize, points: u8) {
    let stroke_no = rt.state.plugins.entries.get(idx).map_or(0, |e| e.strokes.len());
    let count = points.max(1);
    for j in 0..count {
        let x = (0.08 + 0.1 * ((stroke_no % 3) as f32) + 0.12 * f32::from(j)).clamp(0.02, 0.98);
        let y = (0.25 + 0.08 * ((j % 3) as f32)).clamp(0.02, 0.98);
        hp::draw(&mut rt.state, idx, [x, y], j == 0);
    }
}

fn draw_fact(rt: &Rt, idx: usize) -> Result<PngFact, String> {
    let entry = rt.state.plugins.entries.get(idx).ok_or("missing plugin entry")?;
    let pixels = entry.pixels.as_ref().ok_or("no pixels after draw")?;
    let (w, h, rgba) = pixels
        .with_rgba(|w, h, b| (w, h, b.to_vec()))
        .ok_or("empty pixels after draw")?;
    let tex = entry
        .frame
        .as_ref()
        .and_then(|f| f.texture.as_ref())
        .ok_or("no texture after draw")?;
    let mut fact = png_fact(&rgba, &tex.png, Some((tex.width, tex.height)));
    if (w, h) != (tex.width, tex.height) {
        fact.matches = false;
    }
    Ok(fact)
}

fn snapshot(rt: &Rt) -> AppSnap {
    let entries = rt
        .state
        .plugins
        .entries
        .iter()
        .map(|e| EntrySnap {
            enabled: e.enabled,
            fault: e.fault,
            strokes: e.strokes.len(),
            points: e.strokes.iter().map(Vec::len).sum(),
            label: e.frame.as_ref().and_then(|f| f.controls.iter().find_map(control_label)),
            pixels: e.pixels.as_ref().map(|p| p.size()),
            texture: e
                .frame
                .as_ref()
                .and_then(|f| f.texture.as_ref())
                .map(|t| (t.width, t.height)),
            png: e
                .frame
                .as_ref()
                .and_then(|f| f.texture.as_ref())
                .is_some_and(|t| t.png.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10])),
            values: e.values.clone(),
            busy: e.busy(),
            output: e
                .frame
                .as_ref()
                .and_then(|f| f.output.as_ref())
                .is_some_and(|s| !s.is_empty()),
        })
        .collect();
    let (placements, history, can_undo) = match rt.state.tab().and_then(|t| t.edit.editor.as_ref()) {
        Some(ed) => {
            let stamps = annots::list(&ed.doc, 0)
                .map(|l| l.iter().filter(|a| a.subtype == "Stamp").count())
                .unwrap_or(0);
            (stamps, ed.doc.history().len(), ed.doc.can_undo())
        }
        None => (0, 0, false),
    };
    AppSnap {
        entries,
        placements,
        history,
        can_undo,
        error: rt.state.plugins.error.is_some(),
        tab: rt.state.tab().is_some(),
    }
}

fn apply_action(rt: &mut Rt, action: &Action, bug: bool) -> Result<Reply, String> {
    settle_plugins(rt)?;
    match action {
        Action::Enable { idx } => {
            hp::enable(&mut rt.state, usize::from(*idx));
            Ok(Reply::Ack)
        }
        Action::Disable { idx } => {
            let i = usize::from(*idx);
            if !bug {
                hp::disable(&mut rt.state, i);
            }
            Ok(Reply::Ack)
        }
        Action::Reload { idx } => {
            hp::reload(&mut rt.state, usize::from(*idx));
            Ok(Reply::Ack)
        }
        Action::RunProbe { cmd } => {
            let name = if *cmd == 0 { "ping" } else { "gloss" };
            hp::run(&mut rt.state, PROBE, name);
            Ok(Reply::Ack)
        }
        Action::RunInspector { which } => {
            let name = if *which == 0 {
                "quote-selection"
            } else {
                "export-summary"
            };
            hp::run(&mut rt.state, INSPECTOR, name);
            settle_plugins(rt)?;
            let output = rt
                .state
                .plugins
                .entries
                .get(INSPECTOR)
                .and_then(|e| e.frame.as_ref())
                .and_then(|f| f.output.clone());
            Ok(Reply::Inspector { output })
        }
        Action::RunFault { which } => {
            let name = match which {
                0 => "loop",
                1 => "throw",
                2 => "flood",
                _ => "deny",
            };
            hp::run(&mut rt.state, FAULTS, name);
            Ok(Reply::Ack)
        }
        Action::Change { value } => {
            hp::change(&mut rt.state, PROBE, "gloss".into(), f64::from(*value));
            Ok(Reply::Ack)
        }
        Action::Draw { idx, points } => {
            let i = usize::from(*idx);
            gesture(rt, i, *points);
            settle_plugins(rt)?;
            Ok(Reply::Draw(draw_fact(rt, i)?))
        }
        Action::Clear { idx } => {
            hp::clear(&mut rt.state, usize::from(*idx));
            Ok(Reply::Ack)
        }
        Action::Place { idx } => {
            let i = usize::from(*idx);
            let Some(sig) = hp::signature(&rt.state, i) else {
                return Ok(Reply::Signature {
                    got: false,
                    ink_image: false,
                    size: None,
                    png: PngFact::default(),
                    placed: false,
                });
            };
            let (ink_image, size, png) = match &sig.ink {
                Ink::Image { png } => (true, Some(sig.size), signature_png_fact(png)),
                _ => (false, Some(sig.size), PngFact::default()),
            };
            let (id, date) = annots::stamp();
            let placed = reader_desktop::edit::apply(
                &mut rt.state,
                Op::AddSignature {
                    page: 0,
                    rect: [120.0, 160.0, 240.0, 210.0],
                    sig,
                    id,
                    date,
                },
            )
            .is_some();
            Ok(Reply::Signature {
                got: true,
                ink_image,
                size,
                png,
                placed,
            })
        }
        Action::Undo => {
            reader_desktop::edit::undo(&mut rt.state);
            Ok(Reply::Ack)
        }
        Action::BusyReload { idx } => {
            let i = usize::from(*idx);
            gesture(rt, i, 1);
            hp::reload(&mut rt.state, i);
            settle_plugins(rt)?;
            Ok(Reply::Ack)
        }
        Action::BusyDisable { idx } => {
            let i = usize::from(*idx);
            gesture(rt, i, 1);
            if !bug {
                hp::disable(&mut rt.state, i);
            }
            settle_plugins(rt)?;
            Ok(Reply::Ack)
        }
        Action::CloseBusy => {
            let path = rt.state.tab().ok_or("missing tab")?.path.clone();
            gesture(rt, LIQUID, 5);
            rt.state.close_tab(0);
            rt.invalidate();
            rt.frame(FRAME);
            settle_plugins(rt)?;
            if rt.state.tab().is_some()
                || rt.state.plugins.entries.iter().any(|e| {
                    e.pixels.is_some()
                        || !e.strokes.is_empty()
                        || e.frame.as_ref().is_some_and(|f| f.texture.is_some())
                        || (e.enabled && e.frame.is_none())
                })
            {
                return Err("stale document pixels or missing controls after close".into());
            }
            rt.state.open_path(path);
            wait_document(rt)?;
            settle_plugins(rt)?;
            Ok(Reply::Ack)
        }
        Action::LeaveBusy { idx } => {
            gesture(rt, usize::from(*idx), 1);
            Ok(Reply::Ack)
        }
        Action::InstallInvalid => {
            let bad = Package::new("{not json", "return {};", None);
            hp::install(&mut rt.state, bad);
            Ok(Reply::Install {
                error: rt.state.plugins.error.is_some(),
            })
        }
        Action::Api { .. } => Err("api action reached the app host".into()),
    }
}

struct AppHost;

impl Host for AppHost {
    type App = AppRunner;
    type Action = Action;
    type Reply = Reply;
    type Snap = AppSnap;

    fn open(&self, ctx: &HostCtx) -> Result<AppRunner, Failure> {
        let dir = common::trial_dir(ctx, "plugins")?;
        AppRunner::start(dir, ctx.bug.as_deref() == Some(BUG))
    }

    fn act(&self, app: &mut AppRunner, action: Action, _ctx: &HostCtx) -> Result<Reply, Failure> {
        let bug = app.bug;
        let leave_busy = matches!(&action, Action::LeaveBusy { .. });
        app.run(move |rt| {
            let reply = apply_action(rt, &action, bug)?;
            if !leave_busy {
                settle_plugins(rt)?;
            }
            Ok(reply)
        })
        .map_err(|e| Failure::assert(APP_HOST, e))
    }

    fn observe(&self, app: &AppRunner, _ctx: &HostCtx) -> Option<AppSnap> {
        app.snap().ok()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Pending {
    probe: bool,
    action: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct EntryM {
    enabled: bool,
    fault: Option<Fault>,
    strokes: usize,
    points: usize,
    label: Option<String>,
    pixels: bool,
    values: BTreeMap<String, f64>,
    busy: bool,
    pending: Option<Pending>,
    runs: u32,
    output: bool,
}

impl EntryM {
    fn off() -> Self {
        Self {
            enabled: false,
            fault: None,
            strokes: 0,
            points: 0,
            label: None,
            pixels: false,
            values: BTreeMap::new(),
            busy: false,
            pending: None,
            runs: 0,
            output: false,
        }
    }

    fn reset(&mut self) {
        self.enabled = false;
        self.fault = None;
        self.strokes = 0;
        self.points = 0;
        self.label = None;
        self.pixels = false;
        self.values.clear();
        self.busy = false;
        self.pending = None;
        self.output = false;
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Model {
    entries: Vec<EntryM>,
    placements: usize,
    history: usize,
    can_undo: bool,
    error: bool,
}

impl Model {
    fn initial() -> Self {
        Self {
            entries: (0..8).map(|_| EntryM::off()).collect(),
            placements: 0,
            history: 0,
            can_undo: false,
            error: false,
        }
    }

    fn finish_busy(&mut self) {
        for entry in &mut self.entries {
            if entry.busy {
                entry.busy = false;
                if let Some(pending) = entry.pending.take() {
                    if pending.probe {
                        entry.runs += 1;
                        entry.label = Some(format!("Runs {} {}", entry.runs, pending.action));
                    }
                    if entry.strokes > 0 {
                        entry.pixels = true;
                    }
                }
            }
        }
    }

    fn open_entry(&mut self, idx: usize) {
        let entry = &mut self.entries[idx];
        entry.enabled = true;
        entry.fault = None;
        entry.strokes = 0;
        entry.points = 0;
        entry.label = None;
        entry.pixels = false;
        entry.values.clear();
        entry.busy = false;
        entry.pending = None;
        entry.output = false;
        match idx {
            LIQUID => entry.label = Some("Liquid ink".to_owned()),
            INSPECTOR => entry.label = Some("Document".to_owned()),
            PROBE => {
                entry.runs += 1;
                entry.label = Some(format!("Runs {} open", entry.runs));
            }
            FAULTS => {}
            BOMB => {
                entry.enabled = false;
                entry.fault = Some(Fault::Limit);
            }
            BAD_SHADER => {
                entry.enabled = false;
                entry.fault = Some(Fault::Shader);
            }
            DENY_STORAGE => {
                entry.enabled = false;
                entry.fault = Some(Fault::Denied);
            }
            PRIVATE => entry.label = Some("hidden".to_owned()),
            _ => {}
        }
    }

    fn disable_entry(&mut self, idx: usize) {
        self.entries[idx].reset();
    }
}

fn forbidden_text_char(c: char) -> bool {
    matches!(
        c as u32,
        0x00..=0x1F
            | 0x7F..=0x9F
            | 0x061C
            | 0x180E
            | 0x200B..=0x200F
            | 0x2028..=0x202E
            | 0x2060..=0x206F
            | 0xFEFF
    )
}

fn check_output(name: &str, output: &Option<String>) -> Result<String, Failure> {
    let Some(text) = output else {
        return Err(Failure::assert(format!("{name}-present"), "missing output"));
    };
    if text.is_empty() || text.len() > 4096 {
        return Err(Failure::assert(
            format!("{name}-bounded"),
            format!("output length {} is outside 1..=4096", text.len()),
        ));
    }
    if text.chars().any(forbidden_text_char) {
        return Err(Failure::assert(
            format!("{name}-plain"),
            "output contains a control or bidi character",
        ));
    }
    Ok(text.clone())
}

fn check_schema(name: &str, report: &ApiReport, expected: &[(&str, Option<Fault>)]) -> Result<(), Failure> {
    expect_eq!(&format!("{name}-count"), report.schema_faults.len(), expected.len());
    for (i, ((got_name, got_fault), (want_name, want_fault))) in
        report.schema_faults.iter().zip(expected.iter()).enumerate()
    {
        expect_eq!(&format!("{name}-{i}-name"), got_name.as_str(), *want_name);
        expect_eq!(&format!("{name}-{i}-fault"), *got_fault, *want_fault);
    }
    Ok(())
}

fn check_dims(name: &str, fact: &PngFact) -> Result<(), Failure> {
    let Some((w, h)) = fact.dims else {
        return Err(Failure::assert(format!("{name}-dims"), "PNG did not decode"));
    };
    if w == 0 || h == 0 || w > 896 || h > 320 {
        return Err(Failure::assert(
            format!("{name}-dims"),
            format!("PNG dimensions {w}x{h} are out of bounds"),
        ));
    }
    Ok(())
}

fn check_png(name: &str, fact: &PngFact) -> Result<(), Failure> {
    expect_eq!(&format!("{name}-decoded"), fact.decoded, true);
    expect_eq!(&format!("{name}-signature"), fact.signature, true);
    check_dims(name, fact)?;
    expect_eq!(&format!("{name}-matches"), fact.matches, true);
    expect_eq!(&format!("{name}-rgba-len"), fact.rgba_len, 896 * 320 * 4);
    if fact.png_len <= 32 {
        return Err(Failure::assert(
            format!("{name}-png-len"),
            format!("PNG is empty or tiny ({})", fact.png_len),
        ));
    }
    if fact.semi_alpha == 0 {
        return Err(Failure::assert(
            format!("{name}-semi-alpha"),
            "PNG has no antialiased pixels",
        ));
    }
    if !fact.straight_alpha {
        return Err(Failure::assert(
            format!("{name}-straight-alpha"),
            "semi-transparent pixels look premultiplied",
        ));
    }
    if fact.nonzero_alpha == 0 {
        return Err(Failure::assert(
            format!("{name}-nonzero-alpha"),
            "PNG is fully transparent",
        ));
    }
    Ok(())
}

fn check_signature_png(name: &str, fact: &PngFact) -> Result<(), Failure> {
    expect_eq!(&format!("{name}-decoded"), fact.decoded, true);
    expect_eq!(&format!("{name}-signature"), fact.signature, true);
    check_dims(name, fact)?;
    expect_eq!(&format!("{name}-matches"), fact.matches, true);
    if fact.png_len <= 32 {
        return Err(Failure::assert(
            format!("{name}-png-len"),
            format!("signature PNG is empty or tiny ({})", fact.png_len),
        ));
    }
    if fact.semi_alpha == 0 {
        return Err(Failure::assert(
            format!("{name}-semi-alpha"),
            "signature PNG has no antialiased pixels",
        ));
    }
    if !fact.straight_alpha {
        return Err(Failure::assert(
            format!("{name}-straight-alpha"),
            "signature PNG's semi-transparent pixels look premultiplied",
        ));
    }
    if fact.nonzero_alpha == 0 {
        return Err(Failure::assert(
            format!("{name}-nonzero-alpha"),
            "signature PNG is fully transparent",
        ));
    }
    Ok(())
}

fn expected_storage(runs: &str, last: &str) -> Storage {
    BTreeMap::from([
        ("runs".to_string(), runs.to_string()),
        ("last".to_string(), last.to_string()),
    ])
}

fn single_fault(name: &str, report: &ApiReport, fault: Fault, expect_frame: bool) -> Result<(), Failure> {
    expect_eq!(&format!("{name}-start"), report.start_fault, None::<Fault>);
    expect_eq!(&format!("{name}-faults"), report.faults.clone(), vec![fault]);
    expect_eq!(&format!("{name}-sticky"), report.sticky, Some(fault));
    expect_eq!(&format!("{name}-empty-poll"), report.poll_empty, Some(true));
    if expect_frame {
        expect_eq!(&format!("{name}-frames"), report.frames.len(), 1);
        let frame = &report.frames[0];
        expect_eq!(&format!("{name}-label"), frame.label.clone(), None::<String>);
        expect_eq!(&format!("{name}-controls"), frame.controls, 0);
        expect_eq!(&format!("{name}-texture"), frame.texture, None::<(u32, u32)>);
    } else {
        expect_eq!(&format!("{name}-frames"), report.frames.len(), 0);
    }
    Ok(())
}

fn check_api(kind: ApiKind, report: &ApiReport) -> Result<(), Failure> {
    match kind {
        ApiKind::Flow => {
            expect_eq!("api-flow-start", report.start_fault, None::<Fault>);
            expect_eq!("api-flow-faults", report.faults.clone(), Vec::<Fault>::new());
            expect_eq!("api-flow-frames", report.frames.len(), 2);
            let open = &report.frames[0];
            expect_eq!(
                "api-flow-open-label",
                open.label.clone(),
                Some("Runs 1 open".to_owned())
            );
            expect_eq!("api-flow-open-runs", open.storage_runs.clone(), Some("1".to_owned()));
            expect_eq!("api-flow-open-last", open.storage_last.clone(), Some("open".to_owned()));
            expect_eq!("api-flow-open-texture", open.texture, None::<(u32, u32)>);
            let draw = &report.frames[1];
            expect_eq!(
                "api-flow-draw-label",
                draw.label.clone(),
                Some("Runs 2 draw".to_owned())
            );
            expect_eq!("api-flow-draw-runs", draw.storage_runs.clone(), Some("2".to_owned()));
            expect_eq!("api-flow-draw-last", draw.storage_last.clone(), Some("draw".to_owned()));
            expect_eq!("api-flow-draw-texture", draw.texture, Some((896, 320)));
            expect_eq!("api-flow-draw-edit", draw.edit, true);
            check_png("api-flow-draw", &draw.png)?;
            expect_eq!(
                "api-flow-storage",
                report.storage.clone(),
                Some(expected_storage("2", "draw"))
            );
            expect_eq!("api-flow-empty-poll", report.poll_empty, Some(true));
        }
        ApiKind::DenyMissingGrant | ApiKind::DenyExtraGrant => {
            expect_eq!("api-deny-grants-start", report.start_fault, Some(Fault::Denied));
            expect_eq!("api-deny-grants-frames", report.frames.len(), 0);
        }
        ApiKind::Coalesce => {
            expect_eq!("api-coalesce-start", report.start_fault, None::<Fault>);
            expect_eq!("api-coalesce-faults", report.faults.clone(), Vec::<Fault>::new());
            expect_eq!("api-coalesce-busy", report.busy_after_submits, Some(true));
            expect_eq!("api-coalesce-frames", report.frames.len(), 3);
            let labels: Vec<Option<String>> = report.frames.iter().map(|f| f.label.clone()).collect();
            expect_eq!(
                "api-coalesce-labels",
                labels,
                vec![
                    Some("Runs 1 open".to_owned()),
                    Some("Runs 2 draw".to_owned()),
                    Some("Runs 3 pong".to_owned())
                ]
            );
            expect_eq!(
                "api-coalesce-open-texture",
                report.frames[0].texture,
                None::<(u32, u32)>
            );
            expect_eq!("api-coalesce-first-texture", report.frames[1].texture, Some((896, 320)));
            expect_eq!("api-coalesce-last-texture", report.frames[2].texture, Some((896, 320)));
            check_png("api-coalesce-first", &report.frames[1].png)?;
            check_png("api-coalesce-last", &report.frames[2].png)?;
            expect_eq!(
                "api-coalesce-storage",
                report.storage.clone(),
                Some(expected_storage("3", "pong"))
            );
            expect_eq!("api-coalesce-empty-poll", report.poll_empty, Some(true));
        }
        ApiKind::Loop => single_fault("api-loop", report, Fault::Limit, true)?,
        ApiKind::Throw => single_fault("api-throw", report, Fault::Script, true)?,
        ApiKind::Flood => single_fault("api-flood", report, Fault::Limit, true)?,
        ApiKind::DenyUi => single_fault("api-deny-ui", report, Fault::Denied, true)?,
        ApiKind::Bomb => single_fault("api-bomb", report, Fault::Limit, false)?,
        ApiKind::Shader | ApiKind::MalformedShader => single_fault("api-shader", report, Fault::Shader, false)?,
        ApiKind::DenyEdit | ApiKind::DenyCanvas | ApiKind::DenyStorage => {
            single_fault("api-deny-storage", report, Fault::Denied, false)?
        }
        ApiKind::Private => {
            expect_eq!("api-private-start", report.start_fault, None::<Fault>);
            expect_eq!("api-private-faults", report.faults.clone(), Vec::<Fault>::new());
            expect_eq!("api-private-frames", report.frames.len(), 1);
            expect_eq!(
                "api-private-label",
                report.frames[0].label.clone(),
                Some("hidden".to_owned())
            );
            expect_eq!("api-private-controls", report.frames[0].controls, 1);
            expect_eq!("api-private-texture", report.frames[0].texture, None::<(u32, u32)>);
            expect_eq!("api-private-storage", report.storage.clone(), Some(Storage::new()));
        }
        ApiKind::DropBusy => {
            expect_eq!("api-drop-start", report.start_fault, None::<Fault>);
            expect_eq!("api-drop-faults", report.faults.clone(), Vec::<Fault>::new());
            expect_eq!("api-drop-busy", report.busy_after_submits, Some(true));
            expect_eq!("api-drop-frames", report.frames.len(), 1);
            expect_eq!(
                "api-drop-label",
                report.frames[0].label.clone(),
                Some("Runs 1 open".to_owned())
            );
            expect_eq!(
                "api-drop-runs",
                report.frames[0].storage_runs.clone(),
                Some("1".to_owned())
            );
            expect_eq!(
                "api-drop-last",
                report.frames[0].storage_last.clone(),
                Some("open".to_owned())
            );
            expect_eq!(
                "api-drop-storage",
                report.storage.clone(),
                Some(expected_storage("1", "open"))
            );
            expect_eq!("api-drop-empty-poll", report.poll_empty, Some(true));
        }
        ApiKind::Inspector => {
            expect_eq!("api-inspector-start", report.start_fault, None::<Fault>);
            expect_eq!("api-inspector-faults", report.faults.clone(), Vec::<Fault>::new());
            expect_eq!("api-inspector-frames", report.frames.len(), 2);
            expect_eq!("api-inspector-empty-poll", report.poll_empty, Some(true));
            let quote = check_output("api-inspector-quote", &report.frames[0].output)?;
            if !quote.contains("Curious hedgehogs crossed the quiet meadow")
                || !quote.contains("Field Notes.pdf")
                || !quote.contains('3')
            {
                return Err(Failure::assert(
                    "api-inspector-quote-content",
                    format!("quote lacked selected excerpt, title or page: {quote:?}"),
                ));
            }
            let export = check_output("api-inspector-export", &report.frames[1].output)?;
            if !export.contains("Field Notes.pdf") || !export.contains('7') {
                return Err(Failure::assert(
                    "api-inspector-export-content",
                    format!("export lacked title or page count: {export:?}"),
                ));
            }
            if quote == export {
                return Err(Failure::assert(
                    "api-inspector-distinct",
                    "quote-selection and export-summary returned the same output",
                ));
            }
        }
        ApiKind::RejectCamel => check_schema(
            "api-reject-camel",
            report,
            &[
                ("top-apiVersion", Some(Fault::Package)),
                ("contributes-signatureStyles", Some(Fault::Package)),
            ],
        )?,
        ApiKind::RejectUnknown => check_schema(
            "api-reject-unknown",
            report,
            &[
                ("unknown-top", Some(Fault::Package)),
                ("unknown-contributes", Some(Fault::Package)),
            ],
        )?,
        ApiKind::RejectDuplicate => check_schema(
            "api-reject-duplicate",
            report,
            &[
                ("duplicate-across", Some(Fault::Package)),
                ("duplicate-within", Some(Fault::Package)),
            ],
        )?,
        ApiKind::RejectLegacyJson => check_schema(
            "api-reject-legacy-json",
            report,
            &[
                ("new-legacy-json", Some(Fault::Package)),
                ("parse-legacy-json", Some(Fault::Package)),
            ],
        )?,
        ApiKind::ParseSelfContained => {
            check_schema(
                "api-parse-self-contained",
                report,
                &[
                    ("parse-missing-source", Some(Fault::Package)),
                    ("parse-unknown-root", Some(Fault::Package)),
                    ("new-manifest-only", Some(Fault::Package)),
                ],
            )?;
            expect_eq!(
                "api-parse-fact",
                report.parsed.clone(),
                Some(ParsedFact {
                    id: "tear-parsed".into(),
                    source: "return {};".into(),
                    shader: Some(SHADER_OK.into()),
                })
            );
        }
        ApiKind::SelectionWithoutRead => check_schema(
            "api-selection-without-read",
            report,
            &[
                ("selection-without-read", Some(Fault::Denied)),
                ("selection-with-read", None),
            ],
        )?,
        ApiKind::DenyOutput => single_fault("api-deny-output", report, Fault::Denied, false)?,
        ApiKind::BadOutputType => single_fault("api-bad-output-type", report, Fault::Protocol, false)?,
        ApiKind::OversizeOutput => single_fault("api-oversize-output", report, Fault::Limit, false)?,
    }
    Ok(())
}

struct Plugins;

impl Test for Plugins {
    type State = Model;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
      id: "plugins".into(),
      description: Some(
        "Confined local plugins: Instance transport, capability denial, limits, shader faults, coalesced storms, alpha PNG surfaces, signature placement and undo, reload and close while busy"
          .into(),
      ),
      max_steps: Some(MAX_STEPS as u32),
      bug: Some(BUG.into()),
      ..Default::default()
    }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(APP_HOST, AppHost).host(API_HOST, ApiHost)
    }

    fn state(&self) -> Model {
        Model::initial()
    }

    fn choices(&self, w: &World<'_, Model>) -> Vec<Choice<Action>> {
        let s = &*w.state;
        let mut out = Vec::new();
        let enable_weights = [3u32, 1, 8, 3, 2, 2, 2, 2];
        for idx in 0..s.entries.len() {
            out.push(Choice::exact(Action::Enable { idx: idx as u8 }).weight(enable_weights[idx]));
        }
        for idx in 0..s.entries.len() {
            let entry = &s.entries[idx];
            if entry.enabled {
                out.push(Choice::exact(Action::Disable { idx: idx as u8 }).weight(if idx == PROBE { 4 } else { 2 }));
            } else if entry.fault.is_some() {
                out.push(Choice::exact(Action::Disable { idx: idx as u8 }).weight(2));
            }
            if entry.enabled || entry.fault.is_some() {
                let weight = if entry.fault.is_some() {
                    3
                } else if idx == PROBE {
                    2
                } else {
                    1
                };
                out.push(Choice::exact(Action::Reload { idx: idx as u8 }).weight(weight));
            }
        }
        if s.entries[PROBE].enabled {
            out.push(Choice::exact(Action::RunProbe { cmd: 0 }).weight(2));
            out.push(Choice::exact(Action::RunProbe { cmd: 1 }).weight(1));
            out.push(Choice::exact(Action::Change { value: 0 }).weight(1));
            out.push(Choice::exact(Action::Change { value: 1 }).weight(1));
        }
        if s.entries[INSPECTOR].enabled && s.entries[INSPECTOR].fault.is_none() && !s.entries[INSPECTOR].busy {
            out.push(Choice::exact(Action::RunInspector { which: 0 }).weight(2));
            out.push(Choice::exact(Action::RunInspector { which: 1 }).weight(3));
        }
        if s.entries[FAULTS].enabled {
            for which in 0..4u8 {
                out.push(Choice::exact(Action::RunFault { which }).weight(1));
            }
        }
        for idx in [LIQUID, PROBE] {
            let entry = &s.entries[idx];
            if entry.enabled && entry.fault.is_none() {
                if entry.strokes < 3 && entry.points < 900 {
                    let weight = if idx == PROBE { 4 } else { 3 };
                    out.push(
                        Choice::exact(Action::Draw {
                            idx: idx as u8,
                            points: 1,
                        })
                        .weight(weight),
                    );
                    out.push(
                        Choice::exact(Action::Draw {
                            idx: idx as u8,
                            points: 5,
                        })
                        .weight(weight),
                    );
                }
                out.push(Choice::exact(Action::Clear { idx: idx as u8 }).weight(2));
                if !entry.busy {
                    out.push(
                        Choice::exact(Action::BusyReload { idx: idx as u8 }).weight(if idx == PROBE { 2 } else { 1 }),
                    );
                    out.push(Choice::exact(Action::BusyDisable { idx: idx as u8 }).weight(1));
                    out.push(Choice::exact(Action::LeaveBusy { idx: idx as u8 }).weight(1));
                    if entry.strokes > 0 {
                        out.push(Choice::exact(Action::Place { idx: idx as u8 }).weight(if idx == PROBE {
                            5
                        } else {
                            4
                        }));
                    }
                }
            }
        }
        if !s.can_undo && s.entries[LIQUID].enabled {
            out.push(Choice::exact(Action::CloseBusy).weight(5));
        }
        if s.placements > 0 {
            out.push(Choice::exact(Action::Undo).weight(6));
        }
        out.push(Choice::exact(Action::InstallInvalid).weight(1));
        for kind in [
            ApiKind::Flow,
            ApiKind::DenyMissingGrant,
            ApiKind::DenyExtraGrant,
            ApiKind::Coalesce,
            ApiKind::Loop,
            ApiKind::Throw,
            ApiKind::Bomb,
            ApiKind::Shader,
            ApiKind::Flood,
            ApiKind::DenyUi,
            ApiKind::DenyStorage,
            ApiKind::DenyEdit,
            ApiKind::DenyCanvas,
            ApiKind::MalformedShader,
            ApiKind::Private,
            ApiKind::DropBusy,
            ApiKind::Inspector,
            ApiKind::RejectCamel,
            ApiKind::RejectUnknown,
            ApiKind::RejectDuplicate,
            ApiKind::RejectLegacyJson,
            ApiKind::ParseSelfContained,
            ApiKind::SelectionWithoutRead,
            ApiKind::DenyOutput,
            ApiKind::BadOutputType,
            ApiKind::OversizeOutput,
        ] {
            let weight = if kind == ApiKind::Inspector { 2 } else { 1 };
            out.push(Choice::exact(Action::Api { kind }).weight(weight));
        }
        out
    }

    fn act(&self, w: &mut World<'_, Model>, action: Action) -> Result<(), Failure> {
        let is_api = matches!(&action, Action::Api { .. });
        if !is_api {
            w.state.finish_busy();
        }
        let s = &mut *w.state;
        match &action {
            Action::Enable { idx } => s.open_entry(usize::from(*idx)),
            Action::Disable { idx } => s.disable_entry(usize::from(*idx)),
            Action::Reload { idx } => {
                let idx = usize::from(*idx);
                let entry = &s.entries[idx];
                if entry.enabled || entry.fault.is_some() {
                    s.open_entry(idx);
                }
            }
            Action::RunProbe { cmd } => {
                let entry = &mut s.entries[PROBE];
                if entry.enabled {
                    entry.runs += 1;
                    let name = if *cmd == 0 { "ping" } else { "gloss" };
                    entry.label = Some(format!("Runs {} {}", entry.runs, name));
                    entry.pixels = entry.strokes > 0;
                }
            }
            Action::RunInspector { which } => {
                let entry = &mut s.entries[INSPECTOR];
                if entry.enabled && entry.fault.is_none() {
                    if *which == 0 {
                        entry.label = Some("Document".to_owned());
                        entry.output = false;
                    } else {
                        entry.label = Some("Document summary".to_owned());
                        entry.output = true;
                    }
                }
            }
            Action::RunFault { which } => {
                let entry = &mut s.entries[FAULTS];
                if entry.enabled {
                    let fault = match which {
                        0 => Fault::Limit,
                        1 => Fault::Script,
                        2 => Fault::Limit,
                        _ => Fault::Denied,
                    };
                    entry.reset();
                    entry.fault = Some(fault);
                }
            }
            Action::Change { value } => {
                let entry = &mut s.entries[PROBE];
                if entry.enabled {
                    entry.values.insert("gloss".into(), f64::from(*value));
                    entry.runs += 1;
                    entry.label = Some(format!("Runs {} gloss", entry.runs));
                    entry.pixels = entry.strokes > 0;
                }
            }
            Action::Draw { idx, points } => {
                let idx = usize::from(*idx);
                let entry = &mut s.entries[idx];
                entry.strokes += 1;
                entry.points += usize::from(*points);
                if idx == PROBE {
                    entry.runs += if *points == 1 { 1 } else { 2 };
                    entry.label = Some(format!("Runs {} draw", entry.runs));
                }
                entry.pixels = true;
            }
            Action::Clear { idx } => {
                let idx = usize::from(*idx);
                let entry = &mut s.entries[idx];
                if entry.enabled && entry.fault.is_none() {
                    entry.strokes = 0;
                    entry.points = 0;
                    entry.pixels = false;
                    if idx == PROBE {
                        entry.runs += 1;
                        entry.label = Some(format!("Runs {} clear", entry.runs));
                    }
                }
            }
            Action::Place { idx } => {
                let _ = idx;
                s.placements += 1;
                s.history += 1;
                s.can_undo = true;
            }
            Action::Undo => {
                s.placements = s.placements.saturating_sub(1);
                s.history = s.history.saturating_sub(1);
                s.can_undo = s.history > 0;
            }
            Action::BusyReload { idx } => {
                let idx = usize::from(*idx);
                s.open_entry(idx);
            }
            Action::BusyDisable { idx } => {
                s.disable_entry(usize::from(*idx));
            }
            Action::CloseBusy => {
                for i in 0..s.entries.len() {
                    if s.entries[i].enabled {
                        s.open_entry(i); // No document.
                        s.open_entry(i); // Reopened document.
                    }
                }
            }
            Action::LeaveBusy { idx } => {
                let idx = usize::from(*idx);
                let entry = &mut s.entries[idx];
                entry.strokes += 1;
                entry.points += 1;
                entry.busy = true;
                entry.pending = Some(Pending {
                    probe: idx == PROBE,
                    action: "draw".into(),
                });
            }
            Action::InstallInvalid => s.error = true,
            Action::Api { .. } => {}
        }
        let host = if is_api { API_HOST } else { APP_HOST };
        w.send(host, action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, Model>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        let reply: Reply =
            serde_json::from_value(reply).map_err(|e| Failure::assert("plugins-reply", e.to_string()))?;
        let action: Action = sent.decode()?;
        match action {
            Action::Api { kind } => {
                let Reply::Api(report) = reply else {
                    return Err(Failure::assert("api-reply", "expected an API report"));
                };
                check_api(kind, &report)?;
            }
            Action::Draw { .. } => {
                let Reply::Draw(fact) = reply else {
                    return Err(Failure::assert("draw-reply", "expected draw texture facts"));
                };
                check_png("app-draw", &fact)?;
            }
            Action::Place { .. } => {
                let Reply::Signature {
                    got,
                    ink_image,
                    size,
                    png,
                    placed,
                } = reply
                else {
                    return Err(Failure::assert("place-reply", "expected signature facts"));
                };
                expect_eq!("place-got", got, true);
                expect_eq!("place-ink-image", ink_image, true);
                expect_eq!("place-applied", placed, true);
                check_signature_png("app-signature", &png)?;
                let (w, h) = png
                    .dims
                    .ok_or_else(|| Failure::assert("place-dims", "signature PNG did not decode"))?;
                expect_eq!("place-size", size, Some([w as f32 / 2.0, h as f32 / 2.0]));
            }
            Action::InstallInvalid => {
                let Reply::Install { error } = reply else {
                    return Err(Failure::assert("install-reply", "expected install status"));
                };
                expect_eq!("install-error", error, true);
            }
            Action::RunInspector { which } => {
                let Reply::Inspector { output } = reply else {
                    return Err(Failure::assert("inspector-reply", "expected inspector output"));
                };
                if which == 0 {
                    expect_eq!("inspector-app-quote-empty", output, None::<String>);
                } else {
                    let text = check_output("inspector-app-export", &output)?;
                    if !text.contains("blank.pdf") || !text.contains('1') {
                        return Err(Failure::assert(
                            "inspector-app-export",
                            format!("export output lacks title or page count: {text:?}"),
                        ));
                    }
                }
            }
            _ => {
                if !matches!(reply, Reply::Ack) {
                    return Err(Failure::assert("plugins-ack", "expected an acknowledgement"));
                }
            }
        }
        Ok(())
    }

    fn check(&self, w: &World<'_, Model>) -> Result<(), Failure> {
        let snap: AppSnap = serde_json::from_value(w.snapshot(APP_HOST).cloned().unwrap_or(Value::Null))
            .map_err(|e| Failure::assert("app-snapshot", e.to_string()))?;
        let model = &*w.state;
        expect_eq!("app-tab", snap.tab, true);
        expect_eq!("app-error", snap.error, model.error);
        expect_eq!("app-placements", snap.placements, model.placements);
        expect_eq!("app-history", snap.history, model.history);
        expect_eq!("app-can-undo", snap.can_undo, model.can_undo);
        expect_eq!("app-entry-count", snap.entries.len(), model.entries.len());
        for (i, (got, want)) in snap.entries.iter().zip(&model.entries).enumerate() {
            expect_eq!(&format!("entry-{i}-enabled"), got.enabled, want.enabled);
            expect_eq!(&format!("entry-{i}-fault"), got.fault, want.fault);
            expect_eq!(&format!("entry-{i}-strokes"), got.strokes, want.strokes);
            expect_eq!(&format!("entry-{i}-points"), got.points, want.points);
            expect_eq!(&format!("entry-{i}-label"), got.label, want.label);
            expect_eq!(&format!("entry-{i}-values"), got.values, want.values);
            expect_eq!(&format!("entry-{i}-busy"), got.busy, want.busy);
            expect_eq!(&format!("entry-{i}-output"), got.output, want.output);
            if want.pixels {
                expect_eq!(&format!("entry-{i}-pixels"), got.pixels, Some((896, 320)));
                expect_eq!(&format!("entry-{i}-texture"), got.texture, Some((896, 320)));
                expect_eq!(&format!("entry-{i}-png"), got.png, true);
            } else {
                expect_eq!(&format!("entry-{i}-pixels"), got.pixels, None::<(u32, u32)>);
                expect_eq!(&format!("entry-{i}-texture"), got.texture, None::<(u32, u32)>);
                expect_eq!(&format!("entry-{i}-png"), got.png, false);
            }
        }
        Ok(())
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(Plugins)]
}
