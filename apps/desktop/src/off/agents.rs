//! Agents without the `agents` feature (the browser build, which can't listen on a socket or
//! start the CLI's bridge): the names the rest of the app uses, doing nothing. The real module is
//! src/agents.

use crate::app::App;
use rune::El;
use rune_kit::Kit;
use std::collections::HashMap;

pub const PREF_OPENCODE: &str = "agents.opencode";
pub const PREF_LOCAL: &str = "agents.local";

pub struct Session;

impl Session {
    pub fn name(&self) -> String {
        String::new()
    }
}

pub struct PasswordAsk {
    pub session: Session,
    pub path: std::path::PathBuf,
    pub focused: bool,
    pub wrong: bool,
}

#[derive(Default)]
pub struct Agents {
    pub password: Option<PasswordAsk>,
    pub steps: HashMap<u64, ()>,
}

pub fn pref(_key: &str) -> bool {
    false
}
pub fn set_opencode(_on: bool) {}
pub fn set_local(_on: bool) {}
pub fn start() {}
pub fn poll(_s: &mut App, _tx: &mut rune::Tx) -> bool {
    false
}
pub fn working(_s: &App) -> bool {
    false
}
pub fn stopped_now(_s: &App) -> bool {
    false
}
pub fn stop(_s: &mut App) {}
pub fn resume(_s: &mut App) {}
pub fn undo_title_now() -> Option<String> {
    None
}

pub mod view {
    use super::*;
    pub const H: f32 = 46.0;
    pub fn pill(_s: &App, _k: &Kit, _foot: f32) -> Option<El> {
        None
    }
    pub fn tab_mark(_s: &App, _tab: u64, _k: &Kit) -> Option<El> {
        None
    }
    pub fn pointers(_s: &App, _i: usize, _z: f32, _k: &Kit, e: El) -> El {
        e
    }
    pub fn offer(_s: &App, _k: &Kit, _window_w: Option<f32>) -> Option<El> {
        None
    }
}

pub mod connect {
    use super::*;
    pub fn dialog(_s: &App, _k: &Kit, _still: bool, _layer: &mut Vec<El>) {}
}

pub mod live {
    use super::*;
    pub fn give_password(_s: &mut App) {}
    pub fn decline_password(_s: &mut App) {}
}

pub mod local {
    /// `--mcp`: no bridge in this build.
    pub fn bridge() -> i32 {
        1
    }
}
