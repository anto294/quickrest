//! How fast an operation goes, from how many bytes it says that it has gone through.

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

// ---------------------------
//   Pace
// ---------------------------
/// Where an operation was in the last seconds.
#[derive(Debug, Clone, Default)]
pub(super) struct Pace {
    /// When, and how many bytes it had gone through, the oldest first.
    seen: VecDeque<(Instant, u64)>,
}

// ---------------------------
//   Pace impl
// ---------------------------
impl Pace {
    /// Write how fast it goes in the progress of an operation that says how many bytes it has gone through
    /// (bytes_done), and how long it takes still when nobody else says it: restic does of a backup, not of a restore.
    pub(super) fn tell(&mut self, now: Instant, progress: &mut Map<String, Value>) {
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
        // One that counts files alone says nothing of bytes.
        assert_eq!(told(&mut pace, 61, json!({"files_done": 3, "total_files": 9})), (None, None));
    }
}
