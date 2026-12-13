//! Dates and times: the host's time zone, local dates of timestamps, and the formats the
//! logs, mails and certificates use. Every use of the date library goes through here.
//!
//! Times are Unix seconds. The time zone is the host's (TZ, else /etc/localtime), read again
//! when it changes. A local time skipped when daylight saving time starts has no timestamp; one
//! that happens twice when it ends is the earlier.

use jiff::civil::{Date, DateTime};
use jiff::tz::{AmbiguousOffset, TimeZone};
use jiff::{Timestamp, ZonedDateTime};

// ---------------------------
//   zone
// ---------------------------
/// The host's time zone (UTC when none can be read).
pub fn zone() -> TimeZone {
    TimeZone::system()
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
    ZonedDateTime::now()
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
