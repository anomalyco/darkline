//! A host for headless runs: every prompt is answered at once (an alert with its only button, a
//! response with its default), so nothing ever waits; the clock and the random numbers are the
//! caller's, so the same document and the same input give the same result. Effects are recorded,
//! never carried out: a URL is not opened, nothing is printed or launched.

use reader_ops::action::{ActionEffect, ActionHost, DocViewState, HostPrompt, PromptAnswer};
use std::collections::BTreeMap;

/// A script host for the CLI and the MCP server.
pub struct HeadlessHost {
    /// `Date.now()`, from `--script-date`.
    pub now_ms: i64,
    /// `Math.random()`'s starting point, from `--script-seed`.
    state: u64,
    /// Every question a script asked, in order.
    pub prompts: Vec<HostPrompt>,
    /// Every effect a script emitted, in order.
    pub effects: Vec<ActionEffect>,
    /// Answers already given, by prompt id (a replay after a pause keeps them).
    pub answers: BTreeMap<u32, PromptAnswer>,
}

impl HeadlessHost {
    pub fn new(now_ms: i64, seed: u64) -> HeadlessHost {
        HeadlessHost { now_ms, state: seed, prompts: Vec::new(), effects: Vec::new(), answers: BTreeMap::new() }
    }
}

impl ActionHost for HeadlessHost {
    fn doc_view(&self) -> DocViewState {
        DocViewState::default()
    }

    fn resolve_prompt(&mut self, id: u32, prompt: &HostPrompt) -> Option<PromptAnswer> {
        if let Some(answer) = self.answers.get(&id) {
            return Some(answer.clone());
        }
        self.prompts.push(prompt.clone());
        let answer = match prompt {
            HostPrompt::Alert { .. } => PromptAnswer::Ok,
            HostPrompt::Response { default, .. } => PromptAnswer::Text(default.clone()),
        };
        self.answers.insert(id, answer.clone());
        Some(answer)
    }

    fn emit(&mut self, effect: ActionEffect) {
        self.effects.push(effect);
    }

    fn now_epoch_ms(&mut self) -> i64 {
        self.now_ms
    }

    fn random_f64(&mut self) -> f64 {
        // SplitMix64: a fixed sequence per seed, so a calculation that uses `Math.random()` is
        // repeatable.
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        (z >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// `--script-date`: milliseconds since the Unix epoch, or an ISO 8601 date (`2024-05-01`,
/// `2024-05-01T12:00:00Z`, `2024-05-01T12:00:00+02:00`). None when it isn't either.
pub fn epoch_ms(spec: &str) -> Option<i64> {
    let s = spec.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(ms) = s.parse::<i64>() {
        return Some(ms);
    }
    let (date, rest) = match s.split_once(['T', ' ']) {
        Some((d, t)) => (d, Some(t)),
        None => (s, None),
    };
    let mut parts = date.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: i64 = parts.next()?.parse().ok()?;
    let day: i64 = parts.next()?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let mut offset = 0i64;
    if let Some(time) = rest {
        let mut time = time.trim();
        if let Some(z) = time.strip_suffix('Z').or_else(|| time.strip_suffix('z')) {
            time = z;
        } else if let Some(at) = time.rfind(['+', '-']) {
            // A sign after the time is its zone offset; one in a date was consumed above.
            let zone = &time[at..];
            let digits: String = zone[1..].chars().filter(|c| c.is_ascii_digit()).collect();
            let (h, m) = match digits.len() {
                4 => (digits[0..2].parse::<i64>().ok()?, digits[2..4].parse::<i64>().ok()?),
                2 => (digits.parse::<i64>().ok()?, 0),
                _ => return None,
            };
            offset = if zone.starts_with('-') { -(h * 3600 + m * 60) } else { h * 3600 + m * 60 };
            time = &time[..at];
        }
        let mut hms = time.split(':');
        let hour: i64 = hms.next()?.parse().ok()?;
        let minute: i64 = hms.next().unwrap_or("0").parse().ok()?;
        let sec = hms.next().unwrap_or("0");
        let (sec, millis) = match sec.split_once('.') {
            Some((s, frac)) => {
                let mut ms = frac.chars().take(3).collect::<String>();
                while ms.len() < 3 {
                    ms.push('0');
                }
                (s.parse::<i64>().ok()?, ms.parse::<i64>().ok()?)
            }
            None => (sec.parse::<i64>().ok()?, 0),
        };
        if !(0..=23).contains(&hour) || !(0..=59).contains(&minute) || !(0..=60).contains(&sec) {
            return None;
        }
        let seconds = hour * 3600 + minute * 60 + sec;
        let days = days_from_civil(year, month, day);
        return Some((days * 86_400 + seconds - offset) * 1000 + millis);
    }
    Some(days_from_civil(year, month, day) * 86_400_000)
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's algorithm).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}
