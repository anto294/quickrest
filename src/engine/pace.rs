//! How fast an operation goes, from how many bytes it says that it has gone through; and how long one takes still that
//! counts something else, the packs of a repository.
//!
//! Restic reads ahead of what it sends by a pack for each connection, then waits until they are written. With a storage that
//! is slow the bytes so come in waves: with packs of 128 MiB, at 20 Mbit a second, 600 MiB in some seconds and then none for
//! five minutes. Over some seconds that is nothing at all, and now and then thirty times what goes by. So they are measured
//! from the end of a wave to the end of another one; and while a storage is waited for, what rclone says that it carries
//! comes before that.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

/// Over how long the speed is measured, when so much goes by in it (SOME): it is that of now.
const SHORT: Duration = Duration::from_secs(5);
/// Over how long at most, when less does.
const LONG: Duration = Duration::from_secs(30);
/// Some packs; and twice what restic reads ahead, where that is more.
const SOME: u64 = 64 << 20;
/// Nothing more has come for so long: a wave is over.
const PAUSE: Duration = Duration::from_secs(3);
/// Or for this part of the longest wait, where that is more: the packs of a wave are not written all at the same moment.
const PART: u32 = 4;
/// The same while it goes freely: a file that is slow to open holds it up too, and no storage is waited for.
const HELD_UP: Duration = Duration::from_secs(10);
/// How many times what restic reads ahead a wave may hold: a storage makes room for what it is after compression.
const PACKED: u64 = 4;
/// Over so many waves, and for so long, it is measured where they hold little.
const WAVES: (usize, Duration) = (10, Duration::from_secs(120));
/// For how long what rclone says that it carries counts: it says it every other second (rclone::SAYS_HOW_FAST).
const CARRIED_FOR: Duration = Duration::from_secs(10);
/// How far apart the measures are: restic says where it is up to sixty times a second.
const EVERY: Duration = Duration::from_millis(500);
/// Over less than this there is nothing to say yet.
const LEAST: Duration = Duration::from_secs(2);
/// The same of what is counted: packs come some at a time, and the first ones late.
const LEAST_COUNTED: Duration = Duration::from_secs(5);
/// What was counted in this time says how long the rest takes, and so many at least: a server may be slow for an hour, and
/// then no more, and with some connections they come some at a time.
const LATELY: (Duration, u64) = (Duration::from_secs(120), 20);
/// What restic counts when it has read it, and has still to write.
const WRITTEN: [&str; 2] = ["packs copied", "packs repacked"];
/// How many of those wait to be written, as measured: from two to six. The first ones go by in a moment, and say nothing
/// of how fast the storage takes them.
const WAITING: u64 = 4;

// ---------------------------
//   Count
// ---------------------------
/// So many of a total that restic has counted, and for how long it has.
#[derive(Debug, Clone, Copy)]
pub(super) struct Count<'a> {
    /// What, in its words.
    pub(super) what: &'a str,
    /// How many by now.
    pub(super) done: u64,
    /// Of how many.
    pub(super) total: u64,
    /// Since when.
    pub(super) seconds: u64,
}

impl Count<'_> {
    /// Whether what is counted has only been read, and is still to be written.
    pub(super) fn is_written_later(&self) -> bool {
        WRITTEN.contains(&self.what)
    }
}

// ---------------------------
//   Wave
// ---------------------------
/// Bytes that came one after the other, with a pause before them and after.
#[derive(Debug, Clone, Copy)]
struct Wave {
    /// When the first ones came.
    began: Instant,
    /// How many there were before.
    from: u64,
    /// When the last ones came.
    ended: Instant,
    /// How many there were then.
    to: u64,
}

impl Wave {
    /// How many came.
    fn bytes(&self) -> u64 {
        self.to - self.from
    }
}

// ---------------------------
//   Speed
// ---------------------------
/// How fast it went until some moment.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Speed {
    /// How many bytes went by in a second.
    bytes: u64,
    /// How many it had gone through then.
    to: u64,
    /// When.
    until: Instant,
    /// How long it goes on once it has gone through them all: what was read last is still to be sent.
    after: Duration,
}

impl Speed {
    /// So many bytes in so long, up to these.
    // Bytes of some seconds: exact enough as an f64, and no fraction of one is told.
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn of((since, from): (Instant, u64), (until, to): (Instant, u64)) -> Self {
        let passed = until.saturating_duration_since(since).as_secs_f64();
        let bytes = ((to - from) as f64 / passed.max(f64::MIN_POSITIVE)).round() as u64;
        Self {
            bytes,
            to,
            until,
            after: Duration::ZERO,
        }
    }

    /// How many seconds it takes still to go through so many in all; None at its end, and when it stands still.
    fn left(&self, total: u64, now: Instant) -> Option<u64> {
        let left = total.checked_sub(self.to)?.checked_div(self.bytes)?;
        Duration::from_secs(left)
            .checked_add(self.after)?
            .checked_sub(now.saturating_duration_since(self.until))
            .map(|left| left.as_secs())
            .filter(|left| *left > 0)
    }
}

// ---------------------------
//   Pace
// ---------------------------
/// Where an operation was in the last seconds.
#[derive(Debug, Clone, Default)]
pub(super) struct Pace {
    /// How many bytes restic reads ahead of what it sends, or fetches at once (Target::under_way).
    ahead: u64,
    /// Whether it sends what it reads: a backup.
    sends: bool,
    /// Whether it fetches: a restore. What comes first was waited for too; of a backup it was only read.
    fetches: bool,
    /// How many bytes a second rclone carries, by its own word, and when it said so.
    carried: Option<(Instant, u64)>,
    /// When, and how many bytes it had gone through, the oldest first.
    seen: VecDeque<(Instant, u64)>,
    /// The waves that they came in, the oldest first; while it goes freely the last one alone.
    waves: VecDeque<Wave>,
    /// Whether it has paused since it began.
    paused: bool,
    /// What it counts, when it counts something.
    what: String,
    /// When there was one more, and how many there were, the oldest first.
    counted: VecDeque<(Instant, u64)>,
}

// ---------------------------
//   Pace impl
// ---------------------------
impl Pace {
    /// The pace of a backup, that reads so many bytes ahead of what it sends.
    pub(super) fn sending(ahead: u64) -> Self {
        Self {
            ahead,
            sends: true,
            ..Self::default()
        }
    }

    /// The pace of a restore, that fetches so many bytes at once.
    pub(super) fn fetching(ahead: u64) -> Self {
        Self {
            ahead,
            fetches: true,
            ..Self::default()
        }
    }

    /// Whether it measures the same as another one: which way the bytes go, and how many are under way.
    #[cfg(test)]
    pub(super) fn is_like(&self, other: &Self) -> bool {
        (self.ahead, self.sends, self.fetches) == (other.ahead, other.sends, other.fetches)
    }

    /// Hear from rclone how many bytes a second it carries.
    pub(super) fn carries(&mut self, now: Instant, speed: u64) {
        self.carried = Some((now, speed));
    }

    /// How many bytes a second rclone carries now; None where nobody says it.
    pub(super) fn carried(&self, now: Instant) -> Option<u64> {
        self.carried
            .filter(|(then, _)| now.saturating_duration_since(*then) < CARRIED_FOR)
            .map(|(_, speed)| speed)
    }

    /// Write how fast it goes in the progress of an operation that says how many bytes it has gone through
    /// (bytes_done), and how long it takes still when nobody else says it: restic does of a backup, not of a restore.
    ///
    /// While a storage is waited for, it is how fast that one goes, and the time is told here: restic's grows with each wait
    /// and falls with each wave. But of a backup only once restic tells one: until then it still counts what there is.
    pub(super) fn tell(&mut self, now: Instant, progress: &mut Map<String, Value>) {
        // What is counted is measured by its own count.
        if progress.contains_key("count") {
            return;
        }
        // Rclone tells them as numbers with a point.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let bytes = |key: &str| progress.get(key).and_then(Value::as_f64).map(|bytes| bytes.max(0.0) as u64);
        let (done, total) = (bytes("bytes_done"), bytes("total_bytes"));
        let Some(done) = done else {
            return;
        };
        let gone = self.at(now, done, total == Some(done));
        let waits = !self.goes_freely(now);
        let speed = match self.carried(now) {
            // Nothing comes and nothing goes: it stands still, whatever it did before.
            Some(0) if waits && self.since_the_last(now) >= Some(LONG) => Some(0),
            Some(carried) if waits && carried > 0 => Some(carried),
            _ => gone.map(|gone| gone.bytes),
        };
        if let Some(speed) = speed {
            progress.insert("bytes_per_second".into(), json!(speed));
        }
        if self.sends && !progress.contains_key("seconds_remaining") && total != Some(done) {
            return;
        }
        if waits {
            progress.remove("seconds_remaining");
        }
        let gone = gone.filter(|_| speed != Some(0));
        if let Some(left) = gone.zip(total).and_then(|(gone, total)| gone.left(total, now)) {
            progress.entry("seconds_remaining").or_insert_with(|| json!(left));
        }
    }

    /// How fast it goes, now that it has gone through so many bytes, or through all; None while it is too early to say.
    fn at(&mut self, now: Instant, done: u64, all: bool) -> Option<Speed> {
        self.come(now, done);
        if self.goes_freely(now) {
            return self.lately(now, done);
        }
        self.by_waves(now, done, all)
    }

    /// Take in how many bytes it has gone through by now.
    fn come(&mut self, now: Instant, done: u64) {
        let here = Wave {
            began: now,
            from: done,
            ended: now,
            to: done,
        };
        // Fewer than before: it has begun again, or it is at something else.
        if self.waves.back().is_none_or(|wave| done < wave.to) {
            self.waves = VecDeque::from([here]);
            self.seen = VecDeque::from([(now, done)]);
            self.paused = false;
        }
        let far = |then: Instant, than: Duration| now.saturating_duration_since(then) >= than;
        let pause = if self.is_free() { HELD_UP } else { self.pause() };
        if let Some(wave) = self.waves.back_mut().filter(|wave| done > wave.to) {
            let next = Wave {
                from: wave.to,
                to: done,
                ..here
            };
            if wave.bytes() == 0 && !self.fetches {
                // Until then it had read nothing: it looked for what there is.
                *wave = next;
            } else if far(wave.ended, pause) {
                self.seen = VecDeque::from([(now, wave.to)]);
                self.waves.push_back(next);
                self.paused = true;
            } else {
                (wave.ended, wave.to) = (now, done);
            }
        }
        if self.seen.back().is_none_or(|(then, _)| far(*then, EVERY)) {
            self.seen.push_back((now, done));
        }
        while self.seen.get(1).is_some_and(|(then, _)| far(*then, LONG)) {
            self.seen.pop_front();
        }
        if self.is_free() {
            self.waves.drain(..self.waves.len() - 1);
        }
    }

    /// Whether what comes now waits for no storage: it is more than one makes room for at once, or it comes for longer than
    /// one was ever waited for. Until it has paused once it is taken for so, unless rclone tells better.
    fn is_free(&self) -> bool {
        let Some(wave) = self.waves.back() else {
            return false;
        };
        let lasts = wave.ended.saturating_duration_since(wave.began);
        if !self.paused {
            let room = if self.carried.is_some() {
                PACKED * self.ahead * 3 / 2
            } else {
                0
            };
            return wave.bytes() > room || lasts >= LONG;
        }
        let before = self.waves.iter().rev().skip(1).map(Wave::bytes).max().unwrap_or(0);
        let room = before.min(PACKED * self.ahead).max(self.ahead) * 3 / 2;
        wave.bytes() > room || lasts >= self.waited().max(LONG)
    }

    /// The longest that was waited for, from one wave to the next.
    fn waited(&self) -> Duration {
        let pairs = self.waves.iter().zip(self.waves.iter().skip(1));
        let waits = pairs.map(|(one, next)| next.began.saturating_duration_since(one.ended));
        waits.max().unwrap_or_default()
    }

    /// For how long nothing more has to come for a wave to be over.
    fn pause(&self) -> Duration {
        PAUSE.max(self.waited() / PART)
    }

    /// Whether it goes freely now, and has not paused for long.
    fn goes_freely(&self, now: Instant) -> bool {
        self.is_free() && self.since_the_last(now) < Some(HELD_UP)
    }

    /// For how long nothing more has come.
    fn since_the_last(&self, now: Instant) -> Option<Duration> {
        self.waves.back().map(|wave| now.saturating_duration_since(wave.ended))
    }

    /// How fast it went in the last seconds.
    fn lately(&self, now: Instant, done: u64) -> Option<Speed> {
        let some = SOME.max(2 * self.ahead);
        let lately = self
            .seen
            .iter()
            .rfind(|(then, from)| now.saturating_duration_since(*then) >= SHORT && done - from >= some);
        let since = *lately.or_else(|| self.seen.front())?;
        (now.saturating_duration_since(since.0) >= LEAST).then(|| Speed::of(since, (now, done)))
    }

    /// How fast it goes from wave to wave; None before the second one is over.
    fn by_waves(&mut self, now: Instant, done: u64, all: bool) -> Option<Speed> {
        let since = |then: Instant| now.saturating_duration_since(then);
        // The one that comes now is not over yet.
        let over = self.waves.len() - usize::from(since(self.waves.back()?.ended) < self.pause());
        let last = *self.waves.get(over.checked_sub(1)?)?;
        // Each connection has had its turn; or there are so many of them that one more changes little.
        let (many, long) = WAVES;
        let enough = |at: &usize| {
            let wave = &self.waves[*at];
            let passed = last.ended.saturating_duration_since(wave.ended);
            last.to - wave.to >= self.ahead || over - 1 - at >= many && passed >= long
        };
        let first = (0..over - 1).rev().find(enough).unwrap_or(0);
        self.waves.drain(..first);
        let (first, over) = (*self.waves.front()?, over - first);
        let ends = self.waves.iter().take(over).map(|wave| wave.ended);
        let each = ends.clone().zip(ends.skip(1));
        let longest = each.map(|(one, next)| next.saturating_duration_since(one)).max()?;
        let until = if since(last.ended) <= longest || all && last.to == done {
            (last.ended, last.to)
        } else {
            // The next one is late, so it goes slower than it did: up to now, or to what has come of that one.
            (self.waves.get(over).map_or(now, |wave| wave.ended), done)
        };
        let speed = Speed::of((first.ended, first.to), until);
        let after = last.ended.saturating_duration_since(first.ended) / u32::try_from(over - 1).ok()?;
        Some(if self.sends { Speed { after, ..speed } } else { speed })
    }

    /// How many of a count are done in a second, lately, and how many seconds the rest takes, None at its end; None while it
    /// is too early to say.
    pub(super) fn counts(&mut self, now: Instant, count: Count<'_>) -> Option<(f64, Option<u64>)> {
        let Count { what, done, total, .. } = count;
        // Another count, or another one of the same thing.
        if self.what != what || self.counted.back().is_some_and(|(_, before)| done < *before) {
            what.clone_into(&mut self.what);
            self.counted.clear();
        }
        let more = self.counted.back().is_none_or(|(_, before)| done > *before);
        let waiting = if count.is_written_later() { WAITING } else { 0 };
        if waiting > 0 && done <= 2 * waiting {
            // From the last of them on it goes as fast as it is written: from when that one was counted.
            if more {
                self.counted = VecDeque::from([(now, done)]);
            }
            return None;
        }
        if self.counted.is_empty() {
            let began = now.checked_sub(Duration::from_secs(count.seconds)).unwrap_or(now);
            self.counted.push_back((began, 0));
        }
        if more && done > 0 {
            self.counted.push_back((now, done));
        }
        let (long, many) = LATELY;
        let old = |(then, before): &(Instant, u64)| now.saturating_duration_since(*then) >= long && done - before >= many;
        while self.counted.get(1).is_some_and(old) {
            self.counted.pop_front();
        }
        let ((then, from), (last, _)) = (*self.counted.front()?, *self.counted.back()?);
        let some = done - from;
        if some == 0 || now.saturating_duration_since(then) < LEAST_COUNTED {
            return None;
        }
        // From one to the next nothing stands still, unless that takes longer than it ever did: then it goes on slower.
        let each = self.counted.iter().zip(self.counted.iter().skip(1));
        let longest = each.map(|((one, _), (next, _))| next.saturating_duration_since(*one)).max();
        let (counted, waited) = (last.saturating_duration_since(then), now.saturating_duration_since(last));
        let (passed, gone) = if waited <= longest.unwrap_or_default() {
            (counted, waited)
        } else {
            (counted + waited, Duration::ZERO)
        };
        // Some thousands, of some thousands of seconds: exact enough as an f64, and a part of a second is one more.
        #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        {
            let speed = some as f64 / passed.as_secs_f64().max(f64::MIN_POSITIVE);
            let rest = total.checked_sub(done).filter(|rest| *rest > 0).map(|rest| rest + waiting);
            let left = rest.map(|rest| (rest as f64 / speed - gone.as_secs_f64()).ceil().max(1.0) as u64);
            Some((speed, left))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A mebibyte.
    const MIB: u64 = 1 << 20;

    /// How many bytes a second go by at some moment, when it has gone through so many.
    fn speed_at(pace: &mut Pace, now: Instant, done: u64) -> Option<u64> {
        pace.at(now, done, false).map(|speed| speed.bytes)
    }

    /// 300 MiB a second, then 60, then none; and from the beginning again.
    #[test]
    fn how_fast_it_goes_now() {
        let (start, mut pace) = (Instant::now(), Pace::default());
        let after = |tenths: u64| start + Duration::from_millis(tenths * 100);
        for tenth in 0..20 {
            assert_eq!(
                speed_at(&mut pace, after(tenth), tenth * 30 * MIB),
                None,
                "too early: {tenth}"
            );
        }
        for tenth in 20..=400 {
            assert_eq!(
                speed_at(&mut pace, after(tenth), tenth * 30 * MIB),
                Some(300 * MIB),
                "{tenth}"
            );
        }
        assert!(pace.seen.len() <= 62, "{} measures kept", pace.seen.len());
        // Of another speed it says so little by little, and that alone after some seconds.
        let slower = |tenth: u64| 12_000 * MIB + (tenth - 400) * 6 * MIB;
        let told: Vec<u64> = (401..=460)
            .map(|tenth| speed_at(&mut pace, after(tenth), slower(tenth)).unwrap())
            .collect();
        assert!(told.windows(2).all(|two| two[0] >= two[1]), "{told:?}");
        assert_eq!(told.last(), Some(&(60 * MIB)));
        // It stands still: less and less for some seconds, then nothing is told, for how fast it goes on nobody knows.
        let stood = slower(460);
        let told: Vec<Option<u64>> = (461..=770).map(|tenth| speed_at(&mut pace, after(tenth), stood)).collect();
        let (first, then) = told.split_at(99);
        assert!(
            first.is_sorted_by(|one, next| one >= next) && first[98] > Some(0),
            "{first:?}"
        );
        assert!(then.iter().all(Option::is_none), "{then:?}");
        // Another thing, or the same from the beginning: what it did before does not count.
        assert_eq!(speed_at(&mut pace, after(771), 0), None);
        assert_eq!(speed_at(&mut pace, after(791), 4_000), Some(2_000));
    }

    /// A pack of 16 MiB every eight seconds: over five of them it would run at 3 MiB a second, and stand still, by turns.
    #[test]
    fn a_slow_server_goes_at_one_speed() {
        let (start, mut pace) = (Instant::now(), Pace::default());
        for tenth in 0..1_000 {
            let told = speed_at(&mut pace, start + Duration::from_millis(tenth * 100), tenth / 80 * 16 * MIB);
            if tenth >= 300 {
                let told = told.unwrap();
                assert!((3 * MIB / 2..3 * MIB).contains(&told), "{told} after {tenth} tenths");
            }
        }
    }

    /// Pairs of numbers, as "1 33, 2 269".
    fn pairs(text: &str) -> Vec<(u64, u64)> {
        let pair = |pair: &str| {
            pair.split_once(' ')
                .map(|(one, other)| (one.parse().unwrap(), other.parse().unwrap()))
        };
        text.split(", ").map(|text| pair(text).unwrap()).collect()
    }

    /// What is told each second of a run whose bytes came so (at this second, so many MiB by now), of so many in all, and in
    /// which rclone said so much (from this second on, so many tenths of a MiB a second): how fast in MiB, and when it ends.
    /// Restic says that it ends in 99 seconds, whatever comes, until all is read.
    fn told_of(
        mut pace: Pace,
        came: &[(u64, u64)],
        total: u64,
        said: &[(u64, u64)],
        until: u64,
    ) -> Vec<(Option<f64>, Option<u64>)> {
        let start = Instant::now();
        let by = |second: u64, of: &[(u64, u64)]| of.iter().rfind(|(then, _)| *then <= second).map(|(_, what)| *what);
        let each = (0..=until).map(|second| {
            let now = start + Duration::from_secs(second);
            if let Some(tenths) = by(second, said).filter(|_| second % 2 == 0) {
                pace.carries(now, tenths * MIB / 10);
            }
            let done = by(second, came).unwrap_or(0) * MIB;
            let mut told = json!({"bytes_done": done, "total_bytes": total * MIB});
            if done < total * MIB {
                told["seconds_remaining"] = json!(99);
            }
            let mut told = told.as_object().unwrap().clone();
            pace.tell(now, &mut told);
            let speed = told.get("bytes_per_second").and_then(Value::as_f64);
            let left = told.get("seconds_remaining").and_then(Value::as_u64);
            #[allow(clippy::cast_precision_loss)]
            (speed.map(|speed| speed / MIB as f64), left.map(|left| second + left))
        });
        each.collect()
    }

    /// A backup of 510 MiB to a REST server that takes 2.4 a second, as it was measured: restic reads 130 of them at once,
    /// then 80 every 33 seconds, and it is over after 215. Up to 0.3.15 it was told to go at nothing, and at ten times as
    /// much, by turns.
    #[test]
    fn a_backup_that_comes_in_waves_goes_at_one_speed() {
        let came = pairs(
            "0 15, 1 130, 35 138, 36 169, 37 192, 40 205, 71 253, 72 267, 76 289, 105 322, 106 353, 111 377, \
             139 383, 140 434, 143 436, 146 459, 174 483, 176 484, 178 508, 182 510",
        );
        let told = told_of(Pace::sending(80 * MIB), &came, 510, &[], 260);
        // What was read at once says nothing of the storage, and restic's time neither.
        assert!(told[12..49].iter().all(|told| *told == (None, None)), "{told:?}");
        for (second, (speed, end)) in told.iter().enumerate().skip(49) {
            assert!(
                speed.is_some_and(|speed| (1.8..2.6).contains(&speed)),
                "{speed:?} after {second}"
            );
            if second > 214 {
                assert_eq!(*speed, told[214].0, "after {second}");
                continue;
            }
            // When all is read, after 182 seconds, the last packs are still to be sent, and what is told stays.
            assert!(end.is_some_and(|end| (195..=240).contains(&end)), "{end:?} after {second}");
        }
    }

    /// One of 1800 MiB in packs of 64, to a storage that takes 9.5 a second, with what rclone said meanwhile: that is told from
    /// the beginning, and to the end, after 192 seconds, when restic has read all and waits for the last packs.
    #[test]
    fn what_rclone_carries_is_told_while_restic_waits() {
        let came = pairs(
            "1 33, 2 269, 3 401, 35 521, 36 655, 37 672, 38 785, 68 807, 71 1025, 72 1089, 103 1175, 105 1301, \
             107 1415, 135 1483, 139 1623, 142 1761, 168 1781, 170 1800",
        );
        let said = pairs(
            "2 0, 4 161, 6 126, 8 120, 10 101, 20 104, 28 97, 38 95, 42 92, 48 104, 72 87, 84 93, 100 108, \
             108 88, 110 92, 130 102, 152 90, 166 105, 190 92",
        );
        let told = told_of(Pace::sending(320 * MIB), &came, 1800, &said, 191);
        assert!(told[..4].iter().all(|(speed, _)| speed.is_none()), "{told:?}");
        for (second, (speed, _)) in told.iter().enumerate().skip(4) {
            let most = if second < 10 { 17.0 } else { 11.0 };
            assert!(
                speed.is_some_and(|speed| (8.5..most).contains(&speed)),
                "{speed:?} after {second}"
            );
        }
        // How long it takes still is by what it goes through, and known after the second wave.
        assert!(told[2..46].iter().all(|(_, end)| end.is_none()), "{told:?}");
        let near = |end: &Option<u64>| end.is_some_and(|end| (165..=205).contains(&end));
        assert!(told[46..].iter().all(|(_, end)| near(end)), "{told:?}");
    }

    /// A restore of 420 MiB from a REST server that gives 2.4 a second: 80 come together, every 34 seconds, and the first ones
    /// were waited for as the others are.
    #[test]
    fn a_restore_that_comes_in_waves_goes_at_one_speed() {
        let came = pairs(
            "36 50, 38 68, 41 87, 72 121, 73 139, 75 155, 77 174, 106 190, 107 206, 109 240, 113 257, 140 273, \
             143 307, 145 323, 148 340, 174 370, 176 387, 177 404",
        );
        let told = told_of(Pace::fetching(80 * MIB), &came, 420, &[], 177);
        assert!(told[..50].iter().all(|told| *told == (None, None)), "{told:?}");
        for (second, (speed, end)) in told.iter().enumerate().skip(50) {
            assert!(
                speed.is_some_and(|speed| (2.1..2.5).contains(&speed)),
                "{speed:?} after {second}"
            );
            assert!(end.is_some_and(|end| (170..=205).contains(&end)), "{end:?} after {second}");
        }
    }

    /// What was backed up already goes by at once, and that is told; then what is new waits for the storage. Files that are
    /// slow to open do not make it wait, and restic's own time stands while nothing does.
    #[test]
    fn what_goes_freely_is_told_as_it_is() {
        // 1000 MiB a second for a minute, with nothing for 6 seconds in the middle; then waves of 80 every 40.
        let gone = |second: u64| 1_000 * if second < 30 { second } else { 30.max(second - 6) };
        let mut came: Vec<(u64, u64)> = (1..=60).map(|second| (second, gone(second))).collect();
        came.extend((1..=5).map(|wave| (60 + wave * 40, 54_000 + wave * 80)));
        // Some of it is sent meanwhile: what goes by is told all the same.
        let said = [(2, 1), (62, 21)];
        let told = told_of(Pace::sending(80 * MIB), &came, 100_000, &said, 260);
        for (second, (speed, end)) in told.iter().enumerate().take(60).skip(3) {
            assert!(
                speed.is_some_and(|speed| (140.0..=1_000.0).contains(&speed)),
                "{speed:?} after {second}"
            );
            assert_eq!(*end, Some(second as u64 + 99));
        }
        let as_rclone_says = |speed: &Option<f64>| speed.is_some_and(|speed| (2.0..2.2).contains(&speed));
        assert!(told[71..].iter().all(|(speed, _)| as_rclone_says(speed)), "{told:?}");
        assert!(told[70..110].iter().all(|(_, end)| end.is_none()), "{told:?}");
        assert!(told[110..].iter().all(|(_, end)| *end == Some(23_100)), "{told:?}");
    }

    /// What changes is told soon: waves that come half as often, then bytes that wait for nothing, twice, with a pause between
    /// them; and at last some that come slowly, one after the other.
    #[test]
    fn what_changes_is_told_soon() {
        // 80 MiB every 30 seconds, then every 60; 1000 a second for 20 seconds, twice; then one a second.
        let mut came: Vec<(u64, u64)> = (1..=5).map(|wave| (wave * 30, wave * 80)).collect();
        came.extend((1..=4).map(|wave| (150 + wave * 60, 400 + wave * 80)));
        came.extend((1..=20).map(|second| (430 + second, 720 + second * 1_000)));
        came.extend((1..=20).map(|second| (465 + second, 20_720 + second * 1_000)));
        came.extend((1..=100).map(|second| (500 + second, 40_720 + second)));
        let (start, mut pace) = (Instant::now(), Pace::sending(80 * MIB));
        let told = (0..=600).map(|second| {
            let done = came.iter().rfind(|(then, _)| *then <= second).map_or(0, |(_, done)| *done);
            let speed = speed_at(&mut pace, start + Duration::from_secs(second), done * MIB);
            (speed.map(|speed| speed * 100 / MIB), pace.waves.len())
        });
        let told: Vec<(Option<u64>, usize)> = told.collect();
        let near = |from: usize, to: usize, speeds: std::ops::RangeInclusive<u64>| {
            for (second, (speed, _)) in told.iter().enumerate().take(to).skip(from) {
                assert!(speed.is_some_and(|speed| speeds.contains(&speed)), "{speed:?} after {second}");
            }
        };
        // In hundredths of a MiB.
        near(70, 150, 260..=270);
        near(290, 430, 130..=135);
        near(436, 451, 60_000..=120_000);
        near(471, 486, 60_000..=120_000);
        near(540, 601, 95..=105);
        // Nothing is kept of the waves of before.
        assert!([440, 475, 590].iter().all(|second| told[*second].1 == 1), "{told:?}");
    }

    /// A wave may last for longer than half a minute, where the files are read slowly or compress hard: it is one all the
    /// same, for less than what is waited for between two of them. One that does not come makes it go slower and slower.
    #[test]
    fn a_wave_may_last_and_may_be_late() {
        // 600 MiB in 40 seconds, then nothing for 310; four times.
        let come = |wave: u64| (0..=8).map(move |part| (wave * 350 + part * 5, wave * 600 + (part + 1) * 600 / 9));
        let came: Vec<(u64, u64)> = (0..4).flat_map(come).collect();
        let told = told_of(Pace::sending(640 * MIB), &came, 100_000, &[], 2_100);
        for (second, (speed, _)) in told.iter().enumerate().take(1_440).skip(470) {
            assert!(
                speed.is_some_and(|speed| (1.6..1.8).contains(&speed)),
                "{speed:?} after {second}"
            );
        }
        let late: Vec<f64> = told[1_441..].iter().map(|(speed, _)| speed.unwrap()).collect();
        assert!(late.is_sorted_by(|one, next| one > next) && late[659] < 1.2, "{late:?}");
    }

    /// Files that compress to a third, as measured, to a storage that takes 2.4 MiB a second: each wave holds five times what
    /// restic has under way, and is one all the same.
    #[test]
    fn what_compresses_well_waits_too() {
        let came = pairs("1 287, 2 427, 34 578, 35 690, 37 700, 38 816, 64 823, 70 900");
        let said =
            pairs("2 0, 4 120, 6 80, 8 53, 12 42, 20 45, 26 31, 32 21, 48 22, 50 40, 56 32, 62 22, 78 21, 80 31, 92 15");
        let told = told_of(Pace::sending(80 * MIB), &came, 900, &said, 92);
        for (second, (speed, _)) in (0..).zip(&told).skip(4) {
            let (_, tenths) = said.iter().rfind(|(then, _)| *then <= second).unwrap();
            #[allow(clippy::cast_precision_loss)]
            let as_said = *tenths as f64 / 10.0;
            assert!(
                speed.is_some_and(|speed| (speed - as_said).abs() < 0.01),
                "{speed:?} after {second}"
            );
        }
    }

    /// Nothing comes and rclone carries nothing: it stands still. What it carried a while ago says nothing any more.
    #[test]
    fn what_stands_still_is_told_so() {
        let came = [(1, 130), (40, 210), (80, 290)];
        let told = told_of(Pace::sending(80 * MIB), &came, 1_000, &[(2, 20), (90, 0)], 200);
        assert_eq!((told[60].0, told[88].0), (Some(2.0), Some(2.0)));
        assert!(told[92].0.is_some_and(|speed| speed > 1.0), "{told:?}");
        assert!(told[110..].iter().all(|told| *told == (Some(0.0), None)), "{told:?}");
        let (now, mut pace) = (Instant::now(), Pace::sending(80 * MIB));
        pace.carries(now, 7);
        assert_eq!(pace.carried(now + Duration::from_secs(9)), Some(7));
        assert_eq!(pace.carried(now + Duration::from_secs(10)), None);
    }

    /// Of a backup it is restic that says when all that there is has been counted: until then no time is told.
    #[test]
    fn no_time_before_all_is_counted() {
        let (start, mut pace) = (Instant::now(), Pace::sending(0));
        let mut told = |after: u64, progress: Value| {
            let mut progress = progress.as_object().unwrap().clone();
            pace.tell(start + Duration::from_secs(after), &mut progress);
            (
                progress.contains_key("bytes_per_second"),
                progress.get("seconds_remaining").cloned(),
            )
        };
        told(0, json!({"bytes_done": 0, "total_bytes": 10}));
        assert_eq!(told(5, json!({"bytes_done": 5, "total_bytes": 10})), (true, None));
        assert_eq!(
            told(6, json!({"bytes_done": 6, "total_bytes": 10, "seconds_remaining": 3})),
            (true, Some(json!(3)))
        );
    }

    /// Little that comes now and then is measured over ten waves at least and two minutes, and what is older is forgotten.
    #[test]
    fn many_small_waves() {
        let (start, mut pace) = (Instant::now(), Pace::sending(80 * MIB));
        for second in 0..2_000 {
            // A MiB every 20 seconds, then two.
            let done = if second < 1_000 {
                second / 20
            } else {
                50 + (second - 1_000) / 20 * 2
            };
            let told = speed_at(&mut pace, start + Duration::from_secs(second), done * MIB);
            if (60..1_000).contains(&second) {
                assert!(
                    told.is_some_and(|told| told.abs_diff(MIB / 20) < MIB / 400),
                    "{told:?} after {second}"
                );
            }
            if second > 1_230 {
                assert!(
                    told.is_some_and(|told| told.abs_diff(MIB / 10) < MIB / 200),
                    "{told:?} after {second}"
                );
            }
            assert!(pace.waves.len() <= 12, "{} waves kept", pace.waves.len());
        }
        // It begins again: a run that is made once more. What it reads ahead stays.
        assert_eq!(speed_at(&mut pace, start + Duration::from_secs(2_000), 0), None);
        assert_eq!((pace.waves.len(), pace.ahead, pace.paused), (1, 80 * MIB, false));
    }

    /// How long a count takes still: by what was counted lately, whatever it did before; never with what is not known.
    #[test]
    fn how_long_a_count_takes() {
        let (start, mut pace) = (Instant::now(), Pace::default());
        let mut told = |after: u64, what: &str, done: u64, total: u64, seconds: u64| {
            let count = Count {
                what,
                done,
                total,
                seconds,
            };
            pace.counts(start + Duration::from_secs(after), count)
                .and_then(|(_, left)| left)
        };
        // Two packs a second; the first word of it comes when some are there already.
        assert_eq!(told(1, "packs", 2, 1_000, 1), None, "too early");
        assert_eq!(told(5, "packs", 10, 1_000, 5), Some(495));
        for after in 6..=100 {
            let left = told(after, "packs", after * 2, 1_000, after);
            assert_eq!(left, Some((1_000 - after * 2).div_ceil(2)), "{after}");
        }
        // One every ten seconds from then on: after some of them nothing is left of how it went before, and from one to the
        // next the time goes down, second by second.
        let slower = (101..=400).map(|after| told(after, "packs", 200 + (after - 100) / 10, 1_000, after).unwrap());
        let slower: Vec<u64> = slower.collect();
        assert!(slower[0] < 420 && slower[59] < 1_000, "{slower:?}");
        for (after, left) in (101..).zip(&slower).skip(210) {
            assert_eq!(*left, (1_000 - 200) * 10 - (after - 100), "{after}");
        }
        // Then none, for longer than it ever took: it goes on, and slower and slower.
        let waits: Vec<u64> = (405..=700)
            .step_by(5)
            .map(|after| told(after, "packs", 230, 1_000, after).unwrap())
            .collect();
        assert!(
            waits[0] < slower[299] && waits[2..].windows(2).all(|two| two[0] < two[1]),
            "{waits:?}"
        );
        // At its end, and with none done yet; then another one, also of the same thing.
        assert_eq!(told(901, "packs", 1_000, 1_000, 901), None);
        assert_eq!(told(910, "packs", 0, 50, 9), None);
        assert_eq!(told(920, "packs", 10, 50, 19), Some(76));
        assert_eq!(told(930, "files", 40, 50, 10), Some(3));
        // Of how many is not known.
        assert_eq!(told(940, "files", 45, 0, 20), None);
    }

    /// A copy as it was measured, of 500 MB to a storage that takes 15 a second (rclone, 33 seconds in all): restic counts
    /// the first packs at once, and the others by some at a time. What is told is near what came of it.
    #[test]
    fn a_copy_is_as_fast_as_it_is_written() {
        let (start, mut pace) = (Instant::now(), Pace::default());
        let counts = [
            0, 0, 6, 8, 8, 8, 8, 8, 13, 13, 13, 13, 14, 16, 18, 18, 18, 18, 19, 22, 23, 23, 23, 23, 24, 27, 28, 28, 28, 30,
        ];
        let mut far = Vec::new();
        for (after, done) in (0..).zip(counts) {
            let count = Count {
                what: "packs copied",
                done,
                total: 30,
                seconds: after,
            };
            let told = pace.counts(start + Duration::from_secs(after), count);
            let Some((speed, left)) = told else {
                assert!(done <= 8, "nothing is told after {after}");
                continue;
            };
            assert!(done > 8, "too early: {after}");
            // A pack is 16.7 MB.
            let speed = speed * 16.7;
            assert!((10.0..=18.0).contains(&speed), "{speed} MB a second after {after}");
            if let Some(left) = left {
                far.push((after + left).abs_diff(33));
            }
        }
        assert!(far.len() == 21 && far.iter().all(|far| *far <= 10), "{far:?}");
        assert!(far.iter().sum::<u64>() <= 4 * 21, "{far:?}");
        // A small one is over before anything is known of the storage.
        let small = Count {
            what: "packs copied",
            done: 7,
            total: 8,
            seconds: 40,
        };
        assert!(pace.counts(start + Duration::from_secs(100), small).is_none());
    }

    /// In the progress: beside the time that restic or rclone gives, and with one of its own where they give none.
    #[test]
    fn what_is_told_of_it() {
        let start = Instant::now();
        let told = |pace: &mut Pace, after: u64, progress: Value| {
            let mut progress = progress.as_object().unwrap().clone();
            pace.tell(start + Duration::from_secs(after), &mut progress);
            (
                progress.get("bytes_per_second").cloned(),
                progress.get("seconds_remaining").cloned(),
            )
        };
        let mut pace = Pace::default();
        assert_eq!(
            told(&mut pace, 0, json!({"bytes_done": 0, "total_bytes": 10_000})),
            (None, None)
        );
        let restore = json!({"bytes_done": 4_000, "total_bytes": 10_000});
        assert_eq!(told(&mut pace, 4, restore), (Some(json!(1_000)), Some(json!(6))));
        let backup = json!({"bytes_done": 5_000.0, "total_bytes": 10_000.0, "seconds_remaining": 99});
        assert_eq!(told(&mut pace, 5, backup), (Some(json!(1_000)), Some(json!(99))));
        // Of how many is not known yet, or it is all there, or it stands still: no time that is made up.
        assert_eq!(told(&mut pace, 6, json!({"bytes_done": 6_000})), (Some(json!(1_000)), None));
        let all = json!({"bytes_done": 10_000, "total_bytes": 10_000});
        assert_eq!(told(&mut pace, 10, all), (Some(json!(1_000)), None));
        let stands = json!({"bytes_done": 10_000, "total_bytes": 20_000});
        assert_eq!(told(&mut pace, 60, stands), (None, None));
        // What is counted is measured as such, whatever it makes in bytes.
        let copy = json!({"count": {}, "bytes_done": 10_000, "total_bytes": 20_000});
        assert_eq!(told(&mut pace, 90, copy), (None, None));
        // One that counts files alone says nothing of bytes.
        assert_eq!(told(&mut pace, 61, json!({"files_done": 3, "total_files": 9})), (None, None));
    }
}
