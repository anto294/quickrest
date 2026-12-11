//! Notifications of the operations that ended, in the language of the settings.
//!
//! settings.notify_on: "failure" sends the operations that failed or ended with a warning,
//! "always" every backup, prune, check and restore that succeeded too, "never" nothing. The
//! texts are the notify.* keys of web/i18n/<lang>.json, the same files the page uses,
//! embedded in the binary. Messages go through a queue of at most QUEUE_SIZE to one sender
//! task, so an operation never waits for the server; a message that cannot be sent is
//! logged, never raised.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::assets;
use crate::config::LANGUAGES;
use crate::consts::SOURCE_ALERTS;
use crate::engine::{BACKUP, CHECK, Operation, PRUNE, RESTORE};
use crate::history::{FAILED, SUCCESS, WARNING};
use crate::notify::{self, NotifyError};
use crate::procs::{LogBuffer, lock};
use crate::store::Store;

/// The messages waiting to be sent, at most.
pub const QUEUE_SIZE: usize = 100;
/// The kinds of operations notified.
pub const NOTIFIED_KINDS: &[&str] = &[BACKUP, PRUNE, CHECK, RESTORE];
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

/// A message to send: (address, format, text, urgent).
type Message = (String, String, String, bool);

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
            while let Some((url, format, text, urgent)) = receiver.recv().await {
                if let Err(err) = notify::send(&url, &format, &text, urgent).await {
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
        let url = self.store.vault().notify_url().to_string();
        let status = op.status();
        if url.is_empty() || settings.notify_on == "never" || !NOTIFIED_KINDS.contains(&op.kind.as_str()) {
            return;
        }
        let bad = status == FAILED || status == WARNING;
        if !bad && (settings.notify_on != "always" || status != SUCCESS) {
            return;
        }
        let row = op.row();
        let text = message(
            &op.kind,
            &status,
            row.error_code.as_deref(),
            row.error.as_deref(),
            &self.name_of(op),
            &settings.notify_language,
        );
        let Some(queue) = lock(&self.queue).clone() else {
            return;
        };
        if queue.try_send((url, settings.notify_format, text, bad)).is_err() {
            self.logs
                .add(SOURCE_ALERTS, "Too many notifications waiting: one was dropped");
        }
    }

    /// Send a test message now.
    pub async fn test(&self) -> Result<(), NotifyError> {
        let settings = self.store.config().settings.clone();
        let url = self.store.vault().notify_url().to_string();
        if url.is_empty() {
            return Err(NotifyError {
                text: "no address".into(),
                code: "notify_unset",
            });
        }
        let text = texts(&settings.notify_language)
            .get("notify.test")
            .cloned()
            .unwrap_or_else(|| "quickrest: test".into());
        notify::send(&url, &settings.notify_format, &text, false).await
    }

    /// Let the sender finish what is queued (at most STOP_WAIT), then stop it.
    pub async fn stop(&self) {
        lock(&self.queue).take();
        let task = lock(&self.task).take();
        if let Some(mut task) = task {
            if tokio::time::timeout(STOP_WAIT, &mut task).await.is_err() {
                task.abort();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Engine, KEY};
    use crate::restic::tests::fake_restic;
    use crate::store::tests::store_in;
    use serde_json::json;

    #[test]
    fn messages_in_a_language() {
        assert_eq!(
            message(BACKUP, SUCCESS, None, None, "Docs", "en"),
            "quickrest: Backup Docs completed"
        );
        assert_eq!(
            message(PRUNE, FAILED, Some("repo_locked_x"), Some("locked"), "Main", "xx"),
            "quickrest: Prune Main failed: locked"
        );
        assert_eq!(message("odd", "odd", None, None, "N", "it"), "odd N: odd");
        assert_eq!(
            texts("en").get("notify.test").map(String::as_str),
            Some("quickrest: test notification")
        );
        assert!(read_texts("none").is_empty());
    }

    #[tokio::test]
    async fn queues_what_the_settings_ask_for() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(store_in(dir.path()));
        store.set_global_key("global-key-123").await.unwrap();
        let url = dir.path().join("repos/main").to_string_lossy().into_owned();
        let (repo, change) = store.check_repo(None, &json!({"name": "Main", "url": url})).unwrap();
        store.commit_repo(repo.clone(), change).await.unwrap();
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
        // An address on a public name that resolves nowhere: the send fails, and is logged.
        store
            .save_settings(&json!({"notify_format": "json", "notify_url": "https://notify.invalid/hook"}))
            .await
            .unwrap();
        notifier.done(&failed);
        let key = engine
            .submit(KEY, &repo.id, None, "manual", json!({"new": "x"}))
            .await
            .unwrap();
        key.finished().await;
        notifier.done(&key);
        assert_eq!(notifier.name_of(&failed), "Main");
        assert!(notifier.test().await.is_err());
        notifier.stop().await;
        let lines: Vec<String> = logs
            .since(0)
            .into_iter()
            .filter(|l| l.source == SOURCE_ALERTS)
            .map(|l| l.text)
            .collect();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].starts_with("Cannot send a notification"));
        // Stopped: nothing more is queued.
        notifier.done(&failed);
        notifier.stop().await;
    }
}
