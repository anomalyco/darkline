//! Text recognition without the `ocr-native` feature (the browser build: no Vision, Windows OCR
//! or models on disk): no page is recognised. The real module is src/ocr.rs. `wake` is the app's
//! waker for other modules too, so it stays real.

use crate::app::App;
use reader_core::{CancelToken, Document};
use std::sync::Mutex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Queued,
    Running,
    Done(usize),
    Nothing,
    Unavailable,
    Failed,
}

#[derive(Default)]
pub struct Ocr;

impl Ocr {
    pub fn state(&self, _doc: u64, _page: usize) -> Option<State> {
        None
    }
    pub fn preparing(&self) -> bool {
        false
    }
    pub fn busy(&self) -> bool {
        false
    }
    pub fn release_idle_engine(&self, _force: bool) -> bool {
        false
    }
    pub fn carry(&mut self, _old: u64, _new: u64, _pages: &[(usize, usize)]) {}
    pub fn forget(&mut self, _doc: u64) {}
    pub fn warm_up(&mut self, _headless: bool) {}
    pub fn recognizer(&self) -> Recognizer {
        Recognizer
    }
}

#[derive(Clone)]
pub struct Recognizer;

impl Recognizer {
    pub fn recognize(&self, _doc: &Document, _page: usize, _cancel: &CancelToken) {}
}

static WAKER: Mutex<Option<rune::Waker>> = Mutex::new(None);

pub fn set_waker(w: rune::Waker) {
    *WAKER.lock().unwrap() = Some(w);
}

/// Ask for a frame (news to show).
pub fn wake() {
    if let Some(w) = WAKER.lock().unwrap().as_ref() {
        w();
    }
}

/// The recogniser's models changed: there are none here to retry with.
pub fn notify_models_changed() {}

pub fn visible(_s: &mut App, _doc: &Document, _vis: std::ops::Range<usize>) {}
pub fn finished(_s: &mut App) -> Vec<(u64, usize)> {
    Vec::new()
}
pub(crate) fn trim_heap() {}

// -------------------------------------------------------------------------------------------------
// The browser build's prompt (src/ocr_web.rs): with no recogniser here, there is nothing to ask.

pub use crate::ocr_types::{DoneKind, WebOcrErrorKind, WebOcrPrompt};

pub fn web_prompt(_s: &App) -> Option<WebOcrPrompt> {
    None
}

pub fn cancel_download(_s: &mut App) {}
pub fn cancel_batch(_s: &mut App) {}
pub fn retry_error(_s: &mut App) {}
pub fn dismiss_error(_s: &mut App) {}
pub fn toggle_error_details(_s: &mut App) {}
pub fn recognize_all(_s: &mut App) {}
pub fn recognize_page(_s: &mut App) {}
pub fn models_changed(_s: &App) -> bool {
    false
}
pub fn can_recognize_page(_s: &App) -> bool {
    false
}
pub fn recognize_for_search(_s: &mut App) {}
pub fn save_searchable_pdf(_s: &mut App, _tx: &mut rune::Tx) {}

pub fn has_unread_scans(_s: &App) -> bool {
    false
}

pub use crate::ocr_types::{AUTO_SETTING, auto_enabled};

pub fn set_auto_enabled(s: &mut App, on: bool) {
    crate::config::set(AUTO_SETTING, (!on).then_some(false));
    reread(s);
}

pub fn reread(_s: &mut App) {}

pub fn done_toast(_s: &App) -> Option<(DoneKind, &str, &crate::chrome::Countdown)> {
    None
}

pub fn hover_done(_s: &mut App, _over: bool, _tx: &mut rune::Tx) {}

pub fn dismiss_done(_s: &mut App) {}

pub fn tick(_s: &mut App, _tx: &mut rune::Tx) -> bool {
    false
}
