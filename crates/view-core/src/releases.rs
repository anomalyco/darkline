//! Release notes embedded at build time and the shared "what's new" launch state.

use std::sync::OnceLock;

include!(concat!(env!("OUT_DIR"), "/releases.rs"));

/// One release's notes, parsed from `docs/releases/<version>.md`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release<'a> {
    pub version: &'a str,
    pub title: &'a str,
    pub sections: Vec<Section<'a>>,
}

/// A release note section: a `## heading` and its `- bullets`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section<'a> {
    pub title: &'a str,
    pub bullets: Vec<&'a str>,
}

/// The same plain headings and bullets accepted by scripts/guardrails.sh.
pub fn parse<'a>(version: &'a str, markdown: &'a str) -> Option<Release<'a>> {
    let mut lines = markdown.lines().map(str::trim).filter(|line| !line.is_empty());
    let title = lines.next()?.strip_prefix("# ")?;
    let mut sections: Vec<Section<'a>> = Vec::new();
    for line in lines {
        if let Some(title) = line.strip_prefix("## ") {
            sections.push(Section { title, bullets: Vec::new() });
        } else {
            sections.last_mut()?.bullets.push(line.strip_prefix("- ")?);
        }
    }
    if sections.is_empty() || sections.iter().any(|s| s.bullets.is_empty()) {
        return None;
    }
    Some(Release { version, title, sections })
}

/// In numeric version order, oldest first.
pub fn all() -> &'static [Release<'static>] {
    static ALL: OnceLock<Vec<Release<'static>>> = OnceLock::new();
    ALL.get_or_init(|| EMBEDDED.iter().filter_map(|&(v, md)| parse(v, md)).collect())
}

/// Development builds use the newest published notes, not the build number or PWA digest.
pub fn for_version(version: &str) -> &'static Release<'static> {
    all().iter().find(|r| r.version == version).or_else(|| all().last()).expect("at least one valid release")
}

pub fn current() -> &'static Release<'static> {
    for_version(CURRENT_VERSION)
}

/// What's new state a launch returns and the UI keeps.
#[derive(Default, Debug, Clone)]
pub struct WhatsNew {
    pub notice: bool,
    pub open: bool,
}

impl WhatsNew {
    /// Opens the what's new screen and clears its unseen notice.
    pub fn show(&mut self) {
        self.open = true;
        self.notice = false;
    }
}

/// Compares the stored last-seen version with the running one, records the running one silently,
/// and returns a notice only when a previously stored version differs.
pub fn launch(last_seen_version: &mut Option<String>) -> WhatsNew {
    let version = current().version;
    let notice = last_seen_version.as_deref().is_some_and(|seen| seen != version);
    *last_seen_version = Some(version.to_owned());
    WhatsNew { notice, open: false }
}
