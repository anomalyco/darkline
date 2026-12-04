//! Updates without the `updates` feature (the browser build: the page is the app, and the site
//! serves the newest): never checked. The real module is src/updater.

pub const BUILT: bool = false;

pub fn set_waker(_: rune::Waker) {}
pub fn on_quit(_relaunch: bool) {}

pub mod view {
    use crate::app::App;
    use rune::{El, Tx};
    use rune_kit::Kit;

    #[derive(Default)]
    pub struct Updates {
        pub restarting: bool,
    }

    pub fn start() {}
    pub fn poll(_: &mut App, _: &mut Tx) -> bool {
        false
    }
    pub fn quit_cancelled(_: &mut App) {}
    pub fn menu_title() -> &'static str {
        reader_i18n::t::check_for_updates()
    }
    pub fn menu_action(_: &mut App, _: &mut Tx) {}
    pub fn update_now(_: &mut App, _: &mut Tx) {}
    pub fn badge(_: &App, _: &Kit, button: El) -> El {
        button
    }
    pub fn menu_item(_: &App, _: &Kit) -> Option<rune_kit::MenuItem> {
        None
    }
    pub fn popup_item() -> Option<crate::own_menu::Item> {
        None
    }
    pub fn toast(_: &App, _: &Kit, _: Option<f32>) -> Option<El> {
        None
    }
    pub fn settings(_: &App, _: &Kit) -> Option<El> {
        None
    }
}
