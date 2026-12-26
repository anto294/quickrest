//! Four-eyes approval: with it on, every protected operation (a key, quickrest's own state,
//! deleting snapshots, maintenance, the console's writes, a retention that keeps less, the
//! people, the tokens, single sign-on, an update) waits until another admin approves it.
//!
//! The gateway keeps the requests: a protected request that no approval covers becomes a
//! request for approval (who, the method, the path and the body), and the answer says so.
//! Another admin sees it, with its body (secrets masked), and approves or denies it. The
//! person who asked then sends the very same request again (the page does it by itself) and
//! it passes, once, within APPROVED_FOR: the approval holds the SHA-256 of the body, so what
//! runs is what was approved. The person still proves they are at the keyboard (password or
//! a sign-in again at the provider), as without four eyes.
//!
//! The requests live in memory only: their bodies may hold a new key or a password, and a
//! restart of the gateway drops them (someone asks again). The setting is in four_eyes.json
//! in the gateway's folder, or forced by FOUR_EYES=true (on, the page cannot turn it off)
//! or FOUR_EYES=false (off: the way back in when no second admin can approve).

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::auth::{Identity, Kind};
use crate::clock::SLACK;
use crate::consts::Env;
use crate::{random, storage, text};

/// The setting made in the page.
pub const SETTINGS_FILE: &str = "four_eyes.json";
/// A request not decided within this long ends (seconds).
pub const PENDING_FOR: i64 = 24 * 3600;
/// An approved request must be sent again within this long (seconds).
pub const APPROVED_FOR: i64 = 3600;
/// Decided requests are listed this long (seconds).
pub const KEPT_FOR: i64 = 7 * 24 * 3600;
/// Requests kept at most, decided ones first to go.
const MAX_KEPT: usize = 200;
/// Requests waiting at most.
const MAX_PENDING: usize = 100;
/// Requests waiting of one person at most.
const MAX_PENDING_PER_PERSON: usize = 10;
/// A body longer than this is not shown, only its size and hash.
const MAX_SHOWN: usize = 64 * 1024;
/// The longest reason.
const MAX_REASON: usize = 300;
/// The letters of an ID.
const ID_ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
/// The fields of a body shown masked: their names hold one of these. The addresses of the
/// notifications and of a health check are secrets too: whoever has one can write there.
const SECRET_FIELDS: &[&str] = &[
    "notify_url",
    "healthcheck_url",
    "pass",
    "secret",
    "token",
    "key",
    "code",
    "new",
    "confirm",
    "phrase",
    "credential",
];
/// The fields whose whole content is shown masked, whatever the names inside.
const NESTED_SECRETS: &[&str] = &["login"];

// ---------------------------
//   Status
// ---------------------------
/// Where a request is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// Waiting for another admin.
    Pending,
    /// Approved: the person may send it again, once.
    Approved,
    /// Refused by an admin.
    Denied,
    /// Withdrawn by the person who asked.
    Cancelled,
    /// Sent again after the approval: done.
    Used,
    /// Not decided, or not used, in time.
    Expired,
}

// ---------------------------
//   Approval
// ---------------------------
/// A request for approval.
#[derive(Debug, Clone)]
pub struct Approval {
    /// Its ID.
    pub id: String,
    /// Who asked, as the audit names them.
    pub asked_by: String,
    /// Who asked, as a person (person()).
    asker: String,
    /// When (Unix seconds).
    pub asked_at: i64,
    /// The method.
    pub method: String,
    /// The path, with its query.
    pub path: String,
    /// The body, when short enough to show.
    body: Vec<u8>,
    /// Its length.
    body_len: usize,
    /// Its SHA-256.
    hash: [u8; 32],
    /// Why, in the words of who asked.
    pub reason: String,
    /// Where it is.
    pub status: Status,
    /// Who decided (approved, denied), as the audit names them.
    pub decided_by: String,
    /// When it was decided, used, cancelled or ended.
    pub decided_at: Option<i64>,
    /// The note of who decided.
    pub note: String,
}

// ---------------------------
//   Approval impl
// ---------------------------
impl Approval {
    /// For the page: everything but the hash, the body as JSON with its secrets masked.
    pub fn public(&self) -> Value {
        let shown = if self.body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice::<Value>(&self.body).map_or(Value::Null, |v| masked(&v, "", false))
        };
        json!({
            "id": self.id,
            "asked_by": self.asked_by,
            "asked_at": self.asked_at,
            "method": self.method,
            "path": self.path,
            "body": shown,
            "body_size": self.body_len,
            "body_sha256": hex::encode(self.hash),
            "reason": self.reason,
            "status": self.status,
            "decided_by": self.decided_by,
            "decided_at": self.decided_at,
            "note": self.note,
        })
    }
}

// ---------------------------
//   masked
// ---------------------------
/// A JSON value with the strings of secret-looking fields replaced: the approver sees what
/// changes, not the new key or password. Under a secret-looking field, or under one of
/// NESTED_SECRETS, every string is replaced whatever its own name (the keys of a recovery
/// are named by repository, the login of a storage by rclone's options).
fn masked(value: &Value, name: &str, under: bool) -> Value {
    let secret = under || {
        let name = name.to_ascii_lowercase();
        SECRET_FIELDS.iter().any(|s| name.contains(s)) || NESTED_SECRETS.contains(&name.as_str())
    };
    match value {
        Value::String(_) if secret => json!("••••••"),
        Value::Object(map) => Value::Object(map.iter().map(|(k, v)| (k.clone(), masked(v, k, secret))).collect()),
        Value::Array(items) => Value::Array(items.iter().map(|v| masked(v, name, secret)).collect()),
        other => other.clone(),
    }
}

// ---------------------------
//   mine
// ---------------------------
/// A request for the page of the person me, saying whether it is theirs.
fn mine(approval: &Approval, me: &str) -> Value {
    let mut shown = approval.public();
    shown["mine"] = json!(approval.asker == me);
    shown
}

// ---------------------------
//   person
// ---------------------------
/// Who someone is, for "not the same person": a person of the provider by issuer and
/// subject, the main account by its kind alone (there is one, and it may rename itself:
/// under a new name it is still the same person), anyone else by kind and name.
pub fn person(who: &Identity) -> String {
    match who.kind {
        Kind::Sso => format!("sso {}", who.subject),
        Kind::Owner => "Owner".to_string(),
        _ => format!("{:?} {}", who.kind, who.name),
    }
}

// ---------------------------
//   Gate
// ---------------------------
/// What a protected request meets.
#[derive(Debug)]
pub enum Gate {
    /// An approval covers it: it passes (now used). The ID and who approved.
    Pass(String, String),
    /// It waits for approval: the request (and whether it was just made).
    Asked(Value, bool),
    /// No more requests may wait: the page's code.
    Refused(&'static str),
}

// ---------------------------
//   ApprovalError
// ---------------------------
/// A change of the setting that cannot be made.
#[derive(Debug)]
pub enum ApprovalError {
    /// The page's code.
    Code(&'static str),
    /// four_eyes.json could not be written.
    Io(io::Error),
}

// ---------------------------
//   lock
// ---------------------------
/// Take a mutex; a poisoned one is used as it is.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------
//   Approvals
// ---------------------------
/// The setting and the requests.
pub struct Approvals {
    /// four_eyes.json.
    path: PathBuf,
    /// FOUR_EYES: Some when the environment decides.
    forced: Option<bool>,
    /// The page's setting.
    enabled: Mutex<bool>,
    /// The requests, oldest first.
    list: Mutex<Vec<Approval>>,
    /// What is wrong with four_eyes.json or FOUR_EYES, else empty.
    pub problem: String,
}

// ---------------------------
//   Approvals impl
// ---------------------------
impl Approvals {
    /// The setting of FOUR_EYES, else of four_eyes.json in folder (a file that cannot be
    /// read keeps four eyes on: off would be the weaker side).
    pub fn new(folder: &Path, env: &Env) -> Self {
        let path = folder.join(SETTINGS_FILE);
        let mut problem = String::new();
        let forced = match env.get("FOUR_EYES").map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            None | Some("") => None,
            Some("true" | "1" | "yes" | "on") => Some(true),
            Some("false" | "0" | "no" | "off") => Some(false),
            Some(other) => {
                problem = format!("FOUR_EYES {other:?} is neither true nor false: four eyes are on");
                Some(true)
            }
        };
        let enabled = match storage::read_small(&path, 4096) {
            Ok(None) => false,
            Ok(Some(data)) => serde_json::from_slice::<Value>(&data)
                .ok()
                .and_then(|v| v["enabled"].as_bool())
                .unwrap_or_else(|| {
                    problem = format!("{SETTINGS_FILE} is not valid: four eyes are on");
                    true
                }),
            Err(err) => {
                problem = format!("{SETTINGS_FILE} cannot be read ({err}): four eyes are on");
                true
            }
        };
        Self {
            path,
            forced,
            enabled: Mutex::new(enabled),
            list: Mutex::new(Vec::new()),
            problem,
        }
    }

    /// Whether protected operations need another admin's approval.
    pub fn enabled(&self) -> bool {
        self.forced.unwrap_or_else(|| *lock(&self.enabled))
    }

    /// Whether the environment decides (the page cannot change it).
    pub fn forced(&self) -> bool {
        self.forced.is_some()
    }

    /// Turn four eyes on or off (from the page). Blocking (a write).
    pub fn set_enabled(&self, on: bool) -> Result<(), ApprovalError> {
        if self.forced.is_some() {
            return Err(ApprovalError::Code("four_eyes_from_env"));
        }
        storage::write_atomic(&self.path, json!({"enabled": on}).to_string().as_bytes()).map_err(ApprovalError::Io)?;
        *lock(&self.enabled) = on;
        if !on {
            // Nothing waits for an approval that is no longer asked.
            let now = crate::totp::now();
            for approval in lock(&self.list).iter_mut().filter(|a| a.status == Status::Pending) {
                approval.status = Status::Cancelled;
                approval.decided_at = Some(now);
            }
        }
        Ok(())
    }

    /// End what waited or was approved too long, and forget what was decided long ago.
    fn tidy(list: &mut Vec<Approval>, now: i64) {
        // One dated later than now, by a clock that was wrong, would last for years.
        let over = |at: i64, span: i64| !(-SLACK..=span).contains(&(now - at));
        for approval in list.iter_mut() {
            let ended = match approval.status {
                Status::Pending => over(approval.asked_at, PENDING_FOR),
                Status::Approved => approval.decided_at.is_some_and(|at| over(at, APPROVED_FOR)),
                _ => false,
            };
            if ended {
                approval.status = Status::Expired;
                approval.decided_at = Some(now);
            }
        }
        list.retain(|a| a.status == Status::Pending || a.decided_at.is_none_or(|at| now - at <= KEPT_FOR));
        while list.len() > MAX_KEPT {
            match list.iter().position(|a| a.status != Status::Pending) {
                Some(at) => list.remove(at),
                None => break,
            };
        }
    }

    /// A protected request of who: it passes when an approval of the same person covers
    /// the same method, path and body (the approval is then used); else it waits, as a
    /// request made now or the one already waiting.
    pub fn gate(&self, who: &Identity, method: &str, path: &str, body: &[u8], reason: &str) -> Gate {
        let now = crate::totp::now();
        let asker = person(who);
        let hash: [u8; 32] = Sha256::digest(body).into();
        let mut list = lock(&self.list);
        Self::tidy(&mut list, now);
        let same = |a: &Approval| a.asker == asker && a.method == method && a.path == path && a.hash == hash;
        if let Some(approval) = list.iter_mut().find(|a| a.status == Status::Approved && same(a)) {
            approval.status = Status::Used;
            approval.decided_at = Some(now);
            return Gate::Pass(approval.id.clone(), approval.decided_by.clone());
        }
        if let Some(approval) = list.iter().find(|a| a.status == Status::Pending && same(a)) {
            return Gate::Asked(approval.public(), false);
        }
        let waiting = list.iter().filter(|a| a.status == Status::Pending);
        if waiting.clone().count() >= MAX_PENDING || waiting.filter(|a| a.asker == asker).count() >= MAX_PENDING_PER_PERSON {
            return Gate::Refused("too_many_approvals");
        }
        let reason: String = text::clip(reason.trim(), MAX_REASON)
            .chars()
            .filter(|c| text::printable(&c.to_string()))
            .collect();
        let approval = Approval {
            id: random::choice(ID_ALPHABET, 8),
            asked_by: who.audit_name(),
            asker,
            asked_at: now,
            method: method.to_string(),
            path: path.to_string(),
            body: if body.len() <= MAX_SHOWN { body.to_vec() } else { Vec::new() },
            body_len: body.len(),
            hash,
            reason,
            status: Status::Pending,
            decided_by: String::new(),
            decided_at: None,
            note: String::new(),
        };
        let shown = approval.public();
        list.push(approval);
        Gate::Asked(shown, true)
    }

    /// The requests who may see, newest first: an admin all of them, anyone else their
    /// own; each says whether it is who's own (mine).
    pub fn list(&self, who: &Identity) -> Vec<Value> {
        let mut list = lock(&self.list);
        Self::tidy(&mut list, crate::totp::now());
        let me = person(who);
        list.iter()
            .rev()
            .filter(|a| who.is_admin() || a.asker == me)
            .map(|a| mine(a, &me))
            .collect()
    }

    /// How many requests wait for who: for an admin, those of others to decide; for
    /// anyone else, their own.
    pub fn waiting(&self, who: &Identity) -> usize {
        let mut list = lock(&self.list);
        Self::tidy(&mut list, crate::totp::now());
        let me = person(who);
        list.iter()
            .filter(|a| a.status == Status::Pending && (if who.is_admin() { a.asker != me } else { a.asker == me }))
            .count()
    }

    /// One request, for an admin or the person who asked.
    pub fn get(&self, id: &str, who: &Identity) -> Option<Value> {
        let mut list = lock(&self.list);
        Self::tidy(&mut list, crate::totp::now());
        let me = person(who);
        list.iter()
            .find(|a| a.id == id && (who.is_admin() || a.asker == me))
            .map(|a| mine(a, &me))
    }

    /// Approve a request: by an admin (the caller checks) who is not the person who asked.
    pub fn approve(&self, id: &str, approver: &Identity, note: &str) -> Result<Approval, &'static str> {
        let now = crate::totp::now();
        let mut list = lock(&self.list);
        Self::tidy(&mut list, now);
        let approval = list.iter_mut().find(|a| a.id == id).ok_or("not_found")?;
        if approval.status != Status::Pending {
            return Err("approval_decided");
        }
        if approval.asker == person(approver) {
            return Err("approval_own");
        }
        approval.status = Status::Approved;
        approval.decided_by = approver.audit_name();
        approval.decided_at = Some(now);
        approval.note = text::clip(note.trim(), MAX_REASON);
        Ok(approval.clone())
    }

    /// Deny a request (an admin), or withdraw it (the person who asked, even approved).
    pub fn deny(&self, id: &str, who: &Identity, note: &str) -> Result<Approval, &'static str> {
        let now = crate::totp::now();
        let mut list = lock(&self.list);
        Self::tidy(&mut list, now);
        let me = person(who);
        let approval = list
            .iter_mut()
            .find(|a| a.id == id && (who.is_admin() || a.asker == me))
            .ok_or("not_found")?;
        let own = approval.asker == me;
        let open = approval.status == Status::Pending || (own && approval.status == Status::Approved);
        if !open {
            return Err("approval_decided");
        }
        approval.status = if own { Status::Cancelled } else { Status::Denied };
        approval.decided_by = who.audit_name();
        approval.decided_at = Some(now);
        approval.note = text::clip(note.trim(), MAX_REASON);
        Ok(approval.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roles;

    /// Someone of kind with roles.
    fn someone(name: &str, kind: Kind, admin: bool) -> Identity {
        Identity {
            name: name.into(),
            kind,
            roles: vec![if admin { roles::ADMIN } else { roles::OPERATOR }.into()],
            plans: None,
            subject: if kind == Kind::Sso {
                format!("https://id {name}")
            } else {
                String::new()
            },
        }
    }

    #[test]
    fn setting() {
        let dir = tempfile::tempdir().unwrap();
        let env = |value: &str| -> Env { [("FOUR_EYES".to_string(), value.to_string())].into_iter().collect() };
        let approvals = Approvals::new(dir.path(), &Env::new());
        assert!(!approvals.enabled() && !approvals.forced());
        approvals.set_enabled(true).unwrap();
        assert!(Approvals::new(dir.path(), &Env::new()).enabled());
        assert!(!Approvals::new(dir.path(), &env("false")).enabled(), "the way back in");
        let forced = Approvals::new(dir.path(), &env("on"));
        assert!(forced.enabled() && forced.forced());
        assert!(matches!(
            forced.set_enabled(false),
            Err(ApprovalError::Code("four_eyes_from_env"))
        ));
        let odd = Approvals::new(dir.path(), &env("maybe"));
        assert!(odd.enabled() && !odd.problem.is_empty());
        std::fs::write(dir.path().join(SETTINGS_FILE), "nope").unwrap();
        let broken = Approvals::new(dir.path(), &Env::new());
        assert!(
            broken.enabled() && !broken.problem.is_empty(),
            "a broken file keeps four eyes on"
        );
    }

    /// A request that brings the configuration back holds a whole recovery kit: who approves it sees which
    /// storages it is of, and no key nor login.
    #[tokio::test]
    async fn a_kit_shows_no_key() {
        use crate::store::tests::{plan_on, store_in};
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let nas = json!({"name": "Nas", "kind": "rclone", "rclone_type": "sftp", "options": {"host": "nas.lan", "user": "me"},
            "secrets": {"pass": "sftp-secret-1"}});
        let nas = store.save_storage(None, &nas).await.unwrap().id;
        let own = json!({"own_key": true, "password": "own-secret-1234"});
        let plan = plan_on(&store, dir.path(), &nas, "main", own).await;
        store.set_recovery_key(&plan.id, "recovery-secret-1").await.unwrap();
        let kit = crate::recovery::kit(&store.config(), &store.vault(), "h");
        let whole = kit.to_string();
        let secrets = ["global-key-123", "sftp-secret-1", "own-secret-1234", "recovery-secret-1"];
        assert!(secrets.iter().all(|secret| whole.contains(secret)), "{whole}");
        let shown = masked(&json!({"kit": kit, "paused": true}), "", false).to_string();
        assert!(secrets.iter().all(|secret| !shown.contains(secret)), "{shown}");
        assert!(shown.contains("nas.lan") && shown.contains("\"paused\":true"), "{shown}");
    }

    /// Secrets under a field are masked whatever their own names.
    #[test]
    fn nested_secrets() {
        let body = json!({
            "key": "state-key",
            "keys": {"ab12cd34": "repo-key", "more": ["other-key"]},
            "login": {"user": "admin", "sas_url": "https://x/?sig=1", "port": 22},
            "address": "http://nas.lan/",
            "notify_url": "https://ntfy.sh/my-topic",
            "plans": [{"healthcheck_url": "https://hc-ping.com/my-check"}],
        });
        let shown = masked(&body, "", false);
        assert_eq!(shown["key"], "••••••");
        assert_eq!(shown["keys"]["ab12cd34"], "••••••");
        assert_eq!(shown["keys"]["more"][0], "••••••");
        assert_eq!(shown["login"]["sas_url"], "••••••");
        assert_eq!(shown["login"]["user"], "••••••");
        assert_eq!(shown["login"]["port"], 22);
        assert_eq!(shown["address"], "http://nas.lan/");
        // Addresses that are secrets: the page itself never gives them back.
        assert_eq!(shown["notify_url"], "••••••");
        assert_eq!(shown["plans"][0]["healthcheck_url"], "••••••");
    }

    /// The main account renamed is still the one who asked.
    #[test]
    fn the_owner_is_one_person() {
        let dir = tempfile::tempdir().unwrap();
        let approvals = Approvals::new(dir.path(), &Env::new());
        let (before, after) = (someone("admin", Kind::Owner, true), someone("admin2", Kind::Owner, true));
        let Gate::Asked(asked, true) = approvals.gate(&before, "POST", "/api/v1/key", b"{}", "") else {
            panic!("asked")
        };
        let id = asked["id"].as_str().unwrap();
        assert_eq!(approvals.approve(id, &after, "").unwrap_err(), "approval_own");
        assert_eq!(approvals.waiting(&after), 0);
    }

    /// A request, and an approval, made by a clock that was years ahead does not last for years.
    #[test]
    fn a_wrong_clock_does_not_make_them_last() {
        let dir = tempfile::tempdir().unwrap();
        let approvals = Approvals::new(dir.path(), &Env::new());
        let (anna, bob) = (someone("anna", Kind::Local, true), someone("bob", Kind::Local, true));
        let years = 3650 * 86400;
        for approved in [false, true] {
            let Gate::Asked(asked, true) = approvals.gate(&anna, "POST", "/api/v1/key", b"{}", "") else {
                panic!("asked")
            };
            let id = asked["id"].as_str().unwrap();
            if approved {
                approvals.approve(id, &bob, "").unwrap();
            }
            for approval in lock(&approvals.list).iter_mut().filter(|a| a.id == id) {
                approval.asked_at += years;
                approval.decided_at = approval.decided_at.map(|at| at + years);
            }
            assert_eq!(approvals.get(id, &anna).unwrap()["status"], "expired");
        }
    }

    #[test]
    fn ask_approve_use() {
        let dir = tempfile::tempdir().unwrap();
        let approvals = Approvals::new(dir.path(), &Env::new());
        let anna = someone("anna", Kind::Local, true);
        let bob = someone("bob", Kind::Sso, true);
        let carl = someone("carl", Kind::Local, false);
        let body = br#"{"new":"a-new-key","repo":"abcd1234"}"#;
        let Gate::Asked(asked, true) = approvals.gate(&anna, "POST", "/api/v1/key", body, "rotation\n of Q3") else {
            panic!("asked")
        };
        let id = asked["id"].as_str().unwrap().to_string();
        assert_eq!(asked["body"]["new"], "••••••", "a new key is never shown");
        assert_eq!(asked["body"]["repo"], "abcd1234");
        assert_eq!(asked["reason"], "rotation of Q3");
        // Asked again: the same request, not a second one.
        assert!(matches!(
            approvals.gate(&anna, "POST", "/api/v1/key", body, ""),
            Gate::Asked(_, false)
        ));
        assert_eq!((approvals.waiting(&bob), approvals.waiting(&anna)), (1, 0));
        assert_eq!(approvals.waiting(&carl), 0);
        assert!(approvals.list(&carl).is_empty() && approvals.get(&id, &carl).is_none());
        assert_eq!(approvals.approve(&id, &anna, "").unwrap_err(), "approval_own");
        let done = approvals.approve(&id, &bob, "ok").unwrap();
        assert_eq!(done.decided_by, "sso:bob");
        assert_eq!(approvals.approve(&id, &bob, "").unwrap_err(), "approval_decided");
        // Another body is not what was approved; the same passes once.
        assert!(matches!(
            approvals.gate(&anna, "POST", "/api/v1/key", br#"{"new":"other"}"#, ""),
            Gate::Asked(_, true)
        ));
        assert!(
            matches!(approvals.gate(&bob, "POST", "/api/v1/key", body, ""), Gate::Asked(_, true)),
            "another person"
        );
        let Gate::Pass(used, by) = approvals.gate(&anna, "POST", "/api/v1/key", body, "") else {
            panic!("passes")
        };
        assert_eq!((used.as_str(), by.as_str()), (id.as_str(), "sso:bob"));
        assert!(
            matches!(approvals.gate(&anna, "POST", "/api/v1/key", body, ""), Gate::Asked(_, true)),
            "once"
        );
        assert_eq!(approvals.get(&id, &anna).unwrap()["status"], "used");
        assert_eq!(
            (
                approvals.get(&id, &anna).unwrap()["mine"].clone(),
                approvals.list(&bob)[0]["mine"].clone()
            ),
            (json!(true), json!(false))
        );

        // Denied by an admin, withdrawn by who asked; an operator cannot deny another's.
        let Gate::Asked(asked, _) = approvals.gate(&carl, "POST", "/api/v1/repos/abcd1234/maintain", b"{}", "") else {
            panic!()
        };
        let id = asked["id"].as_str().unwrap();
        assert_eq!(approvals.waiting(&carl), 1);
        assert_eq!(
            approvals.deny(id, &someone("dan", Kind::Local, false), "").unwrap_err(),
            "not_found"
        );
        assert_eq!(approvals.deny(id, &anna, "not tonight").unwrap().status, Status::Denied);
        let Gate::Asked(asked, _) = approvals.gate(&carl, "POST", "/api/v1/repos/abcd1234/maintain", b"{}", "") else {
            panic!()
        };
        assert_eq!(
            approvals.deny(asked["id"].as_str().unwrap(), &carl, "").unwrap().status,
            Status::Cancelled
        );

        // Too old: ended; turning four eyes off cancels what waits.
        {
            let mut list = lock(&approvals.list);
            for a in list.iter_mut() {
                a.asked_at -= PENDING_FOR + 1;
            }
        }
        assert_eq!(approvals.waiting(&bob), 0, "what waited a day ended");
        let Gate::Asked(asked, _) = approvals.gate(&anna, "DELETE", "/api/v1/users/x", b"", "") else {
            panic!()
        };
        approvals.set_enabled(false).unwrap();
        assert_eq!(
            approvals.get(asked["id"].as_str().unwrap(), &anna).unwrap()["status"],
            "cancelled"
        );
        for _ in 0..MAX_PENDING_PER_PERSON {
            let _ = approvals.gate(
                &carl,
                "POST",
                &format!("/api/v1/x{}", random::choice(ID_ALPHABET, 6)),
                b"",
                "",
            );
        }
        assert!(matches!(
            approvals.gate(&carl, "POST", "/api/v1/y", b"", ""),
            Gate::Refused("too_many_approvals")
        ));
        assert!(approvals.list(&anna).len() > MAX_PENDING_PER_PERSON);
    }
}
