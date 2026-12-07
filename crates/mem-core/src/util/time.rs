//! Timestamp text for the store, the search index, and the CLI.
//!
//! Stored timestamps keep the exact text chrono 0.4's `to_rfc3339()` wrote before the
//! jiff migration, because SQL compares them as text, and parsing keeps chrono's
//! `parse_from_rfc3339` grammar so stored expirations keep their meaning. Instants are
//! durations since the Unix epoch instead of `jiff::Timestamp`, whose range ends on
//! 9999-12-30 and would expire memories that use `9999-12-31T23:59:59Z` as "never".

use anyhow::{Result, anyhow};
use jiff::civil::DateTime;
use jiff::tz::Offset;
use jiff::{SignedDuration, Timestamp};

use crate::error;

const UNIX_EPOCH: DateTime = DateTime::constant(1970, 1, 1, 0, 0, 0, 0);
const SECONDS_PER_DAY: i64 = 86_400;

/// The current UTC time in stored form.
pub fn now() -> String {
    format_utc(Offset::UTC.to_datetime(Timestamp::now()))
}

/// Parses an RFC 3339 timestamp and returns it in stored UTC form.
pub fn normalize_rfc3339(value: &str) -> Result<String> {
    let since_epoch =
        parse_rfc3339(value).ok_or_else(|| anyhow!("invalid RFC3339 timestamp: {value}"))?;
    utc_datetime(since_epoch)
        .map(format_utc)
        .ok_or_else(|| anyhow!("RFC3339 timestamp is outside the supported range: {value}"))
}

/// Whether `expires_at` has passed. A value that does not parse counts as expired.
pub fn is_expired(expires_at: Option<&str>) -> bool {
    match expires_at {
        None => false,
        Some(value) => parse_rfc3339(value)
            .map(|expires| expires < Timestamp::now().as_duration())
            // Invalid legacy timestamps must never make a memory look active.
            .unwrap_or(true),
    }
}

/// The time `days` days before now in stored form; a negative count reaches forward.
pub fn rfc3339_days_ago(days: i64) -> Result<String> {
    days.checked_mul(SECONDS_PER_DAY)
        .and_then(|seconds| {
            Timestamp::now()
                .as_duration()
                .checked_sub(SignedDuration::from_secs(seconds))
        })
        .and_then(utc_datetime)
        .map(format_utc)
        .ok_or_else(|| {
            error::usage(format!(
                "{days} days before now is outside the supported date range"
            ))
        })
}

/// Whole seconds since a stored timestamp, truncated toward zero, or `None` if it does
/// not parse. Besides RFC 3339 this reads SQLite's `CURRENT_TIMESTAMP` form, which is
/// `YYYY-MM-DD HH:MM:SS` in UTC.
pub fn seconds_since(timestamp: &str) -> Option<i64> {
    let then = parse_rfc3339(timestamp).or_else(|| {
        DateTime::strptime("%Y-%m-%d %H:%M:%S", timestamp)
            .ok()
            .map(|datetime| datetime.duration_since(UNIX_EPOCH))
    })?;
    Timestamp::now()
        .as_duration()
        .checked_sub(then)
        .map(|age| age.as_secs())
}

/// An RFC 3339 timestamp as Unix seconds, rounded down as chrono's `timestamp()` was.
pub(crate) fn rfc3339_unix_seconds(value: &str) -> Option<i64> {
    parse_rfc3339(value)
        .map(|since_epoch| since_epoch.as_secs() - i64::from(since_epoch.subsec_nanos() < 0))
}

/// Reads the grammar chrono 0.4's `parse_from_rfc3339` accepted, which every stored
/// timestamp has passed: `YYYY-MM-DD`, then `T`, `t`, or a space, then `HH:MM:SS`, an
/// optional `.` fraction whose digits past the ninth are ignored, and `Z`, `z`, or
/// `±HH:MM` under 24 hours, where U+2212 may stand for the minus. A leap second (`:60`)
/// reads as `:59`, as jiff reads it; chrono kept it as `:60`.
fn parse_rfc3339(value: &str) -> Option<SignedDuration> {
    let bytes = value.as_bytes();
    if bytes.len() < 19
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't' | b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let second = match digits(&bytes[17..19])? {
        60 => 59,
        second => second,
    };
    let (nanosecond, rest) = match &bytes[19..] {
        [b'.', fraction @ ..] => {
            let len = fraction
                .iter()
                .take_while(|byte| byte.is_ascii_digit())
                .count();
            let significant = len.min(9);
            if significant == 0 {
                return None;
            }
            let scale = 10_i32.pow(9 - significant as u32);
            (
                digits::<i32>(&fraction[..significant])? * scale,
                &fraction[len..],
            )
        }
        rest => (0, rest),
    };
    let offset = match rest {
        [b'Z' | b'z'] => SignedDuration::ZERO,
        [b'+', offset @ ..] => offset_duration(offset)?,
        // U+2212 MINUS SIGN, which chrono also accepted, is E2 88 92 in UTF-8.
        [b'-', offset @ ..] | [0xE2, 0x88, 0x92, offset @ ..] => -offset_duration(offset)?,
        _ => return None,
    };
    let local = DateTime::new(
        digits(&bytes[0..4])?,
        digits(&bytes[5..7])?,
        digits(&bytes[8..10])?,
        digits(&bytes[11..13])?,
        digits(&bytes[14..16])?,
        second,
        nanosecond,
    )
    .ok()?;
    local.duration_since(UNIX_EPOCH).checked_sub(offset)
}

/// `HH:MM` under 24 hours, the range chrono's `FixedOffset` allowed.
fn offset_duration(text: &[u8]) -> Option<SignedDuration> {
    let &[h1, h2, b':', m1, m2] = text else {
        return None;
    };
    let hours: i64 = digits(&[h1, h2]).filter(|hours| *hours < 24)?;
    let minutes: i64 = digits(&[m1, m2]).filter(|minutes| *minutes < 60)?;
    Some(SignedDuration::from_secs(hours * 3_600 + minutes * 60))
}

/// ASCII digits as a number, or `None` if a byte is not a digit or `T` cannot hold it.
fn digits<T: TryFrom<i32>>(bytes: &[u8]) -> Option<T> {
    let number = bytes.iter().try_fold(0_i32, |number, byte| {
        byte.is_ascii_digit()
            .then(|| number * 10 + i32::from(byte - b'0'))
    })?;
    T::try_from(number).ok()
}

fn utc_datetime(since_epoch: SignedDuration) -> Option<DateTime> {
    UNIX_EPOCH.checked_add(since_epoch).ok()
}

/// chrono 0.4's `to_rfc3339()` in UTC: `+00:00`, and 0, 3, 6, or 9 fractional digits.
fn format_utc(datetime: DateTime) -> String {
    let year = datetime.year();
    let year = if (0..=9999).contains(&year) {
        format!("{year:04}")
    } else {
        format!("{year:+05}")
    };
    let nanosecond = datetime.subsec_nanosecond();
    let fraction = if nanosecond == 0 {
        String::new()
    } else if nanosecond % 1_000_000 == 0 {
        format!(".{:03}", nanosecond / 1_000_000)
    } else if nanosecond % 1_000 == 0 {
        format!(".{:06}", nanosecond / 1_000)
    } else {
        format!(".{nanosecond:09}")
    };
    format!(
        "{year}-{:02}-{:02}T{:02}:{:02}:{:02}{fraction}+00:00",
        datetime.month(),
        datetime.day(),
        datetime.hour(),
        datetime.minute(),
        datetime.second(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored(value: &str) -> String {
        normalize_rfc3339(value).expect(value)
    }

    #[test]
    fn writes_the_text_chrono_wrote() {
        // Each expected value is what chrono 0.4.45 gave for
        // `parse_from_rfc3339(input)?.with_timezone(&Utc).to_rfc3339()`.
        for (input, expected) in [
            ("2026-03-04T05:06:07Z", "2026-03-04T05:06:07+00:00"),
            ("2026-03-04T05:06:07.5Z", "2026-03-04T05:06:07.500+00:00"),
            (
                "2026-03-04T05:06:07.120000000Z",
                "2026-03-04T05:06:07.120+00:00",
            ),
            (
                "2026-03-04T05:06:07.000250Z",
                "2026-03-04T05:06:07.000250+00:00",
            ),
            (
                "2026-03-04T05:06:07.000000001Z",
                "2026-03-04T05:06:07.000000001+00:00",
            ),
            (
                "2026-03-04T05:06:07.1234567899Z",
                "2026-03-04T05:06:07.123456789+00:00",
            ),
            (
                "2026-03-04T05:06:07.5+08:00",
                "2026-03-03T21:06:07.500+00:00",
            ),
            ("2026-03-04 05:06:07-02:30", "2026-03-04T07:36:07+00:00"),
            ("2026-03-04t05:06:07z", "2026-03-04T05:06:07+00:00"),
            (
                "2026-03-04T05:06:07\u{2212}01:00",
                "2026-03-04T06:06:07+00:00",
            ),
            ("1969-12-31T23:59:59.5Z", "1969-12-31T23:59:59.500+00:00"),
            ("0000-01-01T00:00:00+00:01", "-0001-12-31T23:59:00+00:00"),
            (
                "9999-12-31T23:59:59.999999999Z",
                "9999-12-31T23:59:59.999999999+00:00",
            ),
        ] {
            assert_eq!(stored(input), expected, "{input}");
        }
    }

    #[test]
    fn rejects_what_chrono_rejected() {
        for input in [
            "",
            "not-a-time",
            "2026-03-04",
            "2026-03-04T05:06Z",
            "2026-03-04T05:06:07",
            "2026-03-04T05:06:07+0800",
            "2026-03-04T05:06:07+08",
            "2026-03-04T05:06:07+24:00",
            "2026-03-04T05:06:07+08:60",
            "2026-03-04T05:06:07.Z",
            "2026-03-04T05:06:07,5Z",
            "2026-03-04T05:06:07ZZ",
            "2026-03-04T05:06:07Z[UTC]",
            "2026-03-04_05:06:07Z",
            "2026-02-30T05:06:07Z",
            "2026-03-04T24:00:00Z",
            "2026-03-04T05:60:07Z",
            "2026-03-04T05:06:61Z",
            "26-03-04T05:06:07Z",
            "+002026-03-04T05:06:07Z",
        ] {
            assert!(normalize_rfc3339(input).is_err(), "{input}");
            assert!(is_expired(Some(input)), "{input}");
            assert_eq!(rfc3339_unix_seconds(input), None, "{input}");
        }
        let error = normalize_rfc3339("not-a-time").unwrap_err();
        assert_eq!(error.to_string(), "invalid RFC3339 timestamp: not-a-time");
    }

    #[test]
    fn now_round_trips_in_stored_form() {
        let stamp = now();
        assert!(stamp.ends_with("+00:00"), "{stamp}");
        assert_eq!(stored(&stamp), stamp);
    }

    #[test]
    fn reads_a_leap_second_as_the_second_before() {
        // jiff has no leap seconds; chrono wrote this one back as `23:59:60`.
        assert_eq!(stored("2016-12-31T23:59:60Z"), "2016-12-31T23:59:59+00:00");
        assert_eq!(
            rfc3339_unix_seconds("2016-12-31T23:59:60.5Z"),
            Some(1_483_228_799)
        );
    }

    #[test]
    fn keeps_expirations_past_the_jiff_timestamp_range() {
        // `jiff::Timestamp::MAX` is 9999-12-30T22:00:00.999999999Z.
        assert!(!is_expired(Some("9999-12-31T23:59:59Z")));
        assert_eq!(
            rfc3339_unix_seconds("9999-12-31T23:59:59Z"),
            Some(253_402_300_799)
        );
        assert_eq!(stored("9999-12-31T23:59:59Z"), "9999-12-31T23:59:59+00:00");
        // chrono wrote this as `+10000-01-01T00:00:59+00:00`, which it could not read
        // back, so the memory expired at once. Refuse it instead.
        let error = normalize_rfc3339("9999-12-31T23:59:59-00:01").unwrap_err();
        assert!(
            error.to_string().contains("outside the supported range"),
            "{error}"
        );
    }

    #[test]
    fn treats_expirations_as_before() {
        assert!(!is_expired(None));
        assert!(is_expired(Some("2000-01-01T00:00:00Z")));
        assert!(!is_expired(Some("9000-01-01T00:00:00+00:00")));
    }

    #[test]
    fn rounds_unix_seconds_down() {
        assert_eq!(rfc3339_unix_seconds("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(rfc3339_unix_seconds("1969-12-31T23:59:59.5Z"), Some(-1));
        assert_eq!(
            rfc3339_unix_seconds("2026-01-01T08:00:00+08:00"),
            Some(1_767_225_600)
        );
    }

    #[test]
    fn counts_days_back_from_now() {
        let since_epoch = |days| parse_rfc3339(&rfc3339_days_ago(days).unwrap()).unwrap();
        let yesterday = since_epoch(1);
        let today = since_epoch(0);
        let tomorrow = since_epoch(-1);
        for (earlier, later) in [(yesterday, today), (today, tomorrow)] {
            let gap = (later - earlier).as_secs();
            assert!(
                (SECONDS_PER_DAY..SECONDS_PER_DAY + 60).contains(&gap),
                "{gap}"
            );
        }
        assert!(rfc3339_days_ago(5_000_000).is_err());
        assert!(rfc3339_days_ago(i64::MAX).is_err());
    }

    #[test]
    fn measures_age_of_rfc3339_and_sqlite_timestamps() {
        let rfc3339 = seconds_since("2000-01-01T00:00:00Z").unwrap();
        let sqlite = seconds_since("2000-01-01 00:00:00").unwrap();
        assert!(rfc3339 > 0);
        assert!((sqlite - rfc3339).abs() <= 1, "{sqlite} vs {rfc3339}");
        assert!(seconds_since("9000-01-01 00:00:00").unwrap() < 0);
        assert_eq!(seconds_since("2000-01-01"), None);
    }
}
