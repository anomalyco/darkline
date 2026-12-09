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
