//! Notifications of the operations that ended, in the language of the settings.
//!
//! settings.notify_on: "failure" sends the operations that failed or ended with a warning,
//! "always" those that succeeded too, "never" nothing. The operations are those that run with
//! nobody watching, or that people wait for (NOTIFIED_KINDS): backups, retention (the delayed
//! deletions run by themselves), prunes, checks, restore tests, restores, the files prepared for
//! download, maintenance. The texts are the notify.* keys of web/i18n/<lang>.json, the same files the page uses,
//! embedded in the binary. Messages go through a queue of at most QUEUE_SIZE to one sender
//! task, so an operation never waits for the server; a message that cannot be sent is
//! logged, never raised, and tried again for a day (deliver).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::assets;
use crate::config::LANGUAGES;
use crate::consts::SOURCE_ALERTS;
use crate::email::{self, Email};
use crate::engine::{
    ARCHIVE, BACKUP, CHECK, CONTAINERS_DOWN, CUTS, FORGET, MAINTAIN, NOTIFY, Operation, PRUNE, RESTORE, VERIFY,
};
use crate::errors;
use crate::history::{FAILED, History, OpRow, Record, SUCCESS, WARNING};
use crate::notify::{self, NOTIFY_UNANSWERED, NotifyError};
use crate::procs::{LogBuffer, lock};
use crate::store::Store;

/// The days the summary covers.
const SUMMARY_DAYS: i64 = 7;
/// The messages waiting to be sent, at most.
pub const QUEUE_SIZE: usize = 100;
/// The kinds of operations notified: those a schedule runs with nobody watching (a restore
/// test that fails is the news it exists for) and those people wait for.
pub const NOTIFIED_KINDS: &[&str] = &[BACKUP, FORGET, PRUNE, CHECK, VERIFY, RESTORE, ARCHIVE, MAINTAIN];
/// How long stop waits for the message being sent.
const STOP_WAIT: Duration = Duration::from_secs(15);
/// When a message that could not be sent is tried again: after each of these, then every last one.
const TRY_AGAIN: &[Duration] = &[
    Duration::from_secs(60),
    Duration::from_secs(5 * 60),
    Duration::from_secs(15 * 60),
    Duration::from_secs(30 * 60),
    Duration::from_secs(60 * 60),
];
/// A message is tried again for this long, then given up.
const GIVE_UP_AFTER: Duration = Duration::from_secs(24 * 3600);

/// The most characters of a reason told in full: ntfy makes a file of a message of more than 4,096 bytes.
const WHY_MAX: usize = 1000;

/// The meta key of the notifications that do not get through: {since, at, text}, the first time and the last
/// one, and why; none once one does, or the settings of where they go change.
pub const UNDELIVERED: &str = "undelivered";

/// The texts of one language: key to text.
type Texts = Arc<HashMap<String, String>>;
/// The texts of each language, read once.
static TEXTS: LazyLock<Mutex<HashMap<String, Texts>>> = LazyLock::new(Mutex::default);

// ---------------------------
//   read_texts
// ---------------------------
/// The strings of an embedded i18n file, or none.
fn read_texts(language: &str) -> HashMap<String, String> {
    let Some((bytes, _)) = assets::get(&format!("i18n/{language}.json")) else {
        return HashMap::new();
    };
    let parsed: Value = serde_json::from_slice(bytes).unwrap_or(Value::Null);
    parsed
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(key, value)| value.as_str().map(|text| (key.clone(), text.to_string())))
        .collect()
}

// ---------------------------
//   texts
// ---------------------------
/// The texts of a language over the English ones; English for an unknown language.
pub fn texts(language: &str) -> Texts {
    let language = if LANGUAGES.contains(&language) { language } else { "en" };
    let mut cache = lock(&TEXTS);
    Arc::clone(cache.entry(language.to_string()).or_insert_with(|| {
        let mut table = read_texts("en");
        if language != "en" {
            table.extend(read_texts(language));
        }
        Arc::new(table)
    }))
}

// ---------------------------
//   counted
// ---------------------------
/// The text of key in a table for so many: that for one ("<key>_one") when there is one, as the
/// page picks it.
fn counted(table: &HashMap<String, String>, key: &str, count: u64) -> String {
    let one = (count == 1).then(|| table.get(&format!("{key}_one"))).flatten();
    one.or_else(|| table.get(key)).cloned().unwrap_or_else(|| key.to_string())
}

// ---------------------------
//   message
// ---------------------------
/// The text of the notification of an operation that ended: that of its kind, when it has one of its own.
pub fn message(kind: &str, status: &str, error_code: Option<&str>, error: Option<&str>, name: &str, language: &str) -> String {
    let table = texts(language);
    let template = table
        .get(&format!("notify.{status}_{kind}"))
        .or_else(|| table.get(&format!("notify.{status}")))
        .map_or("{kind} {name}: {status} {error}", String::as_str);
    let kind = table.get(&format!("kind.{kind}")).map_or(kind, String::as_str);
    let error = error_code.map_or(String::new(), |code| {
        table
            .get(&format!("error.{code}"))
            .map_or_else(|| error.unwrap_or(code).to_string(), |words| errors::with_code(words, code))
    });
    template
        .replace("{kind}", kind)
        .replace("{name}", name)
        .replace("{status}", status)
        .replace("{error}", &error)
        .trim_end()
        .to_string()
}

// ---------------------------
//   more_of
// ---------------------------
/// What follows the message said of an operation that ended, a line each. With details, why it ended so in full, when
/// the message does not say it already: which folder or file, what the server answered. Then a service that is down,
/// whatever else went wrong.
fn more_of(row: &OpRow, said: &str, details: bool, language: &str) -> Vec<String> {
    let why = |text: &str| {
        let line = crate::text::why(text, WHY_MAX);
        (details && !line.is_empty() && !said.contains(&line)).then_some(line)
    };
    let code = row.error_code.as_deref();
    // One with nothing to add has the code again in the place of the reason.
    let error = row.error.as_deref().filter(|error| Some(*error) != code);
    let mut lines: Vec<String> = error.and_then(why).into_iter().collect();
    let down = row.summary.as_ref().and_then(|summary| summary[CONTAINERS_DOWN].as_str());
    if let Some(down) = down.filter(|_| code != Some(CONTAINERS_DOWN)) {
        let words = texts(language).get(&format!("error.{CONTAINERS_DOWN}")).cloned();
        lines.extend(words.map(|words| errors::with_code(&words, CONTAINERS_DOWN)));
        lines.extend(why(down));
    }
    lines
}

// ---------------------------
//   copies_text
// ---------------------------
/// The text of the notification of the copies on a storage that are behind, or back.
fn copies_text(change: &crate::copies::Change, language: &str) -> String {
    let key = if change.behind {
        "notify.copies_behind"
    } else {
        "notify.copies_back"
    };
    let table = texts(language);
    let days = counted(&table, "report.days", change.days.unsigned_abs()).replace("{count}", &change.days.to_string());
    counted(&table, key, change.plans.len() as u64)
        .replace("{time}", &days)
        .replace("{storage}", &change.storage)
        .replace("{names}", &change.plans.join(", "))
}

// ---------------------------
//   summary_text
// ---------------------------
/// The summary of a week from the dashboard's summary of 7 days: the backups and how many
/// went well, then the plans that need a look (damaged, failing, late, never backed up, unproven, with a
/// copy that is behind, or with a warning), each with why; and whether one is worse than a warning (sent as
/// urgent).
pub fn summary_text(board: &Value, names: &BTreeMap<String, String>, language: &str) -> (String, bool) {
    let table = texts(language);
    let text = |key: &str| table.get(key).cloned().unwrap_or_else(|| key.to_string());
    let backups = board.get("backups").and_then(Value::as_u64).unwrap_or(0);
    let rate = board
        .get("success_rate")
        .and_then(Value::as_f64)
        .map_or_else(|| "—".to_string(), |r| format!("{:.0}%", r * 100.0));
    let mut lines = vec![
        counted(&table, "notify.summary_head", backups)
            .replace("{count}", &backups.to_string())
            .replace("{rate}", &rate),
    ];
    let (mut bad, mut urgent) = (Vec::new(), false);
    for plan in board.get("plans").and_then(Value::as_array).into_iter().flatten() {
        let state = plan.get("state").and_then(Value::as_str).unwrap_or_default();
        if matches!(
            state,
            "damaged" | "failing" | "late" | "never" | "unproven" | "behind" | "warned"
        ) {
            urgent |= !matches!(state, "unproven" | "behind" | "warned");
            let id = plan.get("id").and_then(Value::as_str).unwrap_or_default();
            let name = names.get(id).map_or(id, String::as_str);
            bad.push(format!("- {name}: {}", text(&format!("notify.summary_{state}"))));
        }
    }
    if bad.is_empty() {
        lines.push(text("notify.summary_fine"));
    } else {
        lines.push(counted(&table, "notify.summary_look", bad.len() as u64).replace("{count}", &bad.len().to_string()));
        lines.extend(bad);
    }
    (lines.join("\n"), urgent)
}

/// A message to send: where, the text, urgent.
type Message = (Target, String, bool);

// ---------------------------
//   Target
// ---------------------------
/// Where notifications go: a web address in a format, or email.
#[derive(Debug, Clone)]
enum Target {
    /// notify::send to this address in this format.
    Web(String, String),
    /// email::send.
    Email(Email),
}

// ---------------------------
//   Target impl
// ---------------------------
impl Target {
    /// Where the settings and the vault send notifications, None when nowhere.
    fn of(store: &Store) -> Option<Self> {
        let settings = store.config().settings.clone();
        if settings.notify_format == "email" {
            return Email::of(&settings, store.vault().email_password()).map(Self::Email);
        }
        let url = store.vault().notify_url().to_string();
        (!url.is_empty()).then_some(Self::Web(url, settings.notify_format))
    }

    /// Send text there.
    async fn send(&self, text: &str, urgent: bool) -> Result<(), NotifyError> {
        match self {
            Self::Web(url, format) => notify::send(url, format, text, urgent).await,
            Self::Email(email) => email::send(email, text, urgent).await,
        }
    }
}

// ---------------------------
//   Late
// ---------------------------
/// A message that could not be sent, and waits to be tried again.
struct Late {
    /// The text, saying that it comes late.
    text: String,
    /// Whether it is urgent.
    urgent: bool,
    /// When it was given up the first time.
    since: tokio::time::Instant,
    /// How many times it was tried again.
    tries: usize,
    /// When it is tried again.
    next: tokio::time::Instant,
}

// ---------------------------
//   retry_now
// ---------------------------
/// The service answers again: the messages that wait go now.
fn retry_now(waiting: &mut VecDeque<Late>) {
    let now = tokio::time::Instant::now();
    for late in waiting {
        late.next = now;
    }
}

// ---------------------------
//   deliver
// ---------------------------
/// Send the messages of receiver one at a time with send, until it is closed.
///
/// What makes a backup fail at night often keeps its notification from going too: the network
/// is down. So one that could not be sent waits and is tried again (again: TRY_AGAIN), at once
/// when another goes through, for as long as give_up (GIVE_UP_AFTER), and says that it is late.
/// Not one that never can be (an address that is not allowed), nor one that may have arrived.
/// It goes where notifications go by then (goes): to an address put right meanwhile, never to
/// one that was taken away. They wait in memory: a stop loses them, and the log says so.
async fn deliver(
    mut receiver: mpsc::Receiver<Message>,
    send: impl AsyncFn(&Target, &str, bool) -> Result<(), NotifyError>,
    late_text: impl Fn(&str) -> String,
    goes: impl Fn() -> Option<Target>,
    logs: &LogBuffer,
    kept: Option<&Arc<History>>,
    (again, give_up): (&[Duration], Duration),
) {
    let mut waiting: VecDeque<Late> = VecDeque::new();
    loop {
        let next = waiting.iter().map(|late| late.next).min();
        let message = tokio::select! {
            message = receiver.recv() => Some(message),
            () = async { tokio::time::sleep_until(next.expect("one waits")).await }, if next.is_some() => None,
        };
        let now = tokio::time::Instant::now();
        match message {
            // Closed: a stop.
            Some(None) => break,
            Some(Some((target, text, urgent))) => match keep_delivery(kept, send(&target, &text, urgent).await).await {
                // It answers again: those that wait go now.
                Ok(()) => retry_now(&mut waiting),
                Err(err) => {
                    logs.add(SOURCE_ALERTS, &format!("Cannot send a notification: {}", err.text));
                    if err.may_pass() && waiting.len() < QUEUE_SIZE {
                        waiting.push_back(Late {
                            text: late_text(&text),
                            urgent,
                            since: now,
                            tries: 0,
                            next: now + again[0],
                        });
                    }
                }
            },
            None => {
                let Some(mut late) = waiting
                    .iter()
                    .position(|late| late.next <= now)
                    .and_then(|at| waiting.remove(at))
                else {
                    continue;
                };
                let Some(target) = goes() else {
                    logs.add(
                        SOURCE_ALERTS,
                        "Notifications are off now: one that waited to be tried again is dropped",
                    );
                    continue;
                };
                match keep_delivery(kept, send(&target, &late.text, late.urgent).await).await {
                    Ok(()) => {
                        logs.add(SOURCE_ALERTS, "A notification that could not be sent was sent now");
                        retry_now(&mut waiting);
                    }
                    Err(err) if now.duration_since(late.since) >= give_up => logs.add(
                        SOURCE_ALERTS,
                        &format!("Cannot send a notification, tried again for a day and given up: {}", err.text),
                    ),
                    Err(_) => {
                        late.tries += 1;
                        late.next = now + again[late.tries.min(again.len() - 1)];
                        waiting.push_back(late);
                    }
                }
            }
        }
    }
    if !waiting.is_empty() {
        logs.add(
            SOURCE_ALERTS,
            &format!(
                "Notifications that waited to be tried again, lost with this stop: {}",
                waiting.len()
            ),
        );
    }
}

// ---------------------------
//   keep_delivery
// ---------------------------
/// Keep what came of a message, for the dashboard (UNDELIVERED): who waits for a notification takes silence
/// for good news. One that may have arrived, and that the service did not answer for, says neither that
/// they get through nor that they do not. What came of it is given back.
async fn keep_delivery(history: Option<&Arc<History>>, sent: Result<(), NotifyError>) -> Result<(), NotifyError> {
    let why = match &sent {
        Ok(()) => None,
        Err(err) if err.code == NOTIFY_UNANSWERED => return sent,
        Err(err) => Some(crate::text::clip(&err.text, 300)),
    };
    let Some(history) = history.cloned() else {
        return sent;
    };
    let keep = move || -> rusqlite::Result<()> {
        let before = history.get_meta(UNDELIVERED)?;
        let Some(why) = why else {
            return before.map_or(Ok(()), |_| history.delete_meta(UNDELIVERED));
        };
        let before: Value = before.and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default();
        let now = crate::history::now();
        let since = before["since"].as_f64().unwrap_or(now);
        history.set_meta(UNDELIVERED, &json!({"since": since, "at": now, "text": why}).to_string())
    };
    let _ = tokio::task::spawn_blocking(keep).await;
    sent
}

// ---------------------------
//   named
// ---------------------------
/// A message with the instance's name in front, when it has one: "[Office] …".
fn named(instance: &str, text: String) -> String {
    if instance.is_empty() {
        text
    } else {
        format!("[{instance}] {text}")
    }
}

// ---------------------------
//   Notifier
// ---------------------------
/// Decide which ended operations to notify, and send them one at a time.
pub struct Notifier {
    /// The settings and the address.
    store: Arc<Store>,
    /// Where a failure is logged.
    logs: Arc<LogBuffer>,
    /// The queue to the sender (None once stopped).
    queue: Mutex<Option<mpsc::Sender<Message>>>,
    /// The sender task.
    task: Mutex<Option<JoinHandle<()>>>,
}

// ---------------------------
//   Notifier impl
// ---------------------------
impl Notifier {
    /// A notifier and its sender task.
    pub fn start(store: Arc<Store>, logs: Arc<LogBuffer>) -> Arc<Self> {
        let (sender, receiver) = mpsc::channel::<Message>(QUEUE_SIZE);
        let (log, settings) = (Arc::clone(&logs), Arc::clone(&store));
        let task = tokio::spawn(async move {
            let late = |text: &str| {
                texts(&settings.config().settings.notify_language)
                    .get("notify.late")
                    .map_or("{text}", String::as_str)
                    .replace("{time}", &crate::deletions::local_time(crate::deletions::now()))
                    .replace("{text}", text)
            };
            let goes = || {
                let off = settings.config().settings.notify_on == "never";
                (!off).then(|| Target::of(&settings)).flatten()
            };
            let send = async |target: &Target, text: &str, urgent: bool| target.send(text, urgent).await;
            let kept = Some(&settings.history);
            deliver(receiver, send, late, goes, &log, kept, (TRY_AGAIN, GIVE_UP_AFTER)).await;
        });
        Arc::new(Self {
            store,
            logs,
            queue: Mutex::new(Some(sender)),
            task: Mutex::new(Some(task)),
        })
    }

    /// The name shown for an operation: its plan's, else its repository's; before it, for a file prepared for
    /// download, which one.
    fn name_of(&self, op: &Operation) -> String {
        let config = self.store.config();
        let name = op
            .plan
            .as_deref()
            .and_then(|id| config.plan(id))
            .map(|p| p.name.clone())
            .or_else(|| config.repo(&op.repo).map(|r| r.name.clone()))
            .unwrap_or_else(|| op.repo.clone());
        let summary = op.row().summary.filter(|_| op.kind == ARCHIVE);
        let path = summary.as_ref().and_then(|summary| summary["path"].as_str());
        path.map_or_else(|| name.clone(), |path| format!("{path} ({name})"))
    }

    /// What is to be sent of an operation that ended, where to, and whether it is urgent; None when the settings ask
    /// for nothing of it.
    fn told_of(&self, op: &Operation) -> Option<(Target, String, bool)> {
        let settings = self.store.config().settings.clone();
        if settings.notify_on == "never" || !NOTIFIED_KINDS.contains(&op.kind.as_str()) {
            return None;
        }
        let target = Target::of(&self.store)?;
        let (row, language) = (op.row(), &settings.notify_language);
        let bad = row.status == FAILED || row.status == WARNING;
        // A file is ready that somebody waits for, who asked to be told of it.
        let awaited = op.kind == ARCHIVE && row.summary.as_ref().is_some_and(|summary| summary[NOTIFY] == true);
        if !bad && (row.status != SUCCESS || settings.notify_on != "always" && !awaited) {
            return None;
        }
        let (code, error) = (row.error_code.as_deref(), row.error.as_deref());
        let said = message(&op.kind, &row.status, code, error, &self.name_of(op), language);
        let more = more_of(&row, &said, settings.notify_details, language);
        let text = named(&settings.instance_name, [vec![said], more].concat().join("\n"));
        Some((target, text, bad))
    }

    /// An operation ended: queue its message when the settings ask for it. Never fails, never waits.
    pub fn done(&self, op: &Operation) {
        let Some(message) = self.told_of(op) else {
            return;
        };
        let Some(queue) = lock(&self.queue).clone() else {
            return;
        };
        if queue.try_send(message).is_err() {
            self.logs
                .add(SOURCE_ALERTS, "Too many notifications waiting: one was dropped");
        }
    }

    /// A plan broke its recovery point objective of hours, or is back within it: queue its
    /// message unless notifications are off (a breach is urgent). Never fails, never waits.
    pub fn objective(&self, name: &str, hours: i64, change: &crate::rpo::Change) {
        let settings = self.store.config().settings.clone();
        if settings.notify_on == "never" {
            return;
        }
        let Some(target) = Target::of(&self.store) else {
            return;
        };
        let table = texts(&settings.notify_language);
        let key = if change.breached {
            "notify.rpo_breached"
        } else {
            "notify.rpo_met"
        };
        let text = table
            .get(key)
            .cloned()
            .unwrap_or_else(|| key.to_string())
            .replace("{name}", name)
            .replace("{hours}", &hours.to_string())
            .replace("{age}", &format!("{:.0}", change.age / 3600.0));
        let text = named(&settings.instance_name, text);
        let Some(queue) = lock(&self.queue).clone() else {
            return;
        };
        if queue.try_send((target, text, change.breached)).is_err() {
            self.logs
                .add(SOURCE_ALERTS, "Too many notifications waiting: one was dropped");
        }
    }

    /// The copies on a storage are behind (which is urgent), or back: queue one message for all of them, unless
    /// notifications are off. Never fails, never waits.
    pub fn copies(&self, change: &crate::copies::Change) {
        let settings = self.store.config().settings.clone();
        if settings.notify_on == "never" {
            return;
        }
        let Some(target) = Target::of(&self.store) else {
            return;
        };
        let text = named(&settings.instance_name, copies_text(change, &settings.notify_language));
        let Some(queue) = lock(&self.queue).clone() else {
            return;
        };
        if queue.try_send((target, text, change.behind)).is_err() {
            self.logs
                .add(SOURCE_ALERTS, "Too many notifications waiting: one was dropped");
        }
    }

    /// The backups a disk's plug started ended: ok of them went well, failed did not; whether
    /// the system unmounted it after. Queued unless notifications are off, whatever they are
    /// on (someone waits to unplug it), urgent when one failed. Never fails, never waits.
    pub fn disk(&self, name: &str, ok: usize, failed: usize, unmounted: bool) {
        let settings = self.store.config().settings.clone();
        if settings.notify_on == "never" {
            return;
        }
        let Some(target) = Target::of(&self.store) else {
            return;
        };
        let table = texts(&settings.notify_language);
        let key = match (failed > 0, unmounted) {
            (false, true) => "notify.disk_done",
            (false, false) => "notify.disk_done_mounted",
            (true, true) => "notify.disk_failed",
            (true, false) => "notify.disk_failed_mounted",
        };
        // The number the sentence begins with.
        let text = counted(&table, key, if failed > 0 { failed } else { ok } as u64)
            .replace("{name}", name)
            .replace("{ok}", &ok.to_string())
            .replace("{failed}", &failed.to_string());
        let text = named(&settings.instance_name, text);
        let Some(queue) = lock(&self.queue).clone() else {
            return;
        };
        if queue.try_send((target, text, failed > 0)).is_err() {
            self.logs
                .add(SOURCE_ALERTS, "Too many notifications waiting: one was dropped");
        }
    }

    /// The history cannot be written (error), so no operation starts: a backup that did not
    /// even begin, which no other message would tell. Queued unless notifications are off,
    /// always urgent. Never fails, never waits.
    pub fn unwritten(&self, error: &str) {
        self.alarm("notify.history_unwritable", &[("{error}", error)]);
    }

    /// The history was damaged (error), and a new one was begun: the disk may be failing.
    pub fn damaged(&self, error: &str) {
        self.alarm("notify.history_damaged", &[("{error}", error)]);
    }

    /// An operation that a restart stopped and that does not go on (Engine::resume): a restore, that looks
    /// as if it had ended, or a backup or a file prepared for download that was stopped too many times.
    pub fn left(&self, old: &Record) {
        let config = self.store.config();
        let plan = old.row.plan.as_deref().and_then(|id| config.plan(id)).map(|plan| &plan.name);
        let repo = old.row.repo.as_deref().and_then(|id| config.repo(id)).map(|repo| &repo.name);
        let name = plan.or(repo).cloned().unwrap_or_default();
        let told = |key: &str| old.row.summary.as_ref().and_then(|summary| summary.get(key));
        if old.row.kind == RESTORE {
            let place = told("target").and_then(Value::as_str);
            let name = place.map_or_else(|| name.clone(), |place| format!("{name} ({place})"));
            self.alarm("notify.restore_interrupted", &[("{name}", &name)]);
        } else if old.row.kind == ARCHIVE {
            let path = told("path").and_then(Value::as_str).unwrap_or_default();
            self.alarm("notify.archive_given_up", &[("{path}", path), ("{name}", &name)]);
        } else {
            let times = told(CUTS).and_then(Value::as_u64).unwrap_or(0) + 1;
            let values = [("{name}", name.as_str()), ("{count}", &times.to_string())];
            self.alarm("notify.backup_given_up", &values);
        }
    }

    /// Something that nothing else would tell, by its text and what goes in it: queued unless notifications
    /// are off, always urgent.
    fn alarm(&self, key: &str, values: &[(&str, &str)]) {
        let settings = self.store.config().settings.clone();
        if settings.notify_on == "never" {
            return;
        }
        let Some(target) = Target::of(&self.store) else {
            return;
        };
        let table = texts(&settings.notify_language);
        let mut text = table.get(key).cloned().unwrap_or_else(|| key.to_string());
        for (place, value) in values {
            text = text.replace(place, value);
        }
        let text = named(&settings.instance_name, text);
        let Some(queue) = lock(&self.queue).clone() else {
            return;
        };
        if queue.try_send((target, text, true)).is_err() {
            self.logs
                .add(SOURCE_ALERTS, "Too many notifications waiting: one was dropped");
        }
    }

    /// Snapshots of a repository wait to be deleted (delayed deletions): how many, and when.
    /// Queued unless notifications are off, whatever they are on, always urgent (someone may want to keep
    /// them, and may not have asked for it). The usual ones, of a retention at work, come with each backup: they may be
    /// turned off alone, and what a person asked for, or a retention that removes more than it keeps, is told all the
    /// same. Never fails, never waits.
    pub fn deletions(&self, repo: &str, count: usize, due: i64, usual: bool) {
        let settings = self.store.config().settings.clone();
        if settings.notify_on == "never" || usual && !settings.notify_deletions {
            return;
        }
        let Some(target) = Target::of(&self.store) else {
            return;
        };
        let table = texts(&settings.notify_language);
        let text = counted(&table, "notify.deletions_waiting", count as u64)
            .replace("{count}", &count.to_string())
            .replace("{repo}", repo)
            .replace("{due}", &crate::deletions::local_time(due));
        let text = named(&settings.instance_name, text);
        let Some(queue) = lock(&self.queue).clone() else {
            return;
        };
        if queue.try_send((target, text, true)).is_err() {
            self.logs
                .add(SOURCE_ALERTS, "Too many notifications waiting: one was dropped");
        }
    }

    /// Someone asked for an approval (four eyes): who, what (method and path) and why.
    /// Queued unless notifications are off, whatever they are on, always urgent (an admin must act).
    /// Never fails, never waits.
    pub fn approval(&self, who: &str, what: &str, reason: &str) {
        let settings = self.store.config().settings.clone();
        if settings.notify_on == "never" {
            return;
        }
        let Some(target) = Target::of(&self.store) else {
            return;
        };
        let table = texts(&settings.notify_language);
        let key = if reason.is_empty() {
            "notify.approval_asked"
        } else {
            "notify.approval_asked_reason"
        };
        let text = table
            .get(key)
            .cloned()
            .unwrap_or_else(|| key.to_string())
            .replace("{who}", who)
            .replace("{what}", what)
            .replace("{reason}", reason);
        let text = named(&settings.instance_name, text);
        let Some(queue) = lock(&self.queue).clone() else {
            return;
        };
        if queue.try_send((target, text, true)).is_err() {
            self.logs
                .add(SOURCE_ALERTS, "Too many notifications waiting: one was dropped");
        }
    }

    /// Queue the summary of the last 7 days, when notifications go somewhere and are not
    /// off; logged.
    pub async fn summary(&self, history: Arc<History>) {
        let settings = self.store.config().settings.clone();
        if settings.notify_on == "never" {
            return;
        }
        let Some(target) = Target::of(&self.store) else {
            return;
        };
        let config = self.store.config();
        let names: BTreeMap<String, String> = config.plans.iter().map(|p| (p.id.clone(), p.name.clone())).collect();
        let board = tokio::task::spawn_blocking(move || {
            crate::dashboard::collect(&config, &history, crate::history::now(), SUMMARY_DAYS)
        })
        .await;
        let Ok(Ok(board)) = board else {
            self.logs
                .add(SOURCE_ALERTS, "Cannot read the history for the summary of the week");
            return;
        };
        let (text, urgent) = summary_text(&board, &names, &settings.notify_language);
        let text = named(&settings.instance_name, text);
        let Some(queue) = lock(&self.queue).clone() else {
            return;
        };
        if queue.try_send((target, text, urgent)).is_ok() {
            self.logs.add(SOURCE_ALERTS, "Summary of the week sent");
        }
    }

    /// Send a test message now.
    pub async fn test(&self) -> Result<(), NotifyError> {
        let settings = self.store.config().settings.clone();
        let Some(target) = Target::of(&self.store) else {
            return Err(NotifyError {
                text: "no address".into(),
                code: "notify_unset",
            });
        };
        let text = named(
            &settings.instance_name,
            texts(&settings.notify_language)
                .get("notify.test")
                .cloned()
                .unwrap_or_else(|| "QuickRest: test".into()),
        );
        let sent = target.send(&text, false).await;
        // One that goes through is a good sign for the others; one that does not is told here and now.
        if sent.is_ok() {
            return keep_delivery(Some(&self.store.history), sent).await;
        }
        sent
    }

    /// The notifications that do not get through, {since, at, text}; null when they do, or go nowhere
    /// (blocking).
    pub fn undelivered(&self) -> Value {
        if self.store.config().settings.notify_on == "never" || Target::of(&self.store).is_none() {
            return Value::Null;
        }
        let kept = self.store.history.get_meta(UNDELIVERED).ok().flatten();
        kept.and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
    }

    /// Let the sender finish what is queued (at most STOP_WAIT), then stop it.
    pub async fn stop(&self) {
        lock(&self.queue).take();
        let task = lock(&self.task).take();
        if let Some(mut task) = task
            && tokio::time::timeout(STOP_WAIT, &mut task).await.is_err()
        {
            task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Engine, KEY};
    use crate::restic::tests::fake_restic;
    use crate::store::tests::{local_storage, plan_on, store_in};
    use serde_json::json;

    #[test]
    fn messages_in_a_language() {
        assert_eq!(
            message(BACKUP, SUCCESS, None, None, "Docs", "en"),
            "QuickRest: Backup Docs completed"
        );
        assert_eq!(
            message(PRUNE, FAILED, Some("repo_locked_x"), Some("locked"), "Main", "xx"),
            "QuickRest: Prune Main failed: locked"
        );
        assert_eq!(message("odd", "odd", None, None, "N", "it"), "odd N: odd");
        assert_eq!(
            message(ARCHIVE, SUCCESS, None, None, "/srv/photos (Docs)", "en"),
            "QuickRest: /srv/photos (Docs) is ready to download."
        );
        let failed = message(ARCHIVE, FAILED, Some("path_missing"), None, "/srv/photos (Docs)", "en");
        assert!(
            failed.starts_with("QuickRest: /srv/photos (Docs) was not made ready to download: This path"),
            "{failed}"
        );
        assert_eq!(named("", "text".into()), "text");
        assert_eq!(named("Office", "text".into()), "[Office] text");
        assert_eq!(
            texts("en").get("notify.test").map(String::as_str),
            Some("QuickRest: test notification")
        );
        assert!(read_texts("none").is_empty());
    }

    /// With details a message says why in full, once and in few lines; without them its words alone. A service that is
    /// down is told either way.
    #[test]
    fn a_message_says_why() {
        let more = |code: &str, error: &str, down: Option<&str>, details: bool| {
            let row = OpRow {
                error_code: Some(code.into()),
                error: Some(error.into()),
                summary: down.map(|down| json!({CONTAINERS_DOWN: down})),
                ..OpRow::default()
            };
            let said = message(BACKUP, FAILED, Some(code), Some(error), "Docs", "en");
            assert!(said.starts_with("QuickRest: Backup Docs failed: "), "{said}");
            more_of(&row, &said, details, "en")
        };
        let missing = "Missing: /srv/docs, /srv/photos";
        assert_eq!(more("backup_incomplete", missing, None, true), [missing]);
        assert!(more("backup_incomplete", missing, None, false).is_empty());
        let restic = "Is there a repository?\nFatal: unable to open config file: dial tcp 192.0.2.1:22: i/o timeout";
        assert_eq!(
            more("restic_failed", restic, None, true),
            ["unable to open config file: dial tcp 192.0.2.1:22: i/o timeout"]
        );
        // Nothing to add: the code in the place of a reason, or what the message says already.
        assert!(more("no_snapshot", "no_snapshot", None, true).is_empty());
        assert!(more("a_code_without_words", "locked", None, true).is_empty());
        assert!(more("restic_failed", "", None, true).is_empty());
        let long = more("restic_failed", &"é".repeat(5000), None, true);
        assert_eq!((long.len(), long[0].chars().count()), (1, WHY_MAX + 1));

        let down = "data: port is already allocated";
        let words = format!("{} (QR-5031)", texts("en")["error.containers_down"]);
        assert_eq!(
            more("backup_incomplete", missing, Some(down), true),
            [missing, words.as_str(), down]
        );
        assert_eq!(more("backup_incomplete", missing, Some(down), false), [words]);
        assert_eq!(more(CONTAINERS_DOWN, down, Some(down), true), [down]);
    }

    /// One of a thing is told as one, in every text with a number in front of it.
    #[test]
    fn one_is_told_as_one() {
        let table = texts("en");
        for key in [
            "copies_back",
            "copies_behind",
            "deletions_waiting",
            "disk_done",
            "disk_done_mounted",
            "disk_failed",
            "disk_failed_mounted",
            "summary_head",
            "summary_look",
        ] {
            let key = format!("notify.{key}");
            let (one, two) = (counted(&table, &key, 1), counted(&table, &key, 2));
            assert!(
                one != two && !one.contains("1 snapshots") && !one.contains("} backups") && !one.contains("} snapshots"),
                "{one}"
            );
            assert_eq!(counted(&table, &key, 0), two, "{key}");
        }
        assert_eq!(counted(&table, "notify.none", 1), "notify.none");
    }

    /// The copies on one storage are told together, by the names of their plans.
    #[test]
    fn copies_that_are_behind() {
        let change = |plans: &[&str], behind: bool, days: i64| crate::copies::Change {
            storage: "USB disk".into(),
            plans: plans.iter().map(ToString::to_string).collect(),
            behind,
            days,
        };
        for (plans, behind, text) in [
            (
                &["Docs"][..],
                true,
                "QuickRest: the copy of Docs on USB disk is behind: it lacks the backups of the last 36 days.",
            ),
            (
                &["Docs", "Mail"],
                true,
                "QuickRest: the copies of Docs, Mail on USB disk are behind: they lack the backups of the last 36 days.",
            ),
            (
                &["Docs"],
                false,
                "QuickRest: the copy of Docs on USB disk is up to date again.",
            ),
            (
                &["Docs", "Mail"],
                false,
                "QuickRest: the copies of Docs, Mail on USB disk are up to date again.",
            ),
        ] {
            assert_eq!(copies_text(&change(plans, behind, 36), "en"), text);
        }
        let text = copies_text(&change(&["Docs"], true, 1), "en");
        assert!(text.ends_with("it lacks the backups of the last 1 day."), "{text}");
    }

    /// What is wrong is urgent and what is well again is not: the services mark the two in another way.
    #[tokio::test]
    async fn wrong_is_urgent_and_well_again_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(store_in(dir.path()));
        let somewhere = json!({"notify_format": "json", "notify_url": "https://notify.invalid/hook"});
        store.save_settings(&somewhere).await.unwrap();
        let (sender, mut queued) = mpsc::channel::<Message>(QUEUE_SIZE);
        let notifier = Notifier {
            store,
            logs: LogBuffer::new(10, false),
            queue: Mutex::new(Some(sender)),
            task: Mutex::new(None),
        };
        for wrong in [true, false] {
            notifier.copies(&crate::copies::Change {
                storage: "USB disk".into(),
                plans: vec!["Docs".into()],
                behind: wrong,
                days: 36,
            });
            let (_, text, urgent) = queued.try_recv().unwrap();
            assert_eq!((urgent, text.contains(" is behind: ")), (wrong, wrong), "{text}");
            let change = crate::rpo::Change {
                plan: "main".into(),
                breached: wrong,
                age: 30.0 * 3600.0,
            };
            notifier.objective("Docs", 24, &change);
            let (_, text, urgent) = queued.try_recv().unwrap();
            assert_eq!((urgent, text.contains(" is back within ")), (wrong, !wrong), "{text}");
        }
        // Somebody has to act before a time, or for another to go on.
        notifier.deletions("Docs", 2, 0, true);
        notifier.approval("ann", "DELETE /api/v1/plans/x", "");
        for words in [" will be deleted after ", " asks for an approval"] {
            let (_, text, urgent) = queued.try_recv().unwrap();
            assert!(urgent && text.contains(words), "{text}");
        }
    }

    /// What a retention at work is about to delete comes with each backup, and may be turned off; what is out of the
    /// ordinary is told all the same, unless nothing is.
    #[tokio::test]
    async fn the_usual_deletions_may_be_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(store_in(dir.path()));
        let (sender, mut queued) = mpsc::channel::<Message>(QUEUE_SIZE);
        let notifier = Notifier {
            store: Arc::clone(&store),
            logs: LogBuffer::new(10, false),
            queue: Mutex::new(Some(sender)),
            task: Mutex::new(None),
        };
        for (settings, usual, other) in [
            (json!({}), true, true),
            (json!({"notify_deletions": true, "notify_on": "always"}), true, true),
            (json!({"notify_deletions": false}), false, true),
            (json!({"notify_deletions": false, "notify_on": "always"}), false, true),
            (json!({"notify_deletions": true, "notify_on": "never"}), false, false),
        ] {
            let mut document = json!({"notify_format": "json", "notify_url": "https://notify.invalid/hook"});
            document
                .as_object_mut()
                .unwrap()
                .extend(settings.as_object().unwrap().clone());
            store.save_settings(&document).await.unwrap();
            notifier.deletions("Docs", 1, 0, true);
            let first = queued.try_recv();
            assert_eq!(first.is_ok(), usual, "{settings}");
            notifier.deletions("Docs", 9, 0, false);
            let second = queued.try_recv();
            assert_eq!(second.is_ok(), other, "{settings}");
            if let Ok((_, text, urgent)) = second {
                assert!(urgent && text.contains(" 9 snapshots of Docs will be deleted "), "{text}");
            }
        }
    }

    #[tokio::test]
    async fn summary_of_the_week() {
        let names: BTreeMap<String, String> = [("a".to_string(), "Docs".to_string())].into_iter().collect();
        let fine = json!({"backups": 14, "success_rate": 1.0, "plans": [{"id": "a", "state": "ok"}]});
        let (text, urgent) = summary_text(&fine, &names, "en");
        assert_eq!(
            text,
            "QuickRest: the last 7 days, 14 backups, 100% went well.\nEvery plan backs up on time."
        );
        assert!(!urgent);
        let bad = json!({"backups": 0, "success_rate": null, "plans": [
            {"id": "a", "state": "failing"}, {"id": "b", "state": "late"}, {"id": "c", "state": "off"}]});
        let (text, urgent) = summary_text(&bad, &names, "en");
        assert!(urgent);
        assert_eq!(
            text.lines().collect::<Vec<_>>(),
            [
                "QuickRest: the last 7 days, 0 backups, — went well.",
                "2 plans need a look:",
                "- Docs: its last backup failed",
                "- b: no backup since its last scheduled run"
            ]
        );
        // One with a warning alone is said, and is not urgent.
        for (state, words, wanted) in [
            ("damaged", "a check or a restore test found errors in its backups", true),
            ("unproven", "its last check or restore test could not be made", false),
            ("behind", "a copy of it is behind", false),
        ] {
            let board = json!({"backups": 7, "success_rate": 1.0, "plans": [{"id": "a", "state": state}]});
            let (text, urgent) = summary_text(&board, &names, "en");
            assert!(text.contains(words), "{text}");
            assert_eq!(urgent, wanted, "{state}");
        }
        let warned = json!({"backups": 7, "success_rate": 1.0, "plans": [{"id": "a", "state": "warned"}]});
        let (text, urgent) = summary_text(&warned, &names, "en");
        assert!(
            text.ends_with("1 plan needs a look:\n- Docs: its last backup ended with a warning") && !urgent,
            "{text}"
        );
        let one = json!({"plans": [{"id": "a", "state": "never"}]});
        assert!(
            summary_text(&one, &names, "en")
                .0
                .contains("1 plan needs a look:\n- Docs: never backed up")
        );
    }

    /// A message that cannot be sent is tried again until it goes, or is given up; the others go
    /// meanwhile, and one that goes through brings those that waited with it.
    #[tokio::test]
    async fn a_message_that_cannot_be_sent_is_tried_again() {
        let logs = LogBuffer::new(100, false);
        let told = |text: &str| logs.since(0).iter().filter(|l| l.text.contains(text)).count();
        let (sender, receiver) = mpsc::channel::<Message>(10);
        let target = Target::Web("https://notify.invalid/hook".into(), "json".into());
        let down = std::sync::atomic::AtomicBool::new(true);
        let sent: Mutex<Vec<String>> = Mutex::default();
        let now_goes = Mutex::new(Some(target.clone()));
        let send = async |to: &Target, text: &str, _: bool| {
            if text == "never" {
                return Err(NotifyError::forbidden("not there"));
            }
            if down.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(NotifyError::failed("no route"));
            }
            let Target::Web(url, _) = to else { panic!("{to:?}") };
            lock(&sent).push(format!("{url} {text}"));
            Ok(())
        };
        let goes = || lock(&now_goes).clone();
        let ms = Duration::from_millis;
        let waits = [ms(20), ms(40)];
        let work = deliver(
            receiver,
            send,
            |text| format!("late {text}"),
            goes,
            &logs,
            None,
            (&waits, ms(1500)),
        );
        let ask = async {
            let until = async |what: &str, done: &dyn Fn() -> bool| {
                for _ in 0..1000 {
                    if done() {
                        return;
                    }
                    tokio::time::sleep(ms(10)).await;
                }
                panic!("{what}: {:?}", logs.since(0));
            };
            let say = async |text: &str| assert!(sender.send((target.clone(), text.into(), true)).await.is_ok());
            for text in ["first", "never", "second"] {
                say(text).await;
            }
            until("each said once", &|| told("Cannot send") == 3).await;
            tokio::time::sleep(ms(200)).await;
            assert_eq!((told("Cannot send"), lock(&sent).len()), (3, 0), "tried again without a word");
            // The address was wrong, and is put right: they go to the right one.
            *lock(&now_goes) = Some(Target::Web("right".into(), "json".into()));
            down.store(false, std::sync::atomic::Ordering::SeqCst);
            until("both go", &|| lock(&sent).len() == 2).await;
            lock(&sent).sort();
            assert_eq!(*lock(&sent), ["right late first", "right late second"]);
            until("said", &|| told("was sent now") == 2).await;
            // Down for longer than one is kept.
            down.store(true, std::sync::atomic::Ordering::SeqCst);
            say("third").await;
            until("given up", &|| told("given up") == 1).await;
            // The address is taken away: what waited goes nowhere.
            say("nobody's").await;
            until("nobody's", &|| told("no route") == 5).await;
            *lock(&now_goes) = None;
            until("dropped", &|| told("are off now") == 1).await;
            *lock(&now_goes) = Some(target.clone());
            // One that waits is lost with a stop, and said so.
            say("fourth").await;
            until("fourth", &|| told("no route") == 6).await;
            drop(sender);
        };
        tokio::join!(work, ask);
        assert_eq!(told("lost with this stop: 1"), 1);
        assert_eq!(lock(&sent).len(), 2);
    }

    /// That notifications do not get through is kept, since the first one, until one does or they go
    /// somewhere else; and not for one that may have arrived, nor while they go nowhere.
    #[tokio::test]
    async fn what_does_not_get_through_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(store_in(dir.path()));
        let notifier = Notifier::start(Arc::clone(&store), LogBuffer::new(100, false));
        let save = async |changes: Value| {
            let mut settings = serde_json::to_value(&store.config().settings).unwrap();
            settings.as_object_mut().unwrap().extend(changes.as_object().unwrap().clone());
            store.save_settings(&settings).await.unwrap();
        };
        save(json!({"notify_format": "json", "notify_url": "https://notify.invalid/hook"})).await;
        let failed = async |text: &str| keep_delivery(Some(&store.history), Err(NotifyError::failed(text))).await;
        assert_eq!(notifier.undelivered(), Value::Null);
        assert!(failed("no route").await.is_err());
        let first = notifier.undelivered();
        assert_eq!((&first["text"], &first["since"]), (&json!("no route"), &first["at"]));
        assert!(failed("401 Unauthorized").await.is_err());
        let again = notifier.undelivered();
        assert_eq!(
            (&again["text"], &again["since"]),
            (&json!("401 Unauthorized"), &first["since"])
        );
        assert!(again["at"].as_f64() > first["at"].as_f64());
        let unanswered = NotifyError {
            text: "too slow".into(),
            code: NOTIFY_UNANSWERED,
        };
        assert!(keep_delivery(Some(&store.history), Err(unanswered)).await.is_err());
        // Another setting leaves it there; where they go does not, nor does one that goes through.
        save(json!({"max_concurrent": 3})).await;
        assert_eq!(notifier.undelivered(), again);
        save(json!({"notify_on": "never"})).await;
        assert_eq!(notifier.undelivered(), Value::Null);
        save(json!({"notify_on": "always"})).await;
        assert_eq!(notifier.undelivered(), again);
        assert!(keep_delivery(Some(&store.history), Ok(())).await.is_ok());
        assert_eq!(notifier.undelivered(), Value::Null);
        for elsewhere in [
            json!({"notify_url": "https://other.invalid/hook"}),
            json!({"notify_format": "ntfy"}),
        ] {
            assert!(failed("no route").await.is_err());
            assert!(notifier.undelivered().is_object());
            save(elsewhere).await;
            assert_eq!(notifier.undelivered(), Value::Null);
        }
        // One that is really sent leaves it too.
        let message = (Target::of(&store).unwrap(), "x".to_string(), true);
        assert!(lock(&notifier.queue).clone().unwrap().try_send(message).is_ok());
        notifier.stop().await;
        assert!(notifier.undelivered().is_object());
    }

    /// A restore that a restart stopped looks as if it had ended, and nobody tries again a backup stopped too
    /// many times: both are told, whatever the notifications are on but for never.
    #[tokio::test]
    async fn what_a_restart_left_is_told() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(store_in(dir.path()));
        store.set_global_key("global-key-123").await.unwrap();
        let disk = local_storage(&store, dir.path(), "disk").await;
        let plan = plan_on(&store, dir.path(), &disk, "main", json!({"name": "Main"})).await.id;
        let (sender, mut queue) = mpsc::channel(8);
        let notifier = Notifier {
            store: Arc::clone(&store),
            logs: LogBuffer::new(10, false),
            queue: Mutex::new(Some(sender)),
            task: Mutex::new(None),
        };
        let mut old = |kind: &str, summary: Value| {
            let row = crate::history::OpRow {
                kind: kind.into(),
                plan: (kind == BACKUP).then(|| plan.clone()),
                repo: Some(plan.clone()),
                summary: Some(summary),
                ..Default::default()
            };
            notifier.left(&Record {
                id: 7,
                row,
                progress: None,
                log: None,
            });
            queue.try_recv().ok().map(|(_, text, urgent)| (text, urgent))
        };
        let restore = json!({"target": "/srv/restore/x"});
        assert!(old(RESTORE, restore.clone()).is_none(), "no address yet");
        let settings = json!({"notify_format": "json", "notify_url": "https://notify.invalid/hook"});
        store.save_settings(&settings).await.unwrap();
        let (text, urgent) = old(RESTORE, restore.clone()).unwrap();
        assert!(
            urgent && text.contains("stopped the restore of Main (/srv/restore/x): what it had"),
            "{text}"
        );
        let (text, urgent) = old(ARCHIVE, json!({"path": "/srv/photos", "resumes": 3})).unwrap();
        assert!(urgent && text.contains("/srv/photos") && !text.contains('{'), "{text}");
        let (text, _) = old(RESTORE, json!({})).unwrap();
        assert!(text.contains("stopped the restore of Main: what it had"), "{text}");
        let (text, _) = old(BACKUP, json!({"resumes": 9, "cuts": 3})).unwrap();
        assert!(
            text.contains("went down 4 times in a row during the backup of Main"),
            "{text}"
        );
        store
            .save_settings(&json!({"notify_format": "json", "notify_on": "never"}))
            .await
            .unwrap();
        assert!(old(RESTORE, restore).is_none());
    }

    /// That a file is ready to download is told to who asked for that, whatever is notified of the rest; and of what
    /// fails why, or not, as the settings have it.
    #[tokio::test]
    async fn what_is_told_of_an_operation() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(store_in(dir.path()));
        store.set_global_key("global-key-123").await.unwrap();
        let disk = local_storage(&store, dir.path(), "disk").await;
        let repo = plan_on(&store, dir.path(), &disk, "main", json!({"name": "Main"})).await;
        let (restic, _) = fake_restic(dir.path());
        let logs = LogBuffer::new(100, false);
        let restic = Arc::new(restic);
        let engine = Engine::new(
            Arc::clone(&store),
            Arc::clone(&restic),
            Arc::clone(&logs),
            "h",
            dir.path().join("tmp"),
            false,
        );
        engine.set_archives(Arc::new(crate::archives::Archives::new(dir.path().join("downloads"))));
        let notifier = Notifier::start(Arc::clone(&store), logs);
        let told = |op: &Operation| notifier.told_of(op).map(|(_, text, urgent)| (text, urgent));
        let settings = async |on: &str, details: bool| {
            let settings = json!({
                "notify_format": "json", "notify_url": "https://notify.invalid/hook", "notify_on": on, "notify_details": details,
            });
            store.save_settings(&settings).await.unwrap();
        };
        let ended = async |kind: &str, plan: Option<&str>, params: Value| {
            let op = engine.submit(kind, &repo.id, plan, "manual", params).await.unwrap();
            op.finished().await;
            op
        };
        // The repository is not there yet.
        let failed = ended(CHECK, None, Value::Null).await;
        settings("failure", true).await;
        let (text, urgent) = told(&failed).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert!(
            urgent && lines.len() == 2 && lines[0].starts_with("QuickRest: Check Main failed: "),
            "{text}"
        );
        settings("failure", false).await;
        assert_eq!(told(&failed), Some((lines[0].to_string(), true)));

        let target = store.target(store.config().repo(&repo.id).unwrap(), None).unwrap();
        let stop = tokio_util::sync::CancellationToken::new();
        let made = restic.run(&target, &["init".into()], None, None, None, false, &stop).await;
        assert_eq!(made.unwrap().exit_code, 0);
        let docs = dir.path().join("data/docs");
        std::fs::create_dir_all(&docs).unwrap();
        std::fs::write(docs.join("a.txt"), "hello").unwrap();
        let backup = ended(BACKUP, Some(&repo.id), Value::Null).await;
        assert_eq!(backup.status(), SUCCESS, "{}", backup.with_log());
        let asked = |notify: bool| json!({"snapshot": "latest", "path": docs, "archive": "tar", "by": "ann", NOTIFY: notify});
        let (awaited, other) = (
            ended(ARCHIVE, None, asked(true)).await,
            ended(ARCHIVE, None, asked(false)).await,
        );
        for op in [&awaited, &other] {
            assert_eq!(op.status(), SUCCESS, "{}", op.with_log());
        }
        for (on, which) in [
            ("failure", [true, false, false]),
            ("always", [true, true, true]),
            ("never", [false, false, false]),
        ] {
            settings(on, true).await;
            assert_eq!([&awaited, &other, &backup].map(|op| told(op).is_some()), which, "{on}");
        }
        settings("failure", true).await;
        let ready = format!("QuickRest: {} (Main) is ready to download.", docs.display());
        assert_eq!(told(&awaited), Some((ready, false)));
        notifier.stop().await;
    }

    #[tokio::test]
    async fn queues_what_the_settings_ask_for() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(store_in(dir.path()));
        store.set_global_key("global-key-123").await.unwrap();
        let disk = local_storage(&store, dir.path(), "disk").await;
        let repo = plan_on(&store, dir.path(), &disk, "main", json!({"name": "Main"})).await;
        let (restic, _) = fake_restic(dir.path());
        let logs = LogBuffer::new(100, false);
        let engine = Engine::new(
            Arc::clone(&store),
            Arc::new(restic),
            Arc::clone(&logs),
            "h",
            dir.path().join("tmp"),
            false,
        );
        let notifier = Notifier::start(Arc::clone(&store), Arc::clone(&logs));
        assert_eq!(notifier.test().await.unwrap_err().code, "notify_unset");
        // The repository was never initialized: the check fails.
        let failed = engine.submit(CHECK, &repo.id, None, "manual", Value::Null).await.unwrap();
        failed.finished().await;
        notifier.done(&failed);
        let breach = crate::rpo::Change {
            plan: repo.id.clone(),
            breached: true,
            age: 30.0 * 3600.0,
        };
        notifier.objective("Main", 24, &breach);
        let copies = crate::copies::Change {
            storage: "Far".into(),
            plans: vec!["Main".into()],
            behind: true,
            days: 36,
        };
        notifier.copies(&copies);
        notifier.deletions("Main", 2, 0, false);
        // An address on a public name that resolves nowhere: the send fails, and is logged.
        store
            .save_settings(&json!({"notify_format": "json", "notify_url": "https://notify.invalid/hook"}))
            .await
            .unwrap();
        // Notifications off: no summary either.
        let off = json!({"notify_format": "json", "notify_on": "never"});
        store.save_settings(&off).await.unwrap();
        notifier.summary(Arc::clone(&engine.history)).await;
        notifier.copies(&copies);
        store.save_settings(&json!({"notify_format": "json"})).await.unwrap();
        notifier.done(&failed);
        let key = engine
            .submit(KEY, &repo.id, None, "manual", json!({"new": "x"}))
            .await
            .unwrap();
        key.finished().await;
        notifier.done(&key);
        // A restore test that fails is told: here the repository cannot even be read.
        let test = engine.submit(VERIFY, &repo.id, None, "schedule", Value::Null).await.unwrap();
        test.finished().await;
        assert_eq!(test.status(), FAILED);
        notifier.done(&test);
        // So is a file that could not be prepared for download: who waits for it may have closed the page.
        engine.set_archives(Arc::new(crate::archives::Archives::new(dir.path().join("downloads"))));
        let wanted = json!({"snapshot": "latest", "path": "/srv", "archive": "zip"});
        let file = engine.submit(ARCHIVE, &repo.id, None, "manual", wanted).await.unwrap();
        file.finished().await;
        assert_eq!(file.status(), FAILED);
        notifier.done(&file);
        notifier.summary(Arc::clone(&engine.history)).await;
        notifier.objective("Main", 24, &breach);
        notifier.copies(&copies);
        notifier.deletions("Main", 2, 0, false);
        assert_eq!(notifier.name_of(&failed), "Main");
        assert_eq!(notifier.name_of(&file), "/srv (Main)");
        assert!(notifier.test().await.is_err());
        notifier.stop().await;
        let mut lines: Vec<String> = logs
            .since(0)
            .into_iter()
            .filter(|l| l.source == SOURCE_ALERTS)
            .map(|l| l.text)
            .collect();
        assert_eq!(lines.len(), 9, "{lines:?}");
        assert!(lines.pop().is_some_and(|l| l.contains("lost with this stop: 7")), "{lines:?}");
        assert_eq!(lines.iter().filter(|l| l.starts_with("Summary")).count(), 1, "{lines:?}");
        assert!(
            lines
                .iter()
                .all(|l| l.starts_with("Cannot send a notification") || l.starts_with("Summary"))
        );
        // Stopped: nothing more is queued.
        notifier.done(&failed);
        notifier.objective("Main", 24, &breach);
        notifier.copies(&copies);
        store.save_settings(&json!({"notify_on": "never"})).await.unwrap();
        notifier.objective("Main", 24, &breach);
        notifier.deletions("Main", 2, 0, false);
        notifier.stop().await;
    }
}
