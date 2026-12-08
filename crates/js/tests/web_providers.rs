//! The browser providers' pure part, tested on every target, and the engine this crate pins.
//!
//! The JavaScript half needs a page (scripts/web.sh and headless Chromium), but everything that
//! decides what the page is asked is plain Rust: the offset sign, the fallback designation, and the
//! `Intl` options a resolved Psychoscript call becomes.

use std::cmp::Ordering;

use psychoscript::locale::{
    CaseFirst, CollatorOptions, DateKind, DateOptions, Digits, Grouping, HourCycle, Month,
    NumberOptions, RoundingMode, RoundingType, Sensitivity, SignDisplay, Style, TimeZoneName,
    Usage, Width,
};
use reader_js::web_providers::{
    collator_options, date_options, fallback_tz_designation, intl_ordering, intl_text, locales_json,
    number_options, number_text, utc_offset_from_js_minutes,
};
use serde_json::{Value, json};

/// `Intl.NumberFormat`'s defaults, the ones Psychoscript fills in.
fn number_defaults() -> NumberOptions {
    NumberOptions {
        numbering_system: None,
        minimum_integer_digits: 1,
        minimum_fraction_digits: 0,
        maximum_fraction_digits: 3,
        minimum_significant_digits: 1,
        maximum_significant_digits: 21,
        rounding_type: RoundingType::FractionDigits,
        rounding_increment: 1,
        rounding_mode: RoundingMode::HalfExpand,
        strip_if_integer: false,
        use_grouping: Grouping::Auto,
        sign_display: SignDisplay::Auto,
    }
}

#[test]
fn a_javascript_offset_becomes_psychoscripts() {
    // EST is UTC-5: JavaScript says +300 minutes, Psychoscript -18_000_000 ms.
    assert_eq!(utc_offset_from_js_minutes(300.0), -18_000_000.0);
    // IST is UTC+5:30: -330 minutes, +19_800_000 ms.
    assert_eq!(utc_offset_from_js_minutes(-330.0), 19_800_000.0);
    assert_eq!(utc_offset_from_js_minutes(0.0), 0.0);
    assert!(utc_offset_from_js_minutes(0.0).is_sign_positive());
    // -0.0 is UTC, not a negative offset to print as GMT-0000.
    assert!(utc_offset_from_js_minutes(-0.0).is_sign_positive());
    // An invalid Date reads NaN: UTC.
    assert_eq!(utc_offset_from_js_minutes(f64::NAN), 0.0);
    assert_eq!(utc_offset_from_js_minutes(f64::INFINITY), 0.0);
    assert_eq!(utc_offset_from_js_minutes(f64::NEG_INFINITY), 0.0);
    // Nothing outside Date's ±18:00:00 leaves the provider.
    assert_eq!(utc_offset_from_js_minutes(1440.0), -64_800_000.0);
    assert_eq!(utc_offset_from_js_minutes(-1440.0), 64_800_000.0);
}

#[test]
fn the_fallback_designation_spells_the_offset() {
    assert_eq!(fallback_tz_designation(0.0), "UTC");
    assert_eq!(fallback_tz_designation(-0.0), "UTC");
    assert_eq!(fallback_tz_designation(f64::NAN), "UTC");
    assert_eq!(fallback_tz_designation(-18_000_000.0), "UTC-05:00");
    assert_eq!(fallback_tz_designation(19_800_000.0), "UTC+05:30");
    assert_eq!(fallback_tz_designation(3_600_000.0), "UTC+01:00");
    assert_eq!(fallback_tz_designation(-12.0 * 3_600_000.0), "UTC-12:00");
}

#[test]
fn a_number_reaches_javascript_unchanged() {
    assert_eq!(number_text(1234.5), "1234.5");
    assert_eq!(number_text(0.1), "0.1");
    assert_eq!(number_text(-0.0), "-0");
    assert_eq!(number_text(f64::NAN), "NaN");
    assert_eq!(number_text(f64::INFINITY), "Infinity");
    assert_eq!(number_text(f64::NEG_INFINITY), "-Infinity");
    assert_eq!(locales_json(&[]), "[]");
    assert_eq!(locales_json(&["de-DE".into(), "en".into()]), r#"["de-DE","en"]"#);
}

#[test]
fn every_date_field_reaches_intl() {
    let options = DateOptions {
        kind: DateKind::DateTime,
        calendar: Some("gregory".into()),
        hour12: None,
        hour_cycle: Some(HourCycle::H23),
        time_zone: Some("UTC".into()),
        date_style: None,
        time_style: None,
        weekday: Some(Width::Short),
        era: Some(Width::Long),
        year: Some(Digits::Numeric),
        month: Some(Month::Long),
        day: Some(Digits::TwoDigit),
        day_period: Some(Width::Narrow),
        hour: Some(Digits::TwoDigit),
        minute: Some(Digits::Numeric),
        second: Some(Digits::TwoDigit),
        fractional_second_digits: Some(3),
        time_zone_name: Some(TimeZoneName::ShortOffset),
    };
    assert_eq!(
        Value::Object(date_options(&options)),
        json!({
            "calendar": "gregory",
            "hourCycle": "h23",
            "timeZone": "UTC",
            "weekday": "short",
            "era": "long",
            "year": "numeric",
            "month": "long",
            "day": "2-digit",
            "dayPeriod": "narrow",
            "hour": "2-digit",
            "minute": "numeric",
            "second": "2-digit",
            "fractionalSecondDigits": 3,
            "timeZoneName": "shortOffset",
        })
    );
}

#[test]
fn hour12_wins_over_the_hour_cycle() {
    let options = DateOptions {
        hour12: Some(true),
        hour_cycle: Some(HourCycle::H23),
        hour: Some(Digits::Numeric),
        ..DateOptions::default()
    };
    let options = Value::Object(date_options(&options));
    assert_eq!(options["hour12"], json!(true));
    assert_eq!(options.get("hourCycle"), None);
}

#[test]
fn a_style_never_meets_a_component_option() {
    // dateStyle/timeStyle may not be mixed with the component options (ECMA-402), so the
    // resolved style form leaves them out even if they were somehow set too.
    let options = DateOptions {
        date_style: Some(Style::Long),
        time_style: Some(Style::Short),
        time_zone: Some("UTC".into()),
        hour12: Some(false),
        year: Some(Digits::Numeric),
        month: Some(Month::Long),
        time_zone_name: Some(TimeZoneName::Short),
        ..DateOptions::default()
    };
    assert_eq!(
        Value::Object(date_options(&options)),
        json!({
            "dateStyle": "long",
            "timeStyle": "short",
            "timeZone": "UTC",
            "hour12": false,
        })
    );
}

#[test]
fn fraction_digits_are_alone_in_their_rounding_type() {
    let options = NumberOptions {
        numbering_system: Some("arab".into()),
        minimum_integer_digits: 2,
        minimum_fraction_digits: 1,
        maximum_fraction_digits: 2,
        rounding_increment: 5,
        strip_if_integer: true,
        use_grouping: Grouping::Min2,
        sign_display: SignDisplay::ExceptZero,
        ..number_defaults()
    };
    assert_eq!(
        Value::Object(number_options(&options)),
        json!({
            "numberingSystem": "arab",
            "minimumIntegerDigits": 2,
            "roundingMode": "halfExpand",
            "useGrouping": "min2",
            "signDisplay": "exceptZero",
            "trailingZeroDisplay": "stripIfInteger",
            "minimumFractionDigits": 1,
            "maximumFractionDigits": 2,
            "roundingIncrement": 5,
        })
    );
}

#[test]
fn significant_digits_are_alone_in_their_rounding_type() {
    let options = NumberOptions {
        minimum_fraction_digits: 1,
        maximum_fraction_digits: 2,
        minimum_significant_digits: 2,
        maximum_significant_digits: 4,
        rounding_type: RoundingType::SignificantDigits,
        rounding_increment: 5,
        ..number_defaults()
    };
    assert_eq!(
        Value::Object(number_options(&options)),
        json!({
            "minimumIntegerDigits": 1,
            "roundingMode": "halfExpand",
            "useGrouping": "auto",
            "signDisplay": "auto",
            "minimumSignificantDigits": 2,
            "maximumSignificantDigits": 4,
        })
    );
}

#[test]
fn more_and_less_precision_carry_both_pairs_and_their_priority() {
    for (rounding_type, priority) in [
        (RoundingType::MorePrecision, "morePrecision"),
        (RoundingType::LessPrecision, "lessPrecision"),
    ] {
        let options = NumberOptions {
            minimum_fraction_digits: 1,
            maximum_fraction_digits: 2,
            minimum_significant_digits: 2,
            maximum_significant_digits: 4,
            rounding_type,
            ..number_defaults()
        };
        assert_eq!(
            Value::Object(number_options(&options)),
            json!({
                "minimumIntegerDigits": 1,
                "roundingMode": "halfExpand",
                "useGrouping": "auto",
                "signDisplay": "auto",
                "minimumFractionDigits": 1,
                "maximumFractionDigits": 2,
                "minimumSignificantDigits": 2,
                "maximumSignificantDigits": 4,
                "roundingPriority": priority,
            })
        );
    }
}

#[test]
fn never_grouping_is_intls_false() {
    let options = NumberOptions {
        use_grouping: Grouping::Never,
        ..number_defaults()
    };
    assert_eq!(
        Value::Object(number_options(&options))["useGrouping"],
        json!(false)
    );
}

#[test]
fn every_collator_option_reaches_intl() {
    let options = CollatorOptions {
        usage: Usage::Search,
        collation: Some("phonebk".into()),
        numeric: Some(true),
        case_first: Some(CaseFirst::Upper),
        sensitivity: Some(Sensitivity::Case),
        ignore_punctuation: true,
    };
    assert_eq!(
        Value::Object(collator_options(&options)),
        json!({
            "usage": "search",
            "collation": "phonebk",
            "numeric": true,
            "caseFirst": "upper",
            "sensitivity": "case",
            "ignorePunctuation": true,
        })
    );
    // No options at all is the default collation, not an omitted `usage`.
    assert_eq!(
        Value::Object(collator_options(&CollatorOptions::default())),
        json!({ "usage": "sort", "ignorePunctuation": false })
    );
}

#[test]
fn the_helper_envelope_is_a_value_or_a_message() {
    assert_eq!(intl_text(r#"{"ok":true,"value":"1.234,5"}"#), Ok("1.234,5".into()));
    assert_eq!(
        intl_text(r#"{"ok":false,"message":"Invalid time zone specified: Mars/Base"}"#),
        Err("Invalid time zone specified: Mars/Base".into())
    );
    assert!(intl_text("not json").is_err());
    assert_eq!(intl_ordering(r#"{"ok":true,"value":-1}"#), Ok(Ordering::Less));
    assert_eq!(intl_ordering(r#"{"ok":true,"value":0}"#), Ok(Ordering::Equal));
    assert_eq!(intl_ordering(r#"{"ok":true,"value":1}"#), Ok(Ordering::Greater));
    assert!(intl_ordering(r#"{"ok":true,"value":"a"}"#).is_err());
}

#[test]
fn the_engine_is_the_revision_this_crate_maps_for() {
    assert_eq!(
        reader_js::ENGINE_REV,
        "7546b41504e3c8aa296af1f5d19b081a5fa6bd10"
    );
    assert!(reader_js::engine_ready());
    assert!(reader_js::prelude_module().is_some());
    assert_eq!(reader_js::prelude_error(), None);
}

#[test]
fn the_engine_runs_dates_and_numbers_as_javascript_does() {
    let outcome = reader_js::runtime()
        .execute(
            "const d = new Date(1767268800000);\
             return [d.toISOString(), d.getUTCHours(), (1234.5).toFixed(1), 'aä'.length, \
                     (12345678901234567890n).toString()]",
        )
        .result
        .expect("a script runs");
    assert_eq!(
        outcome.to_json().to_string(),
        r#"["2026-01-01T12:00:00.000Z",12,"1234.5",2,"12345678901234567890"]"#
    );
}