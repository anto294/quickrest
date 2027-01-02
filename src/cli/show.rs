//! What the commands print: the service's answers as text, in the words of the page.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use serde_json::Value;

use super::fields::{self, Kind};
use crate::alerts::texts;
use crate::clock::local_text;
use crate::config::within;
use crate::containers::{database_name, runtime_name};
use crate::engine::VERIFY;
use crate::errors;
use crate::history::{CANCELLED, DONE, FAILED, INTERRUPTED, WARNING};
use crate::text::for_terminal;

/// How a date and time is written.
const WHEN: &str = "%Y-%m-%d %H:%M";
/// How the time of a line of the log is written.
const WHEN_LOGGED: &str = "%Y-%m-%d %H:%M:%S";
/// What is written where there is nothing.
const NOTHING: &str = "-";
/// The widest line of a wait: one that wrapped could not be written over.
const PROGRESS_WIDTH: usize = 78;
/// The letters of a snapshot's short ID.
const SHORT_ID: usize = 8;
/// The most letters of the plan's name in the name of a restore's folder.
const SLUG_MAX: usize = 25;
/// The fields of a summary not shown, as in the page: they say how it ran, not what it did.
const SUMMARY_HIDDEN: &[&str] = &[
    "message_type",
    "dry_run",
    "phase",
    "percent_done",
    "current",
    "lacks",
    "cuts",
    "stopped",
    "ready",
    "notify",
];
/// The fields of a summary shown at the end of a command, in this order: `log` has all.
const SUMMARY_SHORT: &[&str] = &[
    "snapshot_id",
    "files_new",
    "files_changed",
    "total_files_processed",
    "total_bytes_processed",
    "data_added",
    "file_errors",
    "missing_paths",
    "containers_stopped",
    "containers_paused",
    "containers_seconds",
    "containers_next",
    "containers_down",
    "replicas",
    "forgot",
    "delayed",
    "check_subset",
    "slice",
    "target",
    "files_restored",
    "bytes_restored",
    "total_size",
    "total_uncompressed_size",
    "compression_ratio",
];
/// The changes of a preview shown, as in the page: --json has all.
const PREVIEW_SHOWN: usize = 200;
/// The counts of a retention, in the order they are told.
const RETENTION_COUNTS: [&str; 6] = [
    "keep_last",
    "keep_hourly",
    "keep_daily",
    "keep_weekly",
    "keep_monthly",
    "keep_yearly",
];

// ---------------------------
//   Text
// ---------------------------
/// Text for a terminal, on one line.
pub fn clean(text: &str) -> String {
    for_terminal(text, |c| c.escape_default().to_string()).into_owned()
}

/// The first letter in upper case.
pub fn capital(text: &str) -> String {
    let mut letters = text.chars();
    letters
        .next()
        .map_or_else(String::new, |first| format!("{}{}", first.to_uppercase(), letters.as_str()))
}

/// A text of the page's catalogue, with each {name} replaced; the key itself when it has none.
/// A count of one picks the text for one, as in the page.
pub fn text(key: &str, params: &[(&str, String)]) -> String {
    let table = texts("en");
    let one = params
        .iter()
        .any(|(name, value)| (*name == "count" || *name == "n") && value == "1");
    let mut text = one
        .then(|| table.get(&format!("{key}_one")))
        .flatten()
        .or_else(|| table.get(key))
        .map_or(key, String::as_str)
        .to_string();
    for (name, value) in params {
        text = text.replace(&format!("{{{name}}}"), value);
    }
    text
}

/// A text of the catalogue with the values of an answer.
fn text_of(key: &str, params: &Value) -> String {
    let params: Vec<(&str, String)> = params
        .as_object()
        .into_iter()
        .flatten()
        .map(|(name, value)| (name.as_str(), plain(value)))
        .collect();
    text(key, &params)
}

/// An error in words, by its name, with its code where there is more to say of it, as the page's sayError.
pub fn error_words(name: &str, params: &Value) -> String {
    errors::with_code(&text_of(&format!("error.{name}"), params), name)
}

/// What an error means and what to do about it, with the address of the documentation that has more.
pub fn explained(error: &errors::Known) -> String {
    let mut shown = format!("{}  {}\n{}\n", error.code(), error.name, error.words());
    let more = error.explained();
    if !more.is_empty() {
        let _ = writeln!(shown, "\n{more}");
    }
    if !error.address().is_empty() {
        let _ = writeln!(shown, "\nMore: {}", error.address());
    }
    shown
}

/// A JSON value as text.
fn plain(value: &Value) -> String {
    value.as_str().map_or_else(|| value.to_string(), str::to_string)
}

/// An answer's error in words: its problems, and the error first unless a problem is the same
/// with more to say. As the page's errorText.
pub fn error_text(data: &Value) -> String {
    let code = data["error"].as_str().unwrap_or("unknown");
    let problems = data["problems"].as_array().map_or(&[][..], Vec::as_slice);
    let again = |problem: &Value| problem["field"].as_str().unwrap_or_default().is_empty() && problem["code"] == code;
    let mut lines: Vec<String> = problems
        .iter()
        .map(|problem| {
            let mut problem = problem.clone();
            if again(&problem)
                && let Some(params) = data["params"].as_object()
            {
                let mut all = params.clone();
                all.extend(problem["params"].as_object().cloned().unwrap_or_default());
                problem["params"] = Value::Object(all);
            }
            problem_text(&problem)
        })
        .collect();
    if !problems.iter().any(again) {
        lines.insert(0, error_words(code, &data["params"]));
    }
    let closed = problems.iter().filter(|problem| problem["code"] == "repo_outside_roots");
    let closed = closed.filter_map(|problem| problem["params"]["path"].as_str());
    let closed: Vec<String> = closed.map(|path| clean(&fields::quoted(path))).collect();
    if !closed.is_empty() {
        lines.push(text(
            "bring_back.outside",
            &[("command", format!("{LET_IN} --storage {}", closed.join(" ")))],
        ));
    }
    lines.extend(here(code));
    lines.join("\n")
}

/// The command by which root lets QuickRest use folders of the machine.
const LET_IN: &str = "sudo quickrest allow --restart";

/// How the command line does what the page has a button for, after the page's words on an error.
fn here(code: &str) -> Option<String> {
    let how = match code {
        "repo_locked" => "Here: quickrest unlock PLAN",
        "setup_required" => "Open the page and enter the setup code: quickrest log --source gateway shows it",
        "restore_unmounted" | "restore_inside" => "To write there all the same: --without-disk",
        "own_key_missing" => "Here: quickrest change-key PLAN --new @FILE",
        "no_snapshot" => "Those that another plan made there: quickrest snapshots PLAN, then --snapshot ID",
        "config_not_empty" => {
            "To have the state of another install in its place: quickrest config seal FILE there, then quickrest config import \
             FILE here"
        }
        "repo_damaged" | "storage_full" | "storage_read_only" => return Some(text(&format!("hint.{code}"), &[])),
        _ => return None,
    };
    Some(how.into())
}

/// One problem in words, with the field it is about.
pub fn problem_text(problem: &Value) -> String {
    let field = problem["field"]
        .as_str()
        .filter(|f| !f.is_empty())
        .map_or_else(String::new, |f| format!("{f}: "));
    let code = problem["code"].as_str().unwrap_or("unknown");
    let mut more = problem["params"]["text"]
        .as_str()
        .filter(|said| !said.is_empty())
        .map_or_else(String::new, |said| format!(" ({said})"));
    // The page shows the choices in a menu.
    let choices: Vec<String> = list(&problem["params"]["choices"])
        .iter()
        .map(plain)
        .filter(|choice| !choice.is_empty())
        .collect();
    if !choices.is_empty() {
        let _ = write!(more, " It is one of: {}.", choices.join(", "));
    }
    let words = text_of(&format!("error.{code}"), &problem["params"]);
    errors::with_code(&format!("{field}{words}{more}"), code)
}

/// A value as JSON for a terminal: what it must not show is written as \uXXXX, which reads back
/// as the same text.
pub fn json_text(value: &Value) -> String {
    // None of them is past U+FFFF: one escape each.
    let escape = |c: char| format!("\\u{:04x}", u32::from(c));
    let mut text = serde_json::to_string_pretty(value)
        .unwrap_or_default()
        .lines()
        .map(|line| for_terminal(line, escape).into_owned())
        .collect::<Vec<_>>()
        .join("\n");
    text.push('\n');
    text
}

// ---------------------------
//   Numbers and times
// ---------------------------
/// A size, as the page writes it.
#[allow(clippy::cast_precision_loss)]
fn size(value: &Value) -> String {
    let Some(mut size) = value.as_f64() else {
        return NOTHING.into();
    };
    let mut units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"].into_iter();
    let mut unit = units.next().unwrap_or_default();
    for next in units {
        if size < 1024.0 {
            break;
        }
        size /= 1024.0;
        unit = next;
    }
    let number = format!("{size:.1}");
    format!("{} {unit}", number.strip_suffix(".0").unwrap_or(&number))
}

/// A number that is not a size: at most two decimals.
fn number(value: &Value) -> String {
    match value.as_f64() {
        Some(number) if !(value.is_i64() || value.is_u64()) => format!("{number:.2}"),
        _ => plain(value),
    }
}

/// Seconds as a whole number, for a clock.
#[allow(clippy::cast_possible_truncation)]
fn whole(seconds: f64) -> i64 {
    seconds.round() as i64
}

/// A duration in seconds, short: "3m 20s", "1h 5m", "2d 3h".
fn duration(seconds: f64) -> String {
    let s = whole(seconds).max(0);
    let (days, hours, minutes) = (s / 86400, s % 86400 / 3600, s % 3600 / 60);
    match (days, hours, minutes) {
        (0, 0, 0) => format!("{s}s"),
        (0, 0, _) => format!("{minutes}m {}s", s % 60),
        (0, ..) => format!("{hours}h {minutes}m"),
        _ => format!("{days}d {hours}h"),
    }
}

/// A timestamp as a local date and time.
fn when(at: &Value) -> String {
    at.as_f64()
        .and_then(|at| local_text(whole(at), WHEN))
        .unwrap_or_else(|| NOTHING.into())
}

/// A time in text (RFC 3339, as restic writes it) as a local date and time in a format.
fn local_when(at: &Value, format: &str) -> String {
    at.as_str()
        .and_then(|at| at.parse::<jiff::Timestamp>().ok())
        .and_then(|at| local_text(at.as_second(), format))
        .unwrap_or_else(|| NOTHING.into())
}

/// A time restic wrote as a local date and time.
pub fn when_text(at: &Value) -> String {
    local_when(at, WHEN)
}

/// How long an operation took, "" while it runs or when it never started.
fn took(op: &Value) -> String {
    match (op["started"].as_f64(), op["ended"].as_f64()) {
        (Some(started), Some(ended)) => duration(ended - started),
        _ => String::new(),
    }
}

// ---------------------------
//   Table
// ---------------------------
/// Rows in columns, under their titles; the columns whose title starts with ">" to the right.
fn table(titles: &[&str], rows: &[Vec<String>]) -> String {
    let right: Vec<bool> = titles.iter().map(|title| title.starts_with('>')).collect();
    let head: Vec<String> = titles.iter().map(|title| title.trim_start_matches('>').to_string()).collect();
    let rows: Vec<Vec<String>> = std::iter::once(head)
        .chain(rows.iter().map(|row| row.iter().map(|cell| clean(cell)).collect()))
        .collect();
    let widths: Vec<usize> = (0..titles.len())
        .map(|at| rows.iter().map(|row| row[at].chars().count()).max().unwrap_or(0))
        .collect();
    let mut text = String::new();
    for row in &rows {
        let mut line = String::new();
        for (at, cell) in row.iter().enumerate() {
            let room = " ".repeat(widths[at] - cell.chars().count());
            let (first, then) = if right[at] {
                (room.as_str(), cell.as_str())
            } else {
                (cell.as_str(), room.as_str())
            };
            line.extend([first, then, "  "]);
        }
        text.push_str(line.trim_end());
        text.push('\n');
    }
    text
}

/// Names and values, one a line; the lines of a value under each other.
fn facts(pairs: &[(String, String)]) -> String {
    let width = pairs.iter().map(|(name, _)| name.chars().count()).max().unwrap_or(0);
    let mut text = String::new();
    for (name, value) in pairs {
        for (at, line) in value.split('\n').enumerate() {
            let name = if at == 0 { format!("{name}:") } else { String::new() };
            text.push_str(format!("  {name:<w$}  {}", clean(line), w = width + 1).trim_end());
            text.push('\n');
        }
    }
    text
}

/// The first letters of an ID.
fn short(id: &Value) -> String {
    id.as_str().unwrap_or(NOTHING).chars().take(SHORT_ID).collect()
}

/// The items of a list of the API.
fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

// ---------------------------
//   Names
// ---------------------------
/// The configuration as the API gives it, to find and to show things by name.
pub struct Names {
    /// GET /api/v1/config.
    pub config: Value,
}

// ---------------------------
//   Names impl
// ---------------------------
impl Names {
    /// The name of the item of a list ("plans", "repos", "storages") with an ID, else the ID.
    pub fn name(&self, kind: &str, id: &str) -> String {
        list(&self.config[kind])
            .iter()
            .find(|item| item["id"] == id)
            .and_then(|item| item["name"].as_str())
            .unwrap_or(id)
            .to_string()
    }

    /// Whether a repository was brought back without its own key, which is not here.
    pub fn key_missing(&self, repo: &str) -> bool {
        let mut repos = list(&self.config["repos"]).iter();
        repos.any(|one| one["id"] == repo && one["own_key"] == true && one["password_set"] == false)
    }

    /// The name of a plan by its ID.
    pub fn plan_name(&self, id: &str) -> String {
        self.name("plans", id)
    }

    /// What an operation is about: its plan, else its repository.
    fn target(&self, op: &Value) -> String {
        match (op["plan"].as_str(), op["repo"].as_str()) {
            (Some(plan), _) => self.name("plans", plan),
            (None, Some(repo)) => self.name("repos", repo),
            (None, None) => NOTHING.into(),
        }
    }

    /// An operation in a few words: "Backup #12 of Documents".
    pub fn title(&self, op: &Value) -> String {
        format!("{} #{} of {}", kind(op), op["id"], clean(&self.target(op)))
    }

    /// The IDs and names of a list.
    pub fn list(&self, kind: &str) -> Vec<(String, String)> {
        list(&self.config[kind])
            .iter()
            .map(|item| (plain(&item["id"]), plain(&item["name"])))
            .collect()
    }

    /// The ID a word stands for in a list: an ID, else the name, else the name in other cases of
    /// the letters. Err when none or more than one is meant: those it may be.
    pub fn find(&self, kind: &str, word: &str) -> Result<String, Vec<(String, String)>> {
        let all = self.list(kind);
        if all.iter().any(|(id, _)| id == word) {
            return Ok(word.to_string());
        }
        let lower = word.to_lowercase();
        let mut named: Vec<_> = all.iter().filter(|(_, name)| name == word).cloned().collect();
        if named.is_empty() {
            named = all.into_iter().filter(|(_, name)| name.to_lowercase() == lower).collect();
        }
        match named.as_slice() {
            [(id, _)] => Ok(id.clone()),
            _ => Err(named),
        }
    }

    /// How a command names a repository: its plan, and for a copy the storage it is on.
    fn words_of(&self, repo: &str) -> String {
        let word = |kind: &str, id: &str| {
            let name = self.name(kind, id);
            let one = self.find(kind, &name).is_ok_and(|found| found == id);
            clean(&fields::quoted(if one { &name } else { id }))
        };
        let Some(found) = list(&self.config["repos"]).iter().find(|one| one["id"] == repo) else {
            return clean(repo);
        };
        let plan = word("plans", &plain(&found["plan"]));
        if found["plan"] == repo {
            plan
        } else {
            format!("{plan} --copy {}", word("storages", &plain(&found["storage"])))
        }
    }

    /// The copies of a plan: the repository, and the ID and the name of its storage.
    pub fn copies(&self, plan: &str) -> Vec<(String, String, String)> {
        list(&self.config["repos"])
            .iter()
            .filter(|repo| repo["plan"] == plan && repo["id"] != plan)
            .map(|repo| {
                let storage = plain(&repo["storage"]);
                (plain(&repo["id"]), storage.clone(), self.name("storages", &storage))
            })
            .collect()
    }
}

// ---------------------------
//   Operations in words
// ---------------------------
/// The kind of an operation in words.
fn kind(op: &Value) -> String {
    text(&format!("kind.{}", op["kind"].as_str().unwrap_or_default()), &[])
}

/// The state of an operation in words.
fn state(op: &Value) -> String {
    text(&format!("status.{}", op["status"].as_str().unwrap_or_default()), &[])
}

/// Why an operation did not go well: the page's words, and restic's or the hook's.
fn why(op: &Value) -> Vec<String> {
    let mut lines = Vec::new();
    let code = op["error_code"].as_str().unwrap_or_default();
    // "Cancelled" says it all: its code would say it again.
    if !code.is_empty() && op["status"] != CANCELLED {
        lines.push(error_words(code, &Value::Null));
    }
    lines.extend(
        op["error"]
            .as_str()
            .filter(|error| !error.is_empty() && *error != code)
            .map(str::to_string),
    );
    lines.extend(here(code));
    lines
}

/// A field of a summary in words: its name and its value, as the page's summaryPair.
fn summary_pair(key: &str, value: &Value, names: &Names) -> (String, String) {
    let label = text(&format!("summary.{key}"), &[]);
    let label = if label.starts_with("summary.") {
        capital(&key.replace('_', " "))
    } else {
        label
    };
    let sized = ["bytes", "size", "data_added", "uncompressed"]
        .iter()
        .any(|part| key.contains(part));
    let shown = match (key, value) {
        ("total_duration" | "containers_seconds", Value::Number(_)) => duration(value.as_f64().unwrap_or_default()),
        ("containers_next", _) => text("containers.next", &[]),
        ("containers_stopped" | "containers_paused", Value::Array(names)) => {
            names.iter().map(|name| clean(&plain(name))).collect::<Vec<_>>().join(", ")
        }
        (_, Value::Number(_)) if sized => size(value),
        (_, Value::Number(_)) => number(value),
        ("backup_start" | "backup_end", Value::String(_)) => when_text(value),
        ("resumed_from" | "backup_operation", _) => format!("#{}", plain(value)),
        ("backup_snapshot" | "snapshot_id", Value::String(_)) => short(value),
        ("into", Value::String(into)) => text(&format!("restore.into_{into}"), &[]),
        ("existing", Value::String(existing)) => text(&format!("restore.existing_{existing}"), &[]),
        ("replicas", Value::Array(copies)) => copies
            .iter()
            .map(|copy| {
                let went = if copy["waiting"].is_string() {
                    text("copy.waits", &[])
                } else if copy["ok"] == true {
                    text("status.success", &[])
                } else {
                    error_words(copy["code"].as_str().unwrap_or("unknown"), &Value::Null)
                };
                format!(
                    "{}: {went}",
                    clean(&names.name("repos", copy["repo"].as_str().unwrap_or_default()))
                )
            })
            .collect::<Vec<_>>()
            .join("\n"),
        (_, Value::Array(items)) if items.iter().all(Value::is_string) => {
            items.iter().map(|item| clean(&plain(item))).collect::<Vec<_>>().join("\n")
        }
        _ => plain(value),
    };
    (label, shown)
}

/// How an operation that runs goes, on one line.
pub fn progress(op: &Value, names: &Names) -> String {
    let progress = &op["progress"];
    let mut parts = vec![match progress["phase"].as_str() {
        // Its disk was pulled out: that is what somebody has to know.
        _ if progress["disk_out"].is_object() => text("copy.waits", &[]),
        _ if progress["share_out"].is_object() => text("operation.waits_share", &[]),
        Some(phase) => text(&format!("phase.{phase}"), &[]),
        None => state(op),
    }];
    if let Some(share) = progress["percent_done"].as_f64() {
        parts.push(format!("{}%", whole(share * 100.0)));
    }
    if progress["bytes_done"].is_number() {
        let total = ["total_bytes", "estimate_bytes"]
            .into_iter()
            .find(|key| progress[*key].as_f64().is_some_and(|n| n > 0.0));
        parts.push(total.map_or_else(
            || size(&progress["bytes_done"]),
            |key| format!("{} of {}", size(&progress["bytes_done"]), size(&progress[key])),
        ));
    }
    if progress["from_bytes"].as_f64().is_some_and(|n| n > 0.0) {
        parts.push(text("operation.from_bytes", &[("size", size(&progress["from_bytes"]))]));
    }
    // How fast, and what restic counts where it tells no bytes: on a line that is too long the time that is left matters
    // more.
    let less = parts.len();
    if progress["bytes_per_second"].is_number() {
        parts.push(text("operation.speed", &[("size", size(&progress["bytes_per_second"]))]));
    } else if progress["bytes_done"].is_null() && progress["count"]["total"].as_u64().is_some_and(|total| total > 0) {
        let count = &progress["count"];
        let key = format!("counted.{}", plain(&count["what"]));
        let words = text(&key, &["done", "total"].map(|name| (name, number(&count[name]))));
        // One that a newer restic counts: how much of it is done is said already.
        if words != key {
            parts.push(words);
        }
    }
    let more = parts.len();
    let step = if progress["count"]["what"] == "packs_copied" {
        "operation.remaining_snapshot"
    } else {
        "operation.remaining_step"
    };
    for (key, words) in [("seconds_remaining", "operation.remaining"), ("step_seconds_remaining", step)] {
        if let Some(left) = progress[key].as_f64().filter(|left| *left > 0.0) {
            parts.push(text(words, &[("time", duration(left))]));
        }
    }
    for (key, words) in [("starts_at", "operation.starts_at"), ("retry_at", "operation.retry_at")] {
        if progress[key].is_number() {
            parts.push(text(words, &[("time", when(&progress[key]))]));
        }
    }
    let mut line = format!("{}: {}", names.title(op), parts.join(", "));
    if line.chars().count() > PROGRESS_WIDTH && more > less {
        parts.remove(less);
        line = format!("{}: {}", names.title(op), parts.join(", "));
    }
    if line.chars().count() <= PROGRESS_WIDTH {
        return line;
    }
    line.chars().take(PROGRESS_WIDTH - 3).chain("...".chars()).collect()
}

/// How an operation ended: the result, why, and what it did.
pub fn outcome(op: &Value, names: &Names) -> String {
    let took = took(op);
    let time = if took.is_empty() { took } else { format!(", in {took}") };
    let mut shown = format!("{}: {}{time}\n", names.title(op), state(op));
    for line in why(op) {
        let _ = writeln!(shown, "  {}", line.replace('\n', "\n  "));
    }
    let pairs: Vec<(String, String)> = SUMMARY_SHORT
        .iter()
        .filter(|key| !op["summary"][**key].is_null())
        .map(|key| summary_pair(key, &op["summary"][*key], names))
        .collect();
    shown.push_str(&facts(&pairs));
    shown
}

/// What a command of restic's said: the log of its operation, after the line with the command.
pub fn said(op: &Value) -> String {
    let log: Vec<String> = list(&op["log"]).iter().map(|line| clean(&plain(line))).collect();
    let from = log
        .iter()
        .position(|line| line.starts_with("$ restic "))
        .map_or(0, |at| at + 1);
    log[from..].iter().fold(String::new(), |said, line| said + line + "\n")
}

/// The last lines of an operation's log, and how to read the rest.
pub fn log_tail(op: &Value, most: usize) -> String {
    let log = list(&op["log"]);
    let mut lines: Vec<String> = log[log.len().saturating_sub(most)..]
        .iter()
        .map(|line| format!("  | {}", clean(&plain(line))))
        .collect();
    lines.push(format!("The whole log: quickrest log {}", op["id"]));
    lines.join("\n")
}

/// One operation: its times, what it did and its log.
pub fn operation(op: &Value, names: &Names) -> String {
    let mut shown = format!("{}: {}\n", names.title(op), state(op));
    for line in why(op) {
        let _ = writeln!(shown, "  {}", line.replace('\n', "\n  "));
    }
    let trigger = format!("trigger.{}", op["trigger"].as_str().unwrap_or_default());
    let mut pairs = vec![(text("operation.trigger", &[]), text(&trigger, &[]))];
    for key in ["queued", "started", "ended"] {
        if op[key].is_number() {
            pairs.push((text(&format!("operation.{key}"), &[]), when(&op[key])));
        }
    }
    if !took(op).is_empty() {
        pairs.push((text("operation.duration", &[]), took(op)));
    }
    let summary = op["summary"].as_object().into_iter().flatten();
    pairs.extend(
        summary
            .filter(|(key, value)| !SUMMARY_HIDDEN.contains(&key.as_str()) && !value.is_null())
            .map(|(key, value)| summary_pair(key, value, names)),
    );
    shown.push_str(&facts(&pairs));
    if !DONE.contains(&op["status"].as_str().unwrap_or_default()) {
        let _ = writeln!(shown, "{}", progress(op, names));
    }
    let log = list(&op["log"]);
    if !log.is_empty() {
        shown.push('\n');
        for line in log {
            shown.push_str(&clean(&plain(line)));
            shown.push('\n');
        }
    }
    shown
}

/// A list of operations.
pub fn operations(ops: &Value, names: &Names) -> String {
    let rows: Vec<Vec<String>> = list(ops)
        .iter()
        .map(|op| {
            let at = if op["started"].is_number() {
                &op["started"]
            } else {
                &op["queued"]
            };
            vec![
                op["id"].to_string(),
                when(at),
                kind(op),
                state(op),
                took(op),
                names.target(op),
            ]
        })
        .collect();
    if rows.is_empty() {
        return format!("{}\n", text("operation.none", &[]));
    }
    table(&[">ID", "WHEN", "WHAT", "RESULT", "TOOK", "PLAN"], &rows)
}

// ---------------------------
//   Configuration in words
// ---------------------------
/// The plans.
pub fn plans(names: &Names) -> String {
    let rows: Vec<Vec<String>> = list(&names.config["plans"])
        .iter()
        .map(|plan| {
            let id = plain(&plan["id"]);
            let copies: Vec<String> = names.copies(&id).into_iter().map(|(_, _, name)| name).collect();
            let runs = match (plan["enabled"] == true, plan["schedule"].as_str().unwrap_or_default()) {
                (false, _) => text("plan_state.off", &[]),
                (true, "") => "only by hand".into(),
                (true, schedule) => schedule.to_string(),
            };
            vec![
                id,
                plain(&plan["name"]),
                runs,
                names.name("storages", plan["storage"].as_str().unwrap_or_default()),
                if copies.is_empty() {
                    NOTHING.into()
                } else {
                    copies.join(", ")
                },
            ]
        })
        .collect();
    if rows.is_empty() {
        return NO_PLAN.into();
    }
    table(&["ID", "PLAN", "RUNS (CRON)", "STORAGE", "COPIES"], &rows)
}

/// What is said where there is no plan yet.
const NO_PLAN: &str = "No plan yet: make one in the page.\n";

/// The storages.
pub fn storages(names: &Names) -> String {
    let rows: Vec<Vec<String>> = list(&names.config["storages"])
        .iter()
        .map(|storage| {
            let tested = &storage["tested"];
            let state = tested["state"].as_str().unwrap_or("untested");
            let mut test = text(&format!("tested.short_{state}"), &[]);
            if let Some(code) = tested["code"].as_str().filter(|code| !code.is_empty()) {
                let _ = write!(test, ": {}", error_words(code, &tested["params"]));
            }
            // A cloud's: the kind rclone gives it.
            let kind = match storage["kind"].as_str().unwrap_or_default() {
                "rclone" => storage["rclone_type"].as_str().unwrap_or_default(),
                kind => kind,
            };
            let shown = text(&format!("storage.kind_{kind}_name"), &[]);
            vec![
                plain(&storage["id"]),
                plain(&storage["name"]),
                if shown.starts_with("storage.") {
                    kind.to_string()
                } else {
                    shown
                },
                storage["plans"].to_string(),
                test,
            ]
        })
        .collect();
    if rows.is_empty() {
        return "No storage yet: add one in the page.\n".into();
    }
    table(&["ID", "STORAGE", "KIND", ">PLANS", "LAST TEST"], &rows)
}

// ---------------------------
//   Containers in words
// ---------------------------
/// The containers of the machine, each as a plan names it, with what it keeps and the plans that
/// back it up; then the daemons that told nothing, and what is left out of the containers that a
/// plan was made for.
pub fn containers(told: &Value, names: &Names) -> String {
    let all = list(&told["containers"]);
    let same = |a: &Value, b: &Value| a["runtime"] == b["runtime"] && a["project"] == b["project"];
    let mut rows: Vec<Vec<String>> = Vec::new();
    for (at, one) in all.iter().enumerate() {
        let (runtime, project) = (plain(&one["runtime"]), plain(&one["project"]));
        if !project.is_empty() && (at == 0 || !same(one, &all[at - 1])) {
            let its: Vec<&Value> = all.iter().filter(|other| same(one, other)).collect();
            let count = its.len().to_string();
            let count = text("containers.count", &[("count", count.clone()), ("n", count)]);
            rows.push(vec![format!("{runtime}:{project}/*"), String::new(), count, String::new()]);
            // What they were made from, once for all of them.
            let mut made = Vec::new();
            for file in its.iter().flat_map(|one| kept(one, names, "recipe")) {
                if !made.contains(&file) {
                    made.push(file);
                }
            }
            rows.extend(
                made.into_iter()
                    .map(|(what, by)| vec![String::new(), String::new(), what, by]),
            );
        }
        let mut image = plain(&one["image"]);
        if ["exited", "created", "dead"].contains(&one["state"].as_str().unwrap_or_default()) {
            let _ = write!(image, ", {}", text("containers.stopped", &[]));
        }
        let mut whose = [format!("{runtime}:{}", plain(&one["name"])), image];
        for (what, by) in keeps(one, names) {
            let [name, image] = std::mem::take(&mut whose);
            rows.push(vec![name, image, what, by]);
        }
    }
    let mut shown = if rows.is_empty() {
        String::new()
    } else {
        table(&["CONTAINER", "IMAGE", "KEEPS", "BACKED UP BY"], &rows)
    };
    for line in silent_runtimes(told) {
        let _ = writeln!(shown, "{}", clean(&line));
    }
    if shown.is_empty() {
        let _ = writeln!(shown, "{}", text("containers.empty", &[]));
    }
    let gaps = told["uncovered"].as_object().into_iter().flatten();
    for (at, (plan, gap)) in gaps
        .flat_map(|(plan, gaps)| list(gaps).iter().map(move |gap| (plan, gap)))
        .enumerate()
    {
        let first = if at == 0 { "\n" } else { "" };
        let _ = writeln!(
            shown,
            "{first}! {}: {}",
            clean(&names.name("plans", plan)),
            clean(&gap_text(gap))
        );
        if let Some(command) = gap_command(plan, gap, all, names) {
            let _ = writeln!(shown, "    {command}");
        }
    }
    shown
}

/// What closes a gap: the command that takes the folder into the plan, or leaves out by name one
/// that may not be backed up, or that plans the dump.
fn gap_command(plan: &str, gap: &Value, all: &[Value], names: &Names) -> Option<String> {
    let container = plain(&gap["container"]);
    let one = all
        .iter()
        .find(|one| container == format!("{}:{}", plain(&one["runtime"]), plain(&one["name"])))?;
    match gap["code"].as_str()? {
        "folder" => {
            let (name, path) = (fields::quoted(&names.name("plans", plan)), plain(&gap["what"]));
            let folder = list(&one["folders"]).iter().find(|folder| folder["path"] == path)?;
            Some(if folder["problem"] == "" {
                format!("to back it up: quickrest change-plan {name} paths+={}", fields::quoted(&path))
            } else {
                let pattern = fields::quoted(&crate::containers::pattern_of(&path));
                format!("to leave it out: quickrest change-plan {name} excludes+={pattern}")
            })
        }
        "dump" => {
            let document = list(&names.config["plans"]).iter().find(|one| one["id"] == *plan)?;
            let storage = names.name("storages", document["storage"].as_str()?);
            Some(format!("to make it: {}", dump_command(one, &storage)))
        }
        _ => None,
    }
}

/// What a container keeps, each with the plans that back it up: of a database its dump, and its
/// files only where one takes them; never nothing.
fn keeps(one: &Value, names: &Names) -> Vec<(String, String)> {
    let mut keeps = Vec::new();
    if let Some(kind) = one["database"]["kind"].as_str() {
        let dump = text("containers.its_dump", &[("kind", database_name(kind).to_string())]);
        keeps.push((dump, backed_up_by(&one["database"]["plans"], names)));
    }
    keeps.extend(kept(one, names, "data"));
    keeps.extend(kept(one, names, "database").into_iter().filter(|(_, by)| by != NOTHING));
    if one["project"] == "" {
        keeps.extend(kept(one, names, "recipe"));
    }
    if keeps.is_empty() {
        keeps.push((NOTHING.into(), NOTHING.into()));
    }
    keeps
}

/// The plans of a list of IDs, by their names.
fn backed_up_by(ids: &Value, names: &Names) -> String {
    let of = list(ids)
        .iter()
        .map(|id| names.name("plans", id.as_str().unwrap_or_default()));
    let of = of.collect::<Vec<_>>().join(", ");
    if of.is_empty() { NOTHING.into() } else { of }
}

/// The folders of a container that hold something (containers::Holds), each with the plans that
/// back it up, and why it cannot be.
fn kept(one: &Value, names: &Names, holds: &str) -> Vec<(String, String)> {
    let of = list(&one["folders"]).iter().filter(|folder| folder["holds"] == holds);
    of.map(|folder| {
        let mut what = plain(&folder["path"]);
        if let Some(why) = folder["problem"].as_str().filter(|why| !why.is_empty()) {
            let _ = write!(what, " ({})", text(&format!("containers.short_{why}"), &[]));
        }
        (what, backed_up_by(&folder["plans"], names))
    })
    .collect()
}

/// Something of a container that no plan backs up, in the words of the page.
fn gap_text(gap: &Value) -> String {
    let (container, code, what) = (plain(&gap["container"]), plain(&gap["code"]), plain(&gap["what"]));
    let (runtime, name) = container.split_once(':').unwrap_or(("", &container));
    let params = [
        ("name", name.trim_end_matches("/*").to_string()),
        (
            "what",
            if code == "dump" {
                database_name(&what).to_string()
            } else {
                what
            },
        ),
        ("runtime", runtime_name(runtime).into()),
    ];
    let of = if code == "gone" && name.ends_with("/*") {
        "_project"
    } else {
        ""
    };
    text(&format!("uncovered.{code}{of}"), &params)
}

/// Why each daemon that told nothing did, in the words of the page: once, when neither is here.
pub fn silent_runtimes(told: &Value) -> Vec<String> {
    let runtimes = told["runtimes"].as_object().into_iter().flatten();
    let states: Vec<(&str, &str)> = runtimes
        .map(|(runtime, told)| (runtime.as_str(), told["state"].as_str().unwrap_or_default()))
        .collect();
    let has = |wanted: &str| states.iter().any(|(_, state)| *state == wanted);
    let mut lines = Vec::new();
    for (runtime, state) in &states {
        match (*runtime, *state) {
            ("podman", "off") => {
                let open = text("containers.podman_off", &[]);
                lines.push(format!("{open} sudo systemctl enable --now podman.socket"));
            }
            (runtime, "off" | "denied" | "silent") => {
                let why = plain(&told["runtimes"][runtime]["text"]);
                let params = [("name", runtime_name(runtime).to_string()), ("text", why)];
                lines.push(text(&format!("containers.{state}"), &params));
            }
            _ => {}
        }
    }
    if lines.is_empty() && !has("ok") {
        let key = match (told["inside"] == true, has("unset")) {
            (true, _) => "containers.inside",
            (false, true) => "containers.unset",
            (false, false) => "containers.none",
        };
        lines.push(text(key, &[]));
    }
    lines
}

/// The command that makes a plan of the dump of a container's database, on a storage.
pub fn dump_command(one: &Value, storage: &str) -> String {
    let word = |value: &Value| fields::quoted(&plain(value));
    let (name, database) = (word(&one["name"]), &one["database"]);
    let mut command = format!(
        "quickrest add-plan {name} database.kind={} database.runtime={} database.container={name} database.user={} storage={}",
        word(&database["kind"]),
        word(&one["runtime"]),
        word(&database["user"]),
        fields::quoted(storage),
    );
    if database["password"].as_str().is_some_and(|name| !name.is_empty()) {
        command.push_str(" db_password=@FILE");
    }
    command
}

// ---------------------------
//   Status in words
// ---------------------------
/// The status: each plan, what runs, and what needs a look.
pub fn status(status: &Value, names: &Names) -> String {
    let mut shown = format!(
        "QuickRest {} on {}\n\n",
        plain(&status["version"]),
        clean(&plain(&names.config["host"]))
    );
    let of = |id: &str| {
        list(&status["plans"])
            .iter()
            .find(|plan| plan["id"] == id)
            .unwrap_or(&Value::Null)
    };
    let rows: Vec<Vec<String>> = list(&names.config["plans"])
        .iter()
        .map(|plan| {
            let now = of(plan["id"].as_str().unwrap_or_default());
            let last = &now["last"];
            let verified = &now["verified"];
            let failed = list(&now["doubts"])
                .iter()
                .find(|look| look["kind"] == VERIFY && look["repo"] == plan["id"]);
            vec![
                plain(&plan["name"]),
                if last.is_object() {
                    state(last)
                } else {
                    "No backup yet".into()
                },
                when(&last["started"]),
                match (plan["enabled"] == true, now["next"].is_number()) {
                    (false, _) => text("plan_state.off", &[]),
                    (true, true) => when(&now["next"]),
                    (true, false) => "only by hand".into(),
                },
                if let Some(failed) = failed {
                    format!("{}, {}", state(failed), when(&failed["ended"]))
                } else if verified.is_object() {
                    when(&verified["time"])
                } else {
                    "never".into()
                },
            ]
        })
        .collect();
    if rows.is_empty() {
        shown.push_str(NO_PLAN);
    } else {
        shown.push_str(&table(&["PLAN", "RESULT", "LAST BACKUP", "NEXT", "RESTORE TESTED"], &rows));
    }
    let running = list(&status["operations"]);
    if !running.is_empty() {
        shown.push_str("\nNow\n");
        for op in running {
            let _ = writeln!(shown, "  {}", progress(op, names));
        }
    }
    let look = to_look_at(status, names);
    if look.is_empty() {
        shown.push_str("\nNothing needs a look.\n");
    } else {
        shown.push_str(&looks(&look));
    }
    shown
}

/// What needs a look, as the page's dashboard says it above everything else.
fn to_look_at(status: &Value, names: &Names) -> Vec<String> {
    let mut look = Vec::new();
    if status["broken"] == true {
        look.push(text("check.broken", &[]));
    }
    look.extend(checks(&status["checks"], false));
    look.extend(list(&names.config["load_problems"]).iter().map(problem_text));
    let file = &status["declared"];
    if let Some(state @ ("refused" | "failed" | "missing")) = file["state"].as_str() {
        look.push(text(
            &format!("declared.dashboard_{state}"),
            &[("file", plain(&file["file"]))],
        ));
    }
    for plan in list(&status["plans"]) {
        let last = &plan["last"];
        if let Some(WARNING | FAILED | INTERRUPTED | CANCELLED) = last["status"].as_str() {
            let name = names.plan_name(plan["id"].as_str().unwrap_or_default());
            let why = why(last).first().map_or_else(String::new, |why| format!(" ({why})"));
            look.push(format!("{name}: {}{why}: quickrest log {}", state(last), last["id"]));
        }
        // The last check, or restore test, of its repository or of a copy, that did not go well.
        for doubt in list(&plan["doubts"]) {
            let why = why(doubt).first().map_or_else(String::new, |why| format!(" ({why})"));
            look.push(format!(
                "{}: {}{why}: quickrest log {}",
                names.title(doubt),
                state(doubt),
                doubt["id"]
            ));
        }
        for copy in list(&plan["copies"]).iter().filter(|copy| copy["behind"] == true) {
            look.push(copy_behind(plan, copy, &status["disks"], names));
        }
    }
    let undelivered = &status["undelivered"];
    if undelivered.is_object() {
        let params = [("time", when(&undelivered["since"])), ("error", plain(&undelivered["text"]))];
        look.push(text("notify.undelivered", &params));
    }
    // Brought back without its key: nothing can be backed up there, nor read.
    for repo in list(&names.config["repos"]) {
        if names.key_missing(repo["id"].as_str().unwrap_or_default()) {
            let what = format!("{}: {}", plain(&repo["name"]), text("error.own_key_missing", &[]));
            look.push(format!("{what} quickrest change-key PLAN --new @FILE"));
        }
    }
    if names.config["settings"]["global_key_set"] == false {
        look.push(text("help.global_key_first", &[]));
    } else if !list(&names.config["repos"]).is_empty() {
        match status["recovery_kit"]["state"].as_str() {
            Some("outdated") => look.push(text("kit.outdated", &[])),
            Some("unsaved") => look.push(text("kit.unsaved", &[])),
            _ => {}
        }
    }
    let update = &status["update"];
    if update["newer"] == true {
        let latest = &update["latest"]["version"];
        look.push(text(
            "update.out",
            &[("version", plain(latest)), ("current", plain(&update["current"]))],
        ));
    }
    look
}

/// A copy of a plan that is behind, in words; disks are those that the storages are on, plugged in or not.
fn copy_behind(plan: &Value, copy: &Value, disks: &Value, names: &Names) -> String {
    let id = plain(&copy["repo"]);
    let all = names.copies(plan["id"].as_str().unwrap_or_default());
    let (_, storage, name) = all.into_iter().find(|(repo, ..)| *repo == id).unwrap_or_default();
    let (key, time) = if copy["has"].is_number() {
        ("copy.behind", &copy["has"])
    } else {
        ("copy.behind_none", &copy["lacks"])
    };
    let mut said = format!(
        "{}: {}",
        names.plan_name(plan["id"].as_str().unwrap_or_default()),
        text(key, &[("name", clean(&name)), ("time", when(time))])
    );
    if disks[storage.as_str()]["present"] == false {
        let starts = list(&names.config["storages"])
            .iter()
            .any(|one| one["id"] == storage.as_str() && one["on_plug"] == true);
        let how = if starts { "copy.plug_in_starts" } else { "copy.plug_in" };
        let _ = write!(said, " {}", text(how, &[]));
    }
    said
}

/// The checks made at the start in words, but for the quiet ones unless all are asked for.
fn checks(checks: &Value, all: bool) -> Vec<String> {
    list(checks)
        .iter()
        .filter(|check| all || check["quiet"] != true)
        .map(check_text)
        .collect()
}

/// A check in words, as the page says it.
pub fn check_text(check: &Value) -> String {
    text_of(
        &format!("check.{}", check["code"].as_str().unwrap_or_default()),
        &check["params"],
    )
}

/// The health of the install, as the page's System tab: what is installed, the machine, the room
/// on the disks, and what is not as it should be.
pub fn system(system: &Value) -> String {
    let word = |key: &str| text(&format!("system.{key}"), &[]);
    let program = |name: &str| {
        system[name]
            .as_str()
            .map_or_else(|| text("system.missing", &[("name", name.into())]), str::to_string)
    };
    let zone = match (system["zone"]["name"].as_str(), system["zone"]["offset"].as_str()) {
        (Some(name), Some(offset)) => format!("{name} (UTC{offset})"),
        (None, Some(offset)) => format!("UTC{offset}"),
        _ => NOTHING.into(),
    };
    #[allow(clippy::cast_precision_loss)]
    let now = jiff::Timestamp::now().as_second() as f64;
    let mut shown = format!(
        "QuickRest {} on {}\n",
        plain(&system["version"]),
        clean(&plain(&system["host"]))
    );
    shown.push_str(&facts(&[
        ("Restic".into(), program("restic")),
        ("Rclone".into(), program("rclone")),
        (word("zone"), zone),
        (
            word("uptime"),
            system["started"]
                .as_f64()
                .map_or_else(|| NOTHING.into(), |at| duration(now - at)),
        ),
        (
            word("root"),
            text(if system["root"] == true { "value.yes" } else { "value.no" }, &[]),
        ),
        (word("history_size"), size(&system["history_size"])),
    ]));
    if !system["proxy"].is_null() {
        shown.push_str(&facts(&[(word("proxy"), proxy(&system["proxy"]))]));
    }
    let mut rows = Vec::new();
    for disk in list(&system["disks"]) {
        let (free, total) = (disk["free"].as_f64().unwrap_or(0.0), disk["total"].as_f64().unwrap_or(0.0));
        let used = if total > 0.0 { (total - free) / total } else { 0.0 };
        let silent = disk["silent"] == true;
        let room = if silent {
            [NOTHING; 3].map(String::from)
        } else {
            [size(&disk["free"]), size(&disk["total"]), format!("{}%", whole(used * 100.0))]
        };
        // The room is the disk's: said once, beside the first of its folders.
        for (at, folder) in list(&disk["folders"]).iter().enumerate() {
            let mut row = if at == 0 { room.to_vec() } else { vec![String::new(); 3] };
            row.push(word(&format!("use_{}", folder["use"].as_str().unwrap_or_default())));
            let path = plain(&folder["path"]);
            row.push(if silent {
                format!("{path} ({})", word("silent"))
            } else {
                path
            });
            rows.push(row);
        }
    }
    if !rows.is_empty() {
        let _ = write!(
            shown,
            "\n{}\n{}",
            word("space"),
            table(&[">FREE", ">OF", ">USED", "FOR", "FOLDER"], &rows)
        );
    }
    let mut look = checks(&system["checks"], true);
    if system["broken"] == true {
        look.insert(0, text("check.broken", &[]));
    }
    if look.is_empty() {
        let _ = writeln!(shown, "\n{}", word("checks_ok"));
    } else {
        shown.push_str(&looks(&look));
    }
    shown
}

/// The proxy that servers are reached through, and what is reached without; the page's proxyText.
fn proxy(told: &Value) -> String {
    let same = told["https"] == told["http"];
    let one = |key: &str| {
        let proxy = told[key].as_str()?.to_string();
        Some(text(&format!("system.proxy_{key}"), &[("proxy", proxy)]))
    };
    let ways: Vec<String> = if same {
        vec![plain(&told["https"])]
    } else {
        ["https", "http"].into_iter().filter_map(one).collect()
    };
    let straight = told["straight"].as_str().filter(|names| !names.is_empty());
    let but = straight.map(|names| text("system.proxy_straight", &[("names", names.into())]));
    ways.into_iter().chain(but).collect::<Vec<_>>().join(" · ")
}

/// What needs a look, as a list.
fn looks(look: &[String]) -> String {
    let mut shown = "\nTo look at\n".to_string();
    for line in look {
        let _ = writeln!(shown, "  - {}", clean(line));
    }
    shown
}

/// Lines of the service's log.
pub fn log_lines(lines: &[Value]) -> String {
    let mut shown = String::new();
    for line in lines {
        let _ = writeln!(
            shown,
            "{} [{}] {}",
            local_when(&line["time"], WHEN_LOGGED),
            clean(&plain(&line["source"])),
            clean(&plain(&line["text"]))
        );
    }
    shown
}

/// Lines of the extended log of an operation: when, who says it, how much it matters, what.
pub fn steps(lines: &[Value]) -> String {
    let mut shown = String::new();
    for line in lines {
        let at = line["at"].as_f64().and_then(|at| local_text(whole(at), WHEN_LOGGED));
        let _ = writeln!(
            shown,
            "{} {:<9} {:<7} {}",
            at.unwrap_or_else(|| NOTHING.into()),
            clean(&plain(&line["source"])),
            clean(&plain(&line["level"])),
            clean(&plain(&line["text"]))
        );
    }
    shown
}

/// What is scheduled in some days.
pub fn calendar(calendar: &Value, names: &Names, days: u32) -> String {
    let rows: Vec<Vec<String>> = list(&calendar["runs"])
        .iter()
        .map(|run| {
            vec![
                when(&run["at"]),
                kind(run),
                names.name("repos", run["repo"].as_str().unwrap_or_default()),
            ]
        })
        .collect();
    let mut shown = if rows.is_empty() {
        format!(
            "Nothing is scheduled in {}.\n",
            text("report.days", &[("count", days.to_string())])
        )
    } else {
        table(&["WHEN", "WHAT", "PLAN"], &rows)
    };
    if calendar["truncated"] == true {
        let _ = writeln!(shown, "{}", text("calendar.truncated", &[]));
    }
    shown
}

/// A test of a storage that went well: also of a folder that is not there yet.
pub fn test_went_well(tested: &Value) -> String {
    let new = tested["code"] == crate::api::IS_NEW;
    text(if new { "storage.test_new" } else { "storage.test_ok" }, &[])
}

/// Why a storage or a repository that was tested cannot be used now; None when it can.
pub fn test_failure(tested: &Value) -> Option<String> {
    if tested["waiting"] == "disk_absent" {
        return Some(text("disk.away_test", &[]));
    }
    let code = tested["code"].as_str().filter(|code| !code.is_empty()).unwrap_or("unknown");
    // What it said is told with it, when the service knows it.
    let told = |hint: &str| hint.starts_with(IN_THE_LOG) && tested["params"]["text"].is_string();
    let here = TEST_HINTS.iter().find(|(of, hint)| *of == code && !told(hint));
    let here = here.map_or_else(String::new, |(_, hint)| format!("\n{hint}"));
    (tested["state"] != "ok").then(|| {
        let why = problem_text(&serde_json::json!({"code": code, "params": tested["params"]}));
        format!("{why}{here}")
    })
}

/// How a hint begins that leads to the log.
const IN_THE_LOG: &str = "What it said: ";

/// What follows the page's words on a test that failed, by their code: how the command line does
/// what the page says to do there, and where to read why, when the words do not tell it.
const TEST_HINTS: [(&str, &str); 4] = [
    (
        "host_key_unknown",
        "Here: ssh-keyscan [-p PORT] HOST > FILE, compare what ssh-keygen -lf FILE says with the server's own, then\n\
         quickrest change-storage STORAGE options.host_keys=@FILE",
    ),
    (
        "cert_untrusted",
        "Here: the server's certificate, or that of the authority that signed it, in a file, then\n\
         quickrest change-storage STORAGE ca_cert=@FILE",
    ),
    ("rclone_failed", "What it said: quickrest log --source rclone"),
    ("restic_failed", "What it said: quickrest log --source restic"),
];

// ---------------------------
//   Report in words
// ---------------------------
/// The compliance report, as the page's: the whole, then each plan.
pub fn report(report: &Value) -> String {
    let word = |key: &str| text(&format!("report.{key}"), &[]);
    let totals = &report["totals"];
    let instance = Some(plain(&report["instance"])).filter(|name| !name.is_empty());
    let mut shown = format!("{}\n", text("report.title", &[("days", plain(&report["days"]))]));
    shown.push_str(&facts(&[
        (word("instance"), instance.unwrap_or_else(|| NOTHING.into())),
        (
            word("period"),
            format!("{} to {}", when(&report["from"]), when(&report["to"])),
        ),
        (word("plans"), plain(&totals["plans"])),
        (word("with_objective"), plain(&totals["with_objective"])),
        (word("meeting"), plain(&totals["meeting"])),
        (word("average"), share(&totals["average_percent"])),
    ]));
    for plan in list(&report["plans"]) {
        let paused = if plan["enabled"] == true { "" } else { ", paused" };
        let _ = writeln!(shown, "\n{}{paused}", clean(&plain(&plan["name"])));
        let hours = plan["rpo_hours"].as_i64().unwrap_or(0);
        let mut pairs = vec![(word("objective"), objective(hours, &plan["met"]))];
        if hours > 0 {
            pairs.push((word("within"), share(&plan["percent"])));
            pairs.push((word("breaches"), plain(&plan["breaches"])));
        }
        pairs.extend([
            (
                word("worst_gap"),
                plan["worst_gap"].as_f64().map_or_else(|| NOTHING.into(), duration),
            ),
            (
                word("last_point"),
                if plan["last_point"].is_number() {
                    when(&plan["last_point"])
                } else {
                    text("plan.never_run", &[])
                },
            ),
            (word("backups"), runs(&plan["backups"])),
            (word("restore_tests"), runs(&plan["restore_tests"])),
            (word("checks"), runs(&plan["checks"])),
            (word("protection"), copies(list(&plan["copies"]))),
            (
                text("plan.retention", &[]),
                retention(&plan["retention"], plan["forget"] == true),
            ),
        ]);
        shown.push_str(&facts(&pairs));
    }
    shown
}

/// A share in percent, with one decimal below 100.
fn share(value: &Value) -> String {
    value.as_f64().map_or_else(
        || NOTHING.into(),
        |share| {
            let share = if share >= 99.95 { 100.0 } else { share };
            let shown = format!("{share:.1}");
            format!("{}%", shown.strip_suffix(".0").unwrap_or(&shown))
        },
    )
}

/// An objective in hours, and whether it is met now.
fn objective(hours: i64, met: &Value) -> String {
    let (unit, count) = match hours {
        0 => return text("rpo.none", &[]),
        hours if hours % 168 == 0 => ("weeks", hours / 168),
        hours if hours % 24 == 0 => ("days", hours / 24),
        hours => ("hours", hours),
    };
    let now = match met.as_bool() {
        Some(true) => "report.met",
        Some(false) => "report.missed",
        None => "report.not_measured",
    };
    let length = text(&format!("rpo.{unit}"), &[("count", count.to_string())]);
    format!("{length} ({})", text(now, &[]))
}

/// How many runs went well and how many failed, and when the last good one was if it is said.
fn runs(counts: &Value) -> String {
    let failed = counts["failed"].as_u64().unwrap_or(0);
    if failed == 0 && counts["good"].as_u64().unwrap_or(0) == 0 {
        return text("report.none_yet", &[]);
    }
    let mut parts = vec![plain(&counts["good"])];
    if failed > 0 {
        parts.push(text("report.failed_count", &[("count", failed.to_string())]));
    }
    if counts["last_good"].is_number() {
        parts.push(text("report.last_good", &[("time", when(&counts["last_good"]))]));
    }
    parts.join(", ")
}

/// The copies of a plan in words: how many, how many away from this machine, append-only.
fn copies(copies: &[Value]) -> String {
    let count = |what: &str| copies.iter().filter(|copy| copy[what] == true).count();
    let counted = |key: &str, count: usize| text(key, &[("count", count.to_string())]);
    let mut parts = vec![counted("report.copies", copies.len())];
    parts.push(match count("offsite") {
        0 => text("report.no_offsite", &[]),
        away => counted("report.offsite", away),
    });
    if count("append_only") > 0 {
        parts.push(counted("report.append_only", count("append_only")));
    }
    if count("behind") > 0 {
        parts.push(counted("report.copies_behind", count("behind")));
    }
    parts.join(", ")
}

/// A retention in a few words.
fn retention(policy: &Value, forget: bool) -> String {
    let mut parts: Vec<String> = RETENTION_COUNTS
        .iter()
        .filter(|name| policy[**name].as_i64().is_some_and(|count| count > 0))
        .map(|name| text(&format!("retention.short_{name}"), &[("n", plain(&policy[*name]))]))
        .collect();
    if let Some(within) = policy["keep_within"].as_str().filter(|within| !within.is_empty()) {
        parts.push(text("retention.short_within", &[("within", within.into())]));
    }
    if !forget || parts.is_empty() {
        return text("retention.everything", &[]);
    }
    parts.join(", ")
}

// ---------------------------
//   Deletions in words
// ---------------------------
/// The IDs of the deletions that wait: not those of the snapshots somebody kept.
pub fn waiting(deletions: &Value) -> Vec<String> {
    list(&deletions["deletions"])
        .iter()
        .filter(|deletion| deletion["kept_by"].as_str().is_none_or(str::is_empty))
        .map(|deletion| plain(&deletion["id"]))
        .collect()
}

/// The delay before a deletion, and the deletions that wait.
pub fn deletions(deletions: &Value, names: &Names) -> String {
    let count = |unit: &str, count: i64| text(&format!("deletions.delay_{unit}"), &[("count", count.to_string())]);
    let delay = match deletions["delay"].as_i64().unwrap_or(0) {
        0 => text("deletions.delay_off", &[]),
        hours if hours % 24 == 0 => count("days", hours / 24),
        hours => count("hours", hours),
    };
    let mut shown = format!("{}: {delay}\n\n", text("deletions.delay", &[]));
    let rows: Vec<Vec<String>> = list(&deletions["deletions"])
        .iter()
        .map(|deletion| {
            vec![
                plain(&deletion["id"]),
                names.name("repos", deletion["repo"].as_str().unwrap_or_default()),
                short(&deletion["snapshot"]),
                match deletion["by"].as_str().unwrap_or_default() {
                    "retention" => text("deletions.by_retention", &[]),
                    by => by.to_string(),
                },
                match deletion["kept_by"].as_str().unwrap_or_default() {
                    "" => when(&deletion["due"]),
                    who => text("deletions.kept_by", &[("who", who.into())]),
                },
            ]
        })
        .collect();
    if rows.is_empty() {
        let _ = writeln!(shown, "{}", text("deletions.none", &[]));
    } else {
        shown.push_str(&table(&["ID", "PLAN", "SNAPSHOT", "ASKED BY", "DELETED AFTER"], &rows));
    }
    shown
}

// ---------------------------
//   Snapshots in words
// ---------------------------
/// The snapshots of the repository of a plan, and that some of them are not the plan's.
pub fn snapshots(snapshots: &Value, plan: &str) -> String {
    let rows: Vec<Vec<String>> = list(snapshots)
        .iter()
        .map(|snapshot| {
            let summary = &snapshot["summary"];
            vec![
                short(&snapshot["id"]),
                when_text(&snapshot["time"]),
                summary["total_files_processed"]
                    .as_u64()
                    .map_or_else(|| NOTHING.into(), |n| n.to_string()),
                size(&summary["total_bytes_processed"]),
                snapshot["host"].as_str().unwrap_or(NOTHING).to_string(),
                if snapshot["elsewhere"] == true {
                    text("snapshot.elsewhere", &[])
                } else if snapshot["pinned"] == true {
                    "pinned".into()
                } else if snapshot["before_restore"] == true {
                    text("snapshot.before_restore", &[])
                } else if snapshot["plan"] != plan {
                    text("snapshot.other", &[])
                } else {
                    String::new()
                },
            ]
        })
        .collect();
    if rows.is_empty() {
        return "No snapshot.\n".into();
    }
    let mut shown = table(&["ID", "MADE", ">FILES", ">SIZE", "HOST", ""], &rows);
    let foreign = list(snapshots).iter().filter(|snapshot| snapshot["plan"] != plan).count();
    if foreign > 0 {
        let count = foreign.to_string();
        let said = text("snapshot.foreign", &[("count", count.clone()), ("n", count)]);
        let _ = writeln!(shown, "{said} To make them the plan's: quickrest adopt PLAN");
    }
    shown
}

/// The snapshots whose files are damaged, by the first letters of their IDs, in words; None when there is none.
pub fn damaged(ids: &Value) -> Option<String> {
    let ids: Vec<&str> = list(ids).iter().filter_map(Value::as_str).collect();
    let count = ids.len().to_string();
    let said = || {
        text(
            "snapshot.damaged",
            &[("count", count.clone()), ("n", count), ("ids", ids.join(", "))],
        )
    };
    (!ids.is_empty()).then(|| errors::with_code(&said(), crate::restic::SNAPSHOT_DAMAGED))
}

/// The size, the time and the path of an entry: a folder has no size, and ends with a "/".
fn entry(item: &Value, name: &str) -> [String; 3] {
    let folder = item["type"] == "dir";
    [
        if folder { NOTHING.into() } else { size(&item["size"]) },
        when_text(&item["mtime"]),
        format!("{}{}", plain(&item[name]), if folder { "/" } else { "" }),
    ]
}

/// What is said under a list that is not whole.
const TRUNCATED: &str = "There is more than this: look for something narrower.\n";

/// The entries of a folder.
pub fn folder(folder: &Value) -> String {
    let rows: Vec<Vec<String>> = list(&folder["entries"])
        .iter()
        .map(|item| entry(item, "name").to_vec())
        .collect();
    let mut shown = if rows.is_empty() {
        "An empty folder.\n".into()
    } else {
        table(&[">SIZE", "CHANGED", "NAME"], &rows)
    };
    if folder["truncated"] == true {
        shown.push_str(TRUNCATED);
    }
    shown
}

/// What a search found, newest snapshot first.
pub fn found(found: &Value) -> String {
    let rows: Vec<Vec<String>> = list(&found["found"])
        .iter()
        .map(|item| {
            let [size, changed, path] = entry(item, "path");
            vec![short(&item["snapshot"]), size, changed, path]
        })
        .collect();
    let mut shown = if rows.is_empty() {
        "Nothing found.\n".into()
    } else {
        table(&["SNAPSHOT", ">SIZE", "CHANGED", "PATH"], &rows)
    };
    if found["truncated"] == true {
        shown.push_str(TRUNCATED);
    }
    shown
}

/// What changed from a snapshot to another: each path with restic's sign, then how much. The
/// list of the repository's snapshots says when the two were made.
pub fn diff(diff: &Value, snapshots: &Value, from: &str, to: &str) -> String {
    let named = |id: &str| {
        let made = list(snapshots)
            .iter()
            .find(|s| s["id"].as_str().is_some_and(|full| full.starts_with(id)))
            .map_or_else(String::new, |s| format!(" ({})", when_text(&s["time"])));
        format!("{}{made}", id.chars().take(SHORT_ID).collect::<String>())
    };
    let title = text("snapshot.diff_title", &[("from", named(from)), ("to", named(to))]);
    let mut shown = format!("{}\n", clean(&title));
    let changes = list(&diff["changes"]);
    for change in changes {
        let _ = writeln!(
            shown,
            "  {:<2} {}",
            clean(&plain(&change["modifier"])),
            clean(&plain(&change["path"]))
        );
    }
    if changes.is_empty() {
        let _ = writeln!(shown, "{}", text("snapshot.diff_none", &[]));
        return shown;
    }
    if diff["truncated"] == true {
        let _ = writeln!(shown, "{}", text("snapshot.diff_truncated", &[]));
    }
    let stats = &diff["stats"];
    let count = |value: &Value| value.as_u64().unwrap_or(0);
    let _ = writeln!(
        shown,
        "{} {}, {} {}, {} {}, {} {}",
        count(&stats["added"]["files"]),
        text("snapshot.diff_added", &[]),
        count(&stats["changed_files"]),
        text("snapshot.diff_changed", &[]),
        count(&stats["removed"]["files"]),
        text("snapshot.diff_removed", &[]),
        size(&stats["added"]["bytes"]),
        text("snapshot.diff_bytes", &[])
    );
    shown
}

/// What became of a plan that was paused or resumed ({plan, changed, next}), and when it runs next.
pub fn enabled(answer: &Value) -> String {
    let plan = &answer["plan"];
    let name = clean(plan["name"].as_str().unwrap_or_default());
    let on = plan["enabled"] == true;
    let done = match (answer["changed"] == true, on) {
        (true, true) => text("plan.resumed", &[("name", name)]),
        (true, false) => text("plan.paused", &[("name", name)]),
        (false, true) => format!("{name} was not paused."),
        (false, false) => format!("{name} is paused already."),
    };
    format!("{done} {}\n", runs_next(plan, &answer["next"]))
}

/// When a plan runs by itself.
fn runs_next(plan: &Value, next: &Value) -> String {
    if plan["schedule"].as_str().unwrap_or_default().is_empty() {
        "It has no schedule: it runs only when started.".to_string()
    } else if plan["enabled"] == true && next.is_null() {
        // A day that no calendar has, or a service that does not answer any more.
        "When it runs next is in quickrest status.".to_string()
    } else if plan["enabled"] == true {
        format!("Its next backup: {}.", when(next))
    } else {
        "Its schedule does not run until quickrest resume.".to_string()
    }
}

// ---------------------------
//   Plans and storages in words
// ---------------------------
/// The name of a plan or a storage.
pub fn name(one: &Value) -> String {
    plain(&one["name"])
}

/// A plan, a storage or the settings with their fields, as the commands take them (all, or those
/// that say something); then what is kept and not shown, and what is wrong in it.
pub fn one(kind: Kind, document: &Value, names: &Names, all: bool) -> String {
    let mut shown = String::new();
    for line in fields::written(kind, document, names, all) {
        let _ = writeln!(shown, "{}", clean(&line));
    }
    let mut kept: Vec<String> = match kind {
        Kind::Plan => [("healthcheck_set", "healthcheck_url"), ("db_password_set", "db_password")]
            .iter()
            .filter(|(set, _)| document[*set] == true)
            .map(|(_, field)| (*field).to_string())
            .collect(),
        Kind::Storage => list(&document["secret_set"])
            .iter()
            .map(|secret| format!("secrets.{}", clean(&plain(secret))))
            .collect(),
        Kind::Settings => [("notify_set", "notify_url"), ("email_password_set", "email_password")]
            .iter()
            .filter(|(set, _)| document[*set] == true)
            .map(|(_, field)| (*field).to_string())
            .collect(),
    };
    if document["ca_cert"].as_str().is_some_and(|text| !text.is_empty()) {
        kept.push("ca_cert".into());
    }
    if !kept.is_empty() {
        let _ = writeln!(shown, "\nSet, and not shown: {}", kept.join(", "));
    }
    let keys = fields::fingerprints(document);
    if !keys.is_empty() {
        let _ = writeln!(shown, "\n{}:{}", text("hostkey.title", &[]), keys.concat());
    }
    for problem in list(&document["problems"]) {
        let _ = writeln!(shown, "\n! {}", clean(&problem_text(problem)));
    }
    if !all {
        let _ = writeln!(
            shown,
            "\nThe other fields are as in a new {}: --all shows them too.",
            kind.word()
        );
    }
    shown
}

/// What became of a plan or a storage just saved. changes: what differs in it, None for a new
/// one; of a new plan it says where its backups go and what it keeps. tested: a storage's test.
pub fn saved(kind: Kind, one: &Value, changes: Option<&[String]>, tested: &Value, next: &Value, names: &Names) -> String {
    let name = clean(&name(one));
    let mut told = String::new();
    for change in changes.unwrap_or_default() {
        let _ = writeln!(told, "{change}");
    }
    match changes {
        Some([]) => return format!("{name} is so already: nothing changed.\n"),
        Some(_) => {
            let _ = write!(told, "{name} is changed.");
        }
        None if kind == Kind::Storage => {
            let _ = write!(told, "{name} is made.");
        }
        None => {
            let _ = write!(
                told,
                "{name} is made: {}. It keeps {}.",
                place(one, names),
                retention(&one["retention"], one["forget"] == true)
            );
        }
    }
    match kind {
        Kind::Plan => {
            let _ = write!(told, " {}", runs_next(one, next));
        }
        Kind::Storage if tested["waiting"] == "disk_absent" => {
            let _ = write!(told, " {}", text("disk.away_test", &[]));
        }
        Kind::Storage if tested["state"] == "ok" => {
            let _ = write!(told, " {}", test_went_well(tested));
        }
        Kind::Storage | Kind::Settings => {}
    }
    told.push('\n');
    told
}

/// Why a plan or a storage was not saved, and what to do about it from here.
pub fn not_saved(data: &Value, names: &Names) -> String {
    let mut why = error_text(data);
    let problems = list(&data["problems"]);
    let any = |code: &str| problems.iter().any(|problem| problem["code"] == code);
    // Which folder, and those that root opened: the page shows them where one is chosen.
    for path in problems.iter().filter_map(|problem| problem["params"]["path"].as_str()) {
        let _ = write!(why, "\n  {}", clean(path));
    }
    for (variable, roots, how, there) in [
        ("BACKUP_ROOTS", "backup", "", any("path_outside_roots")),
        ("REPO_ROOTS", "repo", " --storage", why.contains("REPO_ROOTS")),
    ] {
        if there {
            let open: Vec<String> = list(&names.config["roots"][roots]).iter().map(plain).collect();
            let open = if open.is_empty() {
                "not set".to_string()
            } else {
                clean(&open.join(":"))
            };
            let _ = write!(
                why,
                "\n{variable} is {open}. To let a folder in: quickrest allow{how} --restart FOLDER"
            );
        }
    }
    if any("global_key_unset") {
        why.push_str(GLOBAL_KEY_HINT);
    }
    why
}

/// What became of the settings just saved. sending: what was written is about the notifications.
pub fn settings_saved(changes: &[String], sending: bool) -> String {
    if changes.is_empty() {
        return "The settings are so already: nothing changed.\n".into();
    }
    let more = if sending {
        " To try the notifications: quickrest test-notification"
    } else {
        ""
    };
    format!("{}\nThe settings are changed.{more}\n", changes.join("\n"))
}

/// Why the settings were not saved, and what to do about it from here.
pub fn settings_not_saved(data: &Value) -> String {
    error_text(data)
}

/// How to set the key of the backups, where there is none.
const GLOBAL_KEY_HINT: &str = "\nThe backups are encrypted with it. To make one: quickrest change-key. To give yours, without a password,\n\
    a file with two lines, version: 1 and global_key: YOURS: quickrest config apply FILE";

/// What is said to who makes a plan and does not say where, with more than one storage or none.
pub fn which_storage(names: &Names) -> String {
    let all = names.list("storages");
    if all.is_empty() {
        return "there is no storage yet, for the plan to go on: quickrest add-storage makes one".into();
    }
    let mut why = "which storage? storage=NAME, one of:".to_string();
    for (id, name) in all {
        let _ = write!(why, "\n  {id}  {}", clean(&name));
    }
    why
}

/// What is said to who makes a plan on a storage where the first folder is a bucket, a container or a
/// share, and does not say which: how to (field), and those there are when the storage shows them.
pub fn which_first(what: &str, storage: &str, field: &str, own: &str, there: &[String]) -> String {
    let word = fields::quoted(&format!("{field}my-{what}/{own}"));
    let mut why = format!(
        "on {} the first folder is the {what}, which has to be there already: {word}",
        clean(storage)
    );
    for (n, name) in there.iter().enumerate() {
        let _ = write!(why, "{}{}", if n == 0 { "\nIt has: " } else { ", " }, clean(name));
    }
    why
}

/// The names of the plans that use a storage: for their repository, a copy, or the files to back up.
pub fn users(storage: &str, names: &Names) -> Vec<String> {
    let uses = |plan: &&Value| {
        plan["storage"] == storage
            || plan["source"] == storage
            || list(&plan["replicas"]).iter().any(|copy| copy["storage"] == storage)
    };
    list(&names.config["plans"])
        .iter()
        .filter(uses)
        .map(|plan| clean(&name(plan)))
        .collect()
}

/// Where a plan, or a copy of it, has its repository.
fn place(at: &Value, names: &Names) -> String {
    let storage = names.name("storages", &plain(&at["storage"]));
    format!("on {}, in {}", clean(&storage), clean(&plain(&at["path"])))
}

/// What comes of a change of a plan, a line each: where the backups made until now stay, which folders no backup will
/// have, what becomes of a copy. before is the plan as it was.
pub fn comes_of(before: &Value, now: &Value, names: &Names) -> Vec<String> {
    let moved = ["storage", "path"].iter().any(|field| before[*field] != now[*field]);
    let stay = moved.then(|| left_behind(before, names));
    let folders = no_more(before, now, names);
    stay.into_iter()
        .chain(folders)
        .chain(copies_left(before, now, names))
        .collect()
}

/// What is said of a plan whose repository is somewhere else from now on; before is the plan as
/// it was.
fn left_behind(before: &Value, names: &Names) -> String {
    format!("The backups made until now stay {}.", place(before, names))
}

/// What is said of each copy that a plan has no more: where what was copied stays, and that its key goes out of the
/// recovery kit when it is its own. One that is the plan's repository now is no loss.
fn copies_left(before: &Value, now: &Value, names: &Names) -> Vec<String> {
    let there = |at: &Value| (plain(&at["storage"]), plain(&at["path"]));
    let still = list(&now["replicas"]);
    let gone = |copy: &&Value| still.iter().all(|one| one["id"] != copy["id"]) && there(copy) != there(now);
    let words = |copy: &Value| {
        let storage = names.name("storages", &plain(&copy["storage"]));
        let at = format!("{} / {}", clean(&storage), clean(&plain(&copy["path"])));
        format!(
            "! {}{}",
            text("changes.copy_gone", &[("where", at)]),
            key_goes([copy].into_iter())
        )
    };
    list(&before["replicas"]).iter().filter(gone).map(words).collect()
}

/// That the keys of repositories that no plan has any more go out of the recovery kit, when one of them has its own; the
/// global one stays.
pub fn key_goes<'a>(mut repositories: impl Iterator<Item = &'a Value>) -> String {
    if repositories.any(|one| one["own_key"] == true) {
        format!(" {}", text("key.goes", &[]))
    } else {
        String::new()
    }
}

/// The folders named when the snapshots of others become a plan's (adopted): the rest are counted.
const FOLDERS_NAMED: usize = 5;

/// What is said before the snapshots that a plan did not make become its own: which folders of theirs it does not back
/// up, since no backup has them any more once the retention took the older ones away, as the page says (adoptMeans in
/// web/views/plan.js). snapshots: every one of the repository, the newest first.
pub fn adopted(plan: &str, snapshots: &Value, names: &Names) -> Option<String> {
    let plan = list(&names.config["plans"]).iter().find(|one| one["id"] == plan)?;
    if retention(&plan["retention"], plan["forget"] == true) == text("retention.everything", &[]) {
        return None;
    }
    let folders = |one: &Value| -> Vec<String> { list(&one["paths"]).iter().map(plain).collect() };
    let of_plan = |one: &&Value| one["plan"] == plan["id"];
    let (own, others): (Vec<&Value>, Vec<&Value>) = list(snapshots).iter().partition(of_plan);
    // What the plan backs up is what its own last one has; before the first, what it says.
    let still = folders(own.first().copied().unwrap_or(plan));
    let mut lost: Vec<String> = others
        .into_iter()
        .flat_map(folders)
        .filter(|path| !within(path, &still))
        .collect();
    lost.sort_unstable();
    lost.dedup();
    let more = lost.len().saturating_sub(FOLDERS_NAMED);
    lost.truncate(FOLDERS_NAMED);
    if lost.is_empty() {
        return None;
    }
    let mut shown = clean(&lost.join(", "));
    if more > 0 {
        let _ = write!(shown, " {}", text("plan.and_more", &[("count", more.to_string())]));
    }
    Some(text("snapshot.adopt_folders", &[("folders", shown)]))
}

/// What is said of a plan that does not back up some folder any more, or other things than before: the retention counts
/// the snapshots that have it together with the new ones, as the page says before it saves (sourceMeans in
/// web/changes.js). before is the plan as it was; None when it leaves nothing out.
fn no_more(before: &Value, now: &Value, names: &Names) -> Option<String> {
    let paths = |plan: &Value| -> Vec<String> { list(&plan["paths"]).iter().map(plain).collect() };
    let still = paths(now);
    let gone: Vec<String> = paths(before).into_iter().filter(|path| !within(path, &still)).collect();
    let differs = |fields: &[&str]| fields.iter().any(|field| before[*field] != now[*field]);
    let everything = text("retention.everything", &[]);
    let stay = retention(&now["retention"], now["forget"] == true) == everything
        || names.config["protect"] == true
        || differs(&["storage", "path"]);
    let after = if stay { "stay" } else { "go" };
    if !gone.is_empty() {
        let words = text(&format!("changes.folders_gone_{after}"), &[]);
        return Some(format!("! {}: {words}", clean(&gone.join(", "))));
    }
    // From a folder of a storage or from a database, to something else.
    let other = paths(before).is_empty() && differs(&["paths", "source", "source_path", "database"]);
    other.then(|| format!("! {}", text(&format!("changes.other_source_{after}"), &[])))
}

/// What is said once a copy took the place of the repository of a plan: where the plan backs up from now
/// on, and what becomes of the repository of before, which stays as a copy or not.
pub fn copy_used(plan: &Value, before: &Value, stays: bool, names: &Names) -> String {
    let what = if stays {
        "stays as its copy"
    } else {
        "is left as it is, out of the plan"
    };
    format!(
        "From now on {} backs up {}, with every snapshot that was copied there.\nThe repository of before, {}, {what}.\n",
        clean(&name(plan)),
        place(plan, names),
        place(before, names),
    )
}

/// What stays when a plan or a storage is deleted.
pub fn stays(kind: Kind, document: &Value, names: &Names) -> String {
    if kind == Kind::Storage {
        return "What is in it stays.".into();
    }
    let all = || std::iter::once(document).chain(list(&document["replicas"]));
    let places: Vec<String> = all().map(|at| place(at, names)).collect();
    format!("Its backups stay {}.{}", places.join("; "), key_goes(all()))
}

/// The changes a file of configuration as code made, one a line; "" when it was not all applied.
pub fn declared_changes(status: &Value) -> String {
    let mut text = String::new();
    for change in list(&status["changes"]).iter().filter(|_| status["state"] == "applied") {
        let _ = writeln!(text, "{}", clean(&plain(change)));
    }
    text
}

/// The storages and repositories of a file just applied that cannot be used now, one a line with
/// the reason; "" for none. What to do for a repository that could not be made is said after them.
pub fn declared_failing(status: &Value) -> String {
    let mut text = String::new();
    let failing = list(&status["failing"]);
    for one in failing {
        text.push_str(&unusable(&plain(&one["name"]), &one["tested"]));
    }
    if failing.iter().any(|one| one["kind"] == "repo") {
        text.push_str(CREATE_LATER);
    }
    text
}

/// What to do for a repository that could not be made.
pub const CREATE_LATER: &str = "Once a plan's storage can be used, this makes its repository: quickrest test PLAN --create\n";

/// A storage or a repository that cannot be used now, with the reason.
pub fn unusable(name: &str, tested: &Value) -> String {
    format!("! {}: {}\n", clean(name), test_failure(tested).unwrap_or_default())
}

/// What came of a file of configuration as code: whether it is in force, else why not.
pub fn declared(status: &Value) -> String {
    let file = clean(status["file"].as_str().unwrap_or_default());
    let state = status["state"].as_str().unwrap_or_default();
    let why = |key: &str| {
        let problems = list(&status["problems"]).iter().map(|problem| clean(&plain(problem)));
        std::iter::once(text(key, &[("file", file.clone())]))
            .chain(problems)
            .collect::<Vec<_>>()
            .join("\n")
    };
    match state {
        "applied" => format!("{file} is applied."),
        "unchanged" => format!("{file} is in force already: nothing changed."),
        "missing" => why("declared.dashboard_missing"),
        "failed" => format!(
            "{}\nWhat is left of it: quickrest config check",
            why("declared.dashboard_failed")
        ),
        _ => why("declared.dashboard_refused"),
    }
}

/// What a restore would write, and whether there is room: "~" before what it replaces, "-" before
/// what it deletes.
pub fn preview(seen: &Value) -> String {
    let changes = list(&seen["changes"]);
    let mut shown = String::new();
    for change in changes.iter().take(PREVIEW_SHOWN) {
        let sign = match change["action"].as_str() {
            Some("replace") => '~',
            Some("delete") => '-',
            _ => ' ',
        };
        let _ = writeln!(shown, "{sign} {}", clean(&plain(&change["path"])));
    }
    if seen["truncated"] == true || changes.len() > PREVIEW_SHOWN {
        let most = changes.len().min(PREVIEW_SHOWN).to_string();
        let _ = writeln!(shown, "{}", text("restore.preview_more", &[("shown", most)]));
    }
    if seen["partial"] == true {
        let _ = writeln!(shown, "{}", text("restore.preview_partial", &[]));
    }
    for folder in list(&seen["spared"]) {
        let _ = writeln!(shown, "! {} {}", clean(&plain(folder)), text("restore.preview_spared", &[]));
    }
    for repo in list(&seen["untouched"]) {
        let _ = writeln!(shown, "! {} {}", clean(&plain(repo)), text("restore.preview_untouched", &[]));
    }
    // The folders above them are made too, and counted.
    let count = |key: &str| seen[key].as_u64().unwrap_or(0);
    let files = count("add") + count("replace") + count("delete");
    if files == 0 && seen["partial"] != true {
        let _ = writeln!(shown, "{}", text("restore.preview_nothing", &[]));
        return shown;
    }
    let (bytes, free) = (&seen["bytes"], &seen["free"]);
    let key = match (bytes.as_f64(), free.as_f64()) {
        (_, None) => "restore.preview_bytes",
        (Some(bytes), Some(free)) if bytes > free => "restore.preview_no_space",
        _ => "restore.preview_space",
    };
    let room = text(key, &[("size", size(bytes)), ("free", size(free))]);
    if count("replace") + count("delete") > 0 {
        let of = |key: &str| format!("{}: {}", text(&format!("restore.preview_{key}"), &[]), count(key));
        let _ = writeln!(shown, "{}. {room}", ["add", "replace", "delete", "same"].map(of).join(", "));
        return shown;
    }
    let _ = writeln!(shown, "Files and folders: {files}. {room}");
    shown
}

// ---------------------------
//   restore_name
// ---------------------------
/// The name of a restore's new folder when none is given: "restore-<plan>-<date>-<time>", as
/// the page proposes it, to the second so that two in the same minute do not meet.
pub fn restore_name(plan: &str) -> String {
    let mut slug = String::new();
    for c in plan.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug: String = slug.trim_matches('-').chars().take(SLUG_MAX).collect();
    let stamp = crate::clock::now().strftime("%Y%m%d-%H%M%S").to_string();
    let parts = ["restore", slug.trim_matches('-'), &stamp];
    parts
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

// ---------------------------
//   Dry run in words
// ---------------------------
/// How many are named of the folders on other disks, and of those that the system makes up, as in the page.
const LEFT_OUT_NAMED: [(&str, &str, usize); 2] = [("!", "other_disks", 10), (" ", "made_up", 5)];

/// What a backup of a plan would hold. keep: the words of the command that would save the
/// fields it was counted with, None when they are the plan's own.
pub fn dry_run(plan: &str, counted: &Value, keep: Option<&str>, names: &Names) -> String {
    let words = |key: &str, of: &Value| {
        let count = plain(&of["files"]);
        text(key, &[("count", count.clone()), ("n", count), ("size", size(&of["bytes"]))])
    };
    let cut = counted["truncated"] == true;
    let total = words(if cut { "dry_run.total_cut" } else { "dry_run.total" }, counted);
    let mut shown = format!("A backup of {}: {}\n", clean(plan), total);
    let folders = list(&counted["folders"]);
    if folders.len() > 1 {
        let each = |folder: &Value| (clean(&plain(&folder["path"])), words("dry_run.counted", folder));
        shown.push_str(&facts(&folders.iter().map(each).collect::<Vec<_>>()));
    }
    if cut {
        let _ = writeln!(shown, "! {}", text("dry_run.cut", &[]));
    }
    shown.push_str(&missing(counted));
    let silent: Vec<String> = list(&counted["silent"]).iter().map(|path| clean(&plain(path))).collect();
    if !silent.is_empty() {
        let _ = writeln!(shown, "! {}", text("dry_run.silent", &[("paths", silent.join(", "))]));
    }
    // As in the page: it may be empty for want of what should be mounted there. A link is told by itself.
    let linked: Vec<&Value> = list(&counted["links"]).iter().map(|link| &link["path"]).collect();
    let empty = |folder: &&Value| folder["files"] == 0 && !folder["inside"].is_string() && !linked.contains(&&folder["path"]);
    let hollow = folders.iter().filter(empty).map(|folder| clean(&plain(&folder["path"])));
    let hollow: Vec<String> = hollow.collect();
    if !cut && !hollow.is_empty() {
        let _ = writeln!(shown, "! {}", text("dry_run.no_files", &[("paths", hollow.join(", "))]));
    }
    shown.push_str(&links(counted));
    shown.push_str(&repositories(counted, names));
    for (mark, key, most) in LEFT_OUT_NAMED {
        let all = list(&counted[key]);
        let mut first: Vec<String> = all.iter().take(most).map(|path| clean(&plain(path))).collect();
        if all.len() > most {
            let more = all.len() - most;
            first.push(text("plan.and_more", &[("count", more.to_string())]));
        }
        if !first.is_empty() {
            let _ = writeln!(
                shown,
                "{mark} {}",
                text(&format!("dry_run.{key}"), &[("paths", first.join(", "))])
            );
        }
    }
    if counted["errors"].as_u64().is_some_and(|errors| errors > 0) {
        let errors = plain(&counted["errors"]);
        let _ = writeln!(
            shown,
            "! {}",
            text("dry_run.unreadable", &[("count", errors.clone()), ("n", errors)])
        );
        for one in list(&counted["unreadable"]) {
            let _ = writeln!(shown, "    {}: {}", clean(&plain(&one["item"])), clean(&plain(&one["error"])));
        }
    }
    if let Some(words) = keep {
        let _ = writeln!(shown, "Nothing was saved. To keep it so: quickrest change-plan {words}");
    }
    shown
}

/// The folders of a plan that are links, of a dry run or of a plan just saved: a line each.
pub fn links(told: &Value) -> String {
    let mut shown = String::new();
    for link in list(&told["links"]) {
        let [path, to] = ["path", "to"].map(|key| clean(&plain(&link[key])));
        let _ = writeln!(shown, "! {}", text("dry_run.link", &[("path", path), ("to", to)]));
    }
    shown
}

/// The folders of a plan that are not there, of a dry run or of a plan just saved; "" when all of them are.
pub fn missing(told: &Value) -> String {
    let missing = list(&told["missing"]);
    if missing.is_empty() {
        return String::new();
    }
    let paths = clean(&missing.iter().map(plain).collect::<Vec<_>>().join(", "));
    format!("! {}\n", text("dry_run.missing", &[("paths", paths)]))
}

/// The repositories among the files of a plan, of a dry run: its own, which is left out, and those of other
/// plans, which are backed up once more.
fn repositories(told: &Value, names: &Names) -> String {
    let mut shown = String::new();
    for repo in list(&told["repositories"]) {
        let path = clean(&plain(&repo["path"]));
        let _ = if repo["left_out"] == true {
            writeln!(shown, "  {}", text("held.own", &[("paths", path)]))
        } else {
            let of = clean(&names.plan_name(repo["plan"].as_str().unwrap_or_default()));
            writeln!(shown, "! {} ({path})", text("held.others", &[("names", of)]))
        };
    }
    shown
}

// ---------------------------
//   Copies of the state in words
// ---------------------------
/// The copies of QuickRest's own state on this machine, newest first.
pub fn state_copies(copies: &Value) -> String {
    let word = |key: &str| text(&format!("selfbackup.{key}"), &[]);
    let rows: Vec<Vec<String>> = list(&copies["copies"])
        .iter()
        .map(|copy| {
            let count = |key: &str| text(&format!("count.{key}"), &[("count", plain(&copy[key]))]);
            let history = if copy["history"] == true {
                format!(", {}", word("copy_history"))
            } else {
                String::new()
            };
            let (why, holds) = match copy["error"].as_str() {
                Some(code) => (error_words(code, &Value::Null), NOTHING.to_string()),
                None => (
                    word(&format!("reason_{}", plain(&copy["reason"]))),
                    format!("{}, {}{history}", count("plans"), count("storages")),
                ),
            };
            vec![plain(&copy["name"]), when(&copy["created"]), why, holds, size(&copy["size"])]
        })
        .collect();
    if rows.is_empty() {
        return format!("{}\n", word("no_copies"));
    }
    let shown = table(&["NAME", "MADE", "WHY", "HOLDS", ">SIZE"], &rows);
    format!("{shown}\n{} {}\n", word("copies_where"), clean(&plain(&copies["dir"])))
}

/// A copy of the state just made, and where it is when that is known.
pub fn state_copied(made: &Value, copies: &Value) -> String {
    let name = clean(&plain(&made["name"]));
    match copies["dir"].as_str() {
        Some(dir) => format!("Copy made: {name}, in {}\n", clean(dir)),
        None => format!("Copy made: {name}\n"),
    }
}

// ---------------------------
//   Coming back in, in words
// ---------------------------
/// What is said of the new password of the main account; made: the one made here, shown this once.
pub fn password_reset(done: &Value, made: Option<&str>) -> String {
    let name = clean(&plain(&done["username"]));
    let mut told = match made {
        Some(made) => format!(
            "The new password of {name}: {made}\nIt is shown this once. Log in with it, then change it in Settings, Security.\n"
        ),
        None => format!("The password of {name} is changed.\n"),
    };
    if done["second_factor"] == true {
        told.push_str("The code of the second factor is still asked. Without the phone: quickrest reset-2fa\n");
    }
    if done["local_login"] == false {
        told.push_str(
            "Passwords do not log in here now, only single sign-on does. To let them in, set WEBUI_LOCAL_LOGIN=true\n\
             (in /etc/quickrest/env, or for the container) and restart QuickRest.\n",
        );
    }
    told
}

/// What is said where the first setup was not done.
pub const NO_ACCOUNT: &str =
    "there is no account yet: open the page and enter the setup code, which quickrest log --source gateway shows";

/// Why the main account was not let back in.
pub fn not_recovered(data: &Value) -> String {
    match data["error"].as_str() {
        Some("auth_from_env") => {
            "the main account is set by WEBUI_USERNAME and WEBUI_PASSWORD (in /etc/quickrest/env, or for the \
             container): change them there, then restart QuickRest"
                .into()
        }
        Some("setup_required") => NO_ACCOUNT.into(),
        _ => error_text(data),
    }
}

// ---------------------------
//   What needed a password, in words
// ---------------------------
/// Why a person was not let through: wrong, not an admin, or waiting for another one.
pub fn not_let_through(data: &Value) -> String {
    let why = error_text(data);
    if data["error"] != "approval_pending" {
        return why;
    }
    format!(
        "{why} It is request {}. Once it is approved, give the same command again within an hour.",
        clean(&plain(&data["approval"]["id"]))
    )
}

/// Snapshots whose deletion waits.
pub fn delayed(data: &Value) -> String {
    match data["delayed"].as_u64() {
        Some(0) => "They wait to be deleted already: quickrest deletions\n".into(),
        Some(count) => format!(
            "{count} will be deleted after {}. To keep them until then: quickrest keep. Those that wait: quickrest deletions\n",
            when(&data["due"])
        ),
        None => String::new(),
    }
}

/// What a change of keys does, and the line that does it. words: the plan, as it was written.
pub fn key_change(repo: Option<&str>, names: &Names, words: &[String]) -> String {
    let (what, plan) = match repo {
        Some(repo) => (
            format!(
                "this changes the key of the repository {:?}.",
                clean(&names.name("repos", repo))
            ),
            words
                .first()
                .map(|word| format!(" {}", fields::quoted(word)))
                .unwrap_or_default(),
        ),
        None => (text("key.change_danger", &[]), String::new()),
    };
    format!("{what}\nTo do it: quickrest change-key{plan} --yes, with the other options as they are")
}

/// What is said before snapshots of a repository are deleted, when its plan has the same backups in others.
pub fn deleted_here_alone(names: &Names, repo: &str) -> Option<String> {
    let repos = list(&names.config["repos"]);
    let plan = &repos.iter().find(|one| one["id"] == repo)?["plan"];
    let others = repos.iter().filter(|one| one["plan"] == *plan && one["id"] != repo);
    let others: Vec<String> = others.map(|one| clean(&plain(&one["name"]))).collect();
    if others.is_empty() {
        return None;
    }
    Some(if plan == repo {
        text("snapshot.forget_copies", &[("names", others.join(", "))])
    } else {
        let main = clean(&names.name("repos", plan.as_str().unwrap_or_default()));
        text("snapshot.forget_from_copy", &[("name", main)])
    })
}

/// What became of a change of keys: the new one when it was made, and each repository. entered: of one
/// that was not here, and was given.
pub fn key_changed(report: &Value, names: &Names, entered: bool) -> String {
    if report["running"] == true {
        return "It takes long, and goes on: quickrest operations shows when it ends. Then save the recovery kit again.\n"
            .into();
    }
    let mut told = String::new();
    if let Some(key) = report["key"].as_str() {
        let _ = writeln!(told, "The new key: {}\n{}", clean(key), text("key.keep_it", &[]));
    }
    for one in list(&report["repos"]) {
        let name = clean(&names.name("repos", &plain(&one["repo"])));
        let code = one["code"].as_str().unwrap_or_default();
        let why = |code: &str| error_words(code, &Value::Null);
        let _ = match (one["ok"] == true, code) {
            (true, "") if entered => writeln!(told, "{}", text("key.entered", &[("name", name)])),
            (true, "") => writeln!(told, "  {name}: changed"),
            (true, code) => writeln!(told, "! {name}: {}", why(code)),
            (false, code) if entered => writeln!(told, "! {name}: {}", why(code)),
            (false, code) => writeln!(told, "! {name}: it keeps the key it had. {}", why(code)),
        };
    }
    // None, when there was no repository to change: the key was set all the same.
    let mut changed = list(&report["repos"]).iter();
    if changed.len() == 0 || changed.any(|one| one["ok"] == true) {
        told.push_str("Save the recovery kit, which holds it: quickrest recovery-kit FILE\n");
    }
    told
}

/// What came back with a state brought in.
pub fn brought_back(done: &Value) -> String {
    let count = |key: &str| text(&format!("count.{key}"), &[("count", plain(&done[key]))]);
    let params = [
        ("plans", count("plans")),
        ("storages", count("storages")),
        ("before", clean(&plain(&done["before"]))),
    ];
    let key = if done["before"].is_string() {
        "selfbackup.brought_back"
    } else {
        "selfbackup.brought_back_broken"
    };
    format!("{}\n", text(key, &params))
}

/// What came back with a configuration found in a repository, where it was, and what is still to do.
pub fn recovered(done: &Value, names: &Names, paused: bool) -> String {
    if done["running"] == true {
        return "It takes long, and goes on: quickrest plans lists the plans once they are back, and quickrest log says what \
                came of it.\n"
            .into();
    }
    let count = |key: &str| text(&format!("count.{key}"), &[("count", plain(&done[key]))]);
    let from = &done["from"];
    let params = [
        ("host", clean(&plain(&from["host"]))),
        ("time", when_text(&from["time"])),
        ("storage", clean(&plain(&from["storage"]))),
        ("path", clean(&plain(&from["path"]))),
    ];
    let mut told = format!(
        "{}\n{}\n",
        text(
            "bring_back.done",
            &[("plans", count("plans")), ("storages", count("storages"))]
        ),
        text("bring_back.from", &params)
    );
    for repo in list(&done["own_keys_missing"]) {
        let id = plain(repo);
        let _ = writeln!(
            told,
            "! {}: its own key is not here. With it, from the recovery kit: quickrest change-key {} --new @FILE",
            clean(&names.name("repos", &id)),
            names.words_of(&id)
        );
    }
    for problem in list(&done["problems"]) {
        let _ = writeln!(told, "! {}", problem_text(problem));
    }
    let unread = list(&done["unread"]);
    if !unread.is_empty() {
        let _ = writeln!(told, "! {}", text("bring_back.unread", &[]));
        for problem in unread {
            let _ = writeln!(told, "  {}", problem_text(problem));
        }
    }
    told.push_str(&not_allowed(names));
    told.push_str(&hooks_missing(names));
    told.push_str(if paused {
        "The schedules are off. When the files are back: quickrest resume PLAN\n"
    } else {
        "The schedules are on: bring the files back before the next backup (quickrest calendar), or quickrest pause PLAN.\n"
    });
    told
}

/// The folders of plans and of storages that root does not let QuickRest use on this machine, a line for each of the two
/// with the command that does; "" for none. What may be used is a setting of the machine, and no part of a configuration
/// that comes back.
pub fn not_allowed(names: &Names) -> String {
    let closed = |kind: &str, code: &str| -> BTreeSet<String> {
        let folder = |one: &Value, problem: &Value| match problem["params"]["path"].as_str() {
            Some(path) => path.to_string(),
            None => plain(&one["location"]),
        };
        let all = list(&names.config[kind]).iter();
        let of = all.flat_map(|one| list(&one["problems"]).iter().map(move |problem| (one, problem)));
        of.filter(|(_, problem)| problem["code"] == code)
            .map(|(one, problem)| folder(one, problem))
            .collect()
    };
    let mut told = String::new();
    for (folders, what, how) in [
        (closed("plans", "path_outside_roots"), "back up", ""),
        (closed("storages", "repo_outside_roots"), "keep backups in", " --storage"),
    ] {
        if !folders.is_empty() {
            let words: Vec<String> = folders.iter().map(|folder| clean(&fields::quoted(folder))).collect();
            let _ = writeln!(
                told,
                "! On this machine QuickRest may not {what} {}. To let it: {LET_IN}{how} {}",
                words.join(", "),
                words.join(" ")
            );
        }
    }
    told
}

/// The hooks that plans run and that are not on this machine, a line with where they go; "" for none. They are programs of
/// root's, and no part of a configuration that comes back.
pub fn hooks_missing(names: &Names) -> String {
    let problems = list(&names.config["plans"]).iter().flat_map(|plan| list(&plan["problems"]));
    let missing = problems.filter(|problem| problem["code"] == "hook_unknown");
    let hooks: BTreeSet<String> = missing.map(|problem| clean(&plain(&problem["params"]["hook"]))).collect();
    if hooks.is_empty() {
        return String::new();
    }
    format!(
        "! These hooks are not on this machine, and the plans that run them fail without: {}. Put them in the hooks folder, \
         /var/lib/quickrest/hooks with a package.\n",
        hooks.into_iter().collect::<Vec<_>>().join(", ")
    )
}

// ---------------------------
//   People and tokens in words
// ---------------------------
/// The roles of a list, as they are written.
fn roles(of: &Value) -> String {
    list(of).iter().map(plain).collect::<Vec<_>>().join(", ")
}

/// Who logs in.
pub fn people(found: &Value) -> String {
    let yes = |on: &Value| if *on == true { "yes" } else { "no" }.to_string();
    let owner = &found["owner"];
    let mut rows = vec![vec![
        plain(&owner["name"]),
        "admin (main account)".into(),
        yes(&owner["totp"]),
        NOTHING.into(),
    ]];
    rows.extend(list(&found["users"]).iter().map(|one| {
        vec![
            plain(&one["name"]),
            roles(&one["roles"]),
            yes(&one["totp"]),
            when(&one["created"]),
        ]
    }));
    let mut shown = table(&["NAME", "ROLES", "2FA", "ADDED"], &rows);
    if found["broken"] == true {
        let _ = writeln!(shown, "\n! {}", text("people.broken", &[]));
    }
    if found["local_login"] == false {
        let _ = writeln!(shown, "\n! {}", text("error.local_login_off", &[]));
    }
    shown
}

/// The API tokens.
pub fn tokens(found: &Value, names: &Names) -> String {
    let rows: Vec<Vec<String>> = list(&found["tokens"])
        .iter()
        .map(|one| {
            let plans = match one["plans"].as_array() {
                Some(plans) => plans
                    .iter()
                    .map(|plan| names.plan_name(&plain(plan)))
                    .collect::<Vec<_>>()
                    .join(", "),
                None => text("token.every_plan", &[]),
            };
            let ends = match (one["expired"] == true, one["expires"].is_null()) {
                (true, _) => text("token.expired", &[]),
                (false, true) => text("token.days_never", &[]),
                (false, false) => when(&one["expires"]),
            };
            let used = if one["last_used"].is_null() {
                text("token.never_used", &[])
            } else {
                when(&one["last_used"])
            };
            vec![
                plain(&one["id"]),
                plain(&one["name"]),
                roles(&one["roles"]),
                plans,
                ends,
                used,
            ]
        })
        .collect();
    let mut shown = if rows.is_empty() {
        "There are no tokens.\n".to_string()
    } else {
        table(&["ID", "NAME", "ROLES", "PLANS", "ENDS", "LAST USED"], &rows)
    };
    if found["broken"] == true {
        let _ = writeln!(shown, "\n! {}", text("token.broken", &[]));
    }
    shown
}

/// The requests for approval.
pub fn approvals(found: &Value) -> String {
    if found["enabled"] != true {
        return "Four eyes are off: what needs the password of an admin needs no second one.\n".into();
    }
    let rows: Vec<Vec<String>> = list(&found["approvals"])
        .iter()
        .map(|one| {
            let what = format!("{} {}", plain(&one["method"]), plain(&one["path"]));
            vec![
                plain(&one["id"]),
                when(&one["asked_at"]),
                plain(&one["asked_by"]),
                plain(&one["status"]),
                what,
                plain(&one["reason"]),
            ]
        })
        .collect();
    if rows.is_empty() {
        return "Nothing waits for an approval.\n".into();
    }
    table(&["ID", "ASKED", "BY", "STATUS", "WHAT", "WHY"], &rows)
}

/// A request just decided.
pub fn decided(done: &Value) -> String {
    let (method, path) = (clean(&plain(&done["method"])), clean(&plain(&done["path"])));
    let by = clean(&plain(&done["asked_by"]));
    match done["status"].as_str() {
        Some("approved") => format!("Approved: {method} {path}. {by} can do it now, once, within an hour.\n"),
        Some("denied") => format!("Denied: {method} {path}, asked by {by}.\n"),
        _ => format!("Withdrawn: {method} {path}.\n"),
    }
}

// ---------------------------
//   A storage from the inside, in words
// ---------------------------
/// The folders of a storage.
pub fn folders(found: &Value) -> String {
    let mut shown = String::new();
    for name in list(&found["folders"]) {
        let _ = writeln!(shown, "{}/", clean(&plain(name)));
    }
    if found["repo"] == true {
        shown.push_str("This folder is a restic repository: quickrest repository looks at it.\n");
    } else if shown.is_empty() {
        shown.push_str("There is no folder here.\n");
    }
    if found["truncated"] == true {
        shown.push_str("There are more: only the first are shown.\n");
    }
    shown
}

/// What a repository holds, and the command that makes a plan of it.
pub fn repository(found: &Value, storage: &str, path: &str) -> String {
    let many = |key: &str| list(&found[key]).iter().map(plain).collect::<Vec<_>>();
    let mut pairs = vec![("Snapshots".to_string(), plain(&found["snapshots"]))];
    if found["snapshots"] != 0 {
        pairs.push(("From".into(), when_text(&found["first"])));
        pairs.push(("To".into(), when_text(&found["last"])));
    }
    for (title, key) in [("Made on", "hosts"), ("Folders", "paths"), ("Left out", "excludes")] {
        if !many(key).is_empty() {
            pairs.push((title.into(), many(key).join("\n")));
        }
    }
    let mut words = vec![format!("storage={storage}"), format!("path={path}")];
    words.extend(many("paths").iter().map(|one| format!("paths={one}")));
    words.extend(many("excludes").iter().map(|one| format!("excludes={one}")));
    let words: Vec<String> = words.iter().map(|word| clean(&fields::quoted(word))).collect();
    let mut shown = facts(&pairs);
    if found["config"] == true {
        shown.push_str("It holds a configuration of QuickRest too: the page brings it back (Settings, Backup).\n");
    }
    let _ = writeln!(
        shown,
        "To make a plan of it, with its snapshots as they are:\n  quickrest add-plan NAME {} own_key=yes password=@FILE",
        words.join(" ")
    );
    shown
}

/// Whether there is a newer release.
pub fn update(found: &Value) -> String {
    let current = clean(&plain(&found["current"]));
    if found["newer"] != true {
        return format!("QuickRest {current} is the latest release.\n");
    }
    let latest = clean(&plain(&found["latest"]["version"]));
    let how = if found["can_install"] == true {
        "To install it: quickrest install-update\n"
    } else {
        "How to install it: https://docs.drsprojects.app/quickrest/updates/\n"
    };
    format!("QuickRest {latest} is out; {current} runs here.\n{how}")
}
