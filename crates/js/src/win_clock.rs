//! Windows' own time zone rules, for the `Date` builtins.
//!
//! Psychoscript reads the host zone through `tz-rs`, whose `TimeZone::local()` returns UTC on
//! every non-Unix host, so on Windows `new Date().getTimezoneOffset()` would be `0` and
//! `util.printd` would print UTC. The Win32 API answers with the zone Windows is set to,
//! including its daylight saving changes, so [`WindowsClock`] asks it for the exact offset at an
//! instant. These FFI calls are the crate's only unsafe blocks (`lib.rs` denies unsafe code, and
//! each call allows it).
//!
//! An explicit POSIX `TZ` still wins through Psychoscript's own clock: a host that sets it asks
//! for that zone on every platform.

use psychoscript::{ClockProvider, SystemClock};
use windows_sys::Win32::Foundation::SYSTEMTIME;
use windows_sys::Win32::System::Time::{
    DYNAMIC_TIME_ZONE_INFORMATION, GetDynamicTimeZoneInformation, GetTimeZoneInformationForYear,
    SystemTimeToTzSpecificLocalTimeEx, TIME_ZONE_ID_INVALID, TIME_ZONE_INFORMATION,
};

use crate::web_providers::fallback_tz_designation;

const MS_PER_MINUTE: i64 = 60_000;
const MS_PER_HOUR: i64 = 3_600_000;
const MS_PER_DAY: i64 = 86_400_000;
/// `Date`'s own limit, ±100,000,000 days either side of 1970: the largest instant a script has.
const MAX_DATE_MS: f64 = 8_640_000_000_000_000.0;
/// The years `SYSTEMTIME` and `GetTimeZoneInformationForYear` are defined for (starting at 1602
/// so January 1 in a UTC-west zone never crosses below 1601's FILETIME epoch).
const FIRST_YEAR: i64 = 1602;
const LAST_YEAR: i64 = 9999;
/// The years a projected year maps into: 66 consecutive years, which between them cover every
/// combination of leapness and the weekday of January 1.
const FIRST_PROJECTED_YEAR: i64 = 1972;
const LAST_PROJECTED_YEAR: i64 = 2037;

/// The system's clock and time zone: the wall clock from Psychoscript's, the offset from Win32.
#[derive(Clone, Copy, Debug, Default)]
pub struct WindowsClock;

impl ClockProvider for WindowsClock {
    fn now_ms(&self) -> Result<f64, String> {
        SystemClock.now_ms()
    }

    fn utc_offset_ms(&self, utc_ms: f64) -> (f64, String) {
        if !utc_ms.is_finite() {
            return (0.0, "UTC".into());
        }
        // A host that names a POSIX zone gets that zone, exactly as it would on Unix.
        if std::env::var_os("TZ").is_some_and(|tz| !tz.is_empty()) {
            return SystemClock.utc_offset_ms(utc_ms);
        }
        let Some(dynamic) = dynamic_time_zone() else {
            return (0.0, "UTC".into());
        };
        let utc = system_time(utc_ms);
        let Some(local) = to_local(&dynamic, &utc) else {
            return (0.0, "UTC".into());
        };
        // Both civil times use the same projected year, so the difference is the offset itself:
        // exact across a DST change, and for the half-hour and 45-minute zones alike.
        let offset = civil_to_ms(&local) - civil_to_ms(&utc);
        let name = match zone_info_for_year(utc.wYear, &dynamic) {
            Some(tzi) => designation(
                offset,
                tzi.Bias,
                tzi.DaylightBias,
                tzi.DaylightDate.wMonth,
                &tzi.StandardName,
                &tzi.DaylightName,
            ),
            // The year's rules are gone from the registry but the current zone still knows its
            // biases and names, so the offset is exact and only the designation falls back.
            None => designation(
                offset,
                dynamic.Bias,
                dynamic.DaylightBias,
                dynamic.DaylightDate.wMonth,
                &dynamic.StandardName,
                &dynamic.DaylightName,
            ),
        };
        (offset as f64, name)
    }
}

/// `GetDynamicTimeZoneInformation` as an owned value; `None` if Windows has no usable zone.
#[allow(unsafe_code)]
fn dynamic_time_zone() -> Option<DYNAMIC_TIME_ZONE_INFORMATION> {
    let mut info = DYNAMIC_TIME_ZONE_INFORMATION::default();
    // SAFETY: `info` is a valid, writable DYNAMIC_TIME_ZONE_INFORMATION; the call only fills it.
    let id = unsafe { GetDynamicTimeZoneInformation(&mut info) };
    (id != TIME_ZONE_ID_INVALID).then_some(info)
}

/// `utc` as the local time in `dynamic`'s zone, through the OS's own rules.
#[allow(unsafe_code)]
fn to_local(dynamic: &DYNAMIC_TIME_ZONE_INFORMATION, utc: &SYSTEMTIME) -> Option<SYSTEMTIME> {
    let mut local = SYSTEMTIME::default();
    // SAFETY: both pointers are valid for the call and outlive it: `dynamic` and `utc` are borrowed
    // for its duration, and `local` is a writable SYSTEMTIME.
    let ok = unsafe { SystemTimeToTzSpecificLocalTimeEx(dynamic, utc, &mut local) };
    (ok != 0).then_some(local)
}

/// `year`'s rules for `dynamic`'s zone: its biases, transition dates and names.
#[allow(unsafe_code)]
fn zone_info_for_year(
    year: u16,
    dynamic: &DYNAMIC_TIME_ZONE_INFORMATION,
) -> Option<TIME_ZONE_INFORMATION> {
    let mut info = TIME_ZONE_INFORMATION::default();
    // SAFETY: `dynamic` is a valid DYNAMIC_TIME_ZONE_INFORMATION, and `info` is a writable
    // TIME_ZONE_INFORMATION; the call only reads the former and fills the latter.
    let ok = unsafe { GetTimeZoneInformationForYear(year, dynamic, &mut info) };
    (ok != 0).then_some(info)
}

/// The name Windows gives `offset`: its daylight name when that is the daylight bias's offset and
/// the zone has daylight rules, its standard name otherwise, and the offset's own spelling when
/// Windows has no name for the zone.
fn designation(
    offset: i64,
    bias: i32,
    daylight_bias: i32,
    daylight_month: u16,
    standard: &[u16],
    daylight: &[u16],
) -> String {
    let daylight_offset = -i64::from(bias + daylight_bias) * MS_PER_MINUTE;
    let use_daylight = daylight_bias != 0 && daylight_month != 0 && offset == daylight_offset;
    let name = wide_name(if use_daylight { daylight } else { standard });
    if name.is_empty() {
        fallback_tz_designation(offset as f64)
    } else {
        name
    }
}

/// A UTF-16 name up to its first NUL.
fn wide_name(units: &[u16]) -> String {
    let end = units
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

/// The instant as a UTC `SYSTEMTIME`, with out-of-range years projected into one Windows answers
/// for: the JavaScript date range reaches year ±275,760, and `SYSTEMTIME` stops at 1601 and 9999.
fn system_time(utc_ms: f64) -> SYSTEMTIME {
    let whole = utc_ms.clamp(-MAX_DATE_MS, MAX_DATE_MS).floor() as i64;
    let days = whole.div_euclid(MS_PER_DAY);
    let in_day = whole.rem_euclid(MS_PER_DAY);
    let (year, month, day) = civil_from_days(days);
    SYSTEMTIME {
        wYear: windows_year(year),
        wMonth: month as u16,
        wDay: day as u16,
        wDayOfWeek: 0,
        wHour: (in_day / MS_PER_HOUR) as u16,
        wMinute: (in_day % MS_PER_HOUR / MS_PER_MINUTE) as u16,
        wSecond: (in_day % MS_PER_MINUTE / 1_000) as u16,
        wMilliseconds: (in_day % 1_000) as u16,
    }
}

/// A `SYSTEMTIME` as milliseconds since the epoch: its own year, unprojected.
fn civil_to_ms(time: &SYSTEMTIME) -> i64 {
    days_from_civil(
        i64::from(time.wYear),
        i64::from(time.wMonth),
        i64::from(time.wDay),
    ) * MS_PER_DAY
        + i64::from(time.wHour) * MS_PER_HOUR
        + i64::from(time.wMinute) * MS_PER_MINUTE
        + i64::from(time.wSecond) * 1_000
        + i64::from(time.wMilliseconds)
}

/// `year` as a `SYSTEMTIME` year: itself within Windows' range, otherwise a year whose leapness and
/// January 1 weekday match, so an extreme date still gets the zone's rules for its kind of year.
fn windows_year(year: i64) -> u16 {
    if (FIRST_YEAR..=LAST_YEAR).contains(&year) {
        return year as u16;
    }
    let leap = is_leap_year(year);
    let weekday = weekday_of_january_first(year);
    (FIRST_PROJECTED_YEAR..=LAST_PROJECTED_YEAR)
        .find(|candidate| {
            is_leap_year(*candidate) == leap && weekday_of_january_first(*candidate) == weekday
        })
        .unwrap_or(FIRST_PROJECTED_YEAR) as u16
}

fn is_leap_year(year: i64) -> bool {
    year.rem_euclid(4) == 0 && (year.rem_euclid(100) != 0 || year.rem_euclid(400) == 0)
}

/// The weekday of January 1, 1970 being 0.
fn weekday_of_january_first(year: i64) -> i64 {
    days_from_civil(year, 1, 1).rem_euclid(7)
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

/// The proleptic Gregorian date for days since 1970-01-01 (Hinnant's inverse).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (if month <= 2 { y + 1 } else { y }, month as u32, day as u32)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::Arc;

    use reader_ops::Bytes;
    use reader_ops::edit::forms::Value;
    use reader_ops::edit::{self, Op};

    use crate::{HeadlessHost, JsSession, PromptAnswers};

    use super::*;

    /// The offset the OS reports for `utc_ms`, independent of `WindowsClock`: the test converts
    /// through `SystemTimeToTzSpecificLocalTimeEx` itself.
    fn os_offset(utc_ms: f64) -> i64 {
        let dynamic = dynamic_time_zone().expect("the system has a time zone");
        let utc = system_time(utc_ms);
        let local = to_local(&dynamic, &utc).expect("the OS converts a valid date");
        civil_to_ms(&local) - civil_to_ms(&utc)
    }

    /// `year`, `month`, `day` and `hour` at :00 UTC, as milliseconds.
    fn instant(year: i64, month: i64, day: i64, hour: i64) -> f64 {
        (days_from_civil(year, month, day) * MS_PER_DAY + hour * MS_PER_HOUR) as f64
    }

    fn escape(text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        for c in text.chars() {
            match c {
                '\\' => out.push_str("\\\\"),
                '(' => out.push_str("\\("),
                ')' => out.push_str("\\)"),
                _ => out.push(c),
            }
        }
        out
    }

    /// One text field whose calculate runs `script`.
    fn script_field(script: &str) -> Vec<u8> {
        let action = format!("<< /S /JavaScript /JS ({}) >>", escape(script));
        let objects = [
            r#"<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R] /CO [5 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 6 0 R >> >> >> >>"#.to_string(),
            r#"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 612 792] >>"#.to_string(),
            r#"<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Annots [5 0 R] >>"#.to_string(),
            "<< /Length 0 >>\nstream\n\nendstream".to_string(),
            format!("<< /FT /Tx /T (f) /V () /Type /Annot /Subtype /Widget /Rect [20 700 220 720] /P 3 0 R /AA << /C {action} >> >>"),
            r#"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"#.to_string(),
        ];
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (i, object) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", i + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f\r\n", objects.len() + 1).as_bytes(),
        );
        for offset in offsets {
            out.extend_from_slice(format!("{offset:010} 00000 n\r\n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        out
    }

    #[test]
    fn winter_and_summer_offsets_match_windows() {
        let clock = WindowsClock;
        let dynamic = dynamic_time_zone().expect("the system has a time zone");
        let tzi = zone_info_for_year(2026, &dynamic).expect("2026 has rules");
        let standard = -i64::from(tzi.Bias) * MS_PER_MINUTE;
        let daylight = -i64::from(tzi.Bias + tzi.DaylightBias) * MS_PER_MINUTE;
        let has_daylight = !dynamic.DynamicDaylightTimeDisabled
            && tzi.DaylightBias != 0
            && tzi.DaylightDate.wMonth != 0;

        // Every day of the year at noon UTC: the offset is exact at each instant, and between its
        // DST changes the zone uses each of its two biases.
        let first = days_from_civil(2026, 1, 1);
        let mut seen = BTreeSet::new();
        for day in 0..365 {
            let utc_ms = ((first + day) * MS_PER_DAY + 12 * MS_PER_HOUR) as f64;
            let (offset, _) = clock.utc_offset_ms(utc_ms);
            assert_eq!(offset, os_offset(utc_ms) as f64, "day {day}");
            assert_eq!(offset as i64 % MS_PER_MINUTE, 0, "day {day}: whole minutes");
            seen.insert(offset as i64);
        }
        if has_daylight {
            assert_eq!(seen, BTreeSet::from([standard, daylight]));
        } else {
            assert_eq!(seen, BTreeSet::from([standard]));
        }

        // The mid-season instants this fix was found at.
        let winter = instant(2026, 1, 15, 12);
        let summer = instant(2026, 7, 15, 12);
        assert_eq!(clock.utc_offset_ms(winter).0, os_offset(winter) as f64);
        assert_eq!(clock.utc_offset_ms(summer).0, os_offset(summer) as f64);
    }

    #[test]
    fn the_engine_uses_windows_local_time() {
        let script = r#"event.value = new Date(Date.UTC(2026, 0, 15, 12, 0, 0)).getTimezoneOffset() + "|" + util.printd("yyyy-mm-dd HH:MM", new Date(Date.UTC(2026, 0, 15, 12, 0, 0)));"#;
        let bytes = script_field(script);
        let doc = edit::open(Arc::new(Bytes::Owned(bytes)), None, None).unwrap();
        let mut session = JsSession::new(&doc).unwrap();
        let mut host = HeadlessHost::new(0, 0);
        let outcome = session.calculate_now(&doc, &mut host, &PromptAnswers::new());
        let Op::UpdateForm { changes, .. } = outcome.op.expect("the script ran") else {
            panic!("a calculate writes its field");
        };
        let Some(Value::Text(answer)) = changes[0].value.clone() else {
            panic!("the field holds a string");
        };

        let utc_ms = instant(2026, 1, 15, 12);
        let offset = os_offset(utc_ms);
        let dynamic = dynamic_time_zone().expect("the system has a time zone");
        if dynamic.Bias != 0 {
            assert_ne!(
                offset, 0,
                "Windows reports a non-UTC zone, so the offset must not be 0"
            );
        }
        let local = utc_ms as i64 + offset;
        let (year, month, day) = civil_from_days(local.div_euclid(MS_PER_DAY));
        let in_day = local.rem_euclid(MS_PER_DAY);
        let rendered = format!(
            "{year}-{month:02}-{day:02} {:02}:{:02}",
            in_day / MS_PER_HOUR,
            in_day % MS_PER_HOUR / MS_PER_MINUTE
        );
        let minutes = -offset / MS_PER_MINUTE;
        assert_eq!(answer, format!("{minutes}|{rendered}"));
    }

    #[test]
    fn projected_years_keep_their_calendar() {
        for year in [-400_000, -1, 1500, 1600, 10_000, 275_760] {
            let projected = i64::from(windows_year(year));
            assert!((FIRST_PROJECTED_YEAR..=LAST_PROJECTED_YEAR).contains(&projected));
            assert_eq!(is_leap_year(projected), is_leap_year(year), "{year}");
            assert_eq!(
                weekday_of_january_first(projected),
                weekday_of_january_first(year),
                "{year}"
            );
        }
    }

    #[test]
    fn extreme_dates_never_panic() {
        let clock = WindowsClock;
        for utc_ms in [
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            -MAX_DATE_MS,
            MAX_DATE_MS,
            instant(1500, 6, 1, 12),
            instant(1600, 2, 29, 12),
            instant(1601, 1, 1, 0),
            instant(9999, 12, 31, 23),
            instant(10_000, 1, 1, 0),
            instant(-400_000, 1, 1, 0),
        ] {
            let (offset, name) = clock.utc_offset_ms(utc_ms);
            assert!(offset.is_finite(), "{utc_ms}");
            assert!(offset.abs() <= 64_800_000.0, "{utc_ms}");
            assert!(!name.is_empty(), "{utc_ms}");
        }
        assert_eq!(clock.utc_offset_ms(f64::NAN), (0.0, "UTC".into()));
    }
}
