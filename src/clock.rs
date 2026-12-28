//! Dates and times: the host's time zone, local dates of timestamps, and the formats the
//! logs, mails and certificates use. Every use of the date library goes through here.
//!
//! Times are Unix seconds. The time zone is the host's (TZ, else /etc/localtime), read again
//! when it changes. A local time skipped when daylight saving time starts has no timestamp; one
//! that happens twice when it ends is the earlier.

use std::sync::OnceLock;

use jiff::civil::{Date, DateTime};
use jiff::tz::{AmbiguousOffset, TimeZone};
use jiff::{Timestamp, ZonedDateTime};

/// How many seconds later than now something may be dated: the clocks of two machines differ a little, and
/// one is put right now and then. Later than that, a clock was wrong when it was dated, or is now.
pub const SLACK: i64 = 600;

// ---------------------------
//   ahead
// ---------------------------
/// Whether a time is later than now, by more than two clocks may differ (SLACK).
pub fn ahead(at: f64, now: f64) -> bool {
    #[allow(clippy::cast_precision_loss)]
    let slack = SLACK as f64;
    at > now + slack
}

// ---------------------------
//   younger
// ---------------------------
/// Whether something done at a time is less than span seconds old. What is dated later than now is not: it
/// would be just done for years.
pub fn younger(at: f64, now: f64, span: f64) -> bool {
    !ahead(at, now) && now - at < span
}

// ---------------------------
//   zone
// ---------------------------
/// The zone of TZ, when it was not written as the library reads it.
static GIVEN: OnceLock<TimeZone> = OnceLock::new();

/// The host's time zone (UTC when none can be read).
pub fn zone() -> TimeZone {
    GIVEN.get().cloned().unwrap_or_else(TimeZone::system)
}

// ---------------------------
//   settle
// ---------------------------
/// Take the time zone from TZ as the environment was read (environment.rs), where the library finds quotes around it.
pub fn settle(given: &str) {
    if std::env::var("TZ").is_ok_and(|raw| raw != given) {
        let name = given.trim_start_matches(':');
        if let Ok(zone) = TimeZone::get(name).or_else(|_| TimeZone::posix(name)) {
            let _ = GIVEN.set(zone);
        }
    }
}

// ---------------------------
//   known
// ---------------------------
/// Whether the host's time zone is one that the system knows: else it is UTC for want of it.
pub fn known() -> bool {
    !zone().is_unknown()
}

// ---------------------------
//   names
// ---------------------------
/// The names of the time zones that the system knows.
pub fn names() -> Vec<String> {
    jiff::tz::db().available().map(|name| name.to_string()).collect()
}

// ---------------------------
//   local
// ---------------------------
/// A timestamp in the host's time zone; None outside the dates the library knows.
pub fn local(at: i64) -> Option<ZonedDateTime> {
    local_in(&zone(), at)
}

// ---------------------------
//   local_in
// ---------------------------
/// A timestamp in a time zone; None outside the dates the library knows.
pub fn local_in(zone: &TimeZone, at: i64) -> Option<ZonedDateTime> {
    Timestamp::from_second(at).ok().map(|t| t.to_zoned_datetime(zone.clone()))
}

// ---------------------------
//   now
// ---------------------------
/// Now, in the host's time zone.
pub fn now() -> ZonedDateTime {
    Timestamp::now().to_zoned_datetime(zone())
}

// ---------------------------
//   local_stamp
// ---------------------------
/// The timestamp of a local date and time in a zone: None for a time daylight saving time
/// skips, the earlier of the two for one it repeats.
pub fn local_stamp(zone: &TimeZone, date: Date, hour: i8, minute: i8) -> Option<i64> {
    let ambiguous = zone.to_ambiguous_timestamp(date.at(hour, minute, 0, 0));
    if matches!(ambiguous.offset(), AmbiguousOffset::Gap { .. }) {
        return None;
    }
    ambiguous.earlier().ok().map(Timestamp::as_second)
}

// ---------------------------
//   run_stamp
// ---------------------------
/// The timestamp of what is to run at a local date and time in a zone: local_stamp or, for a time that
/// daylight saving time skips, the moment the clocks go forward, which is the first there is after it.
pub fn run_stamp(zone: &TimeZone, date: Date, hour: i8, minute: i8) -> Option<i64> {
    let ambiguous = zone.to_ambiguous_timestamp(date.at(hour, minute, 0, 0));
    let gap = matches!(ambiguous.offset(), AmbiguousOffset::Gap { .. });
    // In a gap the earlier of the two readings is before the change.
    let earlier = ambiguous.earlier().ok()?;
    if gap {
        return zone.following(earlier).next().map(|change| change.timestamp().as_second());
    }
    Some(earlier.as_second())
}

// ---------------------------
//   gone_forward
// ---------------------------
/// The seconds of local time that the clocks of a zone skip at this very moment; 0 at any other.
pub fn gone_forward(zone: &TimeZone, at: i64) -> i64 {
    let offset = |at: i64| Timestamp::from_second(at).ok().map(|at| zone.to_offset(at).seconds());
    match (offset(at - 1), offset(at)) {
        (Some(before), Some(after)) => i64::from(after - before).max(0),
        _ => 0,
    }
}

// ---------------------------
//   day_after
// ---------------------------
/// The day after a date (the same date at the end of the dates the library knows).
pub fn day_after(date: Date) -> Date {
    date.tomorrow().unwrap_or(date)
}

// ---------------------------
//   day_before
// ---------------------------
/// The day before a date (the same date at the start of the dates the library knows).
pub fn day_before(date: Date) -> Date {
    date.yesterday().unwrap_or(date)
}

// ---------------------------
//   last_days
// ---------------------------
/// The dates of the last days in a zone, as "YYYY-MM-DD", oldest first, the day of the
/// timestamp last. Counted on the calendar: where the hour changes a day lasts 23 or 25
/// hours, so a day's worth of seconds back from just after midnight, or from just before it,
/// lands two dates away or on the same one. None outside the dates the library knows.
pub fn last_days(zone: &TimeZone, at: i64, days: i64) -> Vec<String> {
    let Some(mut date) = local_in(zone, at).map(|moment| moment.date()) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for _ in 0..days {
        found.push(date.to_string());
        date = day_before(date);
    }
    found.reverse();
    found
}

// ---------------------------
//   local_text
// ---------------------------
/// A timestamp as a local date and time in a strftime format ("%Y-%m-%d %H:%M"); None
/// outside the dates the library knows.
pub fn local_text(at: i64, format: &str) -> Option<String> {
    local(at).map(|t| t.strftime(format).to_string())
}

// ---------------------------
//   utc_text
// ---------------------------
/// Now in UTC in a strftime format ("state-%Y%m%dT%H%M%SZ"), seconds later.
pub fn utc_text(format: &str, later: i64) -> String {
    let at = Timestamp::now().as_second().saturating_add(later);
    Timestamp::from_second(at)
        .unwrap_or_else(|_| Timestamp::now())
        .to_zoned_datetime(TimeZone::UTC)
        .strftime(format)
        .to_string()
}

// ---------------------------
//   log_stamp
// ---------------------------
/// Now as the log writes it: RFC 3339 in UTC, to the microsecond ("…T10:00:00.123456+00:00").
pub fn log_stamp() -> String {
    Timestamp::now()
        .to_zoned_datetime(TimeZone::UTC)
        .strftime("%Y-%m-%dT%H:%M:%S%.6f%:z")
        .to_string()
}

// ---------------------------
//   mail_date
// ---------------------------
/// Now as the Date header of a mail (RFC 2822), in UTC.
pub fn mail_date() -> String {
    jiff::fmt::rfc2822::to_string(&Timestamp::now().to_zoned_datetime(TimeZone::UTC)).unwrap_or_default()
}

// ---------------------------
//   utc_ymd
// ---------------------------
/// The UTC year, month and day, days from now (negative for the past).
pub fn utc_ymd(days: i64) -> (i32, u8, u8) {
    let at = Timestamp::now().as_second().saturating_add(days.saturating_mul(86_400));
    let date = Timestamp::from_second(at)
        .unwrap_or_else(|_| Timestamp::now())
        .to_zoned_datetime(TimeZone::UTC)
        .date();
    (
        i32::from(date.year()),
        u8::try_from(date.month()).unwrap_or(1),
        u8::try_from(date.day()).unwrap_or(1),
    )
}

// ---------------------------
//   parse_utc_digits
// ---------------------------
/// A UTC time written as "YYYYMMDDHHMMSS" (a certificate's validity): its timestamp. Exactly
/// 14 digits: strptime alone would take a field one digit short.
pub fn parse_utc_digits(text: &str) -> Option<i64> {
    if text.len() != 14 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let civil = DateTime::strptime("%Y%m%d%H%M%S", text).ok()?;
    TimeZone::UTC
        .to_ambiguous_timestamp(civil)
        .unambiguous()
        .ok()
        .map(Timestamp::as_second)
}

// ---------------------------
//   same_instant
// ---------------------------
/// Whether an RFC 3339 time (restic's mtime of a file) is the very instant of a system time,
/// to the nanosecond; false when the text is not such a time.
pub fn same_instant(text: &str, time: std::time::SystemTime) -> bool {
    match (text.parse::<Timestamp>(), Timestamp::try_from(time)) {
        (Ok(recorded), Ok(actual)) => recorded == actual,
        _ => false,
    }
}

// ---------------------------
//   rfc3339_nanos
// ---------------------------
/// A system time as RFC 3339 in UTC to the nanosecond, as restic writes an mtime.
pub fn rfc3339_nanos(time: std::time::SystemTime) -> String {
    Timestamp::try_from(time)
        .map(|t| {
            t.to_zoned_datetime(TimeZone::UTC)
                .strftime("%Y-%m-%dT%H:%M:%S%.9f%:z")
                .to_string()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What was just done is young for its span, and what a clock that was ahead dated never is.
    #[test]
    fn young_and_ahead() {
        let now = 1_800_000_000.0;
        assert!([0.0, 3599.0, -600.0].iter().all(|ago| younger(now - ago, now, 3600.0)));
        assert!(
            [3600.0, 86400.0, -601.0, -86400.0 * 3650.0]
                .iter()
                .all(|ago| !younger(now - ago, now, 3600.0))
        );
        assert_eq!(
            [-3600.0, 600.0, 601.0].map(|later| ahead(now + later, now)),
            [false, false, true]
        );
    }

    #[test]
    fn local_times_across_daylight_saving() {
        let rome = TimeZone::get("Europe/Rome").unwrap();
        // 2030-03-31 02:30 does not exist in Rome; 2030-10-27 02:30 happens twice.
        assert_eq!(local_stamp(&rome, Date::new(2030, 3, 31).unwrap(), 2, 30), None);
        let twice = local_stamp(&rome, Date::new(2030, 10, 27).unwrap(), 2, 30).unwrap();
        let once = local_stamp(&rome, Date::new(2030, 10, 27).unwrap(), 1, 30).unwrap();
        assert_eq!(twice - once, 3600, "the earlier 02:30, at +02:00");
        assert_eq!(day_after(Date::new(2032, 2, 28).unwrap()), Date::new(2032, 2, 29).unwrap());
        assert_eq!(day_before(Date::new(2030, 3, 1).unwrap()), Date::new(2030, 2, 28).unwrap());
    }

    #[test]
    fn the_last_days_are_counted_on_the_calendar() {
        let rome = TimeZone::get("Europe/Rome").unwrap();
        // 2030-03-31 lasts 23 hours in Rome: at 00:30 of the day after, 24 hours back is the 30th.
        let after = local_stamp(&rome, Date::new(2030, 4, 1).unwrap(), 0, 30).unwrap();
        assert_eq!(
            local_in(&rome, after - 86400).unwrap().date(),
            Date::new(2030, 3, 30).unwrap()
        );
        assert_eq!(last_days(&rome, after, 3), ["2030-03-30", "2030-03-31", "2030-04-01"]);
        // 2030-10-27 lasts 25 hours: at 23:30, 24 hours back is still the 27th.
        let late = local_stamp(&rome, Date::new(2030, 10, 27).unwrap(), 23, 30).unwrap();
        assert_eq!(
            local_in(&rome, late - 86400).unwrap().date(),
            Date::new(2030, 10, 27).unwrap()
        );
        assert_eq!(last_days(&rome, late, 3), ["2030-10-25", "2030-10-26", "2030-10-27"]);
        assert_eq!(last_days(&rome, late, 400).len(), 400);
        assert!(last_days(&rome, late, 0).is_empty());
    }

    #[test]
    fn formats() {
        assert_eq!(parse_utc_digits("20301231235959"), Some(1_924_991_999));
        assert_eq!(parse_utc_digits("2030123123595"), None);
        let stamp = log_stamp();
        assert!(stamp.ends_with("+00:00") && stamp.len() == 32, "{stamp}");
        assert!(mail_date().ends_with("+0000"), "{}", mail_date());
        assert!(utc_text("state-%Y%m%dT%H%M%SZ", 0).starts_with("state-20"));
        let (year, month, day) = utc_ymd(0);
        assert!(year >= 2026 && (1..=12).contains(&month) && (1..=31).contains(&day));
        let time = std::time::UNIX_EPOCH + std::time::Duration::new(1_900_000_000, 123_456_789);
        let text = rfc3339_nanos(time);
        assert_eq!(text, "2030-03-17T17:46:40.123456789+00:00");
        assert!(same_instant(&text, time));
        assert!(same_instant("2030-03-17T18:46:40.123456789+01:00", time));
        assert!(!same_instant("2030-03-17T17:46:40.123456788Z", time));
        assert!(!same_instant("yesterday", time));
    }
}
