//! Replace without the `agents` feature (the browser build, which hasn't the shared document
//! tools it runs on): no chevron, no replace row, no toast or error pill. The real module is src/edit/replace.rs.

use crate::app::App;
use rune::{El, Tx};
use rune_kit::Kit;

pub fn poll(_: &mut App) -> bool {
    false
}

pub fn tick(_: &mut App, _: &mut Tx) -> bool {
    false
}

pub fn toggle(_: &mut App, _: &mut Tx) {}

pub fn dismiss(_: &mut App) {}

pub fn chevron(_: &App, _: &Kit) -> Option<El> {
    None
}

pub fn rows(_: &App, _: &Kit, _: bool) -> Vec<El> {
    Vec::new()
}

pub fn toast(_: &App, _: &Kit) -> Option<El> {
    None
}

pub fn error_pill(_: &App, _: &Kit) -> Option<El> {
    None
}

pub fn row_open(_: &App) -> bool {
    false
}
