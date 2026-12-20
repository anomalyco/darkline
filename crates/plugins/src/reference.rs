//! Local reference packages. They are inert until explicitly enabled.

use crate::Package;

const LIQUID_INK_MANIFEST: &str = include_str!("../examples/liquid-ink/plugin.toml");
const LIQUID_INK_SOURCE: &str = include_str!("../examples/liquid-ink/main.js");
const LIQUID_INK_SHADER: &str = include_str!("../examples/liquid-ink/shade.wgsl");
const INSPECTOR_MANIFEST: &str = include_str!("../examples/inspector/plugin.toml");
const INSPECTOR_SOURCE: &str = include_str!("../examples/inspector/main.js");

/// The reference plugins shipped with the host.
pub fn bundled() -> Vec<Package> {
    vec![
        Package::new(LIQUID_INK_MANIFEST, LIQUID_INK_SOURCE, Some(LIQUID_INK_SHADER))
            .expect("bundled liquid ink plugin is valid"),
        Package::new(INSPECTOR_MANIFEST, INSPECTOR_SOURCE, None).expect("bundled inspector plugin is valid"),
        Package::with_assets(
            include_str!("../examples/reading-lens/plugin.toml"),
            include_str!("../examples/reading-lens/main.js"),
            [("lens".into(), LENS.to_vec())].into(),
        )
        .expect("valid reading lens"),
        Package::new(
            include_str!("../examples/pdf-linter-snap/plugin.toml"),
            include_str!("../examples/pdf-linter-snap/main.js"),
            None,
        )
        .expect("valid page linter"),
        Package::new(
            include_str!("../examples/table-vector-lab/plugin.toml"),
            include_str!("../examples/table-vector-lab/main.js"),
            None,
        )
        .expect("valid chart editor"),
        contour(),
        handwriting(),
    ]
}

/// Only this bounded, prevalidated page function is linked into the page presenter.
/// Package names are not trusted: compare the actual program, not its identifier.
pub const LENS: &[u8] = include_bytes!("../examples/reading-lens/lens.wgsl");

pub fn page_lens(package: &Package) -> bool {
    package.manifest.shader.as_ref().is_some_and(|graph| {
        graph.passes.len() == 1
            && package
                .assets
                .get(&graph.passes[0])
                .is_some_and(|source| source == LENS)
    }) && package.manifest.has(crate::Capability::PageShader)
}

fn contour() -> Package {
    Package::with_assets(
        include_str!("../examples/contour/plugin.toml"),
        include_str!("../examples/contour/main.js"),
        [
            (
                "deposit".into(),
                include_bytes!("../examples/contour/deposit.wgsl").to_vec(),
            ),
            (
                "material".into(),
                include_bytes!("../examples/contour/material.wgsl").to_vec(),
            ),
        ]
        .into(),
    )
    .expect("valid contour")
}

pub fn is_bundled(id: &str) -> bool {
    matches!(
        id,
        "liquid-ink"
            | "inspector"
            | "reading-lens"
            | "pdf-linter-snap"
            | "table-vector-lab"
            | "contour"
            | "handwriting"
    )
}

fn handwriting() -> Package {
    Package::with_assets(
        include_str!("../examples/handwriting/plugin.toml"),
        include_str!("../examples/handwriting/main.js"),
        [
            (
                "rush".into(),
                include_bytes!("../examples/handwriting/rush.ink").to_vec(),
            ),
            (
                "loop".into(),
                include_bytes!("../examples/handwriting/loop.ink").to_vec(),
            ),
            (
                "draft".into(),
                include_bytes!("../examples/handwriting/draft.ink").to_vec(),
            ),
            (
                "note".into(),
                include_bytes!("../examples/handwriting/note.ink").to_vec(),
            ),
            (
                "flourish".into(),
                include_bytes!("../examples/handwriting/flourish.ink").to_vec(),
            ),
            (
                "deposit".into(),
                include_bytes!("../examples/handwriting/deposit.wgsl").to_vec(),
            ),
            (
                "material".into(),
                include_bytes!("../examples/handwriting/material.wgsl").to_vec(),
            ),
        ]
        .into(),
    )
    .expect("valid handwriting package")
}

pub fn handwriting_tables(package: &Package) -> Option<[&[u8]; 5]> {
    let shader = package.manifest.shader.as_ref()?;
    let [deposit, material] = shader.passes.as_slice() else {
        return None;
    };
    if package.assets.get(deposit)?.as_slice() != include_bytes!("../examples/handwriting/deposit.wgsl")
        || package.assets.get(material)?.as_slice() != include_bytes!("../examples/handwriting/material.wgsl")
        || !package.manifest.has(crate::Capability::GpuOffscreen)
    {
        return None;
    }
    if shader.materials != ["blood", "watercolor", "fountain", "ballpoint"] {
        return None;
    }
    let names: &[String; 5] = shader.hands.as_slice().try_into().ok()?;
    Some(
        names
            .each_ref()
            .map(|name| package.assets.get(name).map_or(&[][..], Vec::as_slice)),
    )
}
