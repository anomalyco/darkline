//! Release notes embedded at build time and the shared "what's new" launch state.

#[path = "version.rs"]
mod version;
use std::sync::OnceLock;
use version::number;

include!(concat!(env!("OUT_DIR"), "/releases.rs"));

/// One release's notes, parsed from `docs/releases/<version>.md`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release<'a> {
    pub version: &'a str,
    pub title: &'a str,
    pub sections: Vec<Section<'a>>,
}

impl Release<'_> {
    pub fn badge(&self) -> String {
        format!("v{}", self.version)
    }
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

/// In numeric version order, newest first.
pub fn all() -> &'static [Release<'static>] {
    static ALL: OnceLock<Vec<Release<'static>>> = OnceLock::new();
    ALL.get_or_init(|| EMBEDDED.iter().filter_map(|&(v, md)| parse(v, md)).collect())
}

/// Development builds (0.0.0-dev-…) follow the newest notes. A missing release
/// file in a stable build must never pull in notes for a later release.
fn history_for(version: &str) -> &'static [Release<'static>] {
    let notes = all();
    let Some(upper) = number(version) else { return notes };
    let start = notes.partition_point(|r| number(r.version) > Some(upper));
    if start == notes.len() { notes } else { &notes[start..] }
}

pub fn for_version(version: &str) -> &'static Release<'static> {
    history_for(version).first().expect("at least one valid release")
}

fn history() -> &'static [Release<'static>] {
    static HISTORY: OnceLock<&[Release<'static>]> = OnceLock::new();
    HISTORY.get_or_init(|| history_for(CURRENT_VERSION))
}

pub fn current() -> &'static Release<'static> {
    &history()[0]
}

/// What's new state a launch returns and the UI keeps. Keep the range even after
/// the toast expires, so the menu can reopen the same notes this session.
#[derive(Default, Debug, Clone)]
pub struct WhatsNew {
    pub notice: bool,
    pub open: bool,
    updates: usize,
    expanded: bool,
}

impl WhatsNew {
    pub fn show(&mut self) {
        self.open = true;
        self.notice = false;
        self.expanded = false;
    }

    pub fn releases(&self) -> &'static [Release<'static>] {
        if self.expanded { history() } else { &history()[..self.updates.max(1)] }
    }

    /// Keep the range in reading order even inside a right-to-left header.
    pub fn badge(&self) -> String {
        match self.releases() {
            [newest, .., oldest] => format!("\u{2066}{}–{}\u{2069}", oldest.badge(), newest.version),
            _ => current().badge(),
        }
    }

    pub fn has_more(&self) -> bool {
        self.releases().len() < history().len()
    }

    pub fn show_all(&mut self) {
        self.expanded = true;
    }
}

fn unseen(history: &[Release<'_>], previous: Option<&str>) -> usize {
    let Some(lower) = previous.and_then(number) else { return 0 };
    history.partition_point(|r| number(r.version) > Some(lower))
}

/// Persist the published version even on a silent first run or downgrade.
pub fn launch(last_seen_version: &mut Option<String>) -> WhatsNew {
    let version = current().version;
    let updates = unseen(history(), last_seen_version.as_deref());
    *last_seen_version = Some(version.to_owned());
    WhatsNew { notice: updates > 0, updates, ..Default::default() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upgrade_includes_only_published_notes_since_the_previous_version() {
        let notes = history_for("1.9.18");
        let versions = |seen: &str| notes[..unseen(notes, Some(seen))].iter().map(|r| r.version).collect::<Vec<_>>();
        assert_eq!(versions("1.9.17"), ["1.9.18"]);
        assert_eq!(versions("1.9.12"), ["1.9.18", "1.9.17", "1.9.16", "1.9.15", "1.9.14", "1.9.13"]);
        let sparse = ["2.0.0", "1.10.0", "1.9.10", "1.9.8", "1.8.3"].map(|v| parse(v, "# Title\n## Section\n- Change").unwrap());
        assert_eq!(unseen(&sparse[1..], Some("1.8.3")), 3);
        assert_eq!(unseen(&sparse, Some("1.9.9")), 3);
        assert_eq!(unseen(&sparse, Some("1.9.8")), 3);
    }

    #[test]
    fn silent_launch_still_records_the_version_and_upgrade_is_offered_once() {
        for mut seen in [None, Some("999.0.0".into()), Some("0.0.0-dev.42".into()), Some("1.9".into())] {
            assert!(!launch(&mut seen).notice);
            assert_eq!(seen.as_deref(), Some(current().version));
            assert!(!launch(&mut seen).notice);
        }
        let mut seen = Some("1.9.12".into());
        let mut news = launch(&mut seen);
        assert!(news.notice);
        news.show();
        assert_eq!(news.releases().last().unwrap().version, "1.9.13");
        assert!(!launch(&mut seen).notice);
    }
}
