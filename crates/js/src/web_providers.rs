//! The browser's clock and locale data, for the `wasm32` build: [`WebClock`] reads the page's
//! `Date` and [`WebLocale`] formats and compares with its `Intl`, so `app_bg.wasm` carries no time
//! zone data and no ICU. Psychoscript is built here without its `locale` feature (see
//! `crates/js/Cargo.toml`), so without these providers every `toLocale*String` would take the
//! engine's UTC ISO fallback.
//!
//! The JavaScript side is one `inline_js` module. Each call catches its own exception and answers
//! `{"ok":true,"value":…}` or `{"ok":false,"message":…}`, so a `RangeError` from an unknown time
//! zone or an option the browser refuses reaches the script as the error Psychoscript throws,
//! never a panic or a trap. The mapping from Psychoscript's resolved options to `Intl`'s is plain
//! Rust, below, so it is unit-tested on every target, including the ones that never link the
//! JavaScript.

use std::cmp::Ordering;

use psychoscript::locale::{
    CaseFirst, CollatorOptions, DateOptions, Digits, Grouping, HourCycle, Month, NumberOptions,
    RoundingMode, RoundingType, Sensitivity, SignDisplay, Style, TimeZoneName, Usage, Width,
};
use serde_json::{Map, Value};

/// The largest offset `Date` can mean: ±18:00:00, the range Psychoscript clamps to as well.
const MAX_OFFSET_MS: f64 = 64_800_000.0;

// ---------- the pure mapping, shared by every target ----------

/// A `getTimezoneOffset()` reading as Psychoscript's offset: milliseconds east of UTC, positive
/// ahead of it.
///
/// JavaScript counts `UTC - local` in whole minutes, so EST is `300` and IST is `-330`;
/// Psychoscript wants `local - UTC` in milliseconds, `-18_000_000` and `19_800_000`. A non-finite
/// reading (an invalid `Date`) is UTC, and the result is clamped to ±18:00:00. Zero stays a
/// positive zero, so `toTimeString` never prints `GMT-0000`.
pub fn utc_offset_from_js_minutes(offset_min: f64) -> f64 {
    if !offset_min.is_finite() {
        return 0.0;
    }
    if offset_min == 0.0 {
        return 0.0;
    }
    (-offset_min * 60_000.0).clamp(-MAX_OFFSET_MS, MAX_OFFSET_MS)
}

/// The designation to use when the page's `Intl` has no short name for the zone at that instant:
/// `"UTC"`, or `"UTC+HH:MM"` / `"UTC-HH:MM"` from the offset.
pub fn fallback_tz_designation(offset_ms: f64) -> String {
    if !offset_ms.is_finite() || offset_ms == 0.0 {
        return "UTC".into();
    }
    let minutes = (offset_ms / 60_000.0).round() as i64;
    if minutes == 0 {
        return "UTC".into();
    }
    let sign = if minutes < 0 { '-' } else { '+' };
    let minutes = minutes.unsigned_abs();
    format!("UTC{sign}{:02}:{:02}", minutes / 60, minutes % 60)
}

/// A number as text JavaScript's `Number` reads back to exactly the same value, including the
/// spellings JSON has no room for.
pub fn number_text(value: f64) -> String {
    if value.is_nan() {
        "NaN".into()
    } else if value == f64::INFINITY {
        "Infinity".into()
    } else if value == f64::NEG_INFINITY {
        "-Infinity".into()
    } else {
        // Rust's `Display` is the shortest text that round-trips, so `Number(text)` gives this
        // value back unchanged (and keeps -0's sign).
        value.to_string()
    }
}

/// The requested locales as the JSON array the JavaScript reads; an empty list is the runtime's
/// default.
pub fn locales_json(locales: &[String]) -> String {
    serde_json::to_string(locales).unwrap_or_else(|_| "[]".into())
}

/// A resolved `DateOptions` as `Intl.DateTimeFormat` options.
///
/// `dateStyle` and `timeStyle` may not be combined with the component options (nor with
/// `timeZoneName`), and Psychoscript resolves one form or the other: when a style is present the
/// components are left out, so the browser never sees the illegal mix.
pub fn date_options(options: &DateOptions) -> Map<String, Value> {
    let mut map = Map::new();
    if let Some(calendar) = &options.calendar {
        map.insert("calendar".into(), Value::String(calendar.clone()));
    }
    // `hour12` wins over `hourCycle`, as Psychoscript resolves them.
    if let Some(hour12) = options.hour12 {
        map.insert("hour12".into(), Value::Bool(hour12));
    } else if let Some(cycle) = options.hour_cycle {
        let cycle = match cycle {
            HourCycle::H11 => "h11",
            HourCycle::H12 => "h12",
            HourCycle::H23 => "h23",
            HourCycle::H24 => "h24",
        };
        map.insert("hourCycle".into(), Value::String(cycle.into()));
    }
    if let Some(zone) = &options.time_zone {
        map.insert("timeZone".into(), Value::String(zone.clone()));
    }
    if let Some(style) = options.date_style {
        map.insert("dateStyle".into(), Value::String(style_name(style)));
    }
    if let Some(style) = options.time_style {
        map.insert("timeStyle".into(), Value::String(style_name(style)));
    }
    if options.date_style.is_none() && options.time_style.is_none() {
        if let Some(width) = options.weekday {
            map.insert("weekday".into(), Value::String(width_name(width)));
        }
        if let Some(width) = options.era {
            map.insert("era".into(), Value::String(width_name(width)));
        }
        if let Some(digits) = options.year {
            map.insert("year".into(), Value::String(digits_name(digits)));
        }
        if let Some(month) = options.month {
            let month = match month {
                Month::Numeric => "numeric",
                Month::TwoDigit => "2-digit",
                Month::Narrow => "narrow",
                Month::Short => "short",
                Month::Long => "long",
            };
            map.insert("month".into(), Value::String(month.into()));
        }
        if let Some(digits) = options.day {
            map.insert("day".into(), Value::String(digits_name(digits)));
        }
        if let Some(width) = options.day_period {
            map.insert("dayPeriod".into(), Value::String(width_name(width)));
        }
        if let Some(digits) = options.hour {
            map.insert("hour".into(), Value::String(digits_name(digits)));
        }
        if let Some(digits) = options.minute {
            map.insert("minute".into(), Value::String(digits_name(digits)));
        }
        if let Some(digits) = options.second {
            map.insert("second".into(), Value::String(digits_name(digits)));
        }
        if let Some(digits) = options.fractional_second_digits {
            map.insert("fractionalSecondDigits".into(), Value::from(digits));
        }
        if let Some(name) = options.time_zone_name {
            let name = match name {
                TimeZoneName::Short => "short",
                TimeZoneName::Long => "long",
                TimeZoneName::ShortOffset => "shortOffset",
                TimeZoneName::LongOffset => "longOffset",
                TimeZoneName::ShortGeneric => "shortGeneric",
                TimeZoneName::LongGeneric => "longGeneric",
            };
            map.insert("timeZoneName".into(), Value::String(name.into()));
        }
    }
    map
}

/// A resolved `NumberOptions` as `Intl.NumberFormat` options.
///
/// Only the digit pair its `rounding_type` uses is set: fraction digits, significant digits, or
/// both with an explicit `roundingPriority`. `roundingIncrement` belongs to fraction-digit
/// rounding alone.
pub fn number_options(options: &NumberOptions) -> Map<String, Value> {
    let mut map = Map::new();
    if let Some(system) = &options.numbering_system {
        map.insert("numberingSystem".into(), Value::String(system.clone()));
    }
    map.insert(
        "minimumIntegerDigits".into(),
        Value::from(options.minimum_integer_digits),
    );
    let mode = match options.rounding_mode {
        RoundingMode::Ceil => "ceil",
        RoundingMode::Floor => "floor",
        RoundingMode::Expand => "expand",
        RoundingMode::Trunc => "trunc",
        RoundingMode::HalfCeil => "halfCeil",
        RoundingMode::HalfFloor => "halfFloor",
        RoundingMode::HalfExpand => "halfExpand",
        RoundingMode::HalfTrunc => "halfTrunc",
        RoundingMode::HalfEven => "halfEven",
    };
    map.insert("roundingMode".into(), Value::String(mode.into()));
    let grouping = match options.use_grouping {
        Grouping::Auto => Value::String("auto".into()),
        Grouping::Always => Value::String("always".into()),
        Grouping::Min2 => Value::String("min2".into()),
        Grouping::Never => Value::Bool(false),
    };
    map.insert("useGrouping".into(), grouping);
    let sign = match options.sign_display {
        SignDisplay::Auto => "auto",
        SignDisplay::Never => "never",
        SignDisplay::Always => "always",
        SignDisplay::ExceptZero => "exceptZero",
        SignDisplay::Negative => "negative",
    };
    map.insert("signDisplay".into(), Value::String(sign.into()));
    if options.strip_if_integer {
        map.insert(
            "trailingZeroDisplay".into(),
            Value::String("stripIfInteger".into()),
        );
    }
    let (min_fraction, max_fraction) = (
        options.minimum_fraction_digits,
        options.maximum_fraction_digits,
    );
    let (min_significant, max_significant) = (
        options.minimum_significant_digits,
        options.maximum_significant_digits,
    );
    match options.rounding_type {
        RoundingType::FractionDigits => {
            map.insert("minimumFractionDigits".into(), Value::from(min_fraction));
            map.insert("maximumFractionDigits".into(), Value::from(max_fraction));
            if options.rounding_increment != 1 {
                map.insert(
                    "roundingIncrement".into(),
                    Value::from(options.rounding_increment),
                );
            }
        }
        RoundingType::SignificantDigits => {
            map.insert(
                "minimumSignificantDigits".into(),
                Value::from(min_significant),
            );
            map.insert(
                "maximumSignificantDigits".into(),
                Value::from(max_significant),
            );
        }
        RoundingType::MorePrecision | RoundingType::LessPrecision => {
            map.insert("minimumFractionDigits".into(), Value::from(min_fraction));
            map.insert("maximumFractionDigits".into(), Value::from(max_fraction));
            map.insert(
                "minimumSignificantDigits".into(),
                Value::from(min_significant),
            );
            map.insert(
                "maximumSignificantDigits".into(),
                Value::from(max_significant),
            );
            let priority = if options.rounding_type == RoundingType::MorePrecision {
                "morePrecision"
            } else {
                "lessPrecision"
            };
            map.insert("roundingPriority".into(), Value::String(priority.into()));
        }
    }
    map
}

/// A resolved `CollatorOptions` as `Intl.Collator` options.
pub fn collator_options(options: &CollatorOptions) -> Map<String, Value> {
    let mut map = Map::new();
    let usage = match options.usage {
        Usage::Sort => "sort",
        Usage::Search => "search",
    };
    map.insert("usage".into(), Value::String(usage.into()));
    if let Some(collation) = &options.collation {
        map.insert("collation".into(), Value::String(collation.clone()));
    }
    if let Some(numeric) = options.numeric {
        map.insert("numeric".into(), Value::Bool(numeric));
    }
    if let Some(case_first) = options.case_first {
        let case_first = match case_first {
            CaseFirst::Upper => "upper",
            CaseFirst::Lower => "lower",
            CaseFirst::False => "false",
        };
        map.insert("caseFirst".into(), Value::String(case_first.into()));
    }
    if let Some(sensitivity) = options.sensitivity {
        let sensitivity = match sensitivity {
            Sensitivity::Base => "base",
            Sensitivity::Accent => "accent",
            Sensitivity::Case => "case",
            Sensitivity::Variant => "variant",
        };
        map.insert("sensitivity".into(), Value::String(sensitivity.into()));
    }
    map.insert(
        "ignorePunctuation".into(),
        Value::Bool(options.ignore_punctuation),
    );
    map
}

/// The `{"ok":…}` envelope every JavaScript helper answers, as its value or the message it
/// refused with.
fn intl_value(json: &str) -> Result<Value, String> {
    let envelope: Value = serde_json::from_str(json)
        .map_err(|error| format!("the browser's Intl returned no readable result: {error}"))?;
    if envelope.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(envelope.get("value").cloned().unwrap_or(Value::Null))
    } else {
        Err(envelope
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("the browser's Intl failed")
            .to_owned())
    }
}

/// A formatted date or number from a helper's answer.
pub fn intl_text(json: &str) -> Result<String, String> {
    match intl_value(json)? {
        Value::String(text) => Ok(text),
        value => Err(format!(
            "the browser's Intl answered {value} instead of a string"
        )),
    }
}

/// A collation result from a helper's answer.
pub fn intl_ordering(json: &str) -> Result<Ordering, String> {
    let value = intl_value(json)?;
    let number = value
        .as_f64()
        .ok_or_else(|| format!("the browser's Intl answered {value} instead of a comparison"))?;
    Ok(if number < 0.0 {
        Ordering::Less
    } else if number > 0.0 {
        Ordering::Greater
    } else {
        Ordering::Equal
    })
}

fn style_name(style: Style) -> String {
    match style {
        Style::Full => "full",
        Style::Long => "long",
        Style::Medium => "medium",
        Style::Short => "short",
    }
    .into()
}

fn width_name(width: Width) -> String {
    match width {
        Width::Narrow => "narrow",
        Width::Short => "short",
        Width::Long => "long",
    }
    .into()
}

fn digits_name(digits: Digits) -> String {
    match digits {
        Digits::Numeric => "numeric",
        Digits::TwoDigit => "2-digit",
    }
    .into()
}

#[cfg(target_arch = "wasm32")]
fn options_json(options: Map<String, Value>) -> String {
    Value::Object(options).to_string()
}

// ---------- the browser ----------

#[cfg(target_arch = "wasm32")]
use psychoscript::ClockProvider;
#[cfg(target_arch = "wasm32")]
use psychoscript::locale::Numeric;
#[cfg(target_arch = "wasm32")]
use psychoscript::locale::LocaleProvider;
#[cfg(target_arch = "wasm32")]
use wasm_bindgen::prelude::*;

/// The page's `Date`: the wall clock and the user's own time zone, including its daylight saving
/// changes, which no Rust time zone crate can read in a browser.
#[cfg(target_arch = "wasm32")]
#[derive(Clone, Copy, Debug, Default)]
pub struct WebClock;

#[cfg(target_arch = "wasm32")]
impl ClockProvider for WebClock {
    fn now_ms(&self) -> Result<f64, String> {
        Ok(js_sys::Date::now())
    }

    fn utc_offset_ms(&self, utc_ms: f64) -> (f64, String) {
        if !utc_ms.is_finite() {
            return (0.0, "UTC".into());
        }
        let date = js_sys::Date::new(&JsValue::from_f64(utc_ms));
        let offset = utc_offset_from_js_minutes(js_sys::Date::get_timezone_offset(&date));
        let designation = js::tz_designation(utc_ms);
        let designation = if designation.is_empty() {
            fallback_tz_designation(offset)
        } else {
            designation
        };
        (offset, designation)
    }
}

/// The page's `Intl`: the browser's own CLDR data for the user's locale, which is what its
/// `Date.prototype.toLocale*String` and `Number.prototype.toLocaleString` use.
#[cfg(target_arch = "wasm32")]
#[derive(Clone, Copy, Debug, Default)]
pub struct WebLocale;

#[cfg(target_arch = "wasm32")]
impl LocaleProvider for WebLocale {
    fn format_date(
        &self,
        time: f64,
        locales: &[String],
        options: &DateOptions,
    ) -> Result<String, String> {
        intl_text(&js::format_date(
            time,
            &locales_json(locales),
            &options_json(date_options(options)),
        ))
    }

    fn format_number(
        &self,
        number: &Numeric,
        locales: &[String],
        options: &NumberOptions,
    ) -> Result<String, String> {
        let (kind, value) = match number {
            Numeric::Number(value) => ("number", number_text(*value)),
            Numeric::BigInt(digits) => ("bigint", digits.clone()),
        };
        intl_text(&js::format_number(
            kind,
            &value,
            &locales_json(locales),
            &options_json(number_options(options)),
        ))
    }

    fn compare(
        &self,
        a: &psychoscript::HostString,
        b: &psychoscript::HostString,
        locales: &[String],
        options: Option<&CollatorOptions>,
    ) -> Result<Ordering, String> {
        let options = options.map(collator_options).unwrap_or_default();
        // UTF-16 code units, not UTF-8: a string with an unpaired surrogate must reach
        // `localeCompare` exactly as the script made it.
        let (a, b) = (a.to_utf16(), b.to_utf16());
        intl_ordering(&js::compare(
            &a,
            &b,
            &locales_json(locales),
            &options_json(options),
        ))
    }
}

#[cfg(target_arch = "wasm32")]
mod js {
    use wasm_bindgen::prelude::*;

    #[wasm_bindgen(inline_js = r#"
function reader_units_to_string(units) {
  let text = "";
  // `apply` has a bounded argument count: copy in chunks rather than spreading every unit.
  for (let i = 0; i < units.length; i += 4096) {
    text += String.fromCharCode.apply(null, units.subarray(i, i + 4096));
  }
  return text;
}

// An empty list is the runtime's default locale, as `undefined` alone means.
function reader_locales(json) {
  const locales = JSON.parse(json);
  return locales.length === 0 ? undefined : locales;
}

// Every failure the browser can report for these calls, as the message Psychoscript throws.
function reader_failure(error) {
  const message = error && error.message !== undefined ? error.message : error;
  return JSON.stringify({ ok: false, message: String(message) });
}

export function reader_intl_date(time, locales_json, options_json) {
  try {
    const format = new Intl.DateTimeFormat(reader_locales(locales_json), JSON.parse(options_json));
    return JSON.stringify({ ok: true, value: format.format(new Date(time)) });
  } catch (error) {
    return reader_failure(error);
  }
}

export function reader_intl_number(kind, value, locales_json, options_json) {
  try {
    const number = kind === "bigint" ? BigInt(value) : Number(value);
    const format = new Intl.NumberFormat(reader_locales(locales_json), JSON.parse(options_json));
    return JSON.stringify({ ok: true, value: format.format(number) });
  } catch (error) {
    return reader_failure(error);
  }
}

export function reader_intl_compare(a, b, locales_json, options_json) {
  try {
    const collator = new Intl.Collator(reader_locales(locales_json), JSON.parse(options_json));
    return JSON.stringify({ ok: true, value: collator.compare(reader_units_to_string(a), reader_units_to_string(b)) });
  } catch (error) {
    return reader_failure(error);
  }
}

// The zone's short name at this instant, or "" when the browser has none: the Rust side then
// spells "UTC+HH:MM" from the offset.
export function reader_tz_designation(utc_ms) {
  try {
    const parts = new Intl.DateTimeFormat("en-US", { timeZoneName: "short" }).formatToParts(new Date(utc_ms));
    for (const part of parts) {
      if (part.type === "timeZoneName" && typeof part.value === "string") {
        return part.value;
      }
    }
  } catch (error) {
    // An invalid Date, or an Intl without formatToParts: the offset alone names the zone.
  }
  return "";
}
"#)]
    unsafe extern "C" {
        #[wasm_bindgen(catch)]
        fn reader_intl_date(
            time: f64,
            locales_json: &str,
            options_json: &str,
        ) -> Result<String, JsValue>;

        #[wasm_bindgen(catch)]
        fn reader_intl_number(
            kind: &str,
            value: &str,
            locales_json: &str,
            options_json: &str,
        ) -> Result<String, JsValue>;

        #[wasm_bindgen(catch)]
        fn reader_intl_compare(
            a: &[u16],
            b: &[u16],
            locales_json: &str,
            options_json: &str,
        ) -> Result<String, JsValue>;

        #[wasm_bindgen(catch)]
        fn reader_tz_designation(utc_ms: f64) -> Result<String, JsValue>;
    }

    pub fn format_date(time: f64, locales: &str, options: &str) -> String {
        reader_intl_date(time, locales, options).unwrap_or_else(failure)
    }

    pub fn format_number(kind: &str, value: &str, locales: &str, options: &str) -> String {
        reader_intl_number(kind, value, locales, options).unwrap_or_else(failure)
    }

    pub fn compare(a: &[u16], b: &[u16], locales: &str, options: &str) -> String {
        reader_intl_compare(a, b, locales, options).unwrap_or_else(failure)
    }

    pub fn tz_designation(utc_ms: f64) -> String {
        reader_tz_designation(utc_ms).unwrap_or_default()
    }

    /// A helper that threw before it could catch its own failure (its glue, not its code): the
    /// same envelope, so one failure path serves every call.
    fn failure(error: JsValue) -> String {
        let message = error
            .as_string()
            .unwrap_or_else(|| "the browser's Intl call failed".into());
        serde_json::json!({ "ok": false, "message": message }).to_string()
    }
}