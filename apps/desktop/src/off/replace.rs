//! Replace without the `agents` feature (the browser build, which hasn't the shared document
//! tools it runs on): no replace row. The real module is src/edit/replace.rs.

use crate::app::App;
use rune::El;
use rune_kit::Kit;

#[derive(Default)]
pub struct State {
    pub note: Vec<String>,
}

pub fn poll(_: &mut App) -> bool {
    false
}

pub fn rows(_: &App, _: &Kit, _: bool) -> Vec<El> {
    Vec::new()
}
