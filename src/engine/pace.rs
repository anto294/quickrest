//! How fast an operation goes, from how many bytes it says that it has gone through; and how long one takes still that
//! counts something else, the packs of a repository.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

/// Over how long the speed is measured, when so much goes by in it (SOME): it is that of now.
const SHORT: Duration = Duration::from_secs(5);
/// Over how long at most, when less does. Restic reads ahead of what it sends, some packs of 16 MiB at a time: over a few
/// seconds a slow server would seem to stand still and to run by turns.
const LONG: Duration = Duration::from_secs(30);
/// Some packs.
const SOME: u64 = 64 << 20;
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
//   Pace
// ---------------------------
/// Where an operation was in the last seconds.
#[derive(Debug, Clone, Default)]
pub(super) struct Pace {
    /// When, and how many bytes it had gone through, the oldest first.
    seen: VecDeque<(Instant, u64)>,
    /// What it counts, when it counts something.
    what: String,
    /// When there was one more, and how many there were, the oldest first.
    counted: VecDeque<(Instant, u64)>,
}

// ---------------------------
//   Pace impl
// ---------------------------
impl Pace {
    /// Write how fast it goes in the progress of an operation that says how many bytes it has gone through
    /// (bytes_done), and how long it takes still when nobody else says it: restic does of a backup, not of a restore.
    pub(super) fn tell(&mut self, now: Instant, progress: &mut Map<String, Value>) {
        // What is counted is measured by its own count.
        if progress.contains_key("count") {
            return;
        }
        // Rclone tells them as numbers with a point.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let bytes = |key: &str| progress.get(key).and_then(Value::as_f64).map(|bytes| bytes.max(0.0) as u64);
        let (done, total) = (bytes("bytes_done"), bytes("total_bytes"));
        let Some((done, speed)) = done.and_then(|done| Some((done, self.at(now, done)?))) else {
            return;
        };
        progress.insert("bytes_per_second".into(), json!(speed));
        let left = total
            .map(|total| total.saturating_sub(done))
            .and_then(|left| left.checked_div(speed));
        if let Some(left) = left.filter(|left| *left > 0) {
            progress.entry("seconds_remaining").or_insert_with(|| json!(left));
        }
    }

    /// How many bytes go by in a second, now that it has gone through so many; None while it is too early to say.
    fn at(&mut self, now: Instant, done: u64) -> Option<u64> {
        // Fewer than before: it has begun again, or it is at something else.
        if self.seen.back().is_some_and(|(_, before)| done < *before) {
            self.seen.clear();
        }
        let far = |then: Instant, than: Duration| now.saturating_duration_since(then) >= than;
        if self.seen.back().is_none_or(|(then, _)| far(*then, EVERY)) {
            self.seen.push_back((now, done));
        }
        while self.seen.get(1).is_some_and(|(then, _)| far(*then, LONG)) {
            self.seen.pop_front();
        }
        let lately = self
            .seen
            .iter()
            .rfind(|(then, from)| far(*then, SHORT) && done - from >= SOME);
        let (since, from) = *lately.or_else(|| self.seen.front())?;
        let passed = now.saturating_duration_since(since);
        // Bytes of some seconds: exact enough as an f64, and no fraction of one is told.
        #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let speed = ((done - from) as f64 / passed.as_secs_f64().max(f64::MIN_POSITIVE)).round() as u64;
        (passed >= LEAST).then_some(speed)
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

    /// 300 MiB a second, then 60, then none; and from the beginning again.
    #[test]
    fn how_fast_it_goes_now() {
        let (start, mut pace) = (Instant::now(), Pace::default());
        let after = |tenths: u64| start + Duration::from_millis(tenths * 100);
        for tenth in 0..20 {
            assert_eq!(pace.at(after(tenth), tenth * 30 * MIB), None, "too early: {tenth}");
        }
        for tenth in 20..=400 {
            assert_eq!(pace.at(after(tenth), tenth * 30 * MIB), Some(300 * MIB), "{tenth}");
        }
        assert!(pace.seen.len() <= 62, "{} measures kept", pace.seen.len());
        // Of another speed it says so little by little, and that alone after some seconds.
        let slower = |tenth: u64| 12_000 * MIB + (tenth - 400) * 6 * MIB;
        let told: Vec<u64> = (401..=460)
            .map(|tenth| pace.at(after(tenth), slower(tenth)).unwrap())
            .collect();
        assert!(told.windows(2).all(|two| two[0] >= two[1]), "{told:?}");
        assert_eq!(told.last(), Some(&(60 * MIB)));
        // It stands still: said once it has for long, for a slow server takes its time.
        let stood = slower(460);
        let told: Vec<u64> = (461..=770).map(|tenth| pace.at(after(tenth), stood).unwrap()).collect();
        assert!(told[100] > 0 && told.last() == Some(&0), "{told:?}");
        // Another thing, or the same from the beginning: what it did before does not count.
        assert_eq!(pace.at(after(771), 0), None);
        assert_eq!(pace.at(after(791), 4_000), Some(2_000));
    }

    /// A pack of 16 MiB every eight seconds: over five of them it would run at 3 MiB a second, and stand still, by turns.
    #[test]
    fn a_slow_server_goes_at_one_speed() {
        let (start, mut pace) = (Instant::now(), Pace::default());
        for tenth in 0..1_000 {
            let told = pace.at(start + Duration::from_millis(tenth * 100), tenth / 80 * 16 * MIB);
            if tenth >= 300 {
                let told = told.unwrap();
                assert!((3 * MIB / 2..3 * MIB).contains(&told), "{told} after {tenth} tenths");
            }
        }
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
        assert_eq!(told(&mut pace, 60, stands), (Some(json!(0)), None));
        // What is counted is measured as such, whatever it makes in bytes.
        let copy = json!({"count": {}, "bytes_done": 10_000, "total_bytes": 20_000});
        assert_eq!(told(&mut pace, 90, copy), (None, None));
        // One that counts files alone says nothing of bytes.
        assert_eq!(told(&mut pace, 61, json!({"files_done": 3, "total_files": 9})), (None, None));
    }
}
