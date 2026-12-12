//! Fuzz target: a schedule's cron expression. Nothing may panic, and the next and previous
//! runs of one that parses are found in bounded time and on the right side of the moment.
#![no_main]

use libfuzzer_sys::fuzz_target;

/// The moment the runs are counted from: 2027-01-15 12:00 UTC.
const NOW: i64 = 1_800_000_000;

// ---------------------------
//   fuzz_target
// ---------------------------
fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let Ok(cron) = quickrest::cron::parse(text) else {
        return;
    };
    if let Some(next) = cron.next(NOW) {
        assert!(next > NOW, "next run {next} not after {NOW}");
    }
    if let Some(previous) = cron.previous(NOW) {
        assert!(previous <= NOW, "previous run {previous} after {NOW}");
    }
    let _ = cron.runs_between(NOW, NOW + 7 * 86_400, 50);
});
