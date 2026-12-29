//! Offers the app makes once each, bottom right, paced as OpenCode's tips are (opencode-rune
//! `features/tips/src/queue.rs`): the default PDF reader (`default_app.rs`, first), then Connect
//! OpenCode. One queue: at most one shows, and a day passes between them. Checked only when the
//! person acts, never on a timer.

use crate::app::App;
use serde::{Deserialize, Serialize};

/// `queue.rs` `TIP_INTERVAL_MS`.
const INTERVAL_MS: i64 = 24 * 60 * 60 * 1000;
/// The machine's state (`config::state`): the queue's [`History`].
const PREF: &str = "offers";

/// Kept in the machine's state, not the settings: what was offered here.
#[derive(Clone, Default, Serialize, Deserialize)]
struct History {
    /// When an offer last showed (epoch milliseconds).
    last_shown: i64,
    /// Connect OpenCode closed or used: never again.
    opencode_answered: bool,
}

/// The queue's state in the app.
#[derive(Default)]
pub struct Offers {
    history: Option<History>,
    #[cfg(all(feature = "agents", not(feature = "mas")))]
    pub opencode: bool,
}

fn now_ms() -> i64 {
    rune::time::system_now().duration_since(rune::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

fn history(o: &mut Offers) -> &mut History {
    o.history.get_or_insert_with(|| crate::config::state().get(PREF).unwrap_or_default())
}

fn save(h: &History) {
    if let Err(e) = crate::config::state().set(PREF, h) {
        tracing::warn!("couldn't keep the offers' state: {e:?}");
    }
}

/// Whether a day has passed since an offer last showed.
pub fn quiet(s: &mut App) -> bool {
    now_ms() >= history(&mut s.offers).last_shown + INTERVAL_MS
}

/// An offer began to show.
pub fn shown(s: &mut App) {
    let h = history(&mut s.offers);
    h.last_shown = now_ms();
    save(h);
}

/// Connect OpenCode closed or used: never again.
#[cfg(all(feature = "agents", not(feature = "mas")))]
pub fn answer_opencode(s: &mut App) {
    s.offers.opencode = false;
    let h = history(&mut s.offers);
    h.opencode_answered = true;
    save(h);
}

/// The person acted, and the default PDF reader's offer isn't up or due: Connect OpenCode's turn,
/// once the app is in real use, OpenCode is here and not connected, and the queue is quiet.
#[cfg(all(feature = "agents", not(feature = "mas")))]
pub fn acted(s: &mut App) {
    if s.offers.opencode || s.default_app.showing() || !crate::default_app::in_real_use(s) || crate::default_app::due(s) {
        return;
    }
    if history(&mut s.offers).opencode_answered || crate::agents::pref(crate::agents::PREF_OPENCODE) || !quiet(s) {
        return;
    }
    if crate::agents::opencode::status() != crate::agents::opencode::Status::Off {
        // Looked once a launch, off the UI thread; the next act shows it if it's due.
        if crate::agents::opencode::status() == crate::agents::opencode::Status::Unknown {
            crate::agents::opencode::refresh();
        }
        return;
    }
    s.offers.opencode = true;
    shown(s);
}

/// Without agents, Connect OpenCode is never offered.
#[cfg(not(all(feature = "agents", not(feature = "mas"))))]
pub fn acted(_s: &mut App) {}
