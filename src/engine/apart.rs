//! Snapshots that a repository and a copy of it have with other contents.
//!
//! A repair of a damaged repository writes a snapshot again without what was lost (restic repair snapshots): it has less in
//! it and another ID, and is of the same moment. restic takes it for one that the copy lacks, and copies it beside the
//! whole one. Of two that are of the same moment the retention keeps either, and the other goes: the copy, which is there
//! for the day on which the repository is damaged, would lose what the repository has lost.
//!
//! So a snapshot that was written again is not copied where there is one of its moment with other contents: each of the
//! two repositories keeps its own.

use std::collections::HashMap;

use jiff::Timestamp;

use super::ahead::made_at;
use super::{Engine, OpError, OpResult, Operation, Plan, SOURCE_QUICKREST, Target, Value, has_tag};
use crate::restic::Snapshots;

// ---------------------------
//   apart
// ---------------------------
/// The IDs of the snapshots of a repository (mine) that were written again, and that a copy of it (there) has with other
/// contents.
fn apart<'a>(mine: &'a [Value], there: &'a [Value]) -> Vec<&'a str> {
    let mut trees: HashMap<Timestamp, Vec<&Value>> = HashMap::new();
    for one in there {
        if let Some(at) = made_at(one) {
            trees.entry(at).or_default().push(&one["tree"]);
        }
    }
    let other = |one: &&Value| {
        let of_then = made_at(one).and_then(|at| trees.get(&at));
        was_written_again(one) && of_then.is_some_and(|trees| !trees.contains(&&one["tree"]))
    };
    mine.iter().filter(other).filter_map(|one| one["id"].as_str()).collect()
}

// ---------------------------
//   was_written_again
// ---------------------------
/// Whether a snapshot is not as its backup left it: restic keeps the ID that it had when it writes it again, for a tag
/// or for a repair, and when it copies it.
fn was_written_again(snapshot: &Value) -> bool {
    snapshot["original"].is_string()
}

impl Engine {
    /// Which snapshots of a plan are copied from its repository, which has these, to a copy of it, with its name: those
    /// wanted, or None for every one of the plan, less those that each of the two keeps as it has them (apart).
    ///
    /// The copy is asked only when some were written again: in most repositories none ever was.
    pub(super) async fn to_copy(
        &self,
        op: &Operation,
        plan: &Plan,
        wanted: Option<Vec<String>>,
        source: Snapshots,
        (copy, name): (&Target, &str),
    ) -> OpResult<Option<Vec<String>>> {
        let mut mine = source.all;
        mine.retain(|one| has_tag(one, &plan.tag()));
        let there = if mine.iter().any(was_written_again) {
            let asked = ["--no-lock", &format!("--tag={}", plan.tag())];
            self.restic.snapshots(copy, &asked, &op.cancel).await?.all
        } else {
            Vec::new()
        };
        let left = apart(&mine, &there);
        // With one that it cannot load restic copies only those that are named.
        if left.is_empty() && source.damaged.is_empty() && !source.gone {
            return Ok(wanted);
        }
        let ids = mine.iter().filter_map(|one| one["id"].as_str().map(str::to_string));
        let mut wanted = wanted.unwrap_or_else(|| ids.collect());
        let before = wanted.len();
        wanted.retain(|id| !left.contains(&id.as_str()));
        if wanted.len() < before {
            let text = format!(
                "{} of the snapshots are not copied to {name}, which has them with other contents, as after a repair: each keeps its own",
                before - wanted.len()
            );
            self.log(op, &text, SOURCE_QUICKREST);
        }
        // None would be every one of them for restic.
        if wanted.is_empty() {
            return Err(OpError::failed("no_snapshot", "there is no snapshot to copy"));
        }
        Ok(Some(wanted))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// One that was written again with less in it stays where it is, when the copy has the whole one; not one that the
    /// copy lacks, that was pinned, or that is as its backup left it, whatever was done in the copy.
    #[test]
    fn those_repaired_stay_where_they_are() {
        let one = |id: &str, second: u32, tree: &str, original: Option<&str>| {
            let mut one = json!({"id": id, "time": format!("2026-12-31T18:51:{second:02}.683196868+01:00"), "tree": tree});
            if let Some(original) = original {
                one["original"] = json!(original);
            }
            one
        };
        let mine = [
            one("repaired", 1, "less", Some("a")),
            one("repaired-and-new-to-it", 2, "less", Some("b")),
            one("pinned", 3, "whole", Some("c")),
            one("whole", 4, "whole", None),
        ];
        // In another time zone, as another machine writes it.
        let mut there = vec![
            one("a-copy", 1, "whole", Some("a")),
            one("c-copy", 3, "whole", Some("c")),
            one("d-copy", 4, "less", Some("d-copy-of-before")),
            json!({"id": "?"}),
        ];
        there[0]["time"] = json!("2026-12-31T17:51:01.683196868Z");
        assert_eq!(apart(&mine, &there), ["repaired"]);
        // The copy has both, from a version that copied it: it is there already.
        there.push(one("a-less", 1, "less", Some("a")));
        assert!(apart(&mine, &there).is_empty() && apart(&mine, &[]).is_empty() && apart(&[], &there).is_empty());
    }
}
