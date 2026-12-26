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

/// Whether `id` is a valid Flatpak application ID: reverse-DNS with at least three segments,
/// each starting with an ASCII letter or `_`, containing ASCII letters, digits and `_`, and
/// with hyphens allowed only in the last segment.
pub fn is_valid_flatpak_id(id: &str) -> bool {
    if id.is_empty() || id.len() > 255 || !id.is_ascii() {
        return false;
    }
    let mut segments = id.split('.').peekable();
    let mut count = 0;
    while let Some(segment) = segments.next() {
        count += 1;
        let is_last = segments.peek().is_none();
        let mut bytes = segment.bytes();
        let Some(first) = bytes.next() else {
            return false;
        };
        if !(first.is_ascii_alphabetic() || first == b'_') {
            return false;
        }
        if !bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_' || (is_last && b == b'-')) {
            return false;
        }
    }
    count >= 3
}

/// The app id the desktop should see: `flatpak_id` when it is valid, else [`BUNDLE_ID`].
pub fn resolve_app_id(flatpak_id: Option<&str>) -> &str {
    match flatpak_id {
        Some(id) if is_valid_flatpak_id(id) => id,
        _ => BUNDLE_ID,
    }
}

/// The process's app id for the windowing system: inside a Flatpak sandbox, the valid
/// `FLATPAK_ID` the launcher sets; everywhere else, [`BUNDLE_ID`].
pub fn app_id() -> std::borrow::Cow<'static, str> {
    #[cfg(target_os = "linux")]
    if let Ok(id) = std::env::var("FLATPAK_ID") {
        return std::borrow::Cow::Owned(resolve_app_id(Some(&id)).to_owned());
    }
    std::borrow::Cow::Borrowed(BUNDLE_ID)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_ids() -> Vec<String> {
        vec![
            format!("ly.anoma.{NAME}"),
            "org.example.my-app".into(),
            "org._foo.Bar_2".into(),
            format!("org.example.{}", "a".repeat(243)),
        ]
    }

    fn invalid_ids() -> Vec<String> {
        vec![
            String::new(),
            "   ".into(),
            "org.exa\0mple.App".into(),
            "org/example.App".into(),
            "org\\example.App".into(),
            "org..example".into(),
            "org".into(),
            "org.example".into(),
            "1org.example.App".into(),
            "org.2example.App".into(),
            "org.my-app.example".into(),
            "org.example.-app".into(),
            format!("org.example.{}", "a".repeat(244)),
            "org.exämple.App".into(),
            "org.例.App".into(),
            "org.example.".into(),
            ".org.example".into(),
            "org.exa\nmple.App".into(),
            "\u{1}org.example".into(),
        ]
    }

    #[test]
    fn accepts_valid_flatpak_ids() {
        let ids = valid_ids();
        assert_eq!(ids[3].len(), 255);
        for id in ids {
            assert!(is_valid_flatpak_id(&id), "{id:?} should be valid");
            assert_eq!(resolve_app_id(Some(&id)), id.as_str());
        }
    }

    #[test]
    fn rejects_invalid_flatpak_ids_and_falls_back() {
        for id in invalid_ids() {
            assert!(!is_valid_flatpak_id(&id), "{id:?} should be invalid");
            assert_eq!(resolve_app_id(Some(&id)), BUNDLE_ID);
        }
        assert_eq!(resolve_app_id(None), BUNDLE_ID);
    }
}
