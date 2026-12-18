//! Bundled reference plugins: Liquid ink and Inspector.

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
    ]
}
