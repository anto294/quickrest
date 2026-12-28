//! Cron expressions for the schedules (backups, prune, check).
//!
//! The five fields of crontab(5): minute, hour, day of month, month, day of week. Each takes
//! `*`, a number, a range `a-b`, a step `*/n`, `a-b/n` or `a/n`, and lists of those joined by
//! commas; months and days of the week also take their English names (`jan`, `mon`), and
//! Sunday is 0 or 7, whichever a range needs (`sat-sun`). The macros `@hourly`, `@daily`
//! (`@midnight`), `@weekly`, `@monthly` and `@yearly` (`@annually`) work too. As in Vixie cron,
//! when both the day of the month and the day of the week are restricted (neither starts with
//! `*`), a day that matches either one matches.
//!
//! Two additions, for the schedule picker: `L` in the day of the month is its last day (in a
//! list too: `1,15,L`), and `day#n` in the day of the week is the n-th such day of the month
//! (`mon#1` is the first Monday, n from 1 to 5).
//!
//! Times are local (the TZ of the container). A minute that does not exist on that day (the
//! hour skipped when daylight saving time starts) is taken for the first there is after it, so
//! that a run set for it is made, once; and one that happens twice (the hour it gives back)
//! matches the first time only.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use jiff::civil::{Date, DateTime};
use jiff::tz::TimeZone;
use serde_json::{Map, Value, json};

use crate::clock;

/// The macros and what they stand for.
const MACROS: [(&str, &str); 7] = [
    ("@yearly", "0 0 1 1 *"),
    ("@annually", "0 0 1 1 *"),
    ("@monthly", "0 0 1 * *"),
    ("@weekly", "0 0 * * 0"),
    ("@daily", "0 0 * * *"),
    ("@midnight", "0 0 * * *"),
    ("@hourly", "0 * * * *"),
];
/// The names of the months, from January.
const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];
/// The names of the days of the week, from Sunday.
const DAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];
/// The names of the fields, for the errors.
const FIELD_NAMES: [&str; 5] = ["minute", "hour", "day", "month", "weekday"];
/// Sunday as the last day of a week: the same as 0, the first.
const SUNDAY_LAST: u32 = 7;
/// (low, high) of each field.
const RANGES: [(u32, u32); 5] = [(0, 59), (0, 23), (1, 31), (1, 12), (0, SUNDAY_LAST)];
/// An expression longer than this is refused.
const MAX_LENGTH: usize = 200;
/// How far to look for the next or previous run: 5 years covers every leap day.
const SEARCH_DAYS: i64 = 5 * 366;
/// Expressions parsed lately: the scheduler parses every schedule each minute.
const CACHE_SIZE: usize = 64;

// ---------------------------
//   CronError
// ---------------------------
/// An expression that is not valid: code is error.<code> of the page, params its placeholders.
#[derive(Debug, Clone, PartialEq)]
pub struct CronError {
    /// The code the page translates.
    pub code: &'static str,
    /// The values of its placeholders.
    pub params: Map<String, Value>,
}

// ---------------------------
//   CronError impl
// ---------------------------
impl CronError {
    /// An error without parameters.
    fn bare(code: &'static str) -> Self {
        Self {
            code,
            params: Map::new(),
        }
    }

    /// An error about one value of a field.
    fn value(index: usize, value: &str) -> Self {
        let params = json!({"field": FIELD_NAMES[index], "value": value});
        Self {
            code: "cron_value",
            params: params.as_object().cloned().unwrap_or_default(),
        }
    }
}

// ---------------------------
//   Cron
// ---------------------------
/// A parsed expression: the values each field matches, as bit masks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cron {
    /// Bit n set: minute n matches.
    minutes: u64,
    /// Bit n set: hour n matches.
    hours: u32,
    /// Bit n set: day n of the month matches.
    days: u32,
    /// Bit n set: month n matches.
    months: u16,
    /// Bit n set: day n of the week matches, Sunday 0.
    weekdays: u8,
    /// The last day of the month matches (L).
    last_day: bool,
    /// For each day of the week (Sunday 0), bit n set: its n-th of the month matches (day#n).
    nth: [u8; 7],
    /// Both the day of the month and the day of the week restricted: either one is enough.
    either_day: bool,
}

// ---------------------------
//   Cron impl
// ---------------------------
impl Cron {
    /// Whether some minute of this day may match.
    pub fn matches_day(&self, day: Date) -> bool {
        // Month 1 to 12, day 1 to 31: the shifts stay inside their masks.
        let (month, month_day) = (day.month().unsigned_abs(), day.day().unsigned_abs());
        if self.months & (1 << month) == 0 {
            return false;
        }
        let last = self.last_day && month_day == day.days_in_month().unsigned_abs();
        let by_month_day = self.days & (1 << month_day) != 0 || last;
        let weekday = usize::from(day.weekday().to_sunday_zero_offset().unsigned_abs());
        let nth = self.nth[weekday] & (1 << month_day.div_ceil(7)) != 0;
        let by_weekday = self.weekdays & (1 << weekday) != 0 || nth;
        if self.either_day {
            by_month_day || by_weekday
        } else {
            by_month_day && by_weekday
        }
    }

    /// Whether the minute of this timestamp matches, in local time.
    pub fn matches(&self, now: i64) -> bool {
        self.matches_in(&clock::zone(), now)
    }

    /// Whether the minute of this timestamp matches, in a time zone, as next, previous and
    /// runs_between tell it. A local time that happens twice (the hour daylight saving time gives
    /// back) matches the first time only, and those that it skips match when the clocks go forward:
    /// a backup at 02:30 runs once in either night.
    pub fn matches_in(&self, zone: &TimeZone, now: i64) -> bool {
        let Some(local) = clock::local_in(zone, now).map(|local| local.datetime()) else {
            return false;
        };
        let fits = |at: DateTime| {
            self.minutes & (1 << at.minute().unsigned_abs()) != 0
                && self.hours & (1 << at.hour().unsigned_abs()) != 0
                && self.matches_day(at.date())
        };
        let minute = now - now.rem_euclid(60);
        if fits(local) && clock::local_stamp(zone, local.date(), local.hour(), local.minute()) == Some(minute) {
            return true;
        }
        (1..=clock::gone_forward(zone, minute) / 60).any(|back| {
            let skipped = local.checked_sub(jiff::SignedDuration::from_mins(back));
            skipped.is_ok_and(fits)
        })
    }

    /// The timestamps of the matching minutes of a day that matches, in order (or in reverse).
    fn runs_of(&self, zone: &TimeZone, day: Date, reverse: bool) -> Vec<i64> {
        let mut runs = Vec::new();
        for hour in (0..24i8).filter(|h| self.hours & (1 << h) != 0) {
            for minute in (0..60i8).filter(|m| self.minutes & (1 << m) != 0) {
                runs.extend(clock::run_stamp(zone, day, hour, minute));
            }
        }
        // Those that daylight saving time skips are at one moment, with what is set for it.
        runs.dedup();
        if reverse {
            runs.reverse();
        }
        runs
    }

    /// The matching minutes from from to to (timestamps, both included), in order, at most limit.
    pub fn runs_between(&self, from: i64, to: i64, limit: usize) -> Vec<i64> {
        self.runs_in(&clock::zone(), from, to, limit)
    }

    /// runs_between in a time zone.
    fn runs_in(&self, zone: &TimeZone, from: i64, to: i64, limit: usize) -> Vec<i64> {
        let (Some(start), Some(end)) = (clock::local_in(zone, from), clock::local_in(zone, to)) else {
            return Vec::new();
        };
        let (mut day, last) = (start.date(), end.date());
        let mut runs = Vec::new();
        while day <= last && runs.len() < limit {
            if self.matches_day(day) {
                runs.extend(self.runs_of(zone, day, false).into_iter().filter(|s| (from..=to).contains(s)));
                // Where the clocks skip midnight, the last of a day is the first of the next.
                runs.dedup();
            }
            let after = clock::day_after(day);
            if after == day {
                break;
            }
            day = after;
        }
        runs.truncate(limit);
        runs
    }

    /// The first matching minute strictly after this timestamp, or None within SEARCH_DAYS.
    pub fn next(&self, after: i64) -> Option<i64> {
        self.next_in(&clock::zone(), after)
    }

    /// next in a time zone.
    fn next_in(&self, zone: &TimeZone, after: i64) -> Option<i64> {
        let mut day = clock::local_in(zone, after)?.date();
        for _ in 0..SEARCH_DAYS {
            if self.matches_day(day)
                && let Some(stamp) = self.runs_of(zone, day, false).into_iter().find(|s| *s > after)
            {
                return Some(stamp);
            }
            day = clock::day_after(day);
        }
        None
    }

    /// The last matching minute at or before this timestamp, or None within SEARCH_DAYS.
    pub fn previous(&self, at: i64) -> Option<i64> {
        self.previous_in(&clock::zone(), at)
    }

    /// previous in a time zone.
    fn previous_in(&self, zone: &TimeZone, at: i64) -> Option<i64> {
        let mut day = clock::local_in(zone, at)?.date();
        for _ in 0..SEARCH_DAYS {
            if self.matches_day(day)
                && let Some(stamp) = self.runs_of(zone, day, true).into_iter().find(|s| *s <= at)
            {
                return Some(stamp);
            }
            day = clock::day_before(day);
        }
        None
    }
}

// ---------------------------
//   value_of
// ---------------------------
/// One number or name of a field.
fn value_of(text: &str, index: usize) -> Result<u32, CronError> {
    let (low, high) = RANGES[index];
    let lowered = text.to_ascii_lowercase();
    let names: &[&str] = match index {
        3 => &MONTHS,
        4 => &DAYS,
        _ => &[],
    };
    if let Some(position) = names.iter().position(|n| *n == lowered) {
        let offset = u32::from(index == 3);
        return Ok(u32::try_from(position).unwrap_or(0) + offset);
    }
    if text.is_empty() || text.len() > 4 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(CronError::value(index, text));
    }
    let number: u32 = text.parse().map_err(|_| CronError::value(index, text))?;
    if !(low..=high).contains(&number) {
        let params = json!({"field": FIELD_NAMES[index], "value": text, "min": low, "max": high});
        return Err(CronError {
            code: "cron_range",
            params: params.as_object().cloned().unwrap_or_default(),
        });
    }
    Ok(number)
}

// ---------------------------
//   field_of
// ---------------------------
/// The values one field matches, as a bit mask.
fn field_of(text: &str, index: usize) -> Result<u64, CronError> {
    let (low, high) = RANGES[index];
    let mut values = 0u64;
    for part in text.split(',') {
        let (base, step) = match part.split_once('/') {
            Some((base, step_text)) => {
                let valid = !step_text.is_empty() && step_text.len() <= 4 && step_text.bytes().all(|b| b.is_ascii_digit());
                let step: u32 = if valid { step_text.parse().unwrap_or(0) } else { 0 };
                if step == 0 {
                    return Err(CronError::value(index, part));
                }
                (base, Some(step))
            }
            None => (part, None),
        };
        let (start, end) = if base == "*" {
            (low, high)
        } else if let Some((first, last)) = base.split_once('-') {
            let (start, end) = (value_of(first, index)?, value_of(last, index)?);
            // Sunday ends a week as well as it starts one: "sat-sun".
            let end = if index == 4 && end == 0 && start > 0 {
                SUNDAY_LAST
            } else {
                end
            };
            if start > end {
                return Err(CronError::value(index, part));
            }
            (start, end)
        } else {
            let start = value_of(base, index)?;
            // "5/15" means from 5 to the end, every 15.
            (start, if step.is_some() { high } else { start })
        };
        let mut value = start;
        while value <= end {
            values |= 1 << value;
            value += step.unwrap_or(1);
        }
    }
    if index == 4 && values & (1 << SUNDAY_LAST) != 0 {
        values = (values & !(1 << SUNDAY_LAST)) | 1;
    }
    Ok(values)
}

/// The expressions parsed lately, and what came of them.
static CACHE: LazyLock<Mutex<HashMap<String, Result<Cron, CronError>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

// ---------------------------
//   parse
// ---------------------------
/// Parse an expression; cached, since the scheduler parses the settings every minute.
pub fn parse(expression: &str) -> Result<Cron, CronError> {
    if let Some(found) = CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(expression)
    {
        return found.clone();
    }
    let result = parse_uncached(expression);
    let mut cache = CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache.len() >= CACHE_SIZE {
        cache.clear();
    }
    cache.insert(expression.to_string(), result.clone());
    result
}

// ---------------------------
//   parse_uncached
// ---------------------------
/// Parse an expression.
fn parse_uncached(expression: &str) -> Result<Cron, CronError> {
    let text = expression.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.len() > MAX_LENGTH {
        return Err(CronError::bare("cron_fields"));
    }
    let lowered = text.to_ascii_lowercase();
    let text = MACROS
        .iter()
        .find(|(name, _)| *name == lowered)
        .map_or(text.as_str(), |(_, value)| value);
    let parts: Vec<&str> = text.split(' ').collect();
    if parts.len() != 5 {
        return Err(CronError::bare("cron_fields"));
    }
    let mut masks = [0u64; 5];
    let (mut last_day, mut nth) = (false, [0u8; 7]);
    for (index, part) in parts.iter().enumerate() {
        let mut plain = Vec::new();
        for item in part.split(',') {
            if index == 2 && item.eq_ignore_ascii_case("l") {
                last_day = true;
            } else if let (4, Some((day, count))) = (index, item.split_once('#')) {
                let day = value_of(day, 4)? % 7;
                match count {
                    "1" | "2" | "3" | "4" | "5" => nth[day as usize] |= 1 << count.parse::<u8>().unwrap_or(0),
                    _ => return Err(CronError::value(4, item)),
                }
            } else {
                plain.push(item);
            }
        }
        if !plain.is_empty() {
            masks[index] = field_of(&plain.join(","), index)?;
        }
    }
    let cron = Cron {
        minutes: masks[0],
        hours: u32::try_from(masks[1]).unwrap_or(0),
        days: u32::try_from(masks[2]).unwrap_or(0),
        months: u16::try_from(masks[3]).unwrap_or(0),
        weekdays: u8::try_from(masks[4]).unwrap_or(0),
        last_day,
        nth,
        either_day: !parts[2].starts_with('*') && !parts[4].starts_with('*'),
    };
    let mut day = Date::new(2028, 1, 1).unwrap_or_default();
    let mut ever = false;
    for _ in 0..SEARCH_DAYS {
        if cron.matches_day(day) {
            ever = true;
            break;
        }
        day = clock::day_after(day);
    }
    if !ever {
        return Err(CronError::bare("cron_never"));
    }
    Ok(cron)
}

// ---------------------------
//   zone
// ---------------------------
/// The time zone the schedules run in, for the page to say so next to each time: its name
/// (TZ, else the zone /etc/localtime points to, else /etc/timezone; null if none is known,
/// or if the system does not know that one: they run in UTC then)
/// and its offset from UTC now ("+01:00").
pub fn zone() -> Value {
    let name = std::env::var("TZ")
        .ok()
        .map(|tz| crate::environment::unquoted(&tz).trim_start_matches(':').to_string())
        .filter(|tz| !tz.is_empty() && !tz.starts_with('/'))
        .or_else(|| {
            std::fs::read_link("/etc/localtime").ok().and_then(|target| {
                let text = target.to_string_lossy().into_owned();
                text.split_once("zoneinfo/").map(|(_, zone)| zone.to_string())
            })
        })
        .or_else(|| {
            std::fs::read_to_string("/etc/timezone")
                .ok()
                .map(|text| text.trim().to_string())
                .filter(|zone| !zone.is_empty())
        })
        .filter(|_| clock::known());
    json!({"name": name, "offset": clock::now().strftime("%:z").to_string()})
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A local timestamp.
    fn at(y: i16, mo: i8, d: i8, h: i8, mi: i8) -> i64 {
        clock::local_stamp(&clock::zone(), Date::new(y, mo, d).unwrap(), h, mi).unwrap()
    }

    #[test]
    fn fields_and_macros() {
        let cron = parse("*/15 2 * * mon-fri").unwrap();
        assert!(cron.matches(at(2030, 1, 7, 2, 30)));
        assert!(!cron.matches(at(2030, 1, 6, 2, 30)));
        assert!(!cron.matches(at(2030, 1, 7, 2, 31)));
        assert_eq!(parse("@daily").unwrap(), parse("0 0 * * *").unwrap());
        assert_eq!(parse("0 0 * * 7").unwrap(), parse("0 0 * * sun").unwrap());
        // A range of days may end on Sunday, by any of its names; no other goes around.
        for weekend in ["sat-sun", "6-0", "6-7", "SAT-SUN/1"] {
            let cron = parse(&format!("0 0 * * {weekend}")).unwrap();
            assert_eq!(cron, parse("0 0 * * 0,6").unwrap(), "{weekend}");
        }
        assert_eq!(parse("0 0 * * mon-sun").unwrap(), parse("0 0 * * 0-6").unwrap());
        assert_eq!(parse("0 0 * * sun-sun").unwrap(), parse("0 0 * * 0").unwrap());
        assert_eq!(parse("0 0 * * fri-sun/2").unwrap(), parse("0 0 * * 5,0").unwrap());
        for around in [
            "0 0 * * fri-mon",
            "0 0 * * 6-1",
            "0 0 * dec-jan *",
            "0 22-0 * * *",
            "0 5-0 * * *",
        ] {
            assert_eq!(parse(around).unwrap_err().code, "cron_value", "{around}");
        }
        assert!(parse("5/20 * * jan *").unwrap().matches(at(2030, 1, 1, 0, 45)));
        assert!(parse("1,2 3-4/1 * * *").unwrap().matches(at(2030, 1, 1, 4, 2)));
    }

    #[test]
    fn either_day() {
        let cron = parse("0 0 1 * mon").unwrap();
        assert!(cron.matches(at(2030, 1, 7, 0, 0)));
        assert!(cron.matches(at(2030, 2, 1, 0, 0)));
        assert!(!cron.matches(at(2030, 2, 2, 0, 0)));
    }

    #[test]
    fn next_and_previous() {
        let cron = parse("30 3 * * *").unwrap();
        let now = at(2030, 5, 10, 12, 0);
        assert_eq!(cron.next(now), Some(at(2030, 5, 11, 3, 30)));
        assert_eq!(cron.previous(now), Some(at(2030, 5, 10, 3, 30)));
        assert_eq!(cron.previous(at(2030, 5, 10, 3, 30)), Some(at(2030, 5, 10, 3, 30)));
        assert_eq!(parse("0 0 29 2 *").unwrap().next(now), Some(at(2032, 2, 29, 0, 0)));
    }

    #[test]
    fn an_hour_that_happens_twice_matches_once() {
        // Europe/Rome, 27 October 2030: at 03:00 the clocks go back to 02:00.
        let zone = TimeZone::get("Europe/Rome").expect("the time zone database");
        let day = Date::new(2030, 10, 27).unwrap();
        let first = clock::local_stamp(&zone, day, 2, 30).unwrap();
        let cron = parse("30 2 * * *").unwrap();
        assert!(cron.matches_in(&zone, first));
        assert!(!cron.matches_in(&zone, first + 3600), "02:30 again, an hour later");
        // The hours around it are told apart, and a second inside the minute is the minute's.
        assert!(parse("30 1 * * *").unwrap().matches_in(&zone, first - 3600));
        assert!(parse("30 3 * * *").unwrap().matches_in(&zone, first + 7200));
        assert!(cron.matches_in(&zone, first + 59));
    }

    #[test]
    fn an_hour_that_is_skipped_is_run_at_its_end() {
        // Europe/Rome, 31 March 2030, a Sunday: at 02:00 the clocks go forward to 03:00.
        let zone = TimeZone::get("Europe/Rome").expect("the time zone database");
        let three = clock::local_stamp(&zone, Date::new(2030, 3, 31).unwrap(), 3, 0).unwrap();
        let runs = |expression: &str| {
            let cron = parse(expression).unwrap();
            let minutes = (-120..=120).filter(|minute| cron.matches_in(&zone, three + minute * 60));
            minutes.collect::<Vec<i64>>()
        };
        assert_eq!(runs("30 2 * * *"), [0], "every night, or once a week");
        assert_eq!(runs("30 2 * * 0"), [0]);
        assert!(runs("30 2 * * 1").is_empty(), "another day");
        assert_eq!(runs("30 3 * * *"), [30]);
        assert_eq!(runs("0 * * * *"), [-120, -60, 0, 60, 120], "each hour there is, once");
        assert_eq!(runs("*/30 2,3 * * *"), [0, 30]);
        assert_eq!(
            (clock::gone_forward(&zone, three), clock::gone_forward(&zone, three + 60)),
            (3600, 0)
        );
        // The autumn, and a day like any other: nothing is skipped.
        for (month, day) in [(10, 27), (5, 10)] {
            let three = clock::local_stamp(&zone, Date::new(2030, month, day).unwrap(), 3, 0).unwrap();
            assert_eq!(clock::gone_forward(&zone, three), 0);
        }
    }

    /// What is told of a schedule is what its minutes do, one by one, whatever the clocks do: skip an
    /// hour, half of one, midnight or a whole day.
    #[test]
    fn what_is_told_is_what_is_run() {
        let changes = [
            ("Europe/Rome", (2030, 3, 30)),
            ("Europe/Rome", (2030, 10, 26)),
            ("America/New_York", (2030, 3, 9)),
            ("Australia/Lord_Howe", (2030, 10, 5)),
            ("Africa/Cairo", (2030, 4, 25)),
            ("Pacific/Apia", (2011, 12, 29)),
            ("Asia/Kolkata", (2030, 3, 30)),
        ];
        let schedules = [
            "30 2 * * *",
            "0 * * * *",
            "*/7 0-3 * * *",
            "15 2 * * 0",
            "59 23 * * *",
            "0 0 L * *",
            "10 1 30 * *",
            "5,35 */2 * * fri,sat,sun",
        ];
        for (name, (year, month, day)) in changes {
            let zone = TimeZone::get(name).expect("the time zone database");
            let from = clock::run_stamp(&zone, Date::new(year, month, day).unwrap(), 12, 0).unwrap();
            for expression in schedules {
                let cron = parse(expression).unwrap();
                let minutes = (0..3 * 1440).map(|minute| from + minute * 60);
                let run: Vec<i64> = minutes.filter(|at| cron.matches_in(&zone, *at)).collect();
                let told = cron.runs_in(&zone, from, from + 3 * 86400 - 60, usize::MAX);
                assert_eq!(told, run, "{name}: {expression}");
                for two in run.windows(2) {
                    assert_eq!(cron.next_in(&zone, two[0]), Some(two[1]), "{name}: {expression}");
                    assert_eq!(cron.previous_in(&zone, two[1] - 1), Some(two[0]), "{name}: {expression}");
                }
            }
        }
    }

    #[test]
    fn runs_in_a_range() {
        let cron = parse("0 */6 * * *").unwrap();
        let runs = cron.runs_between(at(2030, 5, 10, 5, 0), at(2030, 5, 11, 6, 0), 100);
        assert_eq!(
            runs,
            vec![
                at(2030, 5, 10, 6, 0),
                at(2030, 5, 10, 12, 0),
                at(2030, 5, 10, 18, 0),
                at(2030, 5, 11, 0, 0),
                at(2030, 5, 11, 6, 0)
            ]
        );
        assert_eq!(cron.runs_between(at(2030, 5, 10, 5, 0), at(2030, 5, 20, 0, 0), 3).len(), 3);
        assert!(cron.runs_between(at(2030, 5, 11, 0, 0), at(2030, 5, 10, 0, 0), 3).is_empty());
    }

    #[test]
    fn last_days_and_nth_weekdays() {
        let last = parse("0 22 L * *").unwrap();
        assert!(last.matches(at(2030, 2, 28, 22, 0)));
        assert!(!last.matches(at(2030, 2, 27, 22, 0)));
        assert_eq!(last.next(at(2032, 2, 1, 0, 0)), Some(at(2032, 2, 29, 22, 0)));
        let both = parse("0 1 1,15,l * *").unwrap();
        assert!(both.matches(at(2030, 4, 30, 1, 0)) && both.matches(at(2030, 4, 15, 1, 0)));
        assert!(!both.matches(at(2030, 4, 29, 1, 0)));
        let first_monday = parse("30 6 * * mon#1").unwrap();
        assert_eq!(first_monday.next(at(2030, 1, 7, 7, 0)), Some(at(2030, 2, 4, 6, 30)));
        assert!(!first_monday.matches(at(2030, 1, 14, 6, 30)));
        let fifth = parse("0 0 * * 5#5,sun").unwrap();
        assert!(fifth.matches(at(2030, 1, 6, 0, 0)), "a Sunday");
        assert!(fifth.matches(at(2030, 5, 31, 0, 0)), "the fifth Friday of May");
        assert!(!fifth.matches(at(2030, 5, 24, 0, 0)));
        assert_eq!(parse("0 0 * * mon#6").unwrap_err().code, "cron_value");
        assert_eq!(parse("0 0 * * mon#").unwrap_err().code, "cron_value");
        assert_eq!(parse("0 0 * * x#1").unwrap_err().code, "cron_value");
        assert_eq!(parse("0 0 * L *").unwrap_err().code, "cron_value");
    }

    #[test]
    fn the_zone() {
        let zone = zone();
        let offset = zone["offset"].as_str().unwrap();
        assert!(offset.len() == 6 && (offset.starts_with('+') || offset.starts_with('-')));
        assert!(zone["name"].is_null() || zone["name"].is_string());
    }

    #[test]
    fn errors() {
        assert_eq!(parse("* * *").unwrap_err().code, "cron_fields");
        assert_eq!(parse("61 * * * *").unwrap_err().code, "cron_range");
        assert_eq!(parse("x * * * *").unwrap_err().code, "cron_value");
        assert_eq!(parse("*/0 * * * *").unwrap_err().code, "cron_value");
        assert_eq!(parse("5-1 * * * *").unwrap_err().code, "cron_value");
        assert_eq!(parse("0 0 31 2 *").unwrap_err().code, "cron_never");
        assert_eq!(parse(&"1 ".repeat(150)).unwrap_err().code, "cron_fields");
        assert_eq!(parse("²  * * * *").unwrap_err().code, "cron_value");
        // Cached: the same answer again.
        assert_eq!(parse("61 * * * *").unwrap_err().code, "cron_range");
    }
}
