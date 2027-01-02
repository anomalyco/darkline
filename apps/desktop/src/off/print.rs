//! Printing without the `printing` feature (the browser build): the names the rest of the app
//! uses, doing nothing. The real module is src/print.

use crate::app::App;
use rune::Tx;

/// No dialogs to parent.
pub fn attach(app: rune::App<App>) -> rune::App<App> {
    app
}

/// No dialogs to parent (peer windows).
#[cfg(not(target_arch = "wasm32"))]
pub fn attach_shared(spec: rune::SharedWindowSpec<App>) -> rune::SharedWindowSpec<App> {
    spec
}
pub fn dialog_open(_: &App) -> bool {
    false
}
pub fn dialog(_: &App, _: &rune_kit::Kit, _: &mut Vec<rune::El>) {}
pub fn open(_s: &mut App, _tx: &mut Tx) {}
/// File ▸ Print all tabs… is desktop only: the browser build has no system print dialog or
/// spooler API, so the whole `printing` feature is off on wasm32 (see docs/plans.md).
pub fn open_all(_s: &mut App, _tx: &mut Tx) {}
/// No printable tabs without the desktop printing path (see `open_all`).
pub fn has_printable_tabs(_s: &App) -> bool {
    false
}
pub fn save_as_pdf(_s: &mut App, _tx: &mut Tx) {}
pub fn poll(_s: &mut App, _tx: &mut Tx) -> bool {
    false
}
pub fn pill(_s: &App) -> Option<String> {
    None
}
pub fn notice(_s: &App, _k: &rune_kit::Kit) -> Option<rune::El> {
    None
}
