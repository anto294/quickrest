//! Notifications of the operations that ended, in the language of the settings.
//!
//! settings.notify_on: "failure" sends the operations that failed or ended with a warning,
//! "always" those that succeeded too, "never" nothing. The operations are those that run with
//! nobody watching, or that people wait for (NOTIFIED_KINDS): backups, retention (the delayed
//! deletions run by themselves), prunes, checks, restore tests, restores, maintenance. The
//! texts are the notify.* keys of web/i18n/<lang>.json, the same files the page uses,
//! embedded in the binary. Messages go through a queue of at most QUEUE_SIZE to one sender
//! task, so an operation never waits for the server; a message that cannot be sent is
//! logged, never raised.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::assets;
use crate::config::LANGUAGES;
use crate::consts::SOURCE_ALERTS;
use crate::email::{self, Email};
use crate::engine::{BACKUP, CHECK, FORGET, MAINTAIN, Operation, PRUNE, RESTORE, VERIFY};
use crate::history::{FAILED, SUCCESS, WARNING};
use crate::notify::{self, NotifyError};
use crate::procs::{LogBuffer, lock};
use crate::store::Store;

/// The days the summary covers.
const SUMMARY_DAYS: i64 = 7;
/// The messages waiting to be sent, at most.
pub const QUEUE_SIZE: usize = 100;
/// The kinds of operations notified: those a schedule runs with nobody watching (a restore
/// test that fails is the news it exists for) and those people wait for.
pub const NOTIFIED_KINDS: &[&str] = &[BACKUP, FORGET, PRUNE, CHECK, VERIFY, RESTORE, MAINTAIN];
/// How long stop waits for the message being sent.
const STOP_WAIT: Duration = Duration::from_secs(15);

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
//   message
// ---------------------------
/// The text of the notification of an operation that ended.
pub fn message(kind: &str, status: &str, error_code: Option<&str>, error: Option<&str>, name: &str, language: &str) -> String {
    let table = texts(language);
    let kind = table.get(&format!("kind.{kind}")).map_or(kind, String::as_str);
    let template = table
        .get(&format!("notify.{status}"))
        .map_or("{kind} {name}: {status} {error}", String::as_str);
    let error = error_code.map_or(String::new(), |code| {
        table
            .get(&format!("error.{code}"))
            .cloned()
            .unwrap_or_else(|| error.unwrap_or(code).to_string())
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
//   summary_text
// ---------------------------
/// The summary of a week from the dashboard's summary of 7 days: the backups and how many
/// went well, then the plans that need a look (failing, late, never backed up), each with
/// why; and whether one does (sent as urgent).
pub fn summary_text(board: &Value, names: &BTreeMap<String, String>, language: &str) -> (String, bool) {
    let table = texts(language);
    let text = |key: &str| table.get(key).cloned().unwrap_or_else(|| key.to_string());
    let backups = board.get("backups").and_then(Value::as_u64).unwrap_or(0);
    let rate = board
        .get("success_rate")
        .and_then(Value::as_f64)
        .map_or_else(|| "—".to_string(), |r| format!("{:.0}%", r * 100.0));
    let mut lines = vec![
        text("notify.summary_head")
            .replace("{count}", &backups.to_string())
            .replace("{rate}", &rate),
    ];
    let mut bad = Vec::new();
    for plan in board.get("plans").and_then(Value::as_array).into_iter().flatten() {
        let state = plan.get("state").and_then(Value::as_str).unwrap_or_default();
        if matches!(state, "failing" | "late" | "never") {
            let id = plan.get("id").and_then(Value::as_str).unwrap_or_default();
            let name = names.get(id).map_or(id, String::as_str);
            bad.push(format!("- {name}: {}", text(&format!("notify.summary_{state}"))));
        }
    }
    let urgent = !bad.is_empty();
    if urgent {
        let key = if bad.len() == 1 {
            "notify.summary_look_one"
        } else {
            "notify.summary_look"
        };
        lines.push(text(key).replace("{count}", &bad.len().to_string()));
        lines.extend(bad);
    } else {
        lines.push(text("notify.summary_fine"));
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
        let (sender, mut receiver) = mpsc::channel::<Message>(QUEUE_SIZE);
        let log = Arc::clone(&logs);
        let task = tokio::spawn(async move {
            while let Some((target, text, urgent)) = receiver.recv().await {
                if let Err(err) = target.send(&text, urgent).await {
                    log.add(SOURCE_ALERTS, &format!("Cannot send a notification: {}", err.text));
                }
            }
        });
        Arc::new(Self {
            store,
            logs,
            queue: Mutex::new(Some(sender)),
            task: Mutex::new(Some(task)),
        })
    }

    /// The name shown for an operation: its plan's, else its repository's.
    fn name_of(&self, op: &Operation) -> String {
        let config = self.store.config();
        op.plan
            .as_deref()
            .and_then(|id| config.plan(id))
            .map(|p| p.name.clone())
            .or_else(|| config.repo(&op.repo).map(|r| r.name.clone()))
            .unwrap_or_else(|| op.repo.clone())
    }

    /// An operation ended: queue its message when the settings ask for it. Never fails, never waits.
    pub fn done(&self, op: &Operation) {
        let settings = self.store.config().settings.clone();
        let status = op.status();
        if settings.notify_on == "never" || !NOTIFIED_KINDS.contains(&op.kind.as_str()) {
            return;
        }
        let Some(target) = Target::of(&self.store) else {
            return;
        };
        let bad = status == FAILED || status == WARNING;
        if !bad && (settings.notify_on != "always" || status != SUCCESS) {
            return;
        }
        let row = op.row();
        let text = named(
            &settings.instance_name,
            message(
                &op.kind,
                &status,
                row.error_code.as_deref(),
                row.error.as_deref(),
                &self.name_of(op),
                &settings.notify_language,
            ),
        );
        let Some(queue) = lock(&self.queue).clone() else {
            return;
        };
        if queue.try_send((target, text, bad)).is_err() {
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
        let text = table
            .get(key)
            .cloned()
            .unwrap_or_else(|| key.to_string())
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
        let settings = self.store.config().settings.clone();
        if settings.notify_on == "never" {
            return;
        }
        let Some(target) = Target::of(&self.store) else {
            return;
        };
        let table = texts(&settings.notify_language);
        let key = "notify.history_unwritable";
        let text = table
            .get(key)
            .cloned()
            .unwrap_or_else(|| key.to_string())
            .replace("{error}", error);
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
    /// Queued unless notifications are off, whatever they are on (someone may want to keep
    /// them). Never fails, never waits.
    pub fn deletions(&self, repo: &str, count: usize, due: i64) {
        let settings = self.store.config().settings.clone();
        if settings.notify_on == "never" {
            return;
        }
        let Some(target) = Target::of(&self.store) else {
            return;
        };
        let text = texts(&settings.notify_language)
            .get("notify.deletions_waiting")
            .cloned()
            .unwrap_or_else(|| "notify.deletions_waiting".to_string())
            .replace("{count}", &count.to_string())
            .replace("{repo}", repo)
            .replace("{due}", &crate::deletions::local_time(due));
        let text = named(&settings.instance_name, text);
        let Some(queue) = lock(&self.queue).clone() else {
            return;
        };
        if queue.try_send((target, text, false)).is_err() {
            self.logs
                .add(SOURCE_ALERTS, "Too many notifications waiting: one was dropped");
        }
    }

    /// Someone asked for an approval (four eyes): who, what (method and path) and why.
    /// Queued unless notifications are off, whatever they are on (an admin must act).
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
        if queue.try_send((target, text, false)).is_err() {
            self.logs
                .add(SOURCE_ALERTS, "Too many notifications waiting: one was dropped");
        }
    }

    /// Queue the summary of the last 7 days, when notifications go somewhere and are not
    /// off; logged.
    pub async fn summary(&self, history: Arc<crate::history::History>) {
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
        target.send(&text, false).await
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
        assert_eq!(named("", "text".into()), "text");
        assert_eq!(named("Office", "text".into()), "[Office] text");
        assert_eq!(
            texts("en").get("notify.test").map(String::as_str),
            Some("QuickRest: test notification")
        );
        assert!(read_texts("none").is_empty());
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
        let one = json!({"plans": [{"id": "a", "state": "never"}]});
        assert!(
            summary_text(&one, &names, "en")
                .0
                .contains("1 plan needs a look:\n- Docs: never backed up")
        );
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
        notifier.deletions("Main", 2, 0);
        // An address on a public name that resolves nowhere: the send fails, and is logged.
        store
            .save_settings(&json!({"notify_format": "json", "notify_url": "https://notify.invalid/hook"}))
            .await
            .unwrap();
        // Notifications off: no summary either.
        let off = json!({"notify_format": "json", "notify_on": "never"});
        store.save_settings(&off).await.unwrap();
        notifier.summary(Arc::clone(&engine.history)).await;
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
        notifier.summary(Arc::clone(&engine.history)).await;
        notifier.objective("Main", 24, &breach);
        notifier.deletions("Main", 2, 0);
        assert_eq!(notifier.name_of(&failed), "Main");
        assert!(notifier.test().await.is_err());
        notifier.stop().await;
        let lines: Vec<String> = logs
            .since(0)
            .into_iter()
            .filter(|l| l.source == SOURCE_ALERTS)
            .map(|l| l.text)
            .collect();
        assert_eq!(lines.len(), 6, "{lines:?}");
        assert_eq!(lines.iter().filter(|l| l.starts_with("Summary")).count(), 1, "{lines:?}");
        assert!(
            lines
                .iter()
                .all(|l| l.starts_with("Cannot send a notification") || l.starts_with("Summary"))
        );
        // Stopped: nothing more is queued.
        notifier.done(&failed);
        notifier.objective("Main", 24, &breach);
        store.save_settings(&json!({"notify_on": "never"})).await.unwrap();
        notifier.objective("Main", 24, &breach);
        notifier.deletions("Main", 2, 0);
        notifier.stop().await;
    }
}
