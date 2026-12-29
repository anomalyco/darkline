//! Only a document prompt may go through the system URL handler. For a passage,
//! even an edited prompt always takes the clipboard route.
use std::path::{Component, Path};

pub const NEW: &str = "opencode://new-session";

pub fn encode(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

pub enum Request {
    Document(String),
    Clipboard(String),
    Open,
}

impl Request {
    pub fn prompt(text: String, selection: bool) -> Self {
        if selection { Self::Clipboard(text) } else { Self::Document(text) }
    }

    /// Take the private payload before dispatch. Only the bare launch request
    /// crosses the worker boundary for selections.
    pub fn take_clipboard(&mut self) -> Option<String> {
        if let Self::Clipboard(text) = self {
            let text = std::mem::take(text);
            *self = Self::Open;
            Some(text)
        } else {
            None
        }
    }

    /// `registered` comes exclusively from the live project registry. The local
    /// directory check runs on the launch worker, never while drawing the menu.
    pub fn url(&self, registered: Option<&Path>) -> String {
        let Self::Document(prompt) = self else { return NEW.into() };
        let Some(dir) = registered else { return NEW.into() };
        let Some(path) = dir.to_str() else { return NEW.into() };
        if !dir.is_absolute()
            || dir.parent().is_none()
            || path.starts_with("//")
            || path.starts_with(r"\\")
            || dir.components().any(|c| c == Component::ParentDir)
            || !dir.is_dir()
        {
            return NEW.into();
        }
        let url = format!("{NEW}?directory={}&prompt={}", encode(path), encode(prompt));
        // Keep a long edit intact even with a handler that limits the URL length.
        if url.len() > 8000 { NEW.into() } else { url }
    }
}
