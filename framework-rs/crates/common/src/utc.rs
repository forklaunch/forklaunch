//! RFC 3339 UTC text, byte-for-byte as the framework has always written it.
//!
//! The framework used to format and parse timestamps with `chrono`, which is
//! unmaintained (RUSTSEC-2026-0543). Every string it put on the wire is
//! reproduced here exactly, with no date library: four-digit years for
//! 0..=9999 and a signed, at-least-four-digit year outside it (`+10000`,
//! `-0001`), `T` and `Z`, and either exactly three fractional digits
//! ([`Precision::Millis`](crate::utc::Precision::Millis)) or the shortest of none, three, six or nine
//! ([`Precision::Auto`](crate::utc::Precision::Auto), what `chrono`'s serde implementation wrote).
//!
//! The representable range is the one those strings could always express:
//! `-262143-01-01T00:00:00Z` through `+262142-12-31T23:59:59.999999999Z`.
//! Anything outside it is `None`, never clamped.

/// How many fractional-second digits to write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Precision {
    /// Exactly three digits, truncating (never rounding) anything finer.
    Millis,
    /// None, three, six or nine digits: the fewest that lose nothing.
    Auto,
}

/// First and last representable day, as days since 1970-01-01.
const MIN_YEAR: i64 = -262_143;
const MAX_YEAR: i64 = 262_142;

/// Days since 1970-01-01 for a proleptic Gregorian date (Hinnant's algorithm).
#[must_use]
pub fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month = i64::from(month);
    let day_of_year =
        (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The proleptic Gregorian date `days` after 1970-01-01.
#[must_use]
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = u32::try_from(day_of_year - (153 * shifted_month + 2) / 5 + 1).unwrap_or(1);
    let month = u32::try_from(if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    })
    .unwrap_or(1);
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// Whether `year-month-day` is a real date.
#[must_use]
pub fn is_valid_date(year: i64, month: u32, day: u32) -> bool {
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let last = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=last).contains(&day)
}

/// Format a UTC instant. `nanos` must be below one second; `None` outside the
/// representable range.
#[must_use]
pub fn format(unix_seconds: i64, nanos: u32, precision: Precision) -> Option<String> {
    if nanos >= 1_000_000_000 {
        return None;
    }
    let days = unix_seconds.div_euclid(86_400);
    let second_of_day = unix_seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    if !(MIN_YEAR..=MAX_YEAR).contains(&year) {
        return None;
    }
    let year = if (0..=9999).contains(&year) {
        format!("{year:04}")
    } else {
        format!("{year:+05}")
    };
    let fraction = match precision {
        Precision::Millis => format!(".{:03}", nanos / 1_000_000),
        Precision::Auto if nanos == 0 => String::new(),
        Precision::Auto if nanos.is_multiple_of(1_000_000) => format!(".{:03}", nanos / 1_000_000),
        Precision::Auto if nanos.is_multiple_of(1_000) => format!(".{:06}", nanos / 1_000),
        Precision::Auto => format!(".{nanos:09}"),
    };
    Some(format!(
        "{year}-{month:02}-{day:02}T{:02}:{:02}:{:02}{fraction}Z",
        second_of_day / 3600,
        second_of_day / 60 % 60,
        second_of_day % 60,
    ))
}

/// Format epoch milliseconds with exactly three fractional digits.
#[must_use]
pub fn format_epoch_millis(millis: i64) -> Option<String> {
    let nanos = u32::try_from(millis.rem_euclid(1000) * 1_000_000).ok()?;
    format(millis.div_euclid(1000), nanos, Precision::Millis)
}

/// Format a [`std::time::SystemTime`]; `None` outside the representable range.
#[must_use]
pub fn format_system_time(time: std::time::SystemTime, precision: Precision) -> Option<String> {
    match time.duration_since(std::time::UNIX_EPOCH) {
        Ok(after) => format(
            i64::try_from(after.as_secs()).ok()?,
            after.subsec_nanos(),
            precision,
        ),
        Err(before) => {
            let before = before.duration();
            let seconds = i64::try_from(before.as_secs()).ok()?;
            match before.subsec_nanos() {
                0 => format(-seconds, 0, precision),
                nanos => format(-seconds - 1, 1_000_000_000 - nanos, precision),
            }
        }
    }
}

/// The current time with exactly three fractional digits.
///
/// # Panics
/// Never in practice: the system clock is always inside the representable range.
#[must_use]
pub fn now_millis() -> String {
    format_epoch_millis(now_epoch_millis()).expect("the system clock is in range")
}

/// The current time as epoch milliseconds (negative before 1970).
#[must_use]
pub fn now_epoch_millis() -> i64 {
    let now = std::time::SystemTime::now();
    match now.duration_since(std::time::UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_millis()).unwrap_or(i64::MAX),
        Err(before) => {
            let before = before.duration();
            -i64::try_from(before.as_millis()).unwrap_or(i64::MAX)
                - i64::from(before.subsec_nanos() % 1_000_000 != 0)
        }
    }
}

/// The current time as whole epoch seconds.
#[must_use]
pub fn now_epoch_seconds() -> i64 {
    now_epoch_millis().div_euclid(1000)
}

/// A parsed RFC 3339 timestamp.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rfc3339 {
    /// Seconds since the epoch, in UTC. A leap second is its `:59` second.
    pub unix_seconds: i64,
    /// Fractional nanoseconds, always below one second. Digits past the ninth are ignored.
    pub nanos: u32,
    /// The text said `:60`.
    pub leap_second: bool,
}

impl Rfc3339 {
    /// Epoch milliseconds, flooring the fraction.
    #[must_use]
    pub fn epoch_millis(&self) -> i64 {
        self.unix_seconds * 1000 + i64::from(self.nanos / 1_000_000)
    }
}

fn two(bytes: &[u8], at: usize) -> Option<u32> {
    let high = bytes.get(at).filter(|b| b.is_ascii_digit())?;
    let low = bytes.get(at + 1).filter(|b| b.is_ascii_digit())?;
    Some(u32::from(high - b'0') * 10 + u32::from(low - b'0'))
}

/// Parse RFC 3339 the way the framework always has.
///
/// `YYYY-MM-DD`, then `T`, `t` or a space, then `HH:MM:SS`, an optional `.`
/// and one or more fractional digits, then `Z`, `z` or a `+HH:MM` / `-HH:MM`
/// (or U+2212 minus) offset below 24 hours. Upper and lower case may mix. A
/// `:60` second is accepted and reported as [`Rfc3339::leap_second`]; callers
/// that must not accept one check it.
#[must_use]
pub fn parse_rfc3339(text: &str) -> Option<Rfc3339> {
    let bytes = text.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let year = i64::from(two(bytes, 0)? * 100 + two(bytes, 2)?);
    let month = two(bytes, 5)?;
    let day = two(bytes, 8)?;
    if bytes[4] != b'-' || bytes[7] != b'-' || !is_valid_date(year, month, day) {
        return None;
    }
    if !matches!(bytes[10], b'T' | b't' | b' ') || bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }
    let hour = two(bytes, 11)?;
    let minute = two(bytes, 14)?;
    let second = two(bytes, 17)?;
    let leap_second = second == 60;
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let mut rest = &text[19..];
    let mut nanos = 0_u32;
    if let Some(fraction) = rest.strip_prefix('.') {
        let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        for (index, digit) in fraction
            .bytes()
            .take(9)
            .take_while(u8::is_ascii_digit)
            .enumerate()
        {
            nanos += u32::from(digit - b'0') * 10_u32.pow(8 - u32::try_from(index).ok()?);
        }
        rest = &fraction[digits..];
    }
    let offset = match rest {
        "Z" | "z" => 0,
        _ => {
            let (negative, rest) = if let Some(rest) = rest.strip_prefix('+') {
                (false, rest)
            } else if let Some(rest) = rest.strip_prefix('-') {
                (true, rest)
            } else {
                (true, rest.strip_prefix('\u{2212}')?)
            };
            let offset = rest.as_bytes();
            if offset.len() != 5 || offset[2] != b':' {
                return None;
            }
            let hours = i64::from(two(offset, 0)?);
            let minutes = i64::from(two(offset, 3)?);
            if hours > 23 || minutes > 59 {
                return None;
            }
            let seconds = hours * 3600 + minutes * 60;
            if negative { -seconds } else { seconds }
        }
    };
    let local = days_from_civil(year, month, day) * 86_400
        + i64::from(hour) * 3600
        + i64::from(minute) * 60
        + i64::from(second.min(59));
    Some(Rfc3339 {
        unix_seconds: local - offset,
        nanos,
        leap_second,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_what_the_framework_always_wrote() {
        assert_eq!(
            format(1_709_210_096, 123_456_789, Precision::Millis).unwrap(),
            "2024-02-29T12:34:56.123Z"
        );
        for (nanos, expected) in [
            (0, "2024-02-29T12:34:56Z"),
            (500_000_000, "2024-02-29T12:34:56.500Z"),
            (123_456_000, "2024-02-29T12:34:56.123456Z"),
            (123_456_789, "2024-02-29T12:34:56.123456789Z"),
        ] {
            assert_eq!(
                format(1_709_210_096, nanos, Precision::Auto).unwrap(),
                expected
            );
        }
        assert_eq!(format_epoch_millis(0).unwrap(), "1970-01-01T00:00:00.000Z");
        assert_eq!(format_epoch_millis(-1).unwrap(), "1969-12-31T23:59:59.999Z");
        assert_eq!(
            format_epoch_millis(-62_135_596_800_000).unwrap(),
            "0001-01-01T00:00:00.000Z"
        );
        // Signed years outside 0..=9999, as the parity fixtures pin them.
        assert_eq!(
            format_epoch_millis(253_402_300_800_000).unwrap(),
            "+10000-01-01T00:00:00.000Z"
        );
        assert_eq!(
            format_epoch_millis(-62_198_755_200_000).unwrap(),
            "-0001-01-01T00:00:00.000Z"
        );
        assert_eq!(
            format_epoch_millis(8_210_235_340_800_000).unwrap(),
            "+262142-01-01T00:00:00.000Z"
        );
        assert_eq!(
            format_epoch_millis(-8_334_601_228_800_000).unwrap(),
            "-262143-01-01T00:00:00.000Z"
        );
        assert!(format_epoch_millis(-8_334_601_228_800_001).is_none());
        assert!(format_epoch_millis(8_640_000_000_000_000).is_none());
        let epoch = std::time::UNIX_EPOCH;
        assert_eq!(
            format_system_time(
                epoch - std::time::Duration::from_millis(1),
                Precision::Millis
            )
            .unwrap(),
            "1969-12-31T23:59:59.999Z"
        );
        assert_eq!(
            format_system_time(
                epoch + std::time::Duration::new(1_709_210_096, 123_456_789),
                Precision::Millis
            )
            .unwrap(),
            "2024-02-29T12:34:56.123Z"
        );
    }

    #[test]
    fn calendar_round_trips() {
        for days in (-100_000_000..100_000_000).step_by(9_973) {
            let (year, month, day) = civil_from_days(days);
            assert!(is_valid_date(year, month, day));
            assert_eq!(days_from_civil(year, month, day), days);
        }
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
    }

    #[test]
    fn parses_the_rfc3339_grammar() {
        let base = 1_709_210_096;
        for (text, seconds, nanos) in [
            ("2024-02-29T12:34:56Z", base, 0),
            ("2024-02-29t12:34:56z", base, 0),
            ("2024-02-29 12:34:56Z", base, 0),
            ("2024-02-29T12:34:56.5Z", base, 500_000_000),
            ("2024-02-29T12:34:56.1234567891Z", base, 123_456_789),
            ("2024-02-29T17:34:56+05:00", base, 0),
            ("2024-02-29T07:34:56-05:00", base, 0),
            ("2024-02-29T07:34:56\u{2212}05:00", base, 0),
        ] {
            let parsed = parse_rfc3339(text).unwrap();
            assert_eq!(
                (parsed.unix_seconds, parsed.nanos),
                (seconds, nanos),
                "{text}"
            );
            assert!(!parsed.leap_second);
        }
        assert!(parse_rfc3339("2016-12-31T23:59:60Z").unwrap().leap_second);
        for text in [
            "2023-02-29T12:34:56Z",
            "2024-02-29T12:34Z",
            "2024-02-29T12:34:56.Z",
            "2024-02-29T12:34:56,5Z",
            "2024-02-29T24:00:00Z",
            "2024-02-29T12:34:61Z",
            "2024-02-29T12:34:56+24:00",
            "2024-02-29T12:34:56+0500",
            "2024-02-29T12:34:56",
            "2024-02-29T12:34:56Zx",
            "+10000-01-01T00:00:00Z",
        ] {
            assert!(parse_rfc3339(text).is_none(), "{text}");
        }
    }
}
