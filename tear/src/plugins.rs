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
use serde_json::{Value, json};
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
    // The public output cap grew to MAX_OUTPUT_BYTES, beyond what an 8 KiB script can spell as a
    // literal. Duplicating the largest literal still fits the source cap and trips the VM's
    // result-unit budget, so a hostile reducer still fails closed with Fault::Limit.
    let literal = "x".repeat(5000);
    let source = format!(r#"const part = "{literal}"; return {{ output: part + part }};"#);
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
    Capabilities,
    Assets,
    Bundled,
    Context,
    Effects,
    Proposals,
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

fn keys_of(value: &Value) -> Vec<String> {
    let mut keys: Vec<String> = value
        .as_object()
        .map(|object| object.keys().cloned().collect())
        .unwrap_or_default();
    keys.sort();
    keys
}

fn expect_keys(name: &str, value: &Value, expected: &[&str]) -> Result<(), Failure> {
    let mut want: Vec<String> = expected.iter().map(|key| (*key).to_owned()).collect();
    want.sort();
    expect_eq!(&format!("{name}-keys"), keys_of(value), want);
    Ok(())
}

fn assets_map(pairs: &[(&str, &[u8])]) -> BTreeMap<String, Vec<u8>> {
    pairs
        .iter()
        .map(|(name, bytes)| ((*name).to_owned(), bytes.to_vec()))
        .collect()
}

fn write_plugin_dir(
    base: &std::path::Path,
    name: &str,
    manifest: &str,
    source: &str,
    extras: &[(&str, &[u8])],
) -> Result<std::path::PathBuf, Failure> {
    let dir = base.join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| Failure::assert("asset-dir", e.to_string()))?;
    std::fs::write(dir.join("plugin.toml"), manifest).map_err(|e| Failure::assert("asset-dir", e.to_string()))?;
    std::fs::write(dir.join("main.js"), source).map_err(|e| Failure::assert("asset-dir", e.to_string()))?;
    for (file, bytes) in extras {
        std::fs::write(dir.join(file), bytes).map_err(|e| Failure::assert("asset-dir", e.to_string()))?;
    }
    Ok(dir)
}

fn run_frame(name: &str, package: &Package, event: Event) -> Result<Frame, Failure> {
    let mut inst = start_instance(package, &full_caps(package))?
        .map_err(|fault| Failure::assert(format!("{name}-start"), format!("{fault:?}")))?;
    match submit_wait(&mut inst, event)? {
        Ok(frame) => Ok(frame),
        Err(fault) => Err(Failure::assert(format!("{name}-fault"), format!("{fault:?}"))),
    }
}

fn run_fault(name: &str, package: &Package, event: Event, expected: Fault) -> Result<(), Failure> {
    let mut inst = start_instance(package, &full_caps(package))?
        .map_err(|fault| Failure::assert(format!("{name}-start"), format!("{fault:?}")))?;
    let result = submit_wait(&mut inst, event.clone())?;
    expect_eq!(&format!("{name}-fault"), result.err(), Some(expected));
    expect_eq!(&format!("{name}-sticky"), inst.submit(event).err(), Some(expected));
    expect_eq!(&format!("{name}-empty"), inst.poll().is_none(), true);
    Ok(())
}

fn effects_package(caps: &[&str], contributes: &str, source: &str) -> Package {
    let list: Vec<String> = caps.iter().map(|cap| format!("\"{cap}\"")).collect();
    let manifest = format!(
        "api_version = 1\nid = \"tear-effects\"\nname = \"Tear effects\"\nversion = \"1.0.0\"\nentry = \"main.js\"\ncapabilities = [{}]\n{contributes}",
        list.join(", ")
    );
    Package::new(&manifest, source, None).expect("effects package")
}

fn capabilities_scenario() -> Result<ApiReport, Failure> {
    use reader_plugins::Capability;
    let all = [
        (Capability::DocumentRead, "document.read", "plugins-read"),
        (Capability::DocumentEdit, "document.edit", "plugins-edit"),
        (Capability::UiSurface, "ui.surface", "plugins-ui"),
        (Capability::CanvasShader, "canvas.shader", "plugins-shader"),
        (Capability::GpuOffscreen, "gpu.offscreen", "plugins-gpu"),
        (Capability::StorageLocal, "storage.local", "plugins-storage"),
        (Capability::TextOutput, "output.text", "plugins-output"),
        (Capability::ExportText, "export.text", "plugins-export-text"),
        (
            Capability::AnnotationsRead,
            "annotations.read",
            "plugins-annotations-read",
        ),
        (Capability::OutlineRead, "outline.read", "plugins-outline-read"),
        (Capability::PageText, "page.text", "plugins-page-text"),
        (Capability::LinksResolve, "links.resolve", "plugins-links-resolve"),
        (Capability::PagePreview, "page.preview", "plugins-page-preview"),
        (Capability::ExportImage, "export.image", "plugins-export-image"),
        (
            Capability::MetadataPropose,
            "metadata.propose",
            "plugins-metadata-propose",
        ),
        (Capability::OcrRequest, "ocr.request", "plugins-ocr-request"),
        (Capability::PageShader, "page.shader", "plugins-page-shader"),
        (Capability::PdfQuery, "pdf.query", "plugins-pdf-query"),
        (Capability::PageOverlay, "page.overlay", "plugins-page-overlay"),
        (Capability::VectorRecipe, "vector.recipe", "plugins-vector-recipe"),
        (Capability::TableCompute, "table.compute", "plugins-table-compute"),
    ];
    for (cap, wire, key) in all {
        expect_eq!(&format!("cap-code-{wire}"), cap.code(), wire);
        expect_eq!(&format!("cap-display-{wire}"), cap.to_string(), wire);
        expect_eq!(&format!("cap-key-{wire}"), cap.i18n_key(), key);
        let encoded = serde_json::to_value(cap).map_err(|e| Failure::assert("cap-json", e.to_string()))?;
        expect_eq!(&format!("cap-json-{wire}"), encoded, Value::String(wire.to_owned()));
        let decoded: Capability = serde_json::from_value(Value::String(wire.to_owned()))
            .map_err(|e| Failure::assert("cap-parse", e.to_string()))?;
        expect_eq!(&format!("cap-parse-{wire}"), decoded, cap);
    }
    let wires: Vec<String> = all
        .iter()
        .filter(|(cap, _, _)| !matches!(cap, Capability::TextOutput))
        .map(|(_, wire, _)| format!("\"{wire}\""))
        .collect();
    let manifest = format!(
        r#"api_version = 1
id = "tear-capabilities"
name = "Tear capabilities"
version = "1.0.0"
entry = "main.js"
capabilities = [{}]
"#,
        wires.join(", ")
    );
    let package =
        Package::new(&manifest, "return {};", None).map_err(|f| Failure::assert("cap-manifest", format!("{f:?}")))?;
    for (cap, wire, _) in all {
        expect_eq!(&format!("cap-has-{wire}"), package.manifest.has(cap), true);
    }
    let export_manifest = r#"api_version = 1
id = "tear-export-new"
name = "Tear export new"
version = "1.0.0"
entry = "main.js"
capabilities = ["export.text"]

[contributes]
export_actions = ["save-summary"]
"#;
    let exported = Package::new(export_manifest, "return {};", None)
        .map_err(|f| Failure::assert("cap-export", format!("{f:?}")))?;
    expect_eq!(
        "cap-export-legacy-has",
        exported.manifest.has(Capability::TextOutput),
        true
    );
    let legacy_manifest = export_manifest
        .replace("export.text", "output.text")
        .replace("tear-export-new", "tear-export-old");
    let legacy = Package::new(&legacy_manifest, "return {};", None)
        .map_err(|f| Failure::assert("cap-legacy-export", format!("{f:?}")))?;
    expect_eq!("cap-legacy-has-new", legacy.manifest.has(Capability::ExportText), true);
    let duplicate = export_manifest
        .replace("[\"export.text\"]", "[\"output.text\", \"export.text\"]")
        .replace("tear-export-new", "tear-export-dupe");
    expect_eq!(
        "cap-duplicate-alias",
        Package::new(&duplicate, "return {};", None).err(),
        Some(Fault::Package)
    );
    let missing = export_manifest
        .replace("[\"export.text\"]", "[\"ui.surface\"]")
        .replace("tear-export-new", "tear-export-missing");
    expect_eq!(
        "cap-export-contribution-denied",
        Package::new(&missing, "return {};", None).err(),
        Some(Fault::Denied)
    );
    Ok(ApiReport::default())
}

fn assets_scenario(ctx: &HostCtx) -> Result<ApiReport, Failure> {
    use reader_plugins::ShaderGraph;
    const GRAPH: &str = r#"api_version = 1
id = "tear-assets"
name = "Tear assets"
version = "1.0.0"
entry = "main.js"
capabilities = ["page.shader", "ui.surface"]

[shader]
passes = ["lens"]
hands = ["hand"]
tabs = ["draw"]
materials = ["Ink"]

[assets]
lens = "lens.wgsl"
hand = "hand.wgsl"
"#;
    let bytes: &[u8] = b"fn lens() {}";
    let assets = assets_map(&[("lens", bytes), ("hand", bytes)]);
    let package = Package::with_assets(GRAPH, "return {};", assets.clone())
        .map_err(|f| Failure::assert("assets-with", format!("{f:?}")))?;
    expect_eq!(
        "assets-manifest-name",
        package.manifest.assets.get("lens").map(String::as_str),
        Some("lens.wgsl")
    );
    expect_eq!(
        "assets-package-bytes",
        package.assets.get("lens").map(Vec::as_slice),
        Some(bytes)
    );
    expect_eq!(
        "assets-graph",
        package.manifest.shader,
        Some(ShaderGraph {
            passes: vec!["lens".into()],
            hands: vec!["hand".into()],
            tabs: vec!["draw".into()],
            materials: vec!["Ink".into()],
        })
    );
    let minimal = r#"api_version = 1
id = "tear-assets-min"
name = "Tear assets minimal"
version = "1.0.0"
entry = "main.js"
capabilities = ["page.shader"]

[shader]
passes = ["lens"]

[assets]
lens = "lens.wgsl"
"#;
    let min = Package::with_assets(minimal, "return {};", assets_map(&[("lens", bytes)]))
        .map_err(|f| Failure::assert("assets-min", format!("{f:?}")))?;
    let graph = min
        .manifest
        .shader
        .as_ref()
        .ok_or_else(|| Failure::assert("assets-min-graph", "missing graph"))?;
    expect_eq!("assets-min-passes", graph.passes.clone(), vec!["lens".to_owned()]);
    expect_eq!(
        "assets-min-defaults",
        (graph.hands.len(), graph.tabs.len(), graph.materials.len()),
        (0, 0, 0)
    );
    expect_eq!(
        "assets-missing-bytes",
        Package::with_assets(GRAPH, "return {};", BTreeMap::new()).err(),
        Some(Fault::Package)
    );
    expect_eq!(
        "assets-extra-bytes",
        Package::with_assets(
            GRAPH,
            "return {};",
            assets_map(&[("lens", bytes), ("hand", bytes), ("extra", bytes)])
        )
        .err(),
        Some(Fault::Package)
    );
    let undeclared = GRAPH
        .replace("passes = [\"lens\"]", "passes = [\"missing\"]")
        .replace("tear-assets", "tear-assets-missing-pass");
    expect_eq!(
        "assets-undeclared-pass",
        Package::with_assets(&undeclared, "return {};", assets.clone()).err(),
        Some(Fault::Package)
    );
    for (name, filename) in [
        ("traversal", "../lens.wgsl"),
        ("nested", "sub/lens.wgsl"),
        ("dotfile", ".lens.wgsl"),
    ] {
        let manifest = GRAPH
            .replace("lens = \"lens.wgsl\"", &format!("lens = \"{filename}\""))
            .replace("tear-assets", &format!("tear-assets-{name}"));
        expect_eq!(
            &format!("assets-filename-{name}"),
            Package::with_assets(&manifest, "return {};", assets.clone()).err(),
            Some(Fault::Package)
        );
    }
    let no_cap = GRAPH
        .replace(
            "capabilities = [\"page.shader\", \"ui.surface\"]",
            "capabilities = [\"ui.surface\"]",
        )
        .replace("tear-assets", "tear-assets-nocap");
    expect_eq!(
        "assets-graph-needs-cap",
        Package::with_assets(&no_cap, "return {};", assets.clone()).err(),
        Some(Fault::Denied)
    );
    let duplicate = GRAPH
        .replace("passes = [\"lens\"]", "passes = [\"lens\", \"lens\"]")
        .replace("tear-assets", "tear-assets-dupe");
    expect_eq!(
        "assets-duplicate-pass",
        Package::with_assets(&duplicate, "return {};", assets.clone()).err(),
        Some(Fault::Package)
    );
    let bad_tab = GRAPH
        .replace("tabs = [\"draw\"]", "tabs = [\"Notes\"]")
        .replace("tear-assets", "tear-assets-tab");
    expect_eq!(
        "assets-graph-tab",
        Package::with_assets(&bad_tab, "return {};", assets.clone()).err(),
        Some(Fault::Package)
    );
    let hands: Vec<String> = (0..33).map(|i| format!("h{i:02}")).collect();
    let too_many_hands = GRAPH.replace(
        "hands = [\"hand\"]",
        &format!(
            "hands = [{}]",
            hands.iter().map(|h| format!("\"{h}\"")).collect::<Vec<_>>().join(", ")
        ),
    );
    expect_eq!(
        "assets-graph-limit",
        Package::with_assets(&too_many_hands, "return {};", assets.clone()).err(),
        Some(Fault::Limit)
    );
    let huge = vec![b'x'; reader_plugins::MAX_ASSET_BYTES + 1];
    expect_eq!(
        "assets-size-limit",
        Package::with_assets(
            GRAPH,
            "return {};",
            assets_map(&[("lens", huge.as_slice()), ("hand", bytes)])
        )
        .err(),
        Some(Fault::Limit)
    );
    expect_eq!(
        "assets-new-without-bytes",
        Package::new(GRAPH, "return {};", None).err(),
        Some(Fault::Package)
    );
    let parsed = GRAPH.replace("entry = \"main.js\"", "entry = \"main.js\"\nsource = \"return {};\"");
    expect_eq!(
        "assets-parse-without-bytes",
        Package::parse(parsed.as_bytes()).err(),
        Some(Fault::Package)
    );
    let both_shader = Package {
        shader: Some(SHADER_OK.into()),
        ..package
    };
    expect_eq!(
        "assets-graph-and-legacy-shader",
        both_shader.validate().err(),
        Some(Fault::Package)
    );

    let base = common::trial_dir(ctx, "plugins-assets")?;
    let dir = write_plugin_dir(
        &base,
        "valid",
        GRAPH,
        "return {};",
        &[("lens.wgsl", bytes), ("hand.wgsl", bytes)],
    )?;
    let loaded = Package::from_dir(&dir).map_err(|f| Failure::assert("assets-dir-valid", format!("{f:?}")))?;
    expect_eq!(
        "assets-dir-bytes",
        loaded.assets.get("lens").map(Vec::as_slice),
        Some(bytes)
    );
    expect_eq!(
        "assets-dir-passes",
        loaded.manifest.shader.as_ref().map(|g| g.passes.clone()),
        Some(vec!["lens".to_owned()])
    );
    let legacy_dir_manifest = r#"api_version = 1
id = "tear-legacy-dir"
name = "Tear legacy dir"
version = "1.0.0"
entry = "main.js"
capabilities = ["canvas.shader"]
"#;
    let legacy_dir = write_plugin_dir(
        &base,
        "legacy",
        legacy_dir_manifest,
        "return {};",
        &[("shade.wgsl", SHADER_OK.as_bytes())],
    )?;
    let loaded = Package::from_dir(&legacy_dir).map_err(|f| Failure::assert("assets-dir-legacy", format!("{f:?}")))?;
    expect_eq!("assets-dir-legacy-shader", loaded.shader.as_deref(), Some(SHADER_OK));
    expect_eq!("assets-dir-legacy-assets", loaded.assets.len(), 0);
    let missing_dir = write_plugin_dir(&base, "missing", GRAPH, "return {};", &[])?;
    expect_eq!(
        "assets-dir-missing",
        Package::from_dir(&missing_dir).err(),
        Some(Fault::Package)
    );
    let dir_as_file = write_plugin_dir(&base, "dir-asset", GRAPH, "return {};", &[("hand.wgsl", bytes)])?;
    std::fs::create_dir(dir_as_file.join("lens.wgsl")).map_err(|e| Failure::assert("assets-dir-dir", e.to_string()))?;
    expect_eq!(
        "assets-dir-not-file",
        Package::from_dir(&dir_as_file).err(),
        Some(Fault::Package)
    );
    let traversal_dir = write_plugin_dir(
        &base,
        "traversal",
        &GRAPH.replace("lens = \"lens.wgsl\"", "lens = \"../lens.wgsl\""),
        "return {};",
        &[],
    )?;
    expect_eq!(
        "assets-dir-traversal",
        Package::from_dir(&traversal_dir).err(),
        Some(Fault::Package)
    );
    #[cfg(unix)]
    {
        let symlink_dir = write_plugin_dir(
            &base,
            "symlink",
            GRAPH,
            "return {};",
            &[("real.wgsl", bytes), ("hand.wgsl", bytes)],
        )?;
        std::os::unix::fs::symlink("real.wgsl", symlink_dir.join("lens.wgsl"))
            .map_err(|e| Failure::assert("assets-dir-symlink", e.to_string()))?;
        expect_eq!(
            "assets-dir-symlink-file",
            Package::from_dir(&symlink_dir).err(),
            Some(Fault::Package)
        );
    }
    let lens = reader_plugins::bundled()
        .into_iter()
        .find(|package| package.manifest.id == "reading-lens")
        .ok_or_else(|| Failure::assert("assets-bundled-lens", "missing reading-lens package"))?;
    lens.validate()
        .map_err(|f| Failure::assert("assets-bundled-lens-valid", format!("{f:?}")))?;
    let graph = lens
        .manifest
        .shader
        .as_ref()
        .ok_or_else(|| Failure::assert("assets-bundled-graph", "missing lens graph"))?;
    expect_eq!("assets-bundled-passes", graph.passes.clone(), vec!["lens".to_owned()]);
    expect_eq!(
        "assets-bundled-has-cap",
        lens.manifest.has(reader_plugins::Capability::PageShader),
        true
    );
    if lens.assets.get("lens").is_none_or(|bytes| bytes.is_empty()) {
        return Err(Failure::assert(
            "assets-bundled-bytes",
            "reading-lens has no lens asset bytes",
        ));
    }
    expect_eq!("assets-page-lens", reader_plugins::page_lens(&lens), true);
    let swapped = Package {
        assets: assets_map(&[("lens", &b"fn lens() { return; }"[..])]),
        ..lens
    };
    expect_eq!("assets-page-lens-program", reader_plugins::page_lens(&swapped), false);
    let contour = reader_plugins::bundled()
        .into_iter()
        .find(|package| package.manifest.id == "contour")
        .ok_or_else(|| Failure::assert("assets-bundled-contour", "missing contour package"))?;
    contour
        .validate()
        .map_err(|f| Failure::assert("assets-contour-valid", format!("{f:?}")))?;
    let graph = contour
        .manifest
        .shader
        .as_ref()
        .ok_or_else(|| Failure::assert("assets-contour-graph", "missing graph"))?;
    expect_eq!(
        "assets-contour-passes",
        graph.passes.clone(),
        vec!["deposit".to_owned(), "material".to_owned()]
    );
    for pass in &graph.passes {
        if contour.assets.get(pass).is_none_or(|bytes| bytes.is_empty()) {
            return Err(Failure::assert(
                "assets-contour-bytes",
                format!("missing asset bytes for {pass}"),
            ));
        }
    }
    expect_eq!("assets-contour-files", contour.manifest.assets.len(), 2);
    Ok(ApiReport::default())
}

fn bundled_scenario() -> Result<ApiReport, Failure> {
    let packages = reader_plugins::bundled();
    if packages.len() < 5 {
        return Err(Failure::assert(
            "bundled-count",
            format!("expected at least 5 bundled plugins, got {}", packages.len()),
        ));
    }
    expect_eq!("bundled-liquid-slot", packages[0].manifest.id.as_str(), "liquid-ink");
    expect_eq!("bundled-inspector-slot", packages[1].manifest.id.as_str(), "inspector");
    let ids: Vec<&str> = packages.iter().map(|package| package.manifest.id.as_str()).collect();
    for required in [
        "liquid-ink",
        "inspector",
        "reading-lens",
        "pdf-linter-snap",
        "table-vector-lab",
    ] {
        if !ids.contains(&required) {
            return Err(Failure::assert(
                "bundled-required",
                format!("missing bundled plugin {required}"),
            ));
        }
    }
    let unique: std::collections::BTreeSet<&str> = ids.iter().copied().collect();
    expect_eq!("bundled-unique", unique.len(), ids.len());
    let sample_doc = reader_core::Document::from_bytes(common::pages_by_width(&[612]), None)
        .map_err(|e| Failure::assert("bundled-doc", e.to_string()))?;
    let context = reader_ops::plugin::context(
        &sample_doc,
        0,
        0,
        &[
            "document.read",
            "annotations.read",
            "outline.read",
            "page.text",
            "links.resolve",
            "page.preview",
            "pdf.query",
            "table.compute",
        ],
    );
    for package in &packages {
        package
            .validate()
            .map_err(|f| Failure::assert("bundled-valid", format!("{}: {f:?}", package.manifest.id)))?;
        let event = Event {
            action: "open".into(),
            document: document(),
            context: context.clone(),
            ..Event::default()
        };
        let frame = run_frame(&format!("bundled-{}", package.manifest.id), package, event)?;
        if frame.controls.len() > reader_plugins::MAX_CONTROLS {
            return Err(Failure::assert("bundled-controls", "bundled plugin exceeded controls"));
        }
    }
    Ok(ApiReport::default())
}

fn context_scenario() -> Result<ApiReport, Failure> {
    use reader_plugins::Capability;
    let doc = reader_core::Document::from_bytes(common::pages_by_width(&[612, 612]), None)
        .map_err(|e| Failure::assert("context-doc", e.to_string()))?;
    let base = reader_ops::plugin::context(&doc, 0, 7, &[]);
    expect_keys("context-base", &base, &["revision", "page", "width", "height"])?;
    expect_eq!(
        "context-base-rev",
        base.get("revision").and_then(Value::as_str),
        Some("7")
    );
    expect_eq!("context-base-page", base.get("page").and_then(Value::as_u64), Some(1));
    expect_eq!(
        "context-base-width",
        base.get("width").and_then(Value::as_f64),
        Some(612.0)
    );
    expect_eq!(
        "context-base-height",
        base.get("height").and_then(Value::as_f64),
        Some(500.0)
    );
    let gates = [
        ("annotations.read", "annotations"),
        ("outline.read", "outline"),
        ("page.text", "lines"),
        ("links.resolve", "anchor"),
        ("page.preview", "preview"),
        ("pdf.query", "query"),
        ("table.compute", "table"),
    ];
    let all: Vec<&str> = gates.iter().map(|(cap, _)| *cap).collect();
    let full = reader_ops::plugin::context(&doc, 0, 7, &all);
    expect_keys(
        "context-full",
        &full,
        &[
            "revision",
            "page",
            "width",
            "height",
            "annotations",
            "outline",
            "lines",
            "anchor",
            "preview",
            "query",
            "table",
        ],
    )?;
    for (cap, key) in gates {
        let one = reader_ops::plugin::context(&doc, 0, 7, &[cap]);
        expect_keys(
            &format!("context-{key}"),
            &one,
            &["revision", "page", "width", "height", key],
        )?;
    }
    let anchor = full
        .get("anchor")
        .ok_or_else(|| Failure::assert("context-anchor", "missing anchor"))?;
    expect_keys("context-anchor", anchor, &["page", "links"])?;
    let anchor_page = anchor
        .get("page")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| Failure::assert("context-anchor-page", "missing opaque anchor"))?
        .to_owned();
    expect_eq!(
        "context-anchor-links",
        anchor.get("links").and_then(Value::as_array).map(Vec::len),
        Some(0)
    );
    let second = reader_ops::plugin::context(&doc, 1, 7, &["links.resolve"]);
    let second_anchor = second
        .pointer("/anchor/page")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| Failure::assert("context-second-anchor", "missing opaque page-2 anchor"))?
        .to_owned();
    let preview = full
        .get("preview")
        .ok_or_else(|| Failure::assert("context-preview", "missing preview"))?;
    expect_keys(
        "context-preview",
        preview,
        &["handle", "width", "height", "scale", "dpi", "rect"],
    )?;
    let preview_handle = preview
        .get("handle")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| Failure::assert("context-preview-handle", "missing opaque preview handle"))?
        .to_owned();
    let pw = preview.get("width").and_then(Value::as_u64).unwrap_or(0);
    let ph = preview.get("height").and_then(Value::as_u64).unwrap_or(0);
    if pw == 0 || ph == 0 || pw.max(ph) > 1024 {
        return Err(Failure::assert(
            "context-preview-size",
            format!("unexpected preview {pw}x{ph}"),
        ));
    }
    let ratio = pw as f64 / ph as f64;
    if (ratio - 612.0 / 500.0).abs() > 0.02 {
        return Err(Failure::assert(
            "context-preview-aspect",
            format!("preview aspect {ratio} does not match the page"),
        ));
    }
    let scale = preview.get("scale").and_then(Value::as_f64).unwrap_or(0.0);
    let dpi = preview.get("dpi").and_then(Value::as_f64).unwrap_or(0.0);
    if !(scale > 0.0 && dpi > 0.0) {
        return Err(Failure::assert(
            "context-preview-scale",
            format!("unexpected preview scale {scale} and dpi {dpi}"),
        ));
    }
    let rect = preview
        .get("rect")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let rect_numbers: Vec<f64> = rect.iter().filter_map(Value::as_f64).collect();
    expect_eq!("context-preview-rect", rect_numbers, vec![0.0, 0.0, 612.0, 500.0]);
    expect_eq!(
        "resolve-preview-handle",
        reader_ops::plugin::resolve(&doc, 7, &preview_handle),
        Some(0)
    );
    expect_eq!(
        "resolve-preview-stale",
        reader_ops::plugin::resolve(&doc, 8, &preview_handle),
        None::<usize>
    );
    expect_eq!(
        "resolve-anchor",
        reader_ops::plugin::resolve(&doc, 7, &anchor_page),
        Some(0)
    );
    expect_eq!(
        "resolve-second",
        reader_ops::plugin::resolve(&doc, 7, &second_anchor),
        Some(1)
    );
    expect_eq!(
        "resolve-stale",
        reader_ops::plugin::resolve(&doc, 8, &second_anchor),
        None::<usize>
    );
    expect_eq!(
        "resolve-malformed",
        reader_ops::plugin::resolve(&doc, 7, "bad"),
        None::<usize>
    );
    expect_eq!("resolve-empty", reader_ops::plugin::resolve(&doc, 7, ""), None::<usize>);

    let content = "BT /F1 12 Tf 72 700 Td (Hello) Tj ET\n0 0 1 RG 1 w 20 20 m 120 120 l S\n";
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>"
            .to_string(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
    ];
    let query_doc = reader_core::Document::from_bytes(common::pdf(&objs), None)
        .map_err(|e| Failure::assert("context-query-doc", e.to_string()))?;
    let query = reader_ops::query::page(&query_doc, 0);
    expect_keys(
        "query",
        &query,
        &[
            "words", "fonts", "colors", "paths", "fields", "tags", "boxes", "images", "issues", "vertices",
        ],
    )?;
    let words = query
        .get("words")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::assert("query-words", "missing"))?;
    if words.is_empty() {
        return Err(Failure::assert("query-words", "no text words on the fixture page"));
    }
    let text = words
        .iter()
        .filter_map(|word| word.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join(" ");
    if !text.contains("Hello") {
        return Err(Failure::assert(
            "query-words-text",
            format!("expected Hello, got {text:?}"),
        ));
    }
    let paths = query
        .get("paths")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::assert("query-paths", "missing"))?;
    if paths.is_empty() {
        return Err(Failure::assert("query-paths", "no vector path on the fixture page"));
    }
    let vertices = query
        .get("vertices")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let flattened: Vec<Value> = paths
        .iter()
        .flat_map(|path| {
            path.get("vertices")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        })
        .collect();
    expect_eq!("query-flattened-vertices", vertices, flattened);
    let table = reader_ops::query::table(&query_doc, 0);
    expect_keys("table", &table, &["rows", "values", "label"])?;
    if table.get("rows").and_then(Value::as_array).is_none()
        || table.get("values").and_then(Value::as_array).is_none()
        || table.get("label").and_then(Value::as_str).is_none()
    {
        return Err(Failure::assert(
            "table-types",
            "table rows, values and label have the wrong type",
        ));
    }
    expect_eq!(
        "table-label",
        table.get("label").and_then(Value::as_str).map(|s| s.is_empty()),
        Some(true)
    );
    let ctx = reader_ops::plugin::context(&query_doc, 0, 3, &["pdf.query", "table.compute"]);
    expect_keys(
        "context-query-keys",
        &ctx,
        &["revision", "page", "width", "height", "query", "table"],
    )?;
    expect_eq!(
        "context-query-words",
        ctx.pointer("/query/words").and_then(Value::as_array).map(Vec::len),
        Some(words.len())
    );

    let source = r#"const c = event.context;
const context = c === null ? "none" : (c.query ? "query" : "no-query") + "/" + (c.lines ? "lines" : "no-lines");
const text = event.text ? event.text : "blank";
return { controls: [{ kind: "label", text: context + "|" + text }] }; "#;
    let signature = "[contributes]\nsignature_styles = [\"tear-context\"]\n";
    let rich = reader_ops::plugin::context(&query_doc, 0, 9, &["pdf.query", "page.text"]);
    // Event context/text round-trip and redaction, checked through a real worker.
    let none = effects_package(&["ui.surface"], "", source);
    let frame = run_frame(
        "context-none",
        &none,
        Event {
            action: "open".into(),
            context: rich.clone(),
            text: "Ada".into(),
            ..Event::default()
        },
    )?;
    expect_eq!(
        "context-none-label",
        frame.controls.first().and_then(control_label),
        Some("none|blank".to_owned())
    );
    let base = effects_package(&["ui.surface", "document.read"], "", source);
    let frame = run_frame(
        "context-base-label",
        &base,
        Event {
            action: "open".into(),
            context: rich.clone(),
            text: "Ada".into(),
            ..Event::default()
        },
    )?;
    expect_eq!(
        "context-base-label-value",
        frame.controls.first().and_then(control_label),
        Some("no-query/no-lines|blank".to_owned())
    );
    let query_pkg = effects_package(&["ui.surface", "document.read", "pdf.query"], "", source);
    let frame = run_frame(
        "context-query-label",
        &query_pkg,
        Event {
            action: "open".into(),
            context: rich.clone(),
            text: "Ada".into(),
            ..Event::default()
        },
    )?;
    expect_eq!(
        "context-query-label-value",
        frame.controls.first().and_then(control_label),
        Some("query/no-lines|blank".to_owned())
    );
    let text_pkg = effects_package(&["ui.surface", "document.read", "document.edit"], signature, source);
    let frame = run_frame(
        "context-text-label",
        &text_pkg,
        Event {
            action: "open".into(),
            context: rich.clone(),
            text: "Ada".into(),
            ..Event::default()
        },
    )?;
    expect_eq!(
        "context-text-label-value",
        frame.controls.first().and_then(control_label),
        Some("no-query/no-lines|Ada".to_owned())
    );
    let text_redacted = effects_package(&["ui.surface", "document.read", "document.edit"], "", source);
    let frame = run_frame(
        "context-text-redacted",
        &text_redacted,
        Event {
            action: "open".into(),
            context: rich,
            text: "Ada".into(),
            ..Event::default()
        },
    )?;
    expect_eq!(
        "context-text-redacted-label",
        frame.controls.first().and_then(control_label),
        Some("no-query/no-lines|blank".to_owned())
    );
    let mut inst = start_instance(&base, &full_caps(&base))?
        .map_err(|fault| Failure::assert("context-invalid-start", format!("{fault:?}")))?;
    let bad_context = Event {
        action: "open".into(),
        context: json!({
            "revision": "7",
            "page": 1,
            "width": 612.0,
            "height": 500.0,
            "bogus": 1
        }),
        ..Event::default()
    };
    expect_eq!("context-unknown-stripped", inst.submit(bad_context).is_ok(), true);
    let frame =
        poll_instance(&mut inst)?.map_err(|fault| Failure::assert("context-unknown-frame", format!("{fault:?}")))?;
    expect_eq!(
        "context-unknown-label",
        frame.controls.first().and_then(control_label),
        Some("no-query/no-lines|blank".to_owned())
    );
    let bad_page = Event {
        action: "open".into(),
        context: json!({ "page": 0 }),
        ..Event::default()
    };
    expect_eq!(
        "context-invalid-page",
        inst.submit(bad_page).err(),
        Some(Fault::Protocol)
    );
    let mut text_inst = start_instance(&text_pkg, &full_caps(&text_pkg))?
        .map_err(|fault| Failure::assert("context-long-start", format!("{fault:?}")))?;
    let long_text = Event {
        action: "open".into(),
        text: "x".repeat(reader_plugins::MAX_TEXT_BYTES + 1),
        ..Event::default()
    };
    expect_eq!(
        "context-long-text",
        text_inst.submit(long_text).err(),
        Some(Fault::Limit)
    );
    expect_eq!("context-cap-code", Capability::PdfQuery.code(), "pdf.query");
    Ok(ApiReport::default())
}

fn effects_scenario() -> Result<ApiReport, Failure> {
    let all_caps = [
        "ui.surface",
        "document.edit",
        "page.overlay",
        "vector.recipe",
        "metadata.propose",
        "links.resolve",
        "export.image",
        "ocr.request",
        "page.shader",
    ];
    let anchor_doc = reader_core::Document::from_bytes(common::pages_by_width(&[612]), None)
        .map_err(|e| Failure::assert("effects-anchor-doc", e.to_string()))?;
    let anchor = reader_ops::plugin::context(&anchor_doc, 0, 0, &["links.resolve"])
        .pointer("/anchor/page")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| Failure::assert("effects-anchor", "missing opaque anchor"))?
        .to_owned();
    let source = r#"return {
  effects: {
    edits: [
      { kind: "add_highlight", rect: [10, 20, 100, 12], text: "Marked", color: 16766784 },
      { kind: "add_stamp", rect: [10, 40, 120, 24], text: "Reviewed" }
    ],
    overlays: [
      { kind: "squiggle", rect: [20, 30, 80, 4], text: "check", color: 3104237 }
    ],
    vector: {
      rect: [10, 10, 100, 60],
      items: [
        { path: [["M", 0, 0], ["L", 10, 10], ["Z"]], fill: 16711680 },
        { text: "V", x: 4, y: 4, size: 8, fill: 1118481 }
      ]
    },
    metadata: { title: "Proposal", author: "Tear" },
    navigate: "__ANCHOR__",
    image: true,
    ocr: true,
    lens: 2
  }
};"#
    .replace("__ANCHOR__", &anchor);
    let package = effects_package(&all_caps, "", &source);
    let frame = run_frame("effects-valid", &package, event("open"))?;
    let effects = frame.effects;
    expect_eq!("effects-edits", effects.edits.len(), 2);
    expect_eq!(
        "effects-edit-kind",
        effects.edits[0].get("kind").and_then(Value::as_str),
        Some("add_highlight")
    );
    expect_eq!("effects-overlays", effects.overlays.len(), 1);
    expect_eq!(
        "effects-overlay-kind",
        effects.overlays[0].get("kind").and_then(Value::as_str),
        Some("squiggle")
    );
    expect_eq!("effects-vector", effects.vector.is_some(), true);
    expect_eq!(
        "effects-metadata",
        effects
            .metadata
            .as_ref()
            .and_then(|m| m.get("title"))
            .and_then(Value::as_str),
        Some("Proposal")
    );
    expect_eq!("effects-navigate", effects.navigate.as_deref(), Some(anchor.as_str()));
    expect_eq!("effects-image", effects.image, true);
    expect_eq!("effects-ocr", effects.ocr, true);
    expect_eq!("effects-lens", effects.lens, Some(2));
    let denied = [
        (
            "edit",
            r#"return { effects: { edits: [{ kind: "add_highlight", rect: [1, 1, 10, 10] }] } };"#,
        ),
        (
            "overlay",
            r#"return { effects: { overlays: [{ kind: "crosshair", rect: [1, 1, 0, 0] }] } };"#,
        ),
        (
            "vector",
            r#"return { effects: { vector: { rect: [0, 0, 50, 50], items: [{ path: [["M", 0, 0], ["L", 1, 1]], fill: 0 }] } } };"#,
        ),
        ("metadata", r#"return { effects: { metadata: { title: "x" } } };"#),
        ("image", r#"return { effects: { image: true } };"#),
        ("ocr", r#"return { effects: { ocr: true } };"#),
        ("lens", r#"return { effects: { lens: 1 } };"#),
    ];
    for (name, source) in denied {
        let package = effects_package(&[], "", source);
        run_fault(
            &format!("effects-denied-{name}"),
            &package,
            event("open"),
            Fault::Denied,
        )?;
    }
    let denied_navigate = format!(r#"return {{ effects: {{ navigate: "{anchor}" }} }};"#);
    let package = effects_package(&[], "", &denied_navigate);
    run_fault("effects-denied-navigate", &package, event("open"), Fault::Denied)?;
    let malformed = [
        ("unknown", &[] as &[&str], r#"return { effects: { bogus: true } };"#),
        (
            "edit-kind",
            &["document.edit"][..],
            r#"return { effects: { edits: [{ kind: "add_nope", rect: [1, 1, 10, 10] }] } };"#,
        ),
        (
            "edit-rect",
            &["document.edit"][..],
            r#"return { effects: { edits: [{ kind: "add_highlight", rect: [1, 1, 0, 10] }] } };"#,
        ),
        (
            "overlay-rect",
            &["page.overlay"][..],
            r#"return { effects: { overlays: [{ kind: "card", rect: [1, 1, -1, 10] }] } };"#,
        ),
        (
            "vector-path",
            &["vector.recipe"][..],
            r#"return { effects: { vector: { rect: [0, 0, 50, 50], items: [{ path: [["M", 0, 0], ["X", 1, 1]], fill: 0 }] } } };"#,
        ),
        (
            "metadata-key",
            &["metadata.propose"][..],
            r#"return { effects: { metadata: { "bad key": "x" } } };"#,
        ),
        (
            "navigate-empty",
            &["links.resolve"][..],
            r#"return { effects: { navigate: "" } };"#,
        ),
    ];
    for (name, caps, source) in malformed {
        let package = effects_package(caps, "", source);
        run_fault(
            &format!("effects-malformed-{name}"),
            &package,
            event("open"),
            Fault::Protocol,
        )?;
    }
    let edits = (0..17)
        .map(|_| "{ kind: \"add_highlight\", rect: [1, 1, 10, 10] }")
        .collect::<Vec<_>>()
        .join(", ");
    let package = effects_package(
        &["document.edit"],
        "",
        &format!("return {{ effects: {{ edits: [{edits}] }} }};"),
    );
    run_fault("effects-limit-edits", &package, event("open"), Fault::Limit)?;
    let overlays = (0..33)
        .map(|_| "{ kind: \"crosshair\", rect: [1, 1, 0, 0] }")
        .collect::<Vec<_>>()
        .join(", ");
    let package = effects_package(
        &["page.overlay"],
        "",
        &format!("return {{ effects: {{ overlays: [{overlays}] }} }};"),
    );
    run_fault("effects-limit-overlays", &package, event("open"), Fault::Limit)?;
    let items = (0..65)
        .map(|_| r#"{"path":[["M",0,0],["L",1,1]],"fill":1}"#)
        .collect::<Vec<_>>()
        .join(",");
    let package = effects_package(
        &["vector.recipe"],
        "",
        &format!("return {{ effects: {{ vector: {{ rect: [0, 0, 100, 100], items: [{items}] }} }} }};"),
    );
    run_fault("effects-limit-vector", &package, event("open"), Fault::Limit)?;
    let keys = (0..33).map(|i| format!("k{i}: \"x\"")).collect::<Vec<_>>().join(",");
    let package = effects_package(
        &["metadata.propose"],
        "",
        &format!("return {{ effects: {{ metadata: {{{keys}}} }} }};"),
    );
    run_fault("effects-limit-metadata", &package, event("open"), Fault::Limit)?;
    let package = effects_package(&["export.text"], "", r#"return { output: "exported" };"#);
    let frame = run_frame("effects-export-text", &package, event("open"))?;
    expect_eq!("effects-export-text-value", frame.output.as_deref(), Some("exported"));
    let package = effects_package(&["output.text"], "", r#"return { output: "legacy" };"#);
    let frame = run_frame("effects-legacy-text", &package, event("open"))?;
    expect_eq!("effects-legacy-text-value", frame.output.as_deref(), Some("legacy"));
    let literal = "y".repeat(5000);
    let package = effects_package(&["export.text"], "", &format!(r#"return {{ output: "{literal}" }};"#));
    let frame = run_frame("effects-long-text", &package, event("open"))?;
    let text = check_output("effects-long-text", &frame.output)?;
    expect_eq!("effects-long-text-len", text.len(), 5000);
    Ok(ApiReport::default())
}

fn proposals_scenario() -> Result<ApiReport, Failure> {
    use std::sync::Arc;
    let source = r#"return {
  effects: {
    edits: [
      { kind: "add_highlight", rect: [20, 30, 140, 18], text: "Marked", color: 16764096 },
      { kind: "add_note", rect: [30, 90, 24, 24], text: "A note", color: 16761415 },
      { kind: "add_callout", rect: [40, 140, 180, 36], text: "Callout", color: 2450411 },
      { kind: "add_stamp", rect: [40, 200, 140, 32], text: "Reviewed", color: 2039895 }
    ],
    vector: {
      rect: [40, 260, 160, 80],
      items: [
        { path: [["M", 1, 1], ["L", 79, 1], ["L", 79, 39], ["L", 1, 39], ["Z"]], fill: 16711680, stroke: 1118481, width: 1 },
        { text: "Plot", x: 6, y: 8, size: 12, fill: 1118481 }
      ]
    },
    metadata: { title: "Proposed title", author: "Tear author" }
  }
};"#;
    let package = effects_package(&["document.edit", "vector.recipe", "metadata.propose"], "", source);
    let frame = run_frame("proposal-frame", &package, event("open"))?;
    let effects = frame.effects;
    let bytes = common::pages_by_width(&[612]);
    let doc = reader_core::Document::from_bytes(bytes.clone(), None)
        .map_err(|e| Failure::assert("proposal-doc", e.to_string()))?;
    let op = reader_ops::edit::plugin::apply(
        &doc,
        0,
        &effects.edits,
        effects.vector.as_ref(),
        effects.metadata.as_ref(),
    )
    .map_err(|e| Failure::assert("proposal-apply", e))?;
    let mut edit_doc = reader_ops::edit::open(Arc::new(reader_ops::Bytes::Owned(bytes.clone())), None, None)
        .map_err(|e| Failure::assert("proposal-open", e.to_string()))?;
    edit_doc
        .apply(op)
        .map_err(|e| Failure::assert("proposal-edit-apply", e.to_string()))?;
    let list = annots::list(&edit_doc, 0).map_err(|e| Failure::assert("proposal-annots", e.to_string()))?;
    let count = |subtype: &str| list.iter().filter(|a| a.subtype == subtype).count();
    expect_eq!("proposal-highlight", count("Highlight"), 1);
    expect_eq!("proposal-note", count("Text"), 1);
    expect_eq!("proposal-callout", count("FreeText"), 1);
    expect_eq!("proposal-stamp", count("Stamp"), 1);
    let note = list
        .iter()
        .find(|a| a.subtype == "Text")
        .and_then(|a| a.markup.as_ref())
        .and_then(|m| m.contents.as_deref());
    expect_eq!("proposal-note-text", note, Some("A note"));
    let meta = reader_ops::edit::get_metadata(&edit_doc, false);
    expect_eq!("proposal-title", meta.title.as_deref(), Some("Proposed title"));
    expect_eq!("proposal-author", meta.author.as_deref(), Some("Tear author"));
    expect_eq!("proposal-history", edit_doc.history().len(), 1);
    let saved = edit_doc
        .to_bytes(&reader_ops::edit::SaveOptions {
            new_file: true,
            ..Default::default()
        })
        .map_err(|e| Failure::assert("proposal-save", e.to_string()))?;
    let reopened = reader_core::Document::from_bytes(saved, None)
        .map_err(|e| Failure::assert("proposal-reopen", e.to_string()))?;
    let query = reader_ops::query::page(&reopened, 0);
    let words = query
        .get("words")
        .and_then(Value::as_array)
        .map(|words| {
            words
                .iter()
                .filter_map(|word| word.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default();
    if !words.contains("Plot") {
        return Err(Failure::assert(
            "proposal-vector-text",
            format!("vector text not found after save: {words:?}"),
        ));
    }
    if query
        .get("paths")
        .and_then(Value::as_array)
        .is_none_or(|paths| paths.is_empty())
    {
        return Err(Failure::assert(
            "proposal-vector-path",
            "vector path not found after save",
        ));
    }
    edit_doc
        .undo()
        .map_err(|e| Failure::assert("proposal-undo", e.to_string()))?;
    expect_eq!("proposal-undo-history", edit_doc.can_undo(), false);
    let undone = annots::list(&edit_doc, 0).map_err(|e| Failure::assert("proposal-undo-annots", e.to_string()))?;
    expect_eq!("proposal-undo-clean", undone.len(), 0);
    let undone_meta = reader_ops::edit::get_metadata(&edit_doc, false);
    expect_eq!("proposal-undo-title", undone_meta.title, None::<String>);
    let wrapped = json!({ "changes": { "title": "Wrapped" } });
    let op = reader_ops::edit::plugin::apply(&doc, 0, &[], None, Some(&wrapped))
        .map_err(|e| Failure::assert("proposal-wrap", e))?;
    let mut wrapped_doc = reader_ops::edit::open(Arc::new(reader_ops::Bytes::Owned(bytes.clone())), None, None)
        .map_err(|e| Failure::assert("proposal-wrap-open", e.to_string()))?;
    wrapped_doc
        .apply(op)
        .map_err(|e| Failure::assert("proposal-wrap-apply", e.to_string()))?;
    expect_eq!(
        "proposal-wrap-title",
        reader_ops::edit::get_metadata(&wrapped_doc, false).title.as_deref(),
        Some("Wrapped")
    );
    expect_eq!(
        "proposal-empty",
        reader_ops::edit::plugin::apply(&doc, 0, &[], None, None).is_err(),
        true
    );
    expect_eq!(
        "proposal-bad-page",
        reader_ops::edit::plugin::apply(&doc, 1, &effects.edits, None, None).is_err(),
        true
    );
    expect_eq!(
        "proposal-outside-edit",
        reader_ops::edit::plugin::apply(
            &doc,
            0,
            &[json!({"kind": "add_highlight", "rect": [600, 10, 40, 12]})],
            None,
            None
        )
        .is_err(),
        true
    );
    expect_eq!(
        "proposal-stamp-text",
        reader_ops::edit::plugin::apply(
            &doc,
            0,
            &[json!({"kind": "add_stamp", "rect": [10, 10, 100, 24]})],
            None,
            None
        )
        .is_err(),
        true
    );
    expect_eq!(
        "proposal-bad-metadata",
        reader_ops::edit::plugin::apply(&doc, 0, &[], None, Some(&json!({"bogus": "x"}))).is_err(),
        true
    );
    let recipe = json!({
        "rect": [10, 10, 100, 60],
        "items": [
            { "path": [["M", 1, 1], ["L", 20, 20]], "stroke": 255, "width": 2 },
            { "text": "V", "x": 4, "y": 4, "size": 8, "fill": 0 }
        ]
    });
    expect_eq!(
        "proposal-recipe-ok",
        reader_ops::edit::recipe::stamp(&doc, 0, &recipe).is_ok(),
        true
    );
    expect_eq!(
        "proposal-recipe-page",
        reader_ops::edit::recipe::stamp(&doc, 1, &recipe).is_err(),
        true
    );
    let outside_rect = json!({
        "rect": [600, 10, 100, 60],
        "items": [{ "path": [["M", 0, 0], ["L", 20, 20]], "fill": 0 }]
    });
    expect_eq!(
        "proposal-recipe-outside-page",
        reader_ops::edit::recipe::stamp(&doc, 0, &outside_rect).is_err(),
        true
    );
    let outside_local = json!({
        "rect": [10, 10, 100, 60],
        "items": [{ "path": [["M", 0, 0], ["L", 200, 10]], "fill": 0 }]
    });
    expect_eq!(
        "proposal-recipe-outside-local",
        reader_ops::edit::recipe::stamp(&doc, 0, &outside_local).is_err(),
        true
    );
    let empty_items = json!({ "rect": [10, 10, 100, 60], "items": [] });
    expect_eq!(
        "proposal-recipe-empty",
        reader_ops::edit::recipe::stamp(&doc, 0, &empty_items).is_err(),
        true
    );
    let empty_text = json!({
        "rect": [10, 10, 100, 60],
        "items": [{ "text": "", "x": 0, "y": 0, "size": 8, "fill": 0 }]
    });
    expect_eq!(
        "proposal-recipe-text",
        reader_ops::edit::recipe::stamp(&doc, 0, &empty_text).is_err(),
        true
    );
    Ok(ApiReport::default())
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

fn api_scenario(kind: ApiKind, bug: bool, ctx: &HostCtx) -> Result<ApiReport, Failure> {
    let mut report = ApiReport::default();
    match kind {
        ApiKind::Capabilities => return capabilities_scenario(),
        ApiKind::Assets => return assets_scenario(ctx),
        ApiKind::Bundled => return bundled_scenario(),
        ApiKind::Context => return context_scenario(),
        ApiKind::Effects => return effects_scenario(),
        ApiKind::Proposals => return proposals_scenario(),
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
                ..Event::default()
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
                ..Event::default()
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
                        ..Event::default()
                    }
                } else {
                    Event {
                        action: "clear".into(),
                        values: BTreeMap::new(),
                        strokes: Vec::new(),
                        document: document(),
                        ..Event::default()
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
                ..Event::default()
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
        Ok(Reply::Api(api_scenario(kind, ctx.bug.as_deref() == Some(BUG), ctx)?))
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
    fn start(dir: PathBuf, bug: bool, setup: fn(&mut Rt) -> Result<(), String>) -> Result<Self, Failure> {
        let pdf = dir.join("blank.pdf");
        std::fs::write(&pdf, common::pages_by_width(&[612]))
            .map_err(|e| Failure::assert("plugins/fixture", e.to_string()))?;
        let (tx, rx) = channel();
        let (ready, built) = channel();
        let join = std::thread::Builder::new()
            .name("plugins-app".into())
            .spawn(move || owner(pdf, rx, ready, setup))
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

fn owner(pdf: PathBuf, rx: Receiver<Cmd>, ready: Sender<Result<(), String>>, setup: fn(&mut Rt) -> Result<(), String>) {
    reader_desktop::init_headless_process();
    let built: Result<Rt, String> = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<Rt, String> {
        let app = reader_desktop::build_headless_app(WINDOW);
        let mut rt = app.headless_runtime(WINDOW, Env::new(false, 1.0));
        rt.frame(FRAME);
        rt.state.open_path(pdf);
        wait_document(&mut rt)?;
        setup(&mut rt)?;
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
    // Keep the two signature fixtures (Liquid ink and Inspector) at their stable slots and
    // replace the extra bundled tools with this suite's six fixture packages. The extra bundled
    // tools are driven by the API suite's bundled scenario instead, so the eight installed slots
    // this app models stay full.
    rt.state.plugins.entries.truncate(2);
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
        let busy = rt.state.plugins.entries.iter().any(|e| e.busy());
        // A document reader waits for its capability-filtered sample before it runs open, so
        // an enabled reader with no frame yet is still settling.
        let waiting_reads = rt.state.plugins.entries.iter().any(|e| {
            e.enabled && e.fault.is_none() && e.frame.is_none() && e.package.manifest.has(Capability::DocumentRead)
        });
        if !busy && !waiting_reads {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("plugin worker did not settle".into());
        }
        rt.invalidate();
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
        AppRunner::start(dir, ctx.bug.as_deref() == Some(BUG), install_fixtures)
    }

    fn act(&self, app: &mut AppRunner, action: Action, _ctx: &HostCtx) -> Result<Reply, Failure> {
        let bug = app.bug;
        let leave_busy = matches!(&action, Action::LeaveBusy { .. });
        app.run(move |rt| {
            let reply = apply_action(rt, &action, bug)?;
            // Edits invalidate the document sample on the next host frame. Observe
            // that revision before accepting another action, including an immediate undo.
            if matches!(action, Action::Place { .. } | Action::Undo) {
                rt.invalidate();
                rt.frame(FRAME);
            }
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

    fn refresh_document(&mut self) {
        let probe = &mut self.entries[PROBE];
        if probe.enabled {
            probe.runs += 1;
            probe.label = Some(format!("Runs {} open", probe.runs));
        }
        self.entries[INSPECTOR].output = false;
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
    if text.is_empty() || text.len() > reader_plugins::MAX_OUTPUT_BYTES {
        return Err(Failure::assert(
            format!("{name}-bounded"),
            format!(
                "output length {} is outside 1..={}",
                text.len(),
                reader_plugins::MAX_OUTPUT_BYTES
            ),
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
        ApiKind::Capabilities
        | ApiKind::Assets
        | ApiKind::Bundled
        | ApiKind::Context
        | ApiKind::Effects
        | ApiKind::Proposals => {}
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
            ApiKind::Capabilities,
            ApiKind::Assets,
            ApiKind::Bundled,
            ApiKind::Context,
            ApiKind::Effects,
            ApiKind::Proposals,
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
                s.refresh_document();
                s.placements += 1;
                s.history += 1;
                s.can_undo = true;
            }
            Action::Undo => {
                s.refresh_document();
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

const FLOW_PROPOSAL: usize = 0;
const FLOW_OVERLAY: usize = 1;
const FLOW_DENIED: usize = 2;

fn flow_proposal_package() -> Package {
    let manifest = r#"api_version = 1
id = "tear-proposal"
name = "Tear proposal"
version = "1.0.0"
entry = "main.js"
capabilities = ["document.read", "document.edit", "ui.surface", "vector.recipe", "metadata.propose"]

[contributes]
panels = ["proposal"]
"#;
    let source = r#"const c = event.context;
const page = c ? c.page : 0;
return {
  controls: [{ kind: "label", text: "Proposal page " + page }],
  effects: {
    edits: [{ kind: "add_highlight", rect: [20, 30, 140, 18], text: "Marked", color: 0xf0c419 }],
    vector: {
      rect: [40, 80, 120, 60],
      items: [
        { path: [["M", 0, 0], ["L", 60, 0], ["L", 60, 30], ["L", 0, 30], ["Z"]], fill: 0x2f6fed },
        { text: "Lab", x: 4, y: 4, size: 10, fill: 0x111111 }
      ]
    },
    metadata: { title: "Proposed title" }
  }
};"#;
    Package::new(manifest, source, None).expect("flow proposal package")
}

fn flow_overlay_package() -> Package {
    let manifest = r#"api_version = 1
id = "tear-overlay"
name = "Tear overlay"
version = "1.0.0"
entry = "main.js"
capabilities = ["document.read", "document.edit", "ui.surface", "page.overlay"]

[contributes]
panels = ["overlay"]
"#;
    let source = r#"const c = event.context;
const page = c ? c.page : 0;
return {
  controls: [{ kind: "label", text: "Overlay page " + page }],
  effects: {
    overlays: [{ kind: "card", rect: [100, 100, 300, 260], text: "Click me", color: 0x2f6fed }],
    edits: [{ kind: "add_note", rect: [30, 90, 24, 24], text: "Overlay note", color: 0x2f6fed }]
  }
};"#;
    Package::new(manifest, source, None).expect("flow overlay package")
}

fn flow_denied_package() -> Package {
    let manifest = r#"api_version = 1
id = "tear-denied"
name = "Tear denied"
version = "1.0.0"
entry = "main.js"
capabilities = ["ui.surface", "document.edit"]
"#;
    let source = r#"return {
  effects: { overlays: [{ kind: "card", rect: [10, 10, 50, 30], text: "Denied", color: 0x2f6fed }] }
};"#;
    Package::new(manifest, source, None).expect("flow denied package")
}

fn install_flow_fixtures(rt: &mut Rt) -> Result<(), String> {
    rt.state.plugins.entries.truncate(0);
    for package in [flow_proposal_package(), flow_overlay_package(), flow_denied_package()] {
        hp::install(&mut rt.state, Ok(package));
        if rt.state.plugins.error.is_some() {
            return Err("flow fixture package was rejected".into());
        }
    }
    if rt.state.plugins.entries.len() != 3 {
        return Err(format!(
            "expected 3 flow entries, got {}",
            rt.state.plugins.entries.len()
        ));
    }
    Ok(())
}

fn settle_flow(rt: &mut Rt, idx: usize) -> Result<(), String> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match rt.state.plugins.entries.get(idx) {
            None => return Err("missing flow entry".into()),
            Some(entry) if entry.fault.is_some() => {
                return Err(format!("flow plugin faulted: {:?}", entry.fault));
            }
            Some(entry) if entry.enabled && !entry.busy() && entry.frame.is_some() => {
                rt.invalidate();
                rt.frame(FRAME);
                return Ok(());
            }
            _ => {}
        }
        if Instant::now() >= deadline {
            return Err("flow plugin did not settle".into());
        }
        rt.invalidate();
        rt.frame(FRAME);
        std::thread::yield_now();
    }
}

fn flow_label(rt: &Rt, idx: usize) -> Option<String> {
    rt.state
        .plugins
        .entries
        .get(idx)?
        .frame
        .as_ref()?
        .controls
        .iter()
        .find_map(control_label)
}

fn annotations(rt: &Rt) -> Result<Vec<(String, Option<String>)>, String> {
    let tab = rt.state.tab().ok_or("no tab")?;
    let editor = tab.edit.editor.as_ref().ok_or("no editor")?;
    let list = annots::list(&editor.doc, 0).map_err(|e| e.to_string())?;
    Ok(list
        .into_iter()
        .map(|a| (a.subtype, a.markup.and_then(|m| m.contents)))
        .collect())
}

/// Built-in formats and other plugins may put this card below the fold. Reveal it
/// through the settings scroll view, then use the same hit test as a pointer click.
fn apply_plugin_changes(rt: &mut Rt, key: &'static str, skip_reveal: bool) -> Result<(), String> {
    rt.update(|s, tx| reader_desktop::settings::open_at(s, "plugins", tx));
    rt.invalidate();
    rt.frame(FRAME);
    if !skip_reveal {
        rt.update(|_, tx| {
            tx.instant();
            tx.scroll_into_view_in("settings-scroll", key);
        });
        rt.frame(FRAME);
    }
    rt.try_click(key).map_err(|e| e.to_string())?;
    rt.frame(FRAME);
    Ok(())
}

fn apply_flow_action(rt: &mut Rt, action: FlowAction, skip_reveal: bool) -> Result<(), String> {
    match action {
        FlowAction::EnableProposal => {
            hp::enable(&mut rt.state, FLOW_PROPOSAL);
            settle_flow(rt, FLOW_PROPOSAL)?;
            let entry = rt
                .state
                .plugins
                .entries
                .get(FLOW_PROPOSAL)
                .ok_or("missing proposal entry")?;
            if !entry.enabled || entry.fault.is_some() {
                return Err("proposal did not enable".into());
            }
            let label = flow_label(rt, FLOW_PROPOSAL);
            if label.as_deref() != Some("Proposal page 1") {
                return Err(format!("proposal context label was {label:?}, expected page 1"));
            }
            let effects = &entry.frame.as_ref().ok_or("proposal frame missing")?.effects;
            if effects.edits.len() != 1 || effects.vector.is_none() || effects.metadata.is_none() {
                return Err("proposal frame did not carry edits, vector and metadata".into());
            }
        }
        FlowAction::ApplyProposal => {
            settle_flow(rt, FLOW_PROPOSAL)?;
            apply_plugin_changes(rt, "plugin-effects-tear-proposal-apply", skip_reveal)?;
            let list = annotations(rt)?;
            let highlights = list
                .iter()
                .filter(|(subtype, _)| subtype.as_str() == "Highlight")
                .count();
            if highlights != 1 || list.len() != 1 {
                return Err(format!("expected one proposed highlight, got {list:?}"));
            }
            let tab = rt.state.tab().ok_or("no tab")?;
            let editor = tab.edit.editor.as_ref().ok_or("no editor")?;
            let meta = reader_ops::edit::get_metadata(&editor.doc, false);
            if meta.title.as_deref() != Some("Proposed title") {
                return Err(format!("proposal metadata title was {:?}", meta.title));
            }
            if editor.doc.history().len() != 1 {
                return Err("proposal did not apply as one undo step".into());
            }
            if !rt
                .state
                .plugins
                .entries
                .get(FLOW_PROPOSAL)
                .is_some_and(|entry| entry.enabled && entry.fault.is_none())
            {
                return Err("proposal entry was not healthy after apply".into());
            }
            settle_flow(rt, FLOW_PROPOSAL)?;
            let label = flow_label(rt, FLOW_PROPOSAL);
            if label.as_deref() != Some("Proposal page 1") {
                return Err(format!("proposal did not refresh with the new revision: {label:?}"));
            }
        }
        FlowAction::UndoProposal => {
            reader_desktop::settings::close(&mut rt.state);
            reader_desktop::edit::undo(&mut rt.state);
            rt.invalidate();
            rt.frame(FRAME);
            let list = annotations(rt)?;
            if !list.is_empty() {
                return Err(format!("undo left annotations {list:?}"));
            }
            let tab = rt.state.tab().ok_or("no tab")?;
            if let Some(editor) = &tab.edit.editor {
                let meta = reader_ops::edit::get_metadata(&editor.doc, false);
                if meta.title.is_some() {
                    return Err(format!("undo left metadata title {:?}", meta.title));
                }
                if editor.doc.can_undo() {
                    return Err("undo left the proposal in history".into());
                }
            }
        }
        FlowAction::EnableDenied => {
            hp::enable(&mut rt.state, FLOW_DENIED);
            let deadline = Instant::now() + TIMEOUT;
            loop {
                match rt.state.plugins.entries.get(FLOW_DENIED) {
                    Some(entry) if entry.fault == Some(Fault::Denied) && !entry.enabled => break,
                    Some(entry) if entry.fault.is_some() => {
                        return Err(format!("denied plugin fault was {:?}", entry.fault));
                    }
                    Some(entry) if entry.enabled && !entry.busy() && entry.frame.is_some() => {
                        return Err("a plugin without page.overlay delivered overlays".into());
                    }
                    _ => {}
                }
                if Instant::now() >= deadline {
                    return Err("denied plugin did not settle".into());
                }
                rt.invalidate();
                rt.frame(FRAME);
                std::thread::yield_now();
            }
        }
        FlowAction::EnableOverlay => {
            reader_desktop::settings::close(&mut rt.state);
            hp::enable(&mut rt.state, FLOW_OVERLAY);
            settle_flow(rt, FLOW_OVERLAY)?;
            let entry = rt
                .state
                .plugins
                .entries
                .get(FLOW_OVERLAY)
                .ok_or("missing overlay entry")?;
            if !entry.enabled || entry.fault.is_some() {
                return Err("overlay did not enable".into());
            }
            let label = flow_label(rt, FLOW_OVERLAY);
            if label.as_deref() != Some("Overlay page 1") {
                return Err(format!("overlay context label was {label:?}, expected page 1"));
            }
            let effects = &entry.frame.as_ref().ok_or("overlay frame missing")?.effects;
            if effects.overlays.len() != 1 || effects.edits.len() != 1 {
                return Err("overlay frame did not carry its overlay and edit".into());
            }
            rt.invalidate();
            rt.frame(FRAME);
            if rt.find("plugin-overlay-1-0").is_none() {
                return Err("overlay element was not painted on the page".into());
            }
        }
        FlowAction::ClickOverlay => {
            settle_flow(rt, FLOW_OVERLAY)?;
            rt.invalidate();
            rt.frame(FRAME);
            if rt.find("page-0").is_none() {
                return Err("page was not visible for the overlay click".into());
            }
            rt.try_click("plugin-overlay-1-0").map_err(|e| e.to_string())?;
            rt.frame(FRAME);
            let list = annotations(rt)?;
            if !list.is_empty() {
                return Err(format!("a page-overlay click accepted pending edits: {list:?}"));
            }
            if rt.state.tab().and_then(|tab| tab.edit.editor.as_ref()).is_some_and(|editor| editor.doc.can_undo()) {
                return Err("a page-overlay click created an undo step".into());
            }
            apply_plugin_changes(rt, "plugin-effects-tear-overlay-apply", skip_reveal)?;
            let list = annotations(rt)?;
            let notes = list
                .iter()
                .filter(|(subtype, text)| subtype.as_str() == "Text" && text.as_deref() == Some("Overlay note"))
                .count();
            if notes != 1 {
                return Err(format!("explicit overlay acceptance did not apply its note: {list:?}"));
            }
            if !rt
                .state
                .plugins
                .entries
                .get(FLOW_OVERLAY)
                .is_some_and(|entry| entry.enabled && entry.fault.is_none())
            {
                return Err("overlay entry was not healthy after click".into());
            }
            settle_flow(rt, FLOW_OVERLAY)?;
            let label = flow_label(rt, FLOW_OVERLAY);
            if label.as_deref() != Some("Overlay page 1") {
                return Err(format!("overlay did not refresh with the new revision: {label:?}"));
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum FlowAction {
    EnableProposal,
    ApplyProposal,
    UndoProposal,
    EnableOverlay,
    ClickOverlay,
    EnableDenied,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct FlowModel {
    enabled_proposal: bool,
    applied: bool,
    undone: bool,
    enabled_overlay: bool,
    clicked: bool,
    denied: bool,
}

impl FlowModel {
    fn next(&self) -> Option<FlowAction> {
        if !self.enabled_proposal {
            Some(FlowAction::EnableProposal)
        } else if !self.applied {
            Some(FlowAction::ApplyProposal)
        } else if !self.undone {
            Some(FlowAction::UndoProposal)
        } else if !self.enabled_overlay {
            Some(FlowAction::EnableOverlay)
        } else if !self.clicked {
            Some(FlowAction::ClickOverlay)
        } else if !self.denied {
            Some(FlowAction::EnableDenied)
        } else {
            None
        }
    }
}

struct FlowHost;

impl Host for FlowHost {
    type App = AppRunner;
    type Action = FlowAction;
    type Reply = Reply;
    type Snap = ();

    fn open(&self, ctx: &HostCtx) -> Result<AppRunner, Failure> {
        let dir = common::trial_dir(ctx, "plugins-flow")?;
        AppRunner::start(dir, false, install_flow_fixtures)
    }

    fn act(&self, app: &mut AppRunner, action: FlowAction, ctx: &HostCtx) -> Result<Reply, Failure> {
        let skip_reveal = ctx.bug.as_deref() == Some("plugins-flow-offscreen-apply");
        app.run(move |rt| {
            apply_flow_action(rt, action, skip_reveal)?;
            Ok(Reply::Ack)
        })
        .map_err(|e| Failure::assert("plugins-flow", e))
    }

    fn observe(&self, _app: &AppRunner, _ctx: &HostCtx) -> Option<()> {
        Some(())
    }
}

struct PluginsFlow;

impl Test for PluginsFlow {
    type State = FlowModel;
    type Action = FlowAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "plugins-flow".into(),
            bug: Some("plugins-flow-offscreen-apply".into()),
            description: Some(
                "Desktop plugin proposals and overlays end to end: context-gated proposal, explicit Apply changes button with undo, painted overlay never grants consent"
                    .into(),
            ),
            max_steps: Some(8),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("plugins-flow", FlowHost)
    }

    fn state(&self) -> FlowModel {
        FlowModel::default()
    }

    fn choices(&self, w: &World<'_, FlowModel>) -> Vec<Choice<FlowAction>> {
        w.state
            .next()
            .map(|action| vec![Choice::exact(action)])
            .unwrap_or_default()
    }

    fn act(&self, w: &mut World<'_, FlowModel>, action: FlowAction) -> Result<(), Failure> {
        let model = &mut *w.state;
        match action {
            FlowAction::EnableProposal => model.enabled_proposal = true,
            FlowAction::ApplyProposal => model.applied = true,
            FlowAction::UndoProposal => model.undone = true,
            FlowAction::EnableOverlay => model.enabled_overlay = true,
            FlowAction::ClickOverlay => model.clicked = true,
            FlowAction::EnableDenied => model.denied = true,
        }
        w.send("plugins-flow", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, FlowModel>, _sent: &Sent, reply: Value) -> Result<(), Failure> {
        let reply: Reply =
            serde_json::from_value(reply).map_err(|e| Failure::assert("plugins-flow-reply", e.to_string()))?;
        if !matches!(reply, Reply::Ack) {
            return Err(Failure::assert("plugins-flow-ack", "expected an acknowledgement"));
        }
        Ok(())
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(Plugins), Box::new(PluginsFlow)]
}
