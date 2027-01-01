//! Configuration as code: the settings, storages and plans declared in a YAML file
//! (CONFIG_AS_CODE), applied when the core starts, at each reload (SIGHUP: `systemctl reload
//! quickrest`) and when asked for (`quickrest config apply`, which also applies once a file
//! that CONFIG_AS_CODE does not name).
//!
//! The file says what the page's documents say, with the page's own field names: a storage
//! or a plan is named, never given an ID, and a plan names its storages. Each item goes
//! through the same checks and the same saves as from the page (tests of the storages, new
//! repositories created), and only when it differs from what is in force: applying the same
//! file again changes nothing. A secret is a text, {file: /path} or {credential: name} (a
//! systemd credential), so that it need not be in the file; null keeps the one QuickRest has.
//!
//! The whole file is reviewed before anything is applied: one problem, and nothing is. In
//! "merge" mode (the default) the file owns what it names and leaves the rest; in "exclusive"
//! mode it also removes the plans and storages it does not name (their backups stay where
//! they are). What it names cannot be changed from the page, which says so; the global key is
//! set from the file only when there is none yet, never changed.
//!
//! The file is root's (or the core's user's) and nobody else may write it, nor the files of
//! its secrets; with a secret written in it, nobody else may read it either.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use serde_json::{Map, Value, json};
use yaml_rust2::parser::{Event, Parser};
use yaml_rust2::{Yaml, YamlLoader};

use crate::api::Parts;
use crate::config::{self, Config, Plan, Problem, Roots};
use crate::consts::{SOURCE_AUDIT, SOURCE_QUICKREST};
use crate::store::{StoreError, TESTED_FAILED};
use crate::vault::Vault;

/// The version of the file's layout.
pub const VERSION: i64 = 1;
/// The largest file read.
const MAX_FILE: u64 = 1024 * 1024;
/// The largest file of a secret.
pub const MAX_SECRET_FILE: u64 = 64 * 1024;
/// The keys of the file's top.
const TOP_KEYS: [&str; 6] = ["version", "mode", "settings", "global_key", "storages", "plans"];
/// The secrets among the settings.
const SETTINGS_SECRETS: [&str; 2] = ["notify_url", "email_password"];
/// The secrets of a plan.
const PLAN_SECRETS: [&str; 3] = ["password", "db_password", "healthcheck_url"];
/// The keys of a replica.
const REPLICA_KEYS: [&str; 4] = ["storage", "path", "own_key", "password"];
/// Keys the file never gives: QuickRest's own.
const OWN_KEYS: [&str; 2] = ["id", "secret_names"];

// ---------------------------
//   parse
// ---------------------------
/// The document of a YAML text, as JSON. Aliases (*name) are refused: they would be copied
/// whole at each use, and a short file could fill the memory.
pub fn parse(text: &str) -> Result<Value, String> {
    let mut parser = Parser::new_from_str(text);
    loop {
        match parser.next_token() {
            Ok((Event::StreamEnd, _)) => break,
            Ok((Event::Alias(_), mark)) => {
                return Err(format!(
                    "line {}: aliases (*name) are not taken; a cron schedule goes in quotes: \"0 3 * * *\"",
                    mark.line()
                ));
            }
            Ok(_) => {}
            Err(err) => return Err(err.to_string()),
        }
    }
    let documents = YamlLoader::load_from_str(text).map_err(|err| err.to_string())?;
    match documents.as_slice() {
        [document] => json_of(document, ""),
        [] => Err("the file is empty".into()),
        _ => Err("the file holds more than one document".into()),
    }
}

// ---------------------------
//   json_of
// ---------------------------
/// A YAML node as JSON; at is where it is, for an error.
fn json_of(node: &Yaml, at: &str) -> Result<Value, String> {
    Ok(match node {
        Yaml::Null => Value::Null,
        Yaml::Boolean(flag) => Value::Bool(*flag),
        Yaml::Integer(number) => json!(number),
        Yaml::Real(text) => text
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map(Value::Number)
            .ok_or_else(|| format!("{at}: {text} is not a number"))?,
        Yaml::String(text) => Value::String(text.clone()),
        Yaml::Array(items) => Value::Array(
            items
                .iter()
                .enumerate()
                .map(|(i, item)| json_of(item, &format!("{at}[{i}]")))
                .collect::<Result<_, _>>()?,
        ),
        Yaml::Hash(pairs) => {
            let mut map = Map::new();
            for (key, value) in pairs {
                let Yaml::String(key) = key else {
                    return Err(format!("{at}: a key is not a text"));
                };
                let place = if at.is_empty() { key.clone() } else { format!("{at}.{key}") };
                map.insert(key.clone(), json_of(value, &place)?);
            }
            Value::Object(map)
        }
        Yaml::Alias(_) | Yaml::BadValue => return Err(format!("{at}: a value that cannot be read")),
    })
}

// ---------------------------
//   check_file
// ---------------------------
/// Whether a file may be trusted: a file owned by root (or by this program's user) that
/// nobody else may write; private also that nobody else may read.
fn check_file(path: &Path, what: &str, private: bool) -> Result<(), String> {
    let meta = std::fs::metadata(path).map_err(|err| format!("{what} {}: {err}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{what} {} is not a file", path.display()));
    }
    let me = nix::unistd::geteuid().as_raw();
    if meta.uid() != 0 && meta.uid() != me {
        return Err(format!("{what} {} must be root's", path.display()));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(format!("{what} {} may be written by others: chmod go-w", path.display()));
    }
    if private && meta.mode() & 0o044 != 0 {
        return Err(format!(
            "{what} {} holds a secret and may be read by others: chmod 600, or give the secret as {{file: /path}}",
            path.display()
        ));
    }
    Ok(())
}

// ---------------------------
//   open_to_others
// ---------------------------
/// The problem of a file that others may read, when a secret is written in it (Review::literal);
/// None for one that is its owner's alone. Asked before the file is applied and by `config
/// check`, so both refuse the same files.
#[must_use]
pub fn open_to_others(path: &Path) -> Option<String> {
    check_file(path, "the file", true).err()
}

// ---------------------------
//   read_file
// ---------------------------
/// The document of the file at path, its ownership and mode checked.
pub fn read_file(path: &Path) -> Result<Value, String> {
    check_file(path, "the file", false)?;
    let raw = crate::storage::read_small(path, MAX_FILE)
        .map_err(|err| format!("{}: {err}", path.display()))?
        .ok_or_else(|| format!("{} does not exist", path.display()))?;
    let text = String::from_utf8(raw).map_err(|_| format!("{} is not UTF-8 text", path.display()))?;
    parse(&text)
}

// ---------------------------
//   Secrets
// ---------------------------
/// How the file's secrets are read: the folder of the systemd credentials, if any.
#[derive(Debug, Clone, Default)]
pub struct Secrets {
    /// $CREDENTIALS_DIRECTORY.
    pub credentials: Option<PathBuf>,
}

// ---------------------------
//   Secrets impl
// ---------------------------
impl Secrets {
    /// A secret as the file gives it: a text, {file: /path}, {credential: name}; None for
    /// null (keep the one QuickRest has). literal is set when one is written in the file.
    fn value(&self, value: &Value, field: &str, literal: &mut bool) -> Result<Option<String>, String> {
        let wrong = || format!("{field}: a secret is a text, {{file: /path}} or {{credential: name}}");
        let path = match value {
            Value::Null => return Ok(None),
            Value::String(text) => {
                *literal |= !text.is_empty();
                return Ok(Some(text.clone()));
            }
            Value::Object(map) if map.len() == 1 => match (map.get("file"), map.get("credential")) {
                (Some(Value::String(path)), None) if path.starts_with('/') => PathBuf::from(path),
                (None, Some(Value::String(name))) => {
                    let valid = !name.is_empty()
                        && !name.starts_with('.')
                        && name.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
                    match (&self.credentials, valid) {
                        (Some(dir), true) => dir.join(name),
                        (None, true) => {
                            return Err(format!(
                                "{field}: no systemd credential can be read: the service needs LoadCredential= (or \
                                 LoadCredentialEncrypted=), and quickrest config check needs the service running"
                            ));
                        }
                        _ => return Err(wrong()),
                    }
                }
                _ => return Err(wrong()),
            },
            _ => return Err(wrong()),
        };
        check_file(&path, &format!("{field}:"), false)?;
        let raw = crate::storage::read_small(&path, MAX_SECRET_FILE)
            .map_err(|err| format!("{field}: {}: {err}", path.display()))?
            .ok_or_else(|| format!("{field}: {} does not exist", path.display()))?;
        let text = String::from_utf8(raw).map_err(|_| format!("{field}: {} is not text", path.display()))?;
        Ok(Some(text.trim_end_matches(['\n', '\r']).to_string()))
    }
}

// ---------------------------
//   Step
// ---------------------------
/// One change the file makes, in the order it is made.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// The settings: the whole document, the file's keys over those in force.
    Settings(Value),
    /// The global key, when there is none yet.
    GlobalKey(String),
    /// A storage to add (no ID) or change: the page's document.
    Storage {
        /// Its ID, None for a new one.
        id: Option<String>,
        /// The page's document, its secrets read.
        data: Value,
    },
    /// A plan to add or change: the page's document, its storages named.
    Plan {
        /// Its ID, None for a new one.
        id: Option<String>,
        /// The page's document, its storages named (their IDs found when it is saved).
        data: Value,
    },
    /// A plan the file no longer names (exclusive mode); its backups stay.
    DeletePlan(String),
    /// A storage the file no longer names (exclusive mode).
    DeleteStorage(String),
}

// ---------------------------
//   Review
// ---------------------------
/// What the file would change, and why it cannot.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Review {
    /// The changes, in order.
    pub steps: Vec<Step>,
    /// Each change in words, never a secret.
    pub changes: Vec<String>,
    /// What is wrong: one, and nothing is applied.
    pub problems: Vec<String>,
    /// Exclusive mode.
    pub exclusive: bool,
    /// The settings the file names.
    pub settings: Vec<String>,
    /// The storages it names.
    pub storages: Vec<String>,
    /// The plans it names.
    pub plans: Vec<String>,
    /// A secret is written in the file itself.
    pub literal: bool,
}

// ---------------------------
//   problem_text
// ---------------------------
/// A problem of a document in words: where, its code, its values.
fn problem_text(at: &str, problem: &Problem) -> String {
    let field = if problem.field.is_empty() {
        String::new()
    } else {
        format!(".{}", problem.field)
    };
    if problem.params.is_empty() {
        format!("{at}{field}: {}", problem.code)
    } else {
        format!("{at}{field}: {} {}", problem.code, Value::Object(problem.params.clone()))
    }
}

// ---------------------------
//   server_changed
// ---------------------------
/// The problem of a secret kept (null, or not in the file) for a server the file changes.
fn server_changed(at: &str) -> String {
    format!(
        "{at}: {}: write it for the new server, or \"\" for none",
        config::SECRET_SERVER_CHANGED
    )
}

// ---------------------------
//   short
// ---------------------------
/// A value in a few characters, for a change in words.
fn short(value: &Value) -> String {
    let text = value.to_string();
    if text.chars().count() > 60 {
        format!("{}…", text.chars().take(57).collect::<String>())
    } else {
        text
    }
}

// ---------------------------
//   differences
// ---------------------------
/// The fields that differ between two documents: "field: before → after".
fn differences(before: &Value, after: &Value, skip: &[&str]) -> Vec<String> {
    let (Some(before), Some(after)) = (before.as_object(), after.as_object()) else {
        return Vec::new();
    };
    after
        .iter()
        .filter(|(key, _)| !skip.contains(&key.as_str()))
        .filter(|(key, value)| before.get(*key) != Some(value))
        .map(|(key, value)| format!("{key}: {} → {}", short(before.get(key).unwrap_or(&Value::Null)), short(value)))
        .collect()
}

// ---------------------------
//   unknown_keys
// ---------------------------
/// The keys of given that known does not have (field names mistyped), nested objects and
/// lists of objects followed; extra keys are allowed at the top.
fn unknown_keys(given: &Value, known: &Value, extra: &[&str], at: &str, found: &mut Vec<String>) {
    match (given, known) {
        (Value::Object(given), Value::Object(known)) => {
            for (key, value) in given {
                if extra.contains(&key.as_str()) {
                    continue;
                }
                match known.get(key) {
                    Some(known) => unknown_keys(value, known, &[], &format!("{at}.{key}"), found),
                    None => found.push(format!("{at}.{key}: not a field")),
                }
            }
        }
        (Value::Array(given), Value::Array(known)) => {
            if let Some(model) = known.first() {
                for (i, item) in given.iter().enumerate() {
                    unknown_keys(item, model, &[], &format!("{at}[{i}]"), found);
                }
            }
        }
        _ => {}
    }
}

// ---------------------------
//   named_items
// ---------------------------
/// The items of a list of the file (storages, plans), each with its name; problems for a
/// list that is not one, an item without a name, a name given twice, or an ID given.
fn named_items<'a>(
    top: &'a Map<String, Value>,
    key: &str,
    problems: &mut Vec<String>,
) -> Vec<(String, &'a Map<String, Value>)> {
    let items = match top.get(key) {
        None | Some(Value::Null) => return Vec::new(),
        Some(Value::Array(items)) => items,
        Some(_) => {
            problems.push(format!("{key}: a list"));
            return Vec::new();
        }
    };
    let mut seen = BTreeSet::new();
    let mut found = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let Some(item) = item.as_object() else {
            problems.push(format!("{key}[{i}]: an item with a name"));
            continue;
        };
        let Some(name) = item.get("name").and_then(Value::as_str).filter(|n| !n.trim().is_empty()) else {
            problems.push(format!("{key}[{i}]: a name"));
            continue;
        };
        if !seen.insert(name.to_string()) {
            problems.push(format!("{key}[{name}]: named twice"));
            continue;
        }
        for own in OWN_KEYS {
            if item.contains_key(own) {
                problems.push(format!("{key}[{name}].{own}: QuickRest's own, not given: items are named"));
            }
        }
        found.push((name.to_string(), item));
    }
    found
}

// ---------------------------
//   by_name
// ---------------------------
/// The one item of a name among those in force; a problem when there are several.
fn by_name<'a, T>(
    items: &'a [T],
    name: &str,
    name_of: impl Fn(&T) -> &str,
    at: &str,
    problems: &mut Vec<String>,
) -> Option<&'a T> {
    let found: Vec<&T> = items.iter().filter(|i| name_of(i) == name).collect();
    if found.len() > 1 {
        problems.push(format!(
            "{at}: QuickRest has {} items of this name: rename them in the page first",
            found.len()
        ));
    }
    found.first().copied()
}

// ---------------------------
//   storage_ids
// ---------------------------
/// The plan's document with its storages (storage, source, each replica's) as IDs of
/// storages, and its replicas' IDs kept from the plan in force (same storage, same path).
/// Problems go to problems.
fn storage_ids(
    data: &Map<String, Value>,
    storages: &[config::Storage],
    current: Option<&config::Plan>,
    at: &str,
    problems: &mut Vec<String>,
) -> Value {
    let mut data = data.clone();
    let id_of = |name: &str, field: &str, problems: &mut Vec<String>| -> String {
        if let Some(storage) = storages.iter().find(|s| s.name == name) {
            storage.id.clone()
        } else {
            problems.push(format!("{at}.{field}: no storage named {name}"));
            String::new()
        }
    };
    for field in ["storage", "source"] {
        if let Some(name) = data.get(field).and_then(Value::as_str).filter(|n| !n.is_empty()) {
            let id = id_of(name, field, problems);
            data.insert(field.into(), Value::String(id));
        }
    }
    if let Some(Value::Array(replicas)) = data.get_mut("replicas") {
        for (i, replica) in replicas.iter_mut().enumerate() {
            let Some(replica) = replica.as_object_mut() else {
                continue;
            };
            for key in replica.keys() {
                if !REPLICA_KEYS.contains(&key.as_str()) {
                    problems.push(format!("{at}.replicas[{i}].{key}: not a field"));
                }
            }
            if let Some(name) = replica.get("storage").and_then(Value::as_str) {
                let id = id_of(name, &format!("replicas[{i}].storage"), problems);
                let path = replica
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim_matches('/');
                if let Some(kept) = current.and_then(|p| {
                    p.replicas
                        .iter()
                        .find(|r| r.storage == id && r.path.trim_matches('/') == path)
                }) {
                    replica.insert("id".into(), Value::String(kept.id.clone()));
                }
                replica.insert("storage".into(), Value::String(id));
            }
        }
    }
    Value::Object(data)
}

// ---------------------------
//   review
// ---------------------------
/// What the document would change in config (and in vault, when given: the secrets are
/// compared with it), and its problems. roots None checks no folder against the roots.
pub fn review(document: &Value, secrets: &Secrets, config: &Config, vault: Option<&Vault>, roots: Option<&Roots>) -> Review {
    let mut review = Review::default();
    let Some(top) = document.as_object() else {
        review
            .problems
            .push("the file is not a mapping (version:, settings:, storages:, plans:)".into());
        return review;
    };
    for key in top.keys().filter(|k| !TOP_KEYS.contains(&k.as_str())) {
        review
            .problems
            .push(format!("{key}: not a part of the file ({})", TOP_KEYS.join(", ")));
    }
    if top.get("version").and_then(Value::as_i64) != Some(VERSION) {
        review.problems.push(format!("version: it must be there, and be {VERSION}"));
    }
    review.exclusive = match top.get("mode").and_then(Value::as_str) {
        None | Some("merge") => false,
        Some("exclusive") => true,
        Some(_) => {
            review.problems.push("mode: merge or exclusive".into());
            false
        }
    };
    review_settings(top, secrets, config, vault, &mut review);
    if let Some(given) = top.get("global_key") {
        match secrets.value(given, "global_key", &mut review.literal) {
            Ok(Some(key)) => match vault.map(Vault::global_password) {
                Some("") => {
                    review.steps.push(Step::GlobalKey(key));
                    review.changes.push("+ the global key".into());
                }
                Some(saved) if saved != key => review.problems.push(
                    "global_key: QuickRest has another one; a change of the global key is made from the page (Settings, Keys)"
                        .into(),
                ),
                _ => {}
            },
            Ok(None) => {}
            Err(err) => review.problems.push(err),
        }
    }
    let storages = review_storages(top, secrets, config, vault, roots, &mut review);
    review_plans(top, secrets, config, vault, roots, &storages, &mut review);
    if review.exclusive {
        for plan in config.plans.iter().filter(|p| !review.plans.contains(&p.name)) {
            review.steps.push(Step::DeletePlan(plan.id.clone()));
            let gone = json!(plan);
            let copies = gone["replicas"].as_array().into_iter().flatten();
            let key = crate::cli::key_goes(std::iter::once(&gone).chain(copies));
            review.changes.push(format!("- plan {} (its backups stay){key}", plan.name));
        }
        for storage in config.storages.iter().filter(|s| !review.storages.contains(&s.name)) {
            review.steps.push(Step::DeleteStorage(storage.id.clone()));
            review.changes.push(format!("- storage {}", storage.name));
        }
    }
    review
}

// ---------------------------
//   review_settings
// ---------------------------
/// The settings of the file over those in force.
fn review_settings(top: &Map<String, Value>, secrets: &Secrets, config: &Config, vault: Option<&Vault>, review: &mut Review) {
    let given = match top.get("settings") {
        None | Some(Value::Null) => return,
        Some(Value::Object(given)) => given,
        Some(_) => {
            review.problems.push("settings: a mapping".into());
            return;
        }
    };
    let before = serde_json::to_value(&config.settings).unwrap_or_default();
    let mut found = Vec::new();
    unknown_keys(
        &Value::Object(given.clone()),
        &before,
        &SETTINGS_SECRETS,
        "settings",
        &mut found,
    );
    review.problems.extend(found);
    let mut merged = before.clone();
    let mut secret_changes = Vec::new();
    for (key, value) in given {
        review.settings.push(key.clone());
        if !SETTINGS_SECRETS.contains(&key.as_str()) {
            merged[key] = value.clone();
            continue;
        }
        match secrets.value(value, &format!("settings.{key}"), &mut review.literal) {
            Ok(Some(text)) => {
                let saved = vault.map(|v| {
                    if key == "notify_url" {
                        v.notify_url()
                    } else {
                        v.email_password()
                    }
                });
                if saved != Some(text.as_str()) {
                    secret_changes.push(format!("{key}: changed"));
                }
                merged[key] = Value::String(text);
            }
            Ok(None) => {}
            Err(err) => review.problems.push(err),
        }
    }
    match config::settings_from_json(&merged) {
        Ok(settings) => {
            if merged.get("email_password").is_none()
                && vault.is_some_and(|v| !v.email_password().is_empty())
                && !config.settings.same_mail_server(&settings)
            {
                review.problems.push(server_changed("settings.email_password"));
            }
            let after = serde_json::to_value(&settings).unwrap_or_default();
            let mut changed = differences(&before, &after, &[]);
            changed.extend(secret_changes);
            if !changed.is_empty() {
                review.changes.push(format!("~ settings: {}", changed.join("; ")));
                review.steps.push(Step::Settings(merged));
            }
        }
        Err(problems) => review.problems.extend(problems.iter().map(|p| problem_text("settings", p))),
    }
}

// ---------------------------
//   review_storages
// ---------------------------
/// The storages of the file: the storages as they will be (those in force, changed and
/// added), for the plans to name.
fn review_storages(
    top: &Map<String, Value>,
    secrets: &Secrets,
    config: &Config,
    vault: Option<&Vault>,
    roots: Option<&Roots>,
    review: &mut Review,
) -> Vec<config::Storage> {
    let mut will_be = config.storages.clone();
    let items = named_items(top, "storages", &mut review.problems);
    for (index, (name, item)) in items.into_iter().enumerate() {
        let at = format!("storages[{name}]");
        review.storages.push(name.clone());
        let current = by_name(&config.storages, &name, |s| s.name.as_str(), &at, &mut review.problems).cloned();
        let id = current.as_ref().map_or_else(|| format!("new{index:05}"), |s| s.id.clone());
        let mut data = item.clone();
        let mut secret_changes = Vec::new();
        if let Some(given) = item.get("secrets") {
            let Some(given) = given.as_object() else {
                review.problems.push(format!("{at}.secrets: a mapping"));
                continue;
            };
            let rclone_type = (item.get("kind").and_then(Value::as_str) == Some("rclone"))
                .then(|| item.get("rclone_type").and_then(Value::as_str).unwrap_or_default());
            let mut read = Map::new();
            for (key, value) in given {
                match secrets.value(value, &format!("{at}.secrets.{key}"), &mut review.literal) {
                    Ok(Some(text)) => {
                        // As the store keeps it (an SFTP key on one line): the same file
                        // again changes nothing.
                        let text = match rclone_type {
                            Some(kind) => config::rclone_secret_value(kind, key, &text),
                            None => text,
                        };
                        let saved = vault.and_then(|v| v.storage_secrets(&id, std::slice::from_ref(key)).remove(key));
                        if saved.as_deref().unwrap_or_default() != text {
                            secret_changes.push(format!("secrets.{key}: changed"));
                        }
                        read.insert(key.clone(), Value::String(text));
                    }
                    Ok(None) => {
                        read.insert(key.clone(), Value::Null);
                    }
                    Err(err) => review.problems.push(err),
                }
            }
            // Their names are checked as the page's are: those of the kind of storage only.
            data.insert("secret_names".into(), json!(read.keys().collect::<Vec<_>>()));
            data.insert("secrets".into(), Value::Object(read));
        }
        let mut data = Value::Object(data);
        let mut storage = match config::storage_from_json(&data, &id, roots) {
            Ok(storage) => storage,
            Err(problems) => {
                review.problems.extend(problems.iter().map(|p| problem_text(&at, p)));
                continue;
            }
        };
        let mut found = Vec::new();
        unknown_keys(
            &Value::Object(item.clone()),
            &serde_json::to_value(&storage).unwrap_or_default(),
            &["secrets"],
            &at,
            &mut found,
        );
        review.problems.extend(found);
        // The secrets that are set, as the store counts them: not one kept (null) that nobody
        // saved, nor one taken away ("").
        storage.secret_names.retain(|name| match &data["secrets"][name.as_str()] {
            Value::String(text) => !text.is_empty(),
            _ => vault.is_none_or(|v| !v.storage_secrets(&id, std::slice::from_ref(name)).is_empty()),
        });
        // A login in an address is kept among the secrets (store.rs): it is compared as it is
        // kept, so that the same file again changes nothing.
        if let Some(login) = config::take_logins(&mut storage) {
            let mut given = data["secrets"].as_object().cloned().unwrap_or_default();
            for (key, text) in login {
                if given.get(&key).and_then(Value::as_str).is_some_and(|typed| !typed.is_empty()) {
                    continue;
                }
                let saved = vault.and_then(|v| v.storage_secrets(&id, std::slice::from_ref(&key)).remove(&key));
                // Compared once: not also as the "" that the file may give in its field.
                let told = format!("secrets.{key}: changed");
                secret_changes.retain(|change| *change != told);
                if saved.as_ref() != Some(&text) {
                    secret_changes.push(told);
                }
                given.insert(key, Value::String(text));
            }
            if storage.kind == "rest" {
                data["location"] = json!(storage.location);
            } else {
                data["options"] = json!(storage.options);
            }
            data["secret_names"] = json!(given.keys().collect::<Vec<_>>());
            data["secrets"] = Value::Object(given);
        }
        // A secret kept (null) for a server that is another one now is refused at the save: said here.
        if current
            .as_ref()
            .is_some_and(|current| !config::same_storage_server(current, &storage))
        {
            for (key, _) in data["secrets"].as_object().into_iter().flatten().filter(|(_, v)| v.is_null()) {
                if vault.is_some_and(|v| !v.storage_secrets(&id, std::slice::from_ref(key)).is_empty()) {
                    review.problems.push(server_changed(&format!("{at}.secrets.{key}")));
                }
            }
        }
        if let Some(current) = &current {
            // The names of the secrets set are the store's to work out; their values are compared above.
            storage.secret_names.clone_from(&current.secret_names);
            let mut changed = differences(
                &serde_json::to_value(current).unwrap_or_default(),
                &serde_json::to_value(&storage).unwrap_or_default(),
                &["secret_names"],
            );
            changed.extend(secret_changes);
            if !changed.is_empty() {
                review.changes.push(format!("~ storage {name}: {}", changed.join("; ")));
                review.steps.push(Step::Storage {
                    id: Some(current.id.clone()),
                    data,
                });
            }
        } else {
            review.changes.push(format!("+ storage {name} ({})", storage.kind));
            review.steps.push(Step::Storage { id: None, data });
        }
        match will_be.iter_mut().find(|s| s.id == storage.id) {
            Some(slot) => *slot = storage,
            None => will_be.push(storage),
        }
    }
    will_be
}

// ---------------------------
//   review_plans
// ---------------------------
/// The plans of the file, against the storages as they will be.
fn review_plans(
    top: &Map<String, Value>,
    secrets: &Secrets,
    config: &Config,
    vault: Option<&Vault>,
    roots: Option<&Roots>,
    storages: &[config::Storage],
    review: &mut Review,
) {
    let items = named_items(top, "plans", &mut review.problems);
    let mut will_be: Vec<config::Plan> = config.plans.clone();
    for (index, (name, item)) in items.into_iter().enumerate() {
        let at = format!("plans[{name}]");
        review.plans.push(name.clone());
        let current = by_name(&config.plans, &name, |p| p.name.as_str(), &at, &mut review.problems).cloned();
        let id = current.as_ref().map_or_else(|| format!("new{index:05}"), |p| p.id.clone());
        let mut data = item.clone();
        let mut secret_changes = Vec::new();
        for key in PLAN_SECRETS {
            let Some(given) = item.get(key) else {
                continue;
            };
            match secrets.value(given, &format!("{at}.{key}"), &mut review.literal) {
                Ok(Some(text)) => {
                    let saved = vault.map(|v| match key {
                        "db_password" => v.db_password(&id).to_string(),
                        "healthcheck_url" => v.healthcheck_url(&id).to_string(),
                        // A repository's own key is given only to make it.
                        _ => text.clone(),
                    });
                    if saved.as_deref() != Some(text.as_str()) {
                        secret_changes.push(format!("{key}: changed"));
                    }
                    data.insert(key.into(), Value::String(text));
                }
                Ok(None) => {
                    data.remove(key);
                }
                Err(err) => review.problems.push(err),
            }
        }
        if let Some(Value::Array(replicas)) = data.get_mut("replicas") {
            for (i, replica) in replicas.iter_mut().enumerate() {
                if let Some(given) = replica.get("password").cloned() {
                    match secrets.value(&given, &format!("{at}.replicas[{i}].password"), &mut review.literal) {
                        Ok(Some(text)) => replica["password"] = Value::String(text),
                        Ok(None) => {
                            if let Some(map) = replica.as_object_mut() {
                                map.remove("password");
                            }
                        }
                        Err(err) => review.problems.push(err),
                    }
                }
            }
        }
        let mut problems = Vec::new();
        let with_ids = storage_ids(&data, storages, current.as_ref(), &at, &mut problems);
        if !problems.is_empty() {
            review.problems.extend(problems);
            continue;
        }
        let others: Vec<config::Plan> = will_be.iter().filter(|p| p.id != id).cloned().collect();
        let plan = match config::plan_from_json(&with_ids, &id, roots, storages, &others, None) {
            Ok(plan) => plan,
            Err(problems) => {
                review.problems.extend(problems.iter().map(|p| problem_text(&at, p)));
                continue;
            }
        };
        let unread = config::unread_patterns(&plan.excludes, &plan.iexcludes);
        review.problems.extend(unread.iter().map(|p| problem_text(&at, p)));
        let mut found = Vec::new();
        let mut known = serde_json::to_value(&plan).unwrap_or_default();
        // The replicas' keys are checked with their IDs, above.
        known["replicas"] = json!([]);
        unknown_keys(&Value::Object(item.clone()), &known, &PLAN_SECRETS, &at, &mut found);
        review.problems.extend(found);
        if let Some(current) = &current {
            if plan.database.is_set()
                && !data.contains_key("db_password")
                && vault.is_some_and(|v| !v.db_password(&id).is_empty())
                && !current.database.same_server(&plan.database)
            {
                review.problems.push(server_changed(&format!("{at}.db_password")));
            }
            let (before, after) = (json!(current), json!(plan));
            let mut changed = differences(&before, &after, &[]);
            changed.extend(secret_changes);
            // As the page and the terminal say it: a list that is cut short names no folder.
            changed.extend(crate::cli::comes_of(&before, &after, config.to_json()));
            if !changed.is_empty() {
                review.changes.push(format!("~ plan {name}: {}", changed.join("; ")));
                review.steps.push(Step::Plan {
                    id: Some(current.id.clone()),
                    data: Value::Object(data),
                });
            }
        } else {
            review.changes.push(format!("+ plan {name}"));
            review.steps.push(Step::Plan {
                id: None,
                data: Value::Object(data),
            });
        }
        match will_be.iter_mut().find(|p| p.id == plan.id) {
            Some(slot) => *slot = plan,
            None => will_be.push(plan),
        }
    }
}

// ---------------------------
//   store_text
// ---------------------------
/// A failed save in words.
pub(crate) fn store_text(at: &str, err: &StoreError) -> String {
    match err {
        StoreError::Invalid(_, code, problems) if problems.is_empty() => format!("{at}: {code}"),
        StoreError::Invalid(_, _, problems) => problems.iter().map(|p| problem_text(at, p)).collect::<Vec<_>>().join("; "),
        StoreError::Broken => format!("{at}: the configuration cannot be read"),
        StoreError::Io(err) => format!("{at}: {err}"),
        StoreError::Rclone(err) => format!("{at}: {}", err.code),
    }
}

// ---------------------------
//   apply
// ---------------------------
/// Make the review's changes, in order, through the page's own saves (and their tests): the
/// first that fails stops the others, with its reason. failing gets each storage and each
/// repository saved that cannot be used now (failed_test), which stops nothing.
pub async fn apply(parts: &Arc<Parts>, review: &Review, failing: &mut Vec<Value>) -> Result<(), String> {
    for step in &review.steps {
        match step {
            Step::Settings(data) => {
                parts
                    .store
                    .save_settings(data)
                    .await
                    .map_err(|err| store_text("settings", &err))?;
                parts.engine.resize();
            }
            Step::GlobalKey(key) => {
                crate::keys::change_global(&parts.engine, Some(key))
                    .await
                    .map_err(|err| match err {
                        crate::keys::KeyChangeError::Code(code) => format!("global_key: {code}"),
                        crate::keys::KeyChangeError::Store(err) => store_text("global_key", &err),
                    })?;
            }
            Step::Storage { id, data } => {
                let storage =
                    parts.store.save_storage(id.as_deref(), data).await.map_err(|err| {
                        store_text(&format!("storages[{}]", data["name"].as_str().unwrap_or_default()), &err)
                    })?;
                let tested = crate::api::storage_saved(parts, &storage).await;
                failing.extend(failed_test("storage", &storage.id, &storage.name, &tested));
            }
            Step::Plan { id, data } => {
                let name = data["name"].as_str().unwrap_or_default().to_string();
                let at = format!("plans[{name}]");
                let config = parts.store.config();
                let current = id.as_deref().and_then(|id| config.plan(id));
                let mut problems = Vec::new();
                let with_ids = storage_ids(
                    data.as_object().unwrap_or(&Map::new()),
                    &config.storages,
                    current,
                    &at,
                    &mut problems,
                );
                if !problems.is_empty() {
                    return Err(problems.join("; "));
                }
                let plan = parts
                    .store
                    .save_plan(id.as_deref(), &with_ids)
                    .await
                    .map_err(|err| store_text(&at, &err))?;
                let tests = crate::api::plan_saved(parts, &plan, &config).await;
                // Those of the other plans were not tested: null.
                for repo in &parts.store.config().repos {
                    failing.extend(failed_test("repo", &repo.id, &repo.name, &tests[&repo.id]));
                }
            }
            Step::DeletePlan(id) => {
                crate::api::plan_deleted(parts, id)
                    .await
                    .map_err(|err| store_text("plans", &err))?;
            }
            Step::DeleteStorage(id) => {
                parts
                    .store
                    .delete_storage(id)
                    .await
                    .map_err(|err| store_text("storages", &err))?;
            }
        }
    }
    Ok(())
}

/// What is told of a storage or a repository (kind, id, name) that cannot be used now, by its
/// test: {kind, id, name, tested}. None when it can, when it was not tested, and for one on a
/// disk that is not plugged in, which is tested when it is.
fn failed_test(kind: &str, id: &str, name: &str, tested: &Value) -> Option<Value> {
    (tested["state"] == TESTED_FAILED && tested["waiting"].is_null())
        .then(|| json!({"kind": kind, "id": id, "name": name, "tested": tested}))
}

// ---------------------------
//   Declared
// ---------------------------
/// The file of the configuration as code, and what its last reading made.
#[derive(Debug)]
pub struct Declared {
    /// CONFIG_AS_CODE, None when unset.
    pub path: Option<PathBuf>,
    /// How its secrets are read.
    secrets: Secrets,
    /// The status of the last reading (for the page).
    status: RwLock<Value>,
    /// One reading at a time.
    running: tokio::sync::Mutex<()>,
}

// ---------------------------
//   reading
// ---------------------------
/// The status of a reading that starts now, of the file shown so, for why.
fn reading(file: &str, why: &str) -> Value {
    json!({"file": file, "at": crate::history::now(), "why": why, "changes": [], "problems": [], "failing": []})
}

/// The status of a reading that has nothing to be compared with: the configuration is broken.
fn refused_broken(mut status: Value) -> Value {
    status["state"] = json!("refused");
    status["problems"] = json!(["the configuration in force cannot be read: fix it first"]);
    status
}

// ---------------------------
//   Declared impl
// ---------------------------
impl Declared {
    /// The file at path (None: no configuration as code), its secrets read with secrets.
    pub fn new(path: Option<PathBuf>, secrets: Secrets) -> Self {
        let status = path
            .as_ref()
            .map_or(Value::Null, |p| json!({"file": p.to_string_lossy(), "state": "pending"}));
        Self {
            path,
            secrets,
            status: RwLock::new(status),
            running: tokio::sync::Mutex::new(()),
        }
    }

    /// The status of the last reading: null without a file; else {file, state (pending,
    /// applied, unchanged, refused, failed, missing), at, changes, problems, failing (what was
    /// saved and cannot be used now: failed_test), exclusive, settings, storages, plans}.
    pub fn status(&self) -> Value {
        self.status.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// Whether the file names the item of kind ("storages", "plans") called name.
    pub fn names(&self, kind: &str, name: &str) -> bool {
        self.status()[kind]
            .as_array()
            .is_some_and(|names| names.iter().any(|n| n == name))
    }

    /// The settings the file names.
    pub fn settings(&self) -> Vec<String> {
        self.status()["settings"]
            .as_array()
            .map(|keys| keys.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default()
    }

    /// Read the file, review it and apply it, for why (start, reload, command); logged and
    /// audited. Its status, null without a file.
    pub async fn run(&self, parts: &Arc<Parts>, why: &str) -> Value {
        let Some(path) = self.path.clone() else {
            return Value::Null;
        };
        let _one = self.running.lock().await;
        let mut status = reading(&path.display().to_string(), why);
        // What the file named stays its own until a reading of it says otherwise.
        let before = self.status();
        for kind in ["settings", "storages", "plans"] {
            status[kind] = before[kind].clone();
        }
        let read = {
            let path = path.clone();
            tokio::task::spawn_blocking(move || read_file(&path)).await
        };
        match read {
            Ok(Ok(document)) => {
                let open = open_to_others(&path);
                status = self.make(parts, status, &document, open, true).await;
            }
            Ok(Err(err)) => {
                status["state"] = json!(if path.exists() { "refused" } else { "missing" });
                status["problems"] = json!([err]);
                parts.logs.add(
                    SOURCE_QUICKREST,
                    &format!("ERROR: Configuration as code: {} not applied: {err}", path.display()),
                );
            }
            Err(_) => return self.status(),
        }
        self.set(status.clone());
        status
    }

    /// Apply the document of a file once (`quickrest config apply FILE`), where CONFIG_AS_CODE
    /// names none: its status. Nothing in it becomes the file's own: the page may change it
    /// after. open: what is wrong when others may read the file, and it holds a secret.
    pub async fn once(&self, parts: &Arc<Parts>, file: &str, document: &Value, open: Option<String>) -> Value {
        let _one = self.running.lock().await;
        self.make(parts, reading(file, "command"), document, open, false).await
    }

    /// What the document of a file would change now, and what is wrong with it (`quickrest
    /// config check`): the status of a reading whose state is changes, unchanged or refused.
    /// Nothing is applied, logged or kept. open: as in once.
    pub fn check(&self, parts: &Arc<Parts>, file: &str, document: &Value, open: Option<String>) -> Value {
        let mut status = reading(file, "check");
        if parts.store.broken().is_some() {
            return refused_broken(status);
        }
        let review = self.review(parts, &mut status, document, open);
        status["state"] = json!(match (review.problems.is_empty(), review.steps.is_empty()) {
            (false, _) => "refused",
            (true, true) => "unchanged",
            (true, false) => "changes",
        });
        status
    }

    /// Review a document against what is in force, with the service's own secrets, credentials
    /// and folders: what it names, what it would change and its problems go in status.
    fn review(&self, parts: &Arc<Parts>, status: &mut Value, document: &Value, open: Option<String>) -> Review {
        let (config, vault) = (parts.store.config(), parts.store.vault());
        let mut review = review(document, &self.secrets, &config, Some(&vault), Some(&parts.store.roots));
        if review.literal {
            review.problems.extend(open);
        }
        status["exclusive"] = json!(review.exclusive);
        status["settings"] = json!(review.settings);
        status["storages"] = json!(review.storages);
        status["plans"] = json!(review.plans);
        status["changes"] = json!(review.changes);
        status["problems"] = json!(review.problems);
        review
    }

    /// Review a document and apply it: status, with what came of it. own: the page may not
    /// change what it names from now on, even if a step fails.
    async fn make(&self, parts: &Arc<Parts>, mut status: Value, document: &Value, open: Option<String>, own: bool) -> Value {
        let log = |text: &str| parts.logs.add(SOURCE_QUICKREST, text);
        let shown = status["file"].as_str().unwrap_or_default().to_string();
        let why = status["why"].as_str().unwrap_or_default().to_string();
        if parts.store.broken().is_some() {
            return refused_broken(status);
        }
        let review = self.review(parts, &mut status, document, open);
        if !review.problems.is_empty() {
            status["state"] = json!("refused");
            for problem in &review.problems {
                log(&format!("ERROR: Configuration as code: {problem}"));
            }
            log(&format!(
                "ERROR: Configuration as code: {shown} not applied ({} problem{}): nothing changed",
                review.problems.len(),
                if review.problems.len() == 1 { "" } else { "s" }
            ));
            return status;
        }
        if review.steps.is_empty() {
            status["state"] = json!("unchanged");
            log(&format!("Configuration as code: {shown} is in force"));
            return status;
        }
        if own {
            let mut applying = status.clone();
            applying["state"] = json!("applying");
            self.set(applying);
        }
        for change in &review.changes {
            log(&format!("Configuration as code: {change}"));
        }
        let mut failing = Vec::new();
        let applied = apply(parts, &review, &mut failing).await;
        status["failing"] = json!(failing);
        match applied {
            Ok(()) => {
                status["state"] = json!("applied");
                parts.logs.add(
                    SOURCE_AUDIT,
                    &format!(
                        "Configuration as code applied from {shown} ({why}): {} change{}",
                        review.changes.len(),
                        if review.changes.len() == 1 { "" } else { "s" }
                    ),
                );
            }
            Err(err) => {
                status["state"] = json!("failed");
                status["problems"] = json!([err]);
                log(&format!("ERROR: Configuration as code: {shown} applied in part: {err}"));
                parts.logs.add(
                    SOURCE_AUDIT,
                    &format!("Configuration as code from {shown} ({why}) failed: {err}"),
                );
            }
        }
        status
    }

    /// Keep the status of a reading.
    fn set(&self, status: Value) {
        *self.status.write().unwrap_or_else(std::sync::PoisonError::into_inner) = status;
    }
}

// ---------------------------
//   document_of
// ---------------------------
/// The configuration in force as the file's document: items named, storages named in the
/// plans, no ID; each secret null (kept as it is), never its value.
pub fn document_of(config: &Config) -> Value {
    let storages: Vec<Value> = config
        .storages
        .iter()
        .map(|storage| {
            let mut data = serde_json::to_value(storage).unwrap_or_default();
            if let Some(map) = data.as_object_mut() {
                for own in OWN_KEYS {
                    map.remove(own);
                }
                if !storage.secret_names.is_empty() {
                    let secrets: Map<String, Value> = storage.secret_names.iter().map(|n| (n.clone(), Value::Null)).collect();
                    map.insert("secrets".into(), Value::Object(secrets));
                }
            }
            data
        })
        .collect();
    let plans: Vec<Value> = config.plans.iter().map(|plan| plan_of(config, plan)).collect();
    json!({
        "version": VERSION,
        "mode": "merge",
        "settings": config.settings,
        "storages": storages,
        "plans": plans,
    })
}

// ---------------------------
//   plan_of
// ---------------------------
/// A plan as the file describes it: its storages by their names, no ID.
fn plan_of(config: &Config, plan: &Plan) -> Value {
    let name_of = |id: &str| config.storage(id).map_or_else(|| id.to_string(), |s| s.name.clone());
    let mut data = serde_json::to_value(plan).unwrap_or_default();
    data["storage"] = json!(name_of(&plan.storage));
    if !plan.source.is_empty() {
        data["source"] = json!(name_of(&plan.source));
    }
    data["replicas"] = Value::Array(
        plan.replicas
            .iter()
            .map(|r| json!({"storage": name_of(&r.storage), "path": r.path, "own_key": r.own_key}))
            .collect(),
    );
    if let Some(map) = data.as_object_mut() {
        map.remove("id");
        // Left out, they mean the same: no database, no hook.
        if !plan.database.is_set() {
            map.remove("database");
        }
        if map
            .get("hooks")
            .and_then(Value::as_object)
            .is_some_and(|h| h.values().all(|v| v == ""))
        {
            map.remove("hooks");
        }
    }
    data
}

// ---------------------------
//   export_plan
// ---------------------------
/// One plan as the YAML of a file of its own, that leaves alone what it does not name.
pub fn export_plan(config: &Config, plan: &Plan) -> String {
    let mut out = "# A plan of QuickRest, for a file of configuration as code: the whole of one, or its part under\n\
                   # \"plans\" for the one that there is. The storages that it names have to be there.\n"
        .to_string();
    let document = json!({"version": VERSION, "mode": "merge", "plans": [plan_of(config, plan)]});
    emit(&document, 0, &mut out);
    out
}

// ---------------------------
//   export
// ---------------------------
/// The configuration in force as the YAML of the file, to start one from.
pub fn export(config: &Config, instance: &str) -> String {
    let mut out = format!(
        "# QuickRest configuration as code{}.\n\
         # Applied at each start and reload (systemctl reload quickrest) when CONFIG_AS_CODE names this file.\n\
         # A secret is a text, {{file: /path}} or {{credential: name}}; null keeps the one QuickRest has.\n\
         # mode: merge leaves what the file does not name; exclusive removes it (its backups stay).\n",
        if instance.is_empty() {
            String::new()
        } else {
            format!(" of {instance}")
        }
    );
    emit(&document_of(config), 0, &mut out);
    out
}

// ---------------------------
//   scalar
// ---------------------------
/// A scalar as YAML: plain when it reads back as the same text, else in double quotes (JSON's
/// escapes, which YAML reads too).
fn scalar(value: &Value) -> String {
    match value {
        Value::String(text) => {
            let plain = !text.is_empty()
                && !text.ends_with(' ')
                && text.chars().all(|c| c.is_ascii_alphanumeric() || "_-./@+ ".contains(c))
                && text
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == '/' || c == '_')
                && !matches!(
                    text.to_ascii_lowercase().as_str(),
                    "true" | "false" | "null" | "yes" | "no" | "on" | "off" | "y" | "n" | "nan" | "inf"
                );
            if plain {
                text.clone()
            } else {
                Value::String(text.clone()).to_string()
            }
        }
        Value::Array(items) if items.is_empty() => "[]".into(),
        Value::Object(map) if map.is_empty() => "{}".into(),
        other => other.to_string(),
    }
}

// ---------------------------
//   ordered
// ---------------------------
/// The keys of a mapping in the order a reader wants them: the file's parts and an item's
/// name and kind first, then the others by name.
fn ordered(map: &Map<String, Value>) -> Vec<(&String, &Value)> {
    const FIRST: [&str; 8] = [
        "version",
        "mode",
        "settings",
        "global_key",
        "storages",
        "plans",
        "name",
        "kind",
    ];
    let rank = |key: &str| FIRST.iter().position(|k| *k == key).unwrap_or(FIRST.len());
    let mut pairs: Vec<(&String, &Value)> = map.iter().collect();
    pairs.sort_by(|a, b| rank(a.0).cmp(&rank(b.0)).then_with(|| a.0.cmp(b.0)));
    pairs
}

// ---------------------------
//   emit
// ---------------------------
/// A value as YAML in block style, indent spaces in.
fn emit(value: &Value, indent: usize, out: &mut String) {
    let pad = " ".repeat(indent);
    match value {
        Value::Object(map) if !map.is_empty() => {
            for (key, value) in ordered(map) {
                match value {
                    Value::Object(inner) if !inner.is_empty() => {
                        let _ = writeln!(out, "{pad}{key}:");
                        emit(value, indent + 2, out);
                    }
                    Value::Array(items) if !items.is_empty() => {
                        let _ = writeln!(out, "{pad}{key}:");
                        emit(value, indent + 2, out);
                    }
                    _ => {
                        let _ = writeln!(out, "{pad}{key}: {}", scalar(value));
                    }
                }
            }
        }
        Value::Array(items) if !items.is_empty() => {
            for item in items {
                match item {
                    Value::Object(map) if !map.is_empty() => {
                        // The item's first key on the line of its dash, the others under it.
                        let mut inner = String::new();
                        emit(item, indent + 2, &mut inner);
                        let _ = write!(out, "{pad}- {}", &inner[indent + 2..]);
                    }
                    Value::Array(inner) if !inner.is_empty() => {
                        let _ = writeln!(out, "{pad}-");
                        emit(item, indent + 2, out);
                    }
                    _ => {
                        let _ = writeln!(out, "{pad}- {}", scalar(item));
                    }
                }
            }
        }
        other => {
            let _ = writeln!(out, "{pad}{}", scalar(other));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::{local_storage, plan_on, store_in};
    use std::os::unix::fs::PermissionsExt;

    /// The problems of a review, joined.
    fn problems(review: &Review) -> String {
        review.problems.join("\n")
    }

    /// YAML is read as JSON; aliases, two documents and keys that are not texts are refused.
    #[test]
    fn what_cannot_be_used_is_told() {
        let told = |tested: Value| failed_test("repo", "abcd1234", "Docs", &tested).is_some();
        assert!(told(json!({"state": "failed", "code": "repo_missing"})));
        assert!(!told(json!({"state": "ok", "code": ""})));
        assert!(!told(Value::Null), "it was not tested");
        // On a disk that is not plugged in, whatever its last test said.
        assert!(!told(
            json!({"state": "failed", "code": "repo_missing", "waiting": "disk_absent"})
        ));
    }

    #[test]
    fn parses_yaml() {
        let value = parse("version: 1\nlist: [a, 2, 1.5, true, null]\nmap: {x: \"0 3 * * *\"}\n").unwrap();
        assert_eq!(
            value,
            json!({"version": 1, "list": ["a", 2, 1.5, true, null], "map": {"x": "0 3 * * *"}})
        );
        assert!(parse("a: &x [1]\nb: *x\n").unwrap_err().contains("aliases"));
        assert_eq!(parse("schedule: 0 3 * * *\n").unwrap(), json!({"schedule": "0 3 * * *"}));
        assert!(parse("a: 1\n---\nb: 2\n").unwrap_err().contains("more than one"));
        assert!(parse("1: a\n").unwrap_err().contains("not a text"));
        assert!(parse("a: 1\na: 2\n").is_err());
        assert!(parse("").unwrap_err().contains("empty"));
    }

    /// A file others may write, or a secret file of others, is refused; a secret written in
    /// the file asks for a file nobody else reads.
    #[test]
    fn checks_files_and_reads_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        std::fs::write(&file, "token\n").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(check_file(&file, "x", false).is_ok());
        assert!(check_file(&file, "x", true).unwrap_err().contains("read by others"));
        assert!(open_to_others(&file).unwrap().contains("read by others"));
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(open_to_others(&file), None);
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        let secrets = Secrets {
            credentials: Some(dir.path().to_path_buf()),
        };
        let mut literal = false;
        let path = file.to_string_lossy().into_owned();
        assert_eq!(
            secrets.value(&json!({"file": path}), "s", &mut literal).unwrap().as_deref(),
            Some("token")
        );
        assert_eq!(
            secrets
                .value(&json!({"credential": "f"}), "s", &mut literal)
                .unwrap()
                .as_deref(),
            Some("token")
        );
        assert!(!literal);
        assert_eq!(
            secrets.value(&json!("inline"), "s", &mut literal).unwrap().as_deref(),
            Some("inline")
        );
        assert!(literal);
        assert_eq!(secrets.value(&Value::Null, "s", &mut literal).unwrap(), None);
        for wrong in [
            json!({"file": "relative"}),
            json!({"credential": "../x"}),
            json!(3),
            json!({"file": path, "credential": "f"}),
        ] {
            assert!(secrets.value(&wrong, "s", &mut literal).is_err(), "{wrong}");
        }
        assert!(
            Secrets::default()
                .value(&json!({"credential": "f"}), "s", &mut literal)
                .unwrap_err()
                .contains("no systemd credential can be read")
        );
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o666)).unwrap();
        assert!(
            secrets
                .value(&json!({"file": path}), "s", &mut literal)
                .unwrap_err()
                .contains("written by others")
        );
        assert!(read_file(&file).unwrap_err().contains("written by others"));
    }

    /// The file of docs/admin/config-as-code.md is one QuickRest takes, its secrets read.
    #[tokio::test]
    async fn the_documented_file_is_taken() {
        let guide = include_str!("../docs/admin/config-as-code.md");
        let start = guide.find("```yaml\nversion: 1").unwrap() + "```yaml\n".len();
        let text = &guide[start..start + guide[start..].find("```").unwrap()];
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let secrets_dir = dir.path().join("secrets");
        std::fs::create_dir(&secrets_dir).unwrap();
        for (name, value) in [
            ("smtp", "smtp-pw"),
            ("rest", "rest-pw"),
            ("ntfy-url", "https://ntfy.example/x"),
            ("global-key", "a-global-key-of-enough-length"),
        ] {
            std::fs::write(secrets_dir.join(name), value).unwrap();
            // Its owner's alone, whatever the umask of the machine running the tests (002 on Debian).
            std::fs::set_permissions(secrets_dir.join(name), std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let text = text.replace("/etc/quickrest/secrets/", &format!("{}/", secrets_dir.display()));
        let secrets = Secrets {
            credentials: Some(secrets_dir),
        };
        let config = store.config();
        let vault = store.vault();
        let review = review(&parse(&text).unwrap(), &secrets, &config, Some(&vault), None);
        assert!(review.problems.is_empty(), "{}", problems(&review));
        assert_eq!(review.storages, ["Backup disk", "Offsite NAS"]);
        assert_eq!(review.plans, ["Documents"]);
        assert!(review.steps.iter().any(|s| matches!(s, Step::GlobalKey(_))));
        // Its plan is looked after: what a file leaves out of these is never done.
        let plan = review.steps.iter().find_map(|step| match step {
            Step::Plan { data, .. } => Some(data),
            _ => None,
        });
        for field in ["schedule", "prune_schedule", "check_schedule"] {
            assert!(plan.unwrap()[field].as_str().is_some_and(|cron| !cron.is_empty()), "{field}");
        }
    }

    /// The export of a configuration reads back to no change, with its storages named.
    #[tokio::test]
    async fn exports_and_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let disk = local_storage(&store, dir.path(), "Big disk").await;
        let other = local_storage(&store, dir.path(), "Other").await;
        plan_on(&store, dir.path(), &disk, "docs", json!({"name": "Docs", "schedule": "0 3 * * *", "replicas": [{"storage": other, "path": "copy"}], "excludes": ["*.tmp", "# not a comment"]})).await;
        let config = store.config();
        let text = export(&config, "Office");
        assert!(text.contains("  - name: Big disk\n"), "{text}");
        assert!(
            text.contains("storage: Big disk\n") && text.contains("schedule: \"0 3 * * *\""),
            "{text}"
        );
        assert!(!text.contains(&disk), "{text}");
        let document = parse(&text).unwrap();
        let vault = store.vault();
        let review = review(&document, &Secrets::default(), &config, Some(&vault), Some(&store.roots));
        assert!(review.problems.is_empty(), "{}", problems(&review));
        assert!(review.steps.is_empty(), "{:?}", review.changes);
        assert_eq!(review.storages, ["Big disk", "Other"]);
        assert_eq!(review.plans, ["Docs"]);
    }

    /// A review names what it adds and changes, finds the storages by name, and refuses
    /// mistyped fields, IDs, names given twice, unknown storages and a global key that differs.
    #[tokio::test]
    async fn reviews_changes_and_problems() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let disk = local_storage(&store, dir.path(), "Disk").await;
        plan_on(&store, dir.path(), &disk, "docs", json!({"name": "Docs"})).await;
        let data = dir.path().join("data").to_string_lossy().into_owned();
        let location = dir.path().join("repos/new").to_string_lossy().into_owned();
        let config = store.config();
        let vault = store.vault();
        let look = |text: String| {
            review(
                &parse(&text).unwrap(),
                &Secrets::default(),
                &config,
                Some(&vault),
                Some(&store.roots),
            )
        };
        let added = look(format!(
            "version: 1\nstorages:\n  - name: New\n    kind: local\n    location: {location}\nplans:\n  - name: Docs\n    storage: Disk\n    path: docs\n    paths: [{data}]\n    schedule: \"0 2 * * *\"\n  - name: Fresh\n    storage: New\n    path: fresh\n    paths: [{data}]\n"
        ));
        assert!(added.problems.is_empty(), "{}", problems(&added));
        assert_eq!(added.changes[0], "+ storage New (local)");
        assert!(
            added.changes[1].starts_with("~ plan Docs: schedule: \"\" → \"0 2 * * *\""),
            "{:?}",
            added.changes
        );
        assert_eq!(added.changes[2], "+ plan Fresh");
        assert!(matches!(&added.steps[1], Step::Plan { id: Some(id), .. } if *id == config.plans[0].id));
        let wrong = look(format!(
            "version: 2\nmode: all\ncolour: blue\nstorages:\n  - name: Disk\n    id: abcdefgh\n    kind: local\n    location: {location}\n    colour: red\n  - name: Disk\n    kind: local\nplans:\n  - name: P\n    storage: Nowhere\n    path: p\n    paths: [{data}]\n  - name: Q\n    storage: Disk\n    path: q\n    paths: [{data}]\n    excludes: [\"*.tmp\", \"a[\"]\n    retention: {{keep_dayly: 3}}\nglobal_key: another-key-1234567\n"
        ));
        let text = problems(&wrong);
        for expected in [
            "colour: not a part",
            "version: it must be there, and be 1",
            "mode: merge or exclusive",
            "storages[Disk].id: QuickRest's own",
            "storages[Disk].colour: not a field",
            "storages[Disk]: named twice",
            "plans[P].storage: no storage named Nowhere",
            "plans[Q].retention.keep_dayly: not a field",
            r#"plans[Q].excludes: exclude_invalid {"pattern":"a["}"#,
            "global_key: QuickRest has another one",
        ] {
            assert!(text.contains(expected), "{expected} not in:\n{text}");
        }
        let secret = look(
            "version: 1\nstorages:\n  - name: Rest\n    kind: rest\n    location: \"https://nas.example:8000/\"\n    secrets: {RESTIC_REST_PASSWORD: pw, RESTIC_REST_USER: me}\n"
                .into(),
        );
        assert_eq!(
            secret.problems,
            ["storages[Rest].secrets.RESTIC_REST_USER: option_not_allowed"]
        );
        assert!(secret.literal);
        let exclusive = look("version: 1\nmode: exclusive\n".into());
        assert_eq!(exclusive.changes, ["- plan Docs (its backups stay)", "- storage Disk"]);
    }

    /// What comes of a change is said with it, as the page and the terminal do: a folder that no backup will have, where
    /// the backups made until now stay, a copy that goes with its key.
    #[tokio::test]
    async fn says_what_comes_of_a_change() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let disk = local_storage(&store, dir.path(), "Disk").await;
        let [films, music] = ["films", "music"].map(|name| dir.path().join("data").join(name).to_string_lossy().into_owned());
        let copy = json!([{"storage": disk, "path": "copy", "own_key": true, "password": "a-key-of-its-own"}]);
        let more = json!({"name": "Media", "paths": [films, music], "replicas": copy, "forget": true});
        plan_on(&store, dir.path(), &disk, "media", more).await;
        let changes = |path: &str, paths: &str, more: &str| {
            let text = format!(
                "version: 1\n{more}\nplans:\n  - name: Media\n    storage: Disk\n    path: {path}\n    paths: [{paths}]\n    forget: true\n"
            );
            let (config, vault) = store.config_and_vault();
            let review = review(&parse(&text).unwrap(), &Secrets::default(), &config, Some(&vault), None);
            assert!(review.problems.is_empty(), "{}", problems(&review));
            review.changes.join("\n")
        };
        let both = format!("{films}, {music}");
        let next = changes("media", &music, "");
        assert!(
            next.contains(&format!(
                "; {films}: New snapshots will not have it, and the older ones go in time: "
            )),
            "{next}"
        );
        assert!(
            next.contains(
                "; The copies made so far stay in Disk / copy. No new one is made there. A key of its own opens them"
            ),
            "{next}"
        );
        let moved = changes("elsewhere", &both, "");
        assert!(
            moved.contains("; The backups made until now stay on Disk, in media."),
            "{moved}"
        );
        assert!(!moved.contains("New snapshots will not have it"), "{moved}");
        let (config, vault) = store.config_and_vault();
        let empty = parse("version: 1\nmode: exclusive\n").unwrap();
        let gone = review(&empty, &Secrets::default(), &config, Some(&vault), None).changes;
        assert!(
            gone[0].starts_with("- plan Media (its backups stay) A key of its own opens them, "),
            "{gone:?}"
        );
    }

    /// An SFTP key given as a file, on its lines as ssh-keygen writes it, is taken on one
    /// line, as the page takes it; the same file again changes nothing.
    #[tokio::test]
    async fn an_sftp_key_from_a_file_is_taken_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let file = dir.path().join("sftp-key");
        std::fs::write(
            &file,
            "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAA\nQUJDRA==\n-----END OPENSSH PRIVATE KEY-----\n",
        )
        .unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        let text = format!(
            "version: 1\nstorages:\n  - name: Server\n    kind: rclone\n    rclone_type: sftp\n    options: {{host: nas.lan, user: backup}}\n    secrets:\n      key_pem: {{file: {}}}\n",
            file.display()
        );
        let look = || {
            review(
                &parse(&text).unwrap(),
                &Secrets::default(),
                &store.config(),
                Some(&store.vault()),
                Some(&store.roots),
            )
        };
        let first = look();
        assert!(first.problems.is_empty(), "{}", problems(&first));
        let Some(Step::Storage { id: None, data }) = first.steps.first() else {
            panic!("{:?}", first.steps);
        };
        let one =
            "-----BEGIN OPENSSH PRIVATE KEY-----\\nb3BlbnNzaC1rZXktdjEAAAAA\\nQUJDRA==\\n-----END OPENSSH PRIVATE KEY-----";
        assert_eq!(data["secrets"]["key_pem"], one);
        store.save_storage(None, data).await.unwrap();
        let again = look();
        assert!(again.problems.is_empty() && again.steps.is_empty(), "{:?}", again.changes);
    }

    /// A login written in the address of a REST or WebDAV server is taken among the secrets, and
    /// the same file again changes nothing.
    #[tokio::test]
    async fn a_login_in_an_address_is_taken_once() {
        for (kind, secret) in [
            (
                "kind: rest\n    location: \"https://me:PASSWORD@nas.example:8000/\"",
                "RESTIC_REST_PASSWORD",
            ),
            (
                "kind: rclone\n    rclone_type: webdav\n    options: {vendor: other, url: \"https://me:PASSWORD@nas.example/dav/\"}",
                "pass",
            ),
            // None in its field: the one of the address is taken.
            (
                "kind: rclone\n    rclone_type: webdav\n    options: {vendor: other, url: \"https://me:PASSWORD@nas.example/dav/\"}\n    secrets: {pass: \"\"}",
                "pass",
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let store = store_in(dir.path());
            let look = |password: &str| {
                let text = format!(
                    "version: 1\nstorages:\n  - name: Server\n    {}\n",
                    kind.replace("PASSWORD", password)
                );
                review(
                    &parse(&text).unwrap(),
                    &Secrets::default(),
                    &store.config(),
                    Some(&store.vault()),
                    Some(&store.roots),
                )
            };
            let first = look("pw-one");
            let Some(Step::Storage { id: None, data }) = first.steps.first() else {
                panic!("{:?}", first.problems);
            };
            assert_eq!(data["secrets"][secret], "pw-one", "{kind}");
            let made = store.save_storage(None, data).await.unwrap();
            let kept = || store.vault().storage_secrets(&made.id, &[secret.to_string()]).remove(secret);
            assert_eq!(kept().as_deref(), Some("pw-one"), "{kind}");
            let again = look("pw-one");
            assert!(again.problems.is_empty() && again.steps.is_empty(), "{:?}", again.changes);
            let changed = look("pw-two");
            assert!(
                changed
                    .changes
                    .contains(&format!("~ storage Server: secrets.{secret}: changed")),
                "{:?}",
                changed.changes
            );
            let Some(Step::Storage { id: Some(id), data }) = changed.steps.first() else {
                panic!("{:?}", changed.steps);
            };
            store.save_storage(Some(id), data).await.unwrap();
            assert_eq!(kept().as_deref(), Some("pw-two"), "{kind}");
            assert!(look("pw-two").steps.is_empty());
        }
    }

    /// A proxy with a login is taken once too; and a secret that the file keeps (null) for a
    /// server it changes is told by the check, before anything is applied.
    #[tokio::test]
    async fn a_secret_kept_for_another_server_is_told() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let look = |text: &str| {
            review(
                &parse(text).unwrap(),
                &Secrets::default(),
                &store.config(),
                Some(&store.vault()),
                Some(&store.roots),
            )
        };
        let file = |host: &str, password: &str, mail: &str, mail_password: &str| {
            format!(
                "version: 1\nsettings:\n  notify_format: email\n  email_host: {mail}\n  email_from: q@example.com\n  \
                 email_to: [me@example.com]\n  email_password: {mail_password}\nstorages:\n  - name: Sftp\n    kind: rclone\n    \
                 rclone_type: sftp\n    options: {{host: {host}, socks_proxy: \"me:proxy-pw@proxy.lan:1080\"}}\n    \
                 secrets: {{pass: {password}}}\n"
            )
        };
        let first = look(&file("nas.lan", "\"sftp-pw\"", "mail.lan", "\"mail-pw\""));
        assert!(first.problems.is_empty(), "{:?}", first.problems);
        for step in &first.steps {
            match step {
                Step::Settings(data) => drop(store.save_settings(data).await.unwrap()),
                Step::Storage { id, data } => drop(store.save_storage(id.as_deref(), data).await.unwrap()),
                other => panic!("{other:?}"),
            }
        }
        let again = look(&file("nas.lan", "null", "mail.lan", "null"));
        assert!(
            again.problems.is_empty() && again.steps.is_empty(),
            "{:?} {:?}",
            again.problems,
            again.changes
        );
        let moved = look(&file("other.lan", "null", "mail.example.com", "null"));
        assert_eq!(
            moved.problems,
            [
                "settings.email_password: secret_server_changed: write it for the new server, or \"\" for none",
                "storages[Sftp].secrets.pass: secret_server_changed: write it for the new server, or \"\" for none",
            ]
        );
        let written = look(&file("other.lan", "\"new-pw\"", "mail.example.com", "\"\""));
        assert!(written.problems.is_empty(), "{:?}", written.problems);
    }
}
