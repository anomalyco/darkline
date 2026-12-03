//! The product's name and identifiers: the one place they are spelled. Everything else
//! (window title, app menu, state folders, bundle and package scripts) derives from these. See
//! AGENTS.md before renaming.

/// Display name: window title, app menu, bundle name.
pub const NAME: &str = "Darkline";

/// Reverse-DNS identifier: the macOS bundle identifier, the Linux app id (Wayland `app_id`,
/// X11 `WM_CLASS`, the .desktop file and icon names), and the folder id for config, state and
/// caches (`rune::dirs::AppDirs`).
pub const BUNDLE_ID: &str = "anomaly.darkline";

/// Prefix for environment variables the app reads (`READER_TRACE`): generic, so a rename never
/// touches them.
pub const ENV_PREFIX: &str = "READER";

/// Where About's links go.
pub const WEBSITE: &str = "https://anoma.ly/darkline";
pub const SOURCE: &str = "https://github.com/anomalyco/darkline";

/// Who makes it, as About's foot names it, and where its wordmark goes.
pub const MAKER: &str = "Anomaly";
pub const MAKER_URL: &str = "https://anoma.ly";

pub fn env_var(suffix: &str) -> String {
    format!("{ENV_PREFIX}_{suffix}")
}
