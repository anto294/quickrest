//! How far restic is, from what it says in words: a copy, a check and a prune write no JSON.
//!
//! Without a terminal it says it at the end alone, unless it is asked for more (ASKED). Then a line comes every second:
//!
//! ```text
//! snapshot fe753674 of [/srv/docs] at 2026-12-29 17:38:35 +0100 CET by root@nas
//!   copy started, this may take a while...
//!   copy 145 blobs with disk size 228.899 MiB in 15 packfiles
//! [0:01] 33.33%  5 / 15 packs copied
//! ```
//!
//! There is one count for each step: one for each snapshot of a copy, some for a prune. The log of the operation has the
//! last line of each, as it always had; the others are for the page and the terminal, as they come.

use std::sync::LazyLock;

use regex::{Captures, Regex};
use serde_json::{Value, json};

/// What asks restic to say how far it is, and how many times a second.
pub const ASKED: (&str, &str) = ("RESTIC_PROGRESS_FPS", "1");
/// The commands that are asked: those that take long and write no JSON.
const COUNTING: [&str; 5] = ["copy", "check", "prune", "repair", "forget"];

/// A count: for how long it has gone on, how many there are by now, of how many once that is known, and what.
static COUNT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\[(?:(\d+):)?(\d+):(\d\d)\] +(?:\d+\.\d\d% +)?(\d+)(?: / (\d+))? ([a-z][a-z ]*)$").expect("a valid pattern")
});
/// How large what is copied of a snapshot is.
static SIZE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^ *copy \d+ blobs with disk size (\d+(?:\.\d+)?) ([KMGT]i)?B in \d+ packfiles$").expect("a valid pattern")
});
/// The line that names a snapshot, before what a copy does with it.
static NAMED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^snapshot [0-9a-f]+ of \[").expect("a valid pattern"));
/// What it says of one that is there already: each night of all of them, but of the new one.
const SKIPPED: &str = "skipping source snapshot ";

// ---------------------------
//   is_asked
// ---------------------------
/// Whether a command of restic's is asked how far it is.
pub fn is_asked(command: &str) -> bool {
    COUNTING.contains(&command)
}

// ---------------------------
//   Told
// ---------------------------
/// What there is in a line of restic's.
#[derive(Debug, PartialEq)]
pub enum Told<'a> {
    /// A line for the log.
    Line(&'a str),
    /// A count: {message_type: "count", what, done, total (null when it is not known), seconds, bytes (of what is copied,
    /// when that is known)}.
    Count(Value),
    /// The count is over.
    Over,
}

// ---------------------------
//   Counts
// ---------------------------
/// The lines of a run of restic, one after the other.
#[derive(Debug, Default)]
pub struct Counts {
    /// The last line of the count that is under way, with what it counts and how many there were.
    last: Option<(String, u64, String)>,
    /// The name of a snapshot, until it is known whether it is copied.
    named: Option<String>,
    /// How large what is copied is.
    bytes: Option<u64>,
}

// ---------------------------
//   Counts impl
// ---------------------------
impl Counts {
    /// Hear a line, and tell what there is in it, and in those before that waited for it.
    pub fn hear(&mut self, line: &str, tell: &mut dyn FnMut(Told<'_>)) {
        if let Some(count) = count_of(line, self.bytes) {
            let (what, done) = (
                count["what"].as_str().unwrap_or_default(),
                count["done"].as_u64().unwrap_or(0),
            );
            // Another one of the same thing, with nothing said between the two.
            if self
                .last
                .as_ref()
                .is_some_and(|(same, before, _)| same != what || done < *before)
            {
                self.end(tell);
            }
            self.last = Some((what.to_string(), done, line.to_string()));
            tell(Told::Count(count));
            return;
        }
        if line.starts_with(SKIPPED) && self.named.take().is_some() {
            return;
        }
        self.end(tell);
        if NAMED.is_match(line) {
            self.named = Some(line.to_string());
            return;
        }
        if let Some(bytes) = size_of(line) {
            self.bytes = Some(bytes);
        }
        tell(Told::Line(line));
    }

    /// Tell what waited: something else is said now, or nothing more.
    pub fn end(&mut self, tell: &mut dyn FnMut(Told<'_>)) {
        if let Some((_, _, line)) = self.last.take() {
            self.bytes = None;
            tell(Told::Line(&line));
            tell(Told::Over);
        }
        if let Some(line) = self.named.take() {
            tell(Told::Line(&line));
        }
    }
}

// ---------------------------
//   count_of
// ---------------------------
/// The count in a line, of so many bytes when that is known.
fn count_of(line: &str, bytes: Option<u64>) -> Option<Value> {
    let found = COUNT.captures(line)?;
    let number = |at: usize| found.get(at).and_then(|text| text.as_str().parse::<u64>().ok());
    let seconds = number(1).unwrap_or(0) * 3600 + number(2)? * 60 + number(3)?;
    let mut count = json!({
        "message_type": "count", "what": found.get(6)?.as_str(), "done": number(4)?, "total": number(5), "seconds": seconds,
    });
    if let Some(bytes) = bytes {
        count["bytes"] = json!(bytes);
    }
    Some(count)
}

// ---------------------------
//   size_of
// ---------------------------
/// The bytes in the line that says how large what is copied is.
fn size_of(line: &str) -> Option<u64> {
    bytes_in(&SIZE.captures(line)?)
}

// ---------------------------
//   bytes_in
// ---------------------------
/// The bytes of a size as people read it, "228.899 MiB": its number is the first group of what was found, and what stands
/// before the B, if anything, the second.
pub fn bytes_in(found: &Captures<'_>) -> Option<u64> {
    let unit = ["", "Ki", "Mi", "Gi", "Ti", "Pi"]
        .iter()
        .position(|unit| *unit == found.get(2).map_or("", |unit| unit.as_str()))?;
    let size: f64 = found.get(1)?.as_str().parse().ok()?;
    // Three figures after the point: near enough for a share of it.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let bytes = (size * 1024_f64.powi(i32::try_from(unit).ok()?)) as u64;
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is told of some lines, with "> " before those for the log.
    fn heard(lines: &str) -> Vec<String> {
        let (mut told, mut counts) = (Vec::new(), Counts::default());
        let mut tell = |one: Told<'_>| {
            told.push(match one {
                Told::Line(line) => format!("> {line}"),
                Told::Count(count) => format!(
                    "{} {}/{} after {}s, {}",
                    count["what"].as_str().unwrap(),
                    count["done"],
                    count["total"],
                    count["seconds"],
                    count["bytes"]
                ),
                Told::Over => "over".into(),
            });
        };
        for line in lines.lines() {
            counts.hear(line, &mut tell);
        }
        counts.end(&mut tell);
        told
    }

    /// A copy: of what was there already nothing is said, of the others how far they are, and the log is what it was.
    #[test]
    fn a_copy_says_how_far_it_is() {
        let lines = "\
snapshot 67aec6aa of [/srv/docs] at 2026-12-28 17:38:35.283323138 +0100 CET by root@nas
skipping source snapshot 67aec6aa, was already copied to snapshot b54d693e
snapshot fe753674 of [/srv/docs] at 2026-12-29 17:38:35.283323138 +0100 CET by root@nas
  copy started, this may take a while...
  copy 145 blobs with disk size 2.500 MiB in 15 packfiles
[0:00]          0 packs copied
[0:01] 33.33%  5 / 15 packs copied
[1:00:02] 100.00%  15 / 15 packs copied
snapshot 11111111 of [/srv/docs] at 2026-12-29 18:38:35.283323138 +0100 CET by root@nas
  copy started, this may take a while...
[0:00] 100.00%  1 / 1 packs copied
snapshot b8fe9eac saved, copied from source snapshot fe753674";
        assert_eq!(
            heard(lines),
            [
                "> snapshot fe753674 of [/srv/docs] at 2026-12-29 17:38:35.283323138 +0100 CET by root@nas",
                ">   copy started, this may take a while...",
                ">   copy 145 blobs with disk size 2.500 MiB in 15 packfiles",
                "packs copied 0/null after 0s, 2621440",
                "packs copied 5/15 after 1s, 2621440",
                "packs copied 15/15 after 3602s, 2621440",
                "> [1:00:02] 100.00%  15 / 15 packs copied",
                "over",
                "> snapshot 11111111 of [/srv/docs] at 2026-12-29 18:38:35.283323138 +0100 CET by root@nas",
                ">   copy started, this may take a while...",
                "packs copied 1/1 after 0s, null",
                "> [0:00] 100.00%  1 / 1 packs copied",
                "over",
                "> snapshot b8fe9eac saved, copied from source snapshot fe753674",
            ]
        );
    }

    /// One count after the other, also of the same thing and with nothing between; and lines that only look like one.
    #[test]
    fn each_count_has_its_last_line_in_the_log() {
        let lines = "\
[0:01] 50.00%  1 / 2 snapshots
[0:02] 100.00%  2 / 2 snapshots
[0:00] 25.00%  1 / 4 packs
[0:01] 100.00%  4 / 4 packs
[0:00] 25.00%  1 / 4 packs
no errors were found";
        let told = heard(lines);
        let log: Vec<&str> = told.iter().filter_map(|one| one.strip_prefix("> ")).collect();
        assert_eq!(
            log,
            [
                "[0:02] 100.00%  2 / 2 snapshots",
                "[0:01] 100.00%  4 / 4 packs",
                "[0:00] 25.00%  1 / 4 packs",
                "no errors were found"
            ]
        );
        assert_eq!(told.iter().filter(|one| *one == "over").count(), 3, "{told:?}");
        // One that is cut off says where it was.
        assert_eq!(heard("[0:07] 21.05%  4 / 19 packs copied").last().unwrap(), "over");
        for line in [
            "[/srv/docs] 3 / 4 files",
            "[0:01] 3 files restored of /srv/A",
            "3 / 4 packs copied",
            "skipping source snapshot fe753674, was already copied to snapshot b8fe9eac",
            "{\"message_type\":\"status\"}",
        ] {
            assert_eq!(heard(line), [format!("> {line}")]);
        }
        let sizes = ["512 B", "3.734 KiB", "228.899 MiB", "1.500 GiB", "2.000 TiB"]
            .map(|size| size_of(&format!("  copy 6 blobs with disk size {size} in 1 packfiles")).unwrap());
        assert_eq!(sizes, [512, 3_823, 240_017_997, 1_610_612_736, 2_199_023_255_552]);
    }
}
