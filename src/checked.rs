//! What a check found: something wrong with the repository, or a storage that did not let it look.
//!
//! restic's check ends with the same words for both, "repository contains errors", and says how to repair it. Of a pack that is
//! in no list, for the list could not be had, it says that it does not exist; of an index that a server did not give, that it is
//! damaged. Who then repairs takes good data away with the bad, or data that was all good.
//!
//! So its lines are heard one by one. What it was refused, after all its tries, explains what it says of the same files later.
//! Only when nothing is left that is not explained so, it is the check that was not whole, and not the repository.

use std::collections::VecDeque;
use std::sync::LazyLock;

use regex::Regex;

/// The page's code of a check that the storage did not let see all there is.
pub const INCOMPLETE: &str = "check_incomplete";
/// The reasons of the storage that are remembered, at most: what they explain comes soon after.
const REASONS: usize = 50;
/// How the line begins that says that there is no list of the packs.
const NO_LIST: &str = "List(data) ";
/// What restic says of a file that it was not given before, all its tries over: it does not ask for it again.
const NOT_GIVEN: &str = "circuit breaker open for file ";
/// What it says of a pack that was wrong when it was read, and right when it was read once more.
const RIGHT_AT_LAST: &str = "check successful on second attempt";
/// How a line begins that says what is wrong: with the index, with a snapshot and, under its name, with a folder of one.
const FOUND: [&str; 3] = ["error: ", "snapshot error ", "  "];

/// What restic asked the storage for and did not get, and why.
static REFUSED: LazyLock<Regex> = LazyLock::new(|| {
    let asked = r"List\((?:data|index|snapshot)\)|Load\(<(?:data|index|snapshot)/[^)]*\)";
    Regex::new(&format!(r"^(?:{asked}) failed: (.+)$")).expect("a valid pattern")
});
/// Why, when it is the file that is wrong and not who keeps it: it is not there, it is shorter, the disk cannot read it.
static ITS_OWN: LazyLock<Regex> = LazyLock::new(|| {
    let words = [
        "does not exist",
        "no such file",
        "too short",
        r"response \(416\)",
        "input/output error",
        "structure needs cleaning",
        "bad message",
    ];
    Regex::new(&format!("(?i){}", words.join("|"))).expect("a valid pattern")
});
/// What restic says of a pack that is wrong.
static PACK: LazyLock<Regex> = LazyLock::new(|| {
    let words = r": does not exist|: unexpected file size| contains \d+ errors: | has different data ";
    Regex::new(&format!("^pack [0-9a-f]{{64}}(?:{words})")).expect("a valid pattern")
});

// ---------------------------
//   Checked
// ---------------------------
/// What a check has said so far that is wrong.
#[derive(Debug, Default)]
pub struct Checked {
    /// The first thing that the storage did not give, as restic says it.
    first: Option<String>,
    /// Why it did not, the last times.
    reasons: VecDeque<String>,
    /// Whether it did not say which packs there are.
    unlisted: bool,
    /// Whether something is wrong with the repository itself.
    damaged: bool,
}

// ---------------------------
//   Checked impl
// ---------------------------
impl Checked {
    /// Hear a line of restic's errors.
    pub fn hears(&mut self, line: &str) {
        if let Some(refused) = REFUSED.captures(line) {
            let why = &refused[1];
            if ITS_OWN.is_match(why) {
                self.damaged = true;
                return;
            }
            self.unlisted |= line.starts_with(NO_LIST);
            self.first.get_or_insert_with(|| line.to_string());
            if self.reasons.len() == REASONS {
                self.reasons.pop_front();
            }
            self.reasons.push_back(why.to_string());
        } else if line.starts_with(RIGHT_AT_LAST) {
            self.first.get_or_insert_with(|| line.to_string());
        } else if PACK.is_match(line) {
            self.damaged |= !(self.unlisted && line.ends_with(": does not exist"));
        } else if FOUND.iter().any(|start| line.starts_with(start)) {
            let told = |why: &String| line.contains(why.as_str());
            self.damaged |= !line.contains(NOT_GIVEN) && !self.reasons.iter().any(told);
        }
    }

    /// The first thing that the storage did not give, when nothing else is wrong.
    #[must_use]
    pub fn not_given(&self) -> Option<&str> {
        self.first.as_deref().filter(|_| !self.damaged)
    }

    /// The same, of what was said by the end.
    #[must_use]
    pub fn of(said: &str) -> Self {
        let mut checked = Self::default();
        for line in said.lines() {
            checked.hears(line);
        }
        checked
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What restic 0.20 says at the end of a check that found errors, after the lines that name them.
    const END: &str = "\nThe repository contains damaged pack files. These damaged files must be removed to repair the repository.\n\n\
                       restic repair packs PACK\nrestic repair snapshots --forget\n\nFatal: repository contains errors";

    /// Some lines of restic's, with the whole name of a pack for PACK.
    fn heard(lines: &[&str]) -> Checked {
        let said = format!("{}{END}", lines.join("\n")).replace("PACK", &"8ee92878".repeat(8));
        Checked::of(&said)
    }

    /// A server that does not list the packs, or an index, a folder, a snapshot or a pack that it does not give, by any of the
    /// answers that it may have for that: the first refusal is told. As restic 0.20 says them, heard from it.
    #[test]
    fn what_the_storage_did_not_give_is_no_damage() {
        let refused = "unexpected HTTP response (403): 403 Forbidden";
        let cut = r#"client.Do: Get "http://127.0.0.1/data/8ee92878": EOF"#;
        for lines in [
            &[
                "List(data) failed: unexpected HTTP response (500): 500 Internal Server Error",
                "unexpected HTTP response (500): 500 Internal Server Error",
                "pack PACK: does not exist",
            ][..],
            &[
                "Load(<index/09c95a106f>, 0, 0) failed: unexpected HTTP response (500): 500 Internal Server Error",
                "error: error loading index 09c95a10: circuit breaker open for file <index/09c95a106f>",
            ],
            &[
                "List(index) failed: unexpected HTTP response (500): 500 Internal Server Error",
                "error: unexpected HTTP response (500): 500 Internal Server Error",
            ],
            &[
                &format!("Load(<data/8ee9287842>, 0, 0) failed: {cut}"),
                "error for tree ff76ccbc:",
                "  ReadFull(<data/8ee9287842>): circuit breaker open for file <data/8ee9287842>",
                "download error: circuit breaker open for file <data/8ee9287842>",
            ],
            &[
                &format!("Load(<data/8ee9287842>, 0, 0) failed: {refused}"),
                "error for tree ff76ccbc:",
                &format!("  ReadFull(<data/8ee9287842>): {refused}"),
                &format!("download error: {refused}"),
            ],
            &[
                &format!("Load(<snapshot/2f9669da09>, 0, 0) failed: {refused}"),
                &format!("snapshot error 2f9669da: failed to load snapshot 2f9669da: {refused}"),
            ],
            &[
                "Load(<data/8ee9287842>, 16924471, 0) failed: readFull: unexpected EOF",
                "download error: circuit breaker open for file <data/8ee9287842>",
            ],
            &["check successful on second attempt, original error pack PACK contains 1 errors: [unexpected pack id 0cc0043b]"],
        ] {
            let first = lines[0].replace("PACK", &"8ee92878".repeat(8));
            assert_eq!(heard(lines).not_given(), Some(first.as_str()), "{lines:?}");
        }
    }

    /// A pack that is gone, shorter or has another byte, an index or a snapshot that is not as it was written: as restic says
    /// it, also after the storage did not give something else. Of what it says of no file nothing is known.
    #[test]
    fn damage_is_damage() {
        let away = "List(data) failed: unexpected HTTP response (500): 500 Internal Server Error";
        for lines in [
            &["pack PACK: does not exist"][..],
            &["pack PACK: unexpected file size: got 8462235, expected 16924471"],
            &["pack PACK contains 2 errors: [blob 70d52117: ciphertext verification failed unexpected pack id 9e1a463e]"],
            &["pack PACK has different data in indexes: [09c95a10 47a36ca4]"],
            &["error for tree ff76ccbc:", "  id ff76ccbc not found in repository"],
            &["error: error loading index 09c95a10: LoadRaw(<index/09c95a106f>): invalid data returned"],
            &[
                "snapshot error 2f9669da: failed to load snapshot 2f9669da: LoadRaw(<snapshot/2f9669da09>): invalid data returned",
            ],
            // The list could not be had, and the pack is not there all the same.
            &["Load(<data/8ee9287842>, 0, 0) failed: <data/8ee9287842> does not exist"],
            &["Load(<data/8ee9287842>, 0, 0) failed: open /mnt/repo/data/8e/8ee9287842: no such file or directory"],
            &["Load(<data/8ee9287842>, 99, 0) failed: file is too short"],
            &["Load(<data/8ee9287842>, 99, 0) failed: unexpected HTTP response (416): partial out of bounds read"],
            &["Load(<data/8ee9287842>, 99, 0) failed: read /mnt/repo/data/8e/8ee9287842: input/output error"],
        ] {
            assert_eq!(heard(lines).not_given(), None, "{lines:?}");
            let with_it = [&[away, "pack PACK: does not exist"], lines].concat();
            if lines[0] != "pack PACK: does not exist" {
                assert_eq!(heard(&with_it).not_given(), None, "{with_it:?}");
            }
        }
        // The list could be had: what is not in it is not there, whatever else was refused.
        let other = ["Load(<index/09c95a106f>, 0, 0) failed: EOF", "pack PACK: does not exist"];
        for lines in [
            &other[..],
            &[],
            &["something new"],
            &["Load(<lock/830a61861d>, 0, 0) failed: EOF"],
        ] {
            assert_eq!(heard(lines).not_given(), None, "{lines:?}");
        }
    }

    /// The reasons are not kept without end: each explains what comes soon after it, as the pack that has just failed.
    #[test]
    fn the_last_reasons_are_remembered() {
        let mut checked = Checked::default();
        let refused = |n: usize| format!("open /mnt/repo/data/{n}: permission denied");
        for n in 0..1000 {
            checked.hears(&format!("Load(<data/{n}>, 0, 0) failed: {}", refused(n)));
            checked.hears(&format!("error: {}", refused(n)));
        }
        assert_eq!(checked.reasons.len(), REASONS);
        assert!(checked.not_given().unwrap().starts_with("Load(<data/0>"));
        checked.hears(&format!("error: {}", refused(7)));
        assert_eq!(checked.not_given(), None);
    }
}
