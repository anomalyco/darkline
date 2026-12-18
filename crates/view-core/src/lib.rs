//! Continuous page geometry and render planning shared by Rune hosts.
pub mod layout;
pub mod tiles;
pub mod icons;
pub mod releases;

/// The fallback at the end is the bundled web serif.
pub const SERIF: rune::Family = rune::Family::Named("Charter, Iowan Old Style, Palatino Linotype, Georgia, Noto Serif, DejaVu Serif, Liberation Serif, Caladea");
