//! Shared CLI clock. Only human-facing deployment and login text uses local time.
use time::{Date, OffsetDateTime, UtcOffset, macros::format_description};

pub(crate) fn unix_seconds() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp()
}

pub(crate) fn unix_millis() -> i64 {
    epoch_millis(OffsetDateTime::now_utc())
}

fn epoch_millis(at: OffsetDateTime) -> i64 {
    at.unix_timestamp() * 1_000 + i64::from(at.millisecond())
}

pub(crate) fn today_utc() -> Date {
    OffsetDateTime::now_utc().date()
}

pub(crate) fn parse_date(value: &str) -> Result<Date, time::error::Parse> {
    Date::parse(value, format_description!("[year]-[month]-[day]"))
}

/// HMAC and release verification use JavaScript Date.toISOString() exactly.
pub(crate) fn signed_now() -> String {
    signed_at(OffsetDateTime::now_utc())
}

fn signed_at(at: OffsetDateTime) -> String {
    at.to_offset(UtcOffset::UTC)
        .format(format_description!(
            "[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:3]Z"
        ))
        .expect("complete timestamp for the signing clock")
}

/// Preserve the manifest and inventory wire format, including +00:00 and
/// fractional seconds in groups of three significant precision digits.
pub(crate) fn report_now() -> String {
    report_at(OffsetDateTime::now_utc())
}

fn report_at(at: OffsetDateTime) -> String {
    let utc = at.to_offset(UtcOffset::UTC);
    let base = utc
        .format(format_description!(
            "[year]-[month]-[day]T[hour]:[minute]:[second]"
        ))
        .expect("complete timestamp for the report clock");
    let nanos = utc.nanosecond();
    match nanos {
        0 => format!("{base}+00:00"),
        n if n.is_multiple_of(1_000_000) => format!("{base}.{:03}+00:00", utc.millisecond()),
        n if n.is_multiple_of(1_000) => format!("{base}.{:06}+00:00", utc.microsecond()),
        n => format!("{base}.{n:09}+00:00"),
    }
}

// Use the offset at the event itself, including any daylight-saving change
// between login and expiry. Fall back to UTC if the host has no local zone.
fn local(at: OffsetDateTime) -> OffsetDateTime {
    UtcOffset::local_offset_at(at)
        .ok()
        .and_then(|offset| at.checked_to_offset(offset))
        .unwrap_or(at)
}

pub(crate) fn local_now() -> String {
    deployment_at(local(OffsetDateTime::now_utc()))
}

fn deployment_at(at: OffsetDateTime) -> String {
    at.format(format_description!(
        "[year]-[month]-[day] [hour]:[minute]:[second]"
    ))
    .expect("complete timestamp for the deployment clock")
}

pub(crate) fn local_expiry(seconds: i64) -> Option<String> {
    let at = OffsetDateTime::from_unix_timestamp(seconds).ok()?;
    Some(expiry_at(local(at)))
}

fn expiry_at(at: OffsetDateTime) -> String {
    at.format(format_description!(
        "[hour]:[minute] [offset_hour sign:mandatory]:[offset_minute]"
    ))
    .expect("complete timestamp for the login clock")
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::{date, datetime};

    #[test]
    fn signing_clock_truncates_to_three_digits_and_normalizes_to_utc() {
        assert_eq!(
            signed_at(datetime!(2024-03-01 00:00:00.007_999_999 +05:30)),
            "2024-02-29T18:30:00.007Z"
        );
        assert_eq!(
            signed_at(datetime!(2024-12-31 23:59:59 -02:00)),
            "2025-01-01T01:59:59.000Z"
        );
        assert_eq!(
            epoch_millis(datetime!(1970-01-01 00:00:01.999_999 UTC)),
            1_999
        );
        assert_eq!(epoch_millis(datetime!(1969-12-31 23:59:59.999_999 UTC)), -1);
    }

    #[test]
    fn manifest_timestamps_retain_their_fractional_precision() {
        let at = datetime!(2025-01-01 00:00:00 UTC);
        for (nanos, suffix) in [
            (0, ""),
            (120_000_000, ".120"),
            (120_300_000, ".120300"),
            (120_300_010, ".120300010"),
        ] {
            assert_eq!(
                report_at(at.replace_nanosecond(nanos).unwrap()),
                format!("2025-01-01T00:00:00{suffix}+00:00")
            );
        }
    }

    #[test]
    fn local_text_preserves_wall_time_and_signed_offset() {
        let at = datetime!(2024-02-29 03:04:05 -03:30);
        assert_eq!(deployment_at(at), "2024-02-29 03:04:05");
        assert_eq!(expiry_at(at), "03:04 -03:30");
        assert_eq!(expiry_at(datetime!(2025-01-01 00:00 UTC)), "00:00 +00:00");
        assert_eq!(local_expiry(i64::MAX), None);
    }

    #[test]
    fn exemptions_use_calendar_dates_without_offsets() {
        assert_eq!(parse_date("2024-02-29").unwrap(), date!(2024 - 02 - 29));
        assert!(parse_date("2025-02-29").is_err());
        assert!(parse_date("2024-02-29T10:00:00Z").is_err());
    }
}
