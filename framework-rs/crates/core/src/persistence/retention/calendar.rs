//! Explicit UTC calendar policies matching TypeScript Date setter order in TZ=UTC.
use super::{RetentionAction, RetentionPolicy, invalid};
use crate::{common::FrameworkResult, persistence::compliance::ComplianceMetadata};
use forklaunch_common::utc::{civil_from_days, days_from_civil};
use jiff::Timestamp;

/// ISO date-only duration. Fractional units, weeks and time units are unsupported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetentionDuration {
    years: u32,
    months: u32,
    days: u32,
}
impl std::str::FromStr for RetentionDuration {
    type Err = crate::common::FrameworkError;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let fail = || invalid("Expected nonzero retention duration P[n]Y[n]M[n]D");
        if value.len() > 64 {
            return Err(fail());
        }
        let mut rest = value.strip_prefix('P').ok_or_else(fail)?;
        let mut values = [0_u32; 3];
        for (index, unit) in b"YMD".iter().copied().enumerate() {
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            if rest.as_bytes().get(digits) == Some(&unit) {
                values[index] = rest[..digits].parse().map_err(|_| fail())?;
                rest = &rest[digits + 1..];
            }
        }
        if !rest.is_empty() || values == [0, 0, 0] {
            return Err(fail());
        }
        Ok(Self {
            years: values[0],
            months: values[1],
            days: values[2],
        })
    }
}
impl RetentionDuration {
    /// Resolve a cutoff using year, month, then day setters, in that order.
    /// Month-end and leap-day overflow deliberately match JS Date, not clamping.
    /// This does not infer the server's local timezone or implement DST policies.
    /// # Errors
    /// Rejects submillisecond timestamps and cutoffs before `-9999-01-01`.
    pub fn subtract_utc(self, now: Timestamp) -> FrameworkResult<Timestamp> {
        let fail = || invalid("Retention calendar cutoff is out of range");
        if now.subsec_nanosecond() % 1_000_000 != 0 {
            return Err(fail());
        }
        let millis = now.as_millisecond();
        let day = millis.div_euclid(86_400_000);
        let time_of_day = millis.rem_euclid(86_400_000);
        let (year, month, day_of_month) = civil_from_days(day);
        // JS `setFullYear`: keep month and day, let the day overflow.
        let after_year =
            overflow_days(year - i64::from(self.years), i64::from(month), day_of_month)
                .ok_or_else(fail)?;
        // JS `setMonth`: from the date the year setter produced.
        let (year, month, day_of_month) = civil_from_days(after_year);
        let after_month = overflow_days(
            year,
            i64::from(month) - i64::from(self.months),
            day_of_month,
        )
        .ok_or_else(fail)?;
        let days = after_month
            .checked_sub(i64::from(self.days))
            .ok_or_else(fail)?;
        let cutoff = days
            .checked_mul(86_400_000)
            .and_then(|millis| millis.checked_add(time_of_day))
            .ok_or_else(fail)?;
        Timestamp::from_millisecond(cutoff).map_err(|_| fail())
    }
}
/// Days since the epoch for `day` of `month` in `year`, where `month` may run
/// past either end of the year and `day` past the end of the month.
fn overflow_days(year: i64, month: i64, day: u32) -> Option<i64> {
    let absolute_month = year.checked_mul(12)?.checked_add(month - 1)?;
    let year = absolute_month.div_euclid(12);
    let month = u32::try_from(absolute_month.rem_euclid(12) + 1).ok()?;
    // Far outside any representable timestamp; keeps the arithmetic in range.
    if year.abs() > 1_000_000 {
        return None;
    }
    Some(days_from_civil(year, month, 1) + i64::from(day) - 1)
}
impl RetentionPolicy {
    /// Resolve an explicitly UTC declared duration using the same compliance fields
    /// and exclusive cutoff as [`Self::for_entity`].
    /// # Errors
    /// Rejects invalid metadata, duration or calendar bounds.
    pub fn for_duration_utc<T: ComplianceMetadata>(
        now: Timestamp,
        duration: RetentionDuration,
        action: RetentionAction,
    ) -> FrameworkResult<Self> {
        let cutoff = std::time::SystemTime::try_from(duration.subtract_utc(now)?)
            .map_err(|_| invalid("Retention calendar cutoff is out of range"))?;
        Self::for_entity::<T>(cutoff, action)
    }
}
