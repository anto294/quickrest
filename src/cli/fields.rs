//! The fields of a plan, a storage or the settings as a command writes them, FIELD=VALUE: what each
//! one holds, what is wrong in what was written, and what it makes of the document the page would send.
//!
//! The names are the page's own, those of the configuration as code. What a field holds is read in
//! a plan, a storage and the settings of the program itself, so a field added there is known here too.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use serde_json::{Map, Value, json};

use super::show::{Names, clean, error_words};
use crate::config::{self, REST_ENV};
use crate::{hostkeys, providers};

/// What a new storage, a new plan and the settings of a new install are in this program, for the
/// names of their fields and what each one holds.
static MODELS: LazyLock<(Value, Value, Value)> = LazyLock::new(|| {
    let storage = json!({"name": "x", "kind": "local", "location": "/x"});
    let storage = config::storage_from_json(&storage, "aaaaaaaa", None).expect("a storage");
    let plan = json!({"name": "x", "storage": storage.id, "path": "x", "paths": ["/x"]});
    let plan = config::plan_from_json(&plan, "bbbbbbbb", None, std::slice::from_ref(&storage), &[], None).expect("a plan");
    (
        serde_json::to_value(storage).unwrap_or_default(),
        serde_json::to_value(plan).unwrap_or_default(),
        serde_json::to_value(config::Settings::default()).unwrap_or_default(),
    )
});
/// QuickRest's own, never written by hand.
const OWN: [&str; 2] = ["id", "secret_names"];
/// The secrets of a plan: a key of its own, its database's password, its health check's address.
const PLAN_SECRETS: [&str; 3] = ["password", "db_password", "healthcheck_url"];
/// The secrets of the settings: where the notifications go (the address holds a token, or is
/// itself what lets one write there), and the password of the email server.
const SETTINGS_SECRETS: [&str; 2] = ["notify_url", "email_password"];
/// The fields shown first, those one looks for; the others follow by name.
const FIRST: [&str; 14] = [
    "name",
    "enabled",
    "kind",
    "rclone_type",
    "location",
    "paths",
    "containers",
    "source",
    "source_path",
    "storage",
    "path",
    "schedule",
    "retention",
    "replicas",
];
/// How far a field's name may be from another to be taken for it badly written.
const NEAR: usize = 2;
/// What a person may call a field that has another name.
const CALLED: [(Kind, &str, &str); 19] = [
    (Kind::Plan, "copies", "replicas"),
    (Kind::Plan, "copy", "replicas"),
    (Kind::Plan, "folder", "paths"),
    (Kind::Plan, "folders", "paths"),
    (Kind::Plan, "cron", "schedule"),
    (Kind::Plan, "keep", "retention.keep_daily"),
    (Kind::Storage, "path", "location"),
    (Kind::Storage, "folder", "location"),
    (Kind::Storage, "address", "location"),
    (Kind::Storage, "server", "location"),
    (Kind::Storage, "type", "kind"),
    (Kind::Settings, "name", "instance_name"),
    (Kind::Settings, "language", "notify_language"),
    (Kind::Settings, "address", "notify_url"),
    (Kind::Settings, "url", "notify_url"),
    (Kind::Settings, "service", "notify_format"),
    (Kind::Settings, "email", "email_to"),
    (Kind::Settings, "copies", "state_copies"),
    (Kind::Settings, "summary", "summary_schedule"),
];
/// The most letters shown of a value that changed.
const SHOWN: usize = 100;
/// The field of the keys of a storage's server (hostkeys::OPTION).
const SERVER_KEYS: &str = "options.host_keys";

// ---------------------------
//   Kind
// ---------------------------
/// What a command is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A plan.
    Plan,
    /// A storage.
    Storage,
    /// The settings: one document, with no name and no ID.
    Settings,
}

// ---------------------------
//   Kind impl
// ---------------------------
impl Kind {
    /// What it is called.
    pub fn word(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Storage => "storage",
            Self::Settings => "settings",
        }
    }

    /// Where they are, in the configuration and in the API's paths.
    pub fn list(self) -> &'static str {
        match self {
            Self::Plan => "plans",
            Self::Storage => "storages",
            Self::Settings => "settings",
        }
    }

    /// The one of MODELS.
    pub fn model(self) -> &'static Value {
        match self {
            Self::Plan => &MODELS.1,
            Self::Storage => &MODELS.0,
            Self::Settings => &MODELS.2,
        }
    }

    /// Its secrets with a field of their own (those of a storage are secrets.NAME).
    fn secrets(self) -> &'static [&'static str] {
        match self {
            Self::Plan => &PLAN_SECRETS,
            Self::Storage => &[],
            Self::Settings => &SETTINGS_SECRETS,
        }
    }
}

// ---------------------------
//   Holds
// ---------------------------
/// What a field holds, which says how its value is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Holds {
    /// A text, as it is.
    Text,
    /// A text of several lines, which @FILE takes from a file.
    Long,
    /// The keys of a server: what ssh-keyscan prints of it, kept as the page keeps them.
    Keys,
    /// Yes or no.
    Flag,
    /// A number.
    Number,
    /// Texts: one for each time the field is written.
    Texts,
    /// A storage, by its name or its ID.
    Storage,
    /// The copies of a plan, each STORAGE or STORAGE:FOLDER.
    Copies,
    /// A secret: from a file, never written out.
    Secret,
    /// What is kept with a secret, and is none: the user of a REST server.
    Login,
}

// ---------------------------
//   Holds impl
// ---------------------------
impl Holds {
    /// Whether @FILE is a file to read, or only a value that begins with that letter.
    fn takes_file(self) -> bool {
        matches!(self, Self::Secret | Self::Login | Self::Long | Self::Keys)
    }
}

// ---------------------------
//   How
// ---------------------------
/// What is done with a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum How {
    /// FIELD=VALUE.
    Set,
    /// FIELD+=VALUE: one more of a list.
    Add,
    /// FIELD-=VALUE: one less of it.
    Take,
}

// ---------------------------
//   Given
// ---------------------------
/// A field as it was written, its file read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Given {
    /// Its name, "retention.keep_daily" for one inside another.
    field: String,
    /// What to do with the value.
    how: How,
    /// The value.
    value: String,
}

/// Whether a field is among those written.
pub fn has(given: &[Given], field: &str) -> bool {
    given.iter().any(|one| one.field == field)
}

/// What was written to be in a list, not what was to go from it.
pub fn put_in<'a>(given: &'a [Given], field: &str) -> Vec<&'a str> {
    let written = given
        .iter()
        .filter(|one| one.field == field && one.how != How::Take && !one.value.is_empty());
    written.map(|one| one.value.as_str()).collect()
}

/// Whether one of the fields written has a name that begins with one of these.
pub fn any(given: &[Given], beginnings: &[&str]) -> bool {
    let begins = |one: &Given| beginnings.iter().any(|start| one.field.starts_with(start));
    given.iter().any(begins)
}

/// The first of the fields written that is not one of these.
pub fn other_than<'a>(given: &'a [Given], fields: &[&str]) -> Option<&'a str> {
    let mut names = given.iter().map(|one| one.field.as_str());
    names.find(|name| !fields.contains(name))
}

/// A text of a file, without the line break that ends its last line.
pub fn one_text(mut text: String) -> String {
    if text.ends_with('\n') {
        text.pop();
        if text.ends_with('\r') {
            text.pop();
        }
    }
    text
}

// ---------------------------
//   read
// ---------------------------
/// Whether one of the words takes its value from the standard input.
pub fn from_input(kind: Kind, words: &[String]) -> bool {
    let taken = |field: &str| holds(kind, field).is_ok_and(Holds::takes_file);
    words.iter().filter_map(|word| word.strip_suffix("=@-")).any(taken)
}

/// The fields among the words of a command. file gives the text of what follows an @: a file,
/// or "-" for the standard input. Else what is wrong with one of them.
pub fn read(kind: Kind, words: &[String], file: &mut dyn FnMut(&str) -> Result<String, String>) -> Result<Vec<Given>, String> {
    words.iter().map(|word| read_one(kind, word, file)).collect()
}

/// One field.
fn read_one(kind: Kind, word: &str, file: &mut dyn FnMut(&str) -> Result<String, String>) -> Result<Given, String> {
    let Some((name, value)) = word.split_once('=') else {
        let one = kind.word();
        let which = if kind == Kind::Settings {
            String::new()
        } else {
            format!(" {}", one.to_uppercase())
        };
        return Err(format!(
            "{word:?} is not FIELD=VALUE: quickrest {one}{which} shows the fields"
        ));
    };
    let (field, how) = match (name.strip_suffix('+'), name.strip_suffix('-')) {
        (Some(field), _) => (field, How::Add),
        (_, Some(field)) => (field, How::Take),
        _ => (name, How::Set),
    };
    let holds = holds(kind, field)?;
    if how != How::Set && !matches!(holds, Holds::Texts | Holds::Copies) {
        return Err(format!("{field} is not a list: {field}=VALUE"));
    }
    match holds {
        Holds::Flag => flag(field, value).map(drop)?,
        Holds::Number => number(field, value).map(drop)?,
        _ if kind == Kind::Storage && ["kind", "rclone_type"].contains(&field) => storage_kind(field, value)?,
        _ => {}
    }
    let value = match (holds, value.strip_prefix('@')) {
        (_, Some(from)) if holds.takes_file() => {
            let read = file(from).map_err(|why| format!("{field}: {why}"))?;
            // A program that failed gives nothing: what is kept is not taken away for that.
            if read.trim().is_empty() {
                let from = if from == "-" { "the standard input" } else { from };
                return Err(format!(
                    "{field}: there is nothing in {from}. To take away what is kept: {field}="
                ));
            }
            read
        }
        // "" takes it away.
        (Holds::Secret, None) if !value.is_empty() => {
            return Err(format!(
                "{field} is a secret, and every user of this machine can read the line of a command: put it in a file \
                 only root reads, then {field}=@FILE; or {field}=@- to take it from another program"
            ));
        }
        (Holds::Text, _) if login_in(value) => {
            return Err(format!(
                "{field} has a password in its address, and every user of this machine can read the line of a command: \
                 leave it out, and give it among the secrets, from a file"
            ));
        }
        _ => value.to_string(),
    };
    Ok(Given {
        field: field.to_string(),
        how,
        value: if holds == Holds::Keys {
            host_keys(field, &value)?
        } else {
            value
        },
    })
}

/// The keys of a server as a storage keeps them, in a text as the page takes it: the lines that
/// ssh-keyscan prints, or those of a known_hosts or a .pub file (hostkeys.rs).
fn host_keys(field: &str, written: &str) -> Result<String, String> {
    match hostkeys::parse(written) {
        // Its comments alone: what ssh-keyscan leaves of a server that showed no key.
        Ok(keys) if keys.is_empty() && !written.is_empty() => Err("host_key_invalid"),
        Ok(keys) => Ok(hostkeys::to_option(&keys)),
        Err(code) => Err(code),
    }
    .map_err(|code| format!("{field}: {}", error_words(code, &Value::Null)))
}

/// Whether there is such a kind of storage (in kind), or of rclone's (in rclone_type, empty for
/// the others); else the kinds there are.
fn storage_kind(field: &str, value: &str) -> Result<(), String> {
    let own = if field == "kind" { config::STORAGE_KINDS } else { &[""] };
    if own.contains(&value) || providers::find(value).is_some() {
        return Ok(());
    }
    let first = if field == "kind" {
        "local (a folder of this machine), rest (a REST server) or "
    } else {
        ""
    };
    Err(format!(
        "{field} is not {value:?}. It is {first}one of rclone's: {}",
        providers::kinds().join(", ")
    ))
}

/// Whether an address has a user and a password in it (https://user:password@host/).
fn login_in(value: &str) -> bool {
    value
        .split_once("://")
        .and_then(|(_, rest)| rest.split(['/', '?', '#']).next())
        .and_then(|place| place.rsplit_once('@'))
        .is_some_and(|(login, _)| login.contains(':'))
}

// ---------------------------
//   holds
// ---------------------------
/// What a field holds; for one that is not there, what is wrong with its name.
fn holds(kind: Kind, field: &str) -> Result<Holds, String> {
    let (top, inner) = field.split_once('.').map_or((field, None), |(top, inner)| (top, Some(inner)));
    match (kind, top, inner) {
        (Kind::Storage, "secrets", Some(name)) if !name.is_empty() => {
            return Ok(if name == REST_ENV[0] { Holds::Login } else { Holds::Secret });
        }
        (Kind::Storage, "options", Some(name)) if !name.is_empty() => {
            return Ok(if name == hostkeys::OPTION { Holds::Keys } else { Holds::Text });
        }
        (Kind::Storage, "secrets" | "options", _) => return Err(format!("{top} has a name for each: {top}.NAME=VALUE")),
        (Kind::Storage, "ca_cert", None) => return Ok(Holds::Long),
        (Kind::Plan, "storage" | "source", None) => return Ok(Holds::Storage),
        (Kind::Plan, "replicas", None) => return Ok(Holds::Copies),
        (_, name, None) if kind.secrets().contains(&name) => return Ok(Holds::Secret),
        _ => {}
    }
    let model = kind.model();
    let found = match inner {
        None => model.get(top),
        Some(inner) => model.get(top).and_then(|part| part.get(inner)),
    };
    match found.filter(|_| !OWN.contains(&top)) {
        Some(Value::Bool(_)) => Ok(Holds::Flag),
        Some(Value::Number(_)) => Ok(Holds::Number),
        Some(Value::Array(_)) => Ok(Holds::Texts),
        Some(Value::Object(parts)) => Err(format!(
            "{top} is more than one field: {}",
            parts
                .keys()
                .map(|part| format!("{top}.{part}"))
                .collect::<Vec<_>>()
                .join(", ")
        )),
        Some(_) => Ok(Holds::Text),
        None => Err(unknown(kind, field)),
    }
}

// ---------------------------
//   names
// ---------------------------
/// The names of every field that can be written, those inside another whole.
pub fn names(kind: Kind) -> Vec<String> {
    let mut all = Vec::new();
    for (name, value) in ordered(kind.model()) {
        match value {
            _ if OWN.contains(&name.as_str()) => {}
            Value::Object(_) if name == "options" => all.push("options.NAME".into()),
            Value::Object(parts) => all.extend(parts.keys().map(|part| format!("{name}.{part}"))),
            _ => all.push(name.clone()),
        }
    }
    all.extend(kind.secrets().iter().map(|name| (*name).to_string()));
    if kind == Kind::Storage {
        all.push("secrets.NAME".into());
    }
    all
}

/// What is said of a field that is not there: the one it may be, else all of them.
fn unknown(kind: Kind, field: &str) -> String {
    let all = names(kind);
    let wrong = match kind {
        Kind::Settings => format!("the settings have no field {field:?}"),
        _ => format!("a {} has no field {field:?}", kind.word()),
    };
    if let Some((.., name)) = CALLED.iter().find(|(of, word, _)| *of == kind && *word == field) {
        return format!("{wrong}: is it {name}?");
    }
    // An option of a kind of storage, written without where it goes.
    let option = |kind: &&str| providers::find(kind).and_then(|provider| provider.options.get(field));
    if kind == Kind::Storage
        && let Some(option) = providers::kinds().iter().find_map(option)
    {
        let place = if option.secret { "secrets" } else { "options" };
        return format!("{wrong}: is it {place}.{field}?");
    }
    let last = |name: &str| name.rsplit('.').next().unwrap_or_default().to_string();
    let near = all.iter().find(|name| last(name) == field).or_else(|| {
        all.iter()
            .filter(|name| distance(name, field) <= NEAR)
            .min_by_key(|name| distance(name, field))
    });
    match near {
        Some(name) => format!("{wrong}: is it {name}?"),
        None => format!("{wrong}. Its fields: {}", all.join(", ")),
    }
}

/// How many letters are added, left out, changed or put before the one they follow between two words.
fn distance(one: &str, other: &str) -> usize {
    let (one, other): (Vec<char>, Vec<char>) = (one.chars().collect(), other.chars().collect());
    // rows[i][j]: between the first i letters of one and the first j of the other.
    let mut rows: Vec<Vec<usize>> = vec![(0..=other.len()).collect()];
    for i in 1..=one.len() {
        let mut row = vec![i];
        for j in 1..=other.len() {
            let changed = rows[i - 1][j - 1] + usize::from(one[i - 1] != other[j - 1]);
            let mut least = changed.min(rows[i - 1][j] + 1).min(row[j - 1] + 1);
            if i > 1 && j > 1 && one[i - 1] == other[j - 2] && one[i - 2] == other[j - 1] {
                least = least.min(rows[i - 2][j - 2] + 1);
            }
            row.push(least);
        }
        rows.push(row);
    }
    rows[one.len()][other.len()]
}

// ---------------------------
//   apply
// ---------------------------
/// Write the fields in a document of the page. The storages are named: names finds their IDs.
/// What became of the secrets, a line each.
pub fn apply(kind: Kind, document: &mut Value, given: &[Given], names: &Names) -> Result<Vec<String>, String> {
    let mut secrets = Vec::new();
    // The lists that a first = has emptied, for the next ones of the same command.
    let mut begun = BTreeSet::new();
    // What the others depend on first; the copies last, their folder being the plan's.
    let turn = |one: &Given| match one.field.as_str() {
        "kind" | "rclone_type" => 0,
        "replicas" => 2,
        _ => 1,
    };
    let mut ordered: Vec<&Given> = given.iter().collect();
    ordered.sort_by_key(|one| turn(one));
    let were = document["replicas"].as_array().cloned().unwrap_or_default();
    for one in ordered {
        let Given { field, how, value } = one;
        let holds = holds(kind, field)?;
        let written = match holds {
            Holds::Text | Holds::Long | Holds::Keys => json!(value),
            Holds::Flag => json!(flag(field, value)?),
            Holds::Number => json!(number(field, value)?),
            Holds::Storage if value.is_empty() => json!(""),
            Holds::Storage => json!(storage(field, value, names)?),
            Holds::Texts | Holds::Copies => {
                let list = list_of(document, field, *how == How::Set && begun.insert(field.clone()));
                if holds == Holds::Copies {
                    let folder = document["path"].as_str().unwrap_or_default();
                    json!(copies(list, &were, *how, value, folder, names)?)
                } else {
                    json!(texts(list, field, *how, value)?)
                }
            }
            // What is kept is not told, so whether it is another one is not known.
            Holds::Secret | Holds::Login => {
                let done = if value.is_empty() { "removed" } else { "changed" };
                secrets.push(format!("~ {field}: {done}"));
                json!(value)
            }
        };
        put(document, field, written, kind)?;
    }
    if kind == Kind::Storage {
        guess_kind(document);
    }
    Ok(secrets)
}

/// The kind of a storage where none is written: what its address says.
fn guess_kind(document: &mut Value) {
    if document["kind"].is_string() {
        return;
    }
    let location = document["location"].as_str().unwrap_or_default();
    let kind = match location.split_once("://") {
        Some(("http" | "https", _)) => "rest",
        _ if location.starts_with('/') => "local",
        _ => return,
    };
    document["kind"] = json!(kind);
}

/// Put a value in a document; "" takes an option of a storage away. A kind of rclone's (sftp, b2)
/// may be written as the storage's own kind, and is enough to say that it is one of rclone's.
fn put(document: &mut Value, field: &str, value: Value, kind: Kind) -> Result<(), String> {
    let Some((top, inner)) = field.split_once('.') else {
        let of_rclone = kind == Kind::Storage && value.as_str().is_some_and(|name| providers::find(name).is_some());
        let field = if of_rclone && ["kind", "rclone_type"].contains(&field) {
            document["kind"] = json!("rclone");
            "rclone_type"
        } else {
            field
        };
        document[field] = value;
        return Ok(());
    };
    if kind == Kind::Storage && top == "options" {
        let rclone_type = document["rclone_type"].as_str().unwrap_or_default();
        if providers::find(rclone_type)
            .and_then(|provider| provider.options.get(inner))
            .is_some_and(|option| option.secret)
        {
            return Err(format!(
                "{inner} is a secret, and every user of this machine can read the line of a command: secrets.{inner}=@FILE"
            ));
        }
        if value == "" {
            if let Some(options) = document["options"].as_object_mut() {
                options.remove(inner);
            }
            return Ok(());
        }
    }
    if !document[top].is_object() {
        document[top] = json!({});
    }
    document[top][inner] = value;
    Ok(())
}

/// Yes or no, as it is written.
fn flag(field: &str, value: &str) -> Result<bool, String> {
    match value.to_ascii_lowercase().as_str() {
        "yes" | "true" | "on" => Ok(true),
        "no" | "false" | "off" => Ok(false),
        _ => Err(format!("{field} is yes or no, not {value:?}")),
    }
}

/// A number, as it is written.
fn number(field: &str, value: &str) -> Result<i64, String> {
    value.parse().map_err(|_| format!("{field} is a number, not {value:?}"))
}

/// The ID of a storage named in a field.
fn storage(field: &str, value: &str, names: &Names) -> Result<String, String> {
    names.find("storages", value).map_err(|found| {
        let (why, shown) = if found.is_empty() {
            ("there is no storage", names.list("storages"))
        } else {
            ("more than one storage is named", found)
        };
        let shown: Vec<String> = shown.iter().map(|(id, name)| format!("\n  {id}  {}", clean(name))).collect();
        format!("{field}: {why} {value:?}.{}", shown.concat())
    })
}

/// The list a field holds now, empty for one written from its start.
fn list_of(document: &Value, field: &str, anew: bool) -> Vec<Value> {
    if anew {
        return Vec::new();
    }
    document[field].as_array().cloned().unwrap_or_default()
}

/// A list of texts with one more, or one less; "" alone leaves it as it is, for an empty one.
fn texts(mut list: Vec<Value>, field: &str, how: How, value: &str) -> Result<Vec<Value>, String> {
    match how {
        _ if value.is_empty() => {}
        How::Take => {
            let before = list.len();
            list.retain(|one| one != value);
            if list.len() == before {
                return Err(format!("{field} does not have {value:?}"));
            }
        }
        How::Set | How::Add if list.iter().any(|one| one == value) => {}
        How::Set | How::Add => list.push(json!(value)),
    }
    Ok(list)
}

/// The copies of a plan with one more, or one less, on a storage: in the folder written after its
/// name, else in one called as the plan's own. One of those that were there stays the same, with
/// its ID and its key.
fn copies(
    mut list: Vec<Value>,
    were: &[Value],
    how: How,
    value: &str,
    folder: &str,
    names: &Names,
) -> Result<Vec<Value>, String> {
    if value.is_empty() {
        return Ok(list);
    }
    // A name may have a colon of its own.
    let (id, path) = match (names.find("storages", value), value.rsplit_once(':')) {
        (Err(none), Some((name, path))) if none.is_empty() && names.find("storages", name).is_ok() => {
            (storage("replicas", name, names)?, Some(path.trim_matches('/')))
        }
        _ => (storage("replicas", value, names)?, None),
    };
    let same = |one: &Value, path: Option<&str>| one["storage"] == id && path.is_none_or(|path| one["path"] == path);
    if how == How::Take {
        match list.iter().filter(|one| same(one, path)).count() {
            0 => return Err(format!("replicas: the plan has no copy on {value:?}")),
            1 => list.retain(|one| !same(one, path)),
            _ => {
                return Err(format!(
                    "replicas: the plan has more than one copy on {value:?}: STORAGE:FOLDER says which"
                ));
            }
        }
        return Ok(list);
    }
    let path = path.unwrap_or(folder);
    if !list.iter().any(|one| same(one, Some(path))) {
        let kept = were.iter().find(|one| same(one, Some(path))).cloned();
        list.push(kept.unwrap_or_else(|| json!({"storage": id, "path": path, "own_key": false})));
    }
    Ok(list)
}

// ---------------------------
//   written
// ---------------------------
/// The fields of a plan or a storage as a command writes them, one a line, each quoted for a
/// shell where it needs it. Without all, only those one looks for and those that are not as
/// in a new one.
pub fn written(kind: Kind, document: &Value, names: &Names, all: bool) -> Vec<String> {
    lines_of(kind.model(), document, names, &|looked_for, value, new| {
        all || (if looked_for { !is_empty(value) } else { value != new })
    })
}

/// Whether nothing is set in a field.
fn is_empty(value: &Value) -> bool {
    [json!(""), json!(0), json!([])].contains(value)
}

/// Whether to write a field: whether it is one of those that one looks for, its value, and that of a new one.
type Wanted<'a> = &'a dyn Fn(bool, &Value, &Value) -> bool;

/// The fields of a document as a command writes them, those that are wanted, beside a new one.
fn lines_of(new_one: &Value, document: &Value, names: &Names, wanted: Wanted<'_>) -> Vec<String> {
    let mut lines = Vec::new();
    for (name, value) in ordered(document) {
        // What the API adds to the document (its state, its revision) is no field of it.
        let Some(new) = new_one.get(name).filter(|_| !OWN.contains(&name.as_str())) else {
            continue;
        };
        let looked_for = FIRST.contains(&name.as_str()) || name == "options";
        let shown = |value: &Value, new: &Value| wanted(looked_for, value, new);
        let mut line = |field: &str, value: &str| lines.push(format!("{field}={}", quoted(value)));
        match value {
            // Many lines of letters: told apart (show::one).
            _ if name == "ca_cert" => {}
            Value::Object(parts) => {
                for (part, value) in parts.iter().filter(|(part, value)| shown(value, &new[part.as_str()])) {
                    line(&format!("{name}.{part}"), &told(part, value, names));
                }
            }
            _ if !shown(value, new) => {}
            Value::Array(list) if list.is_empty() => line(name, ""),
            Value::Array(list) => {
                for one in list {
                    line(name, &told(name, one, names));
                }
            }
            _ => line(name, &told(name, value, names)),
        }
    }
    lines
}

/// What a new plan starts from, as the page proposes it (editor.js, newPlanDocument): every night at three, a week of
/// days, a month of weeks and a year of months kept, its repository pruned and a restore tested every week, and the
/// repository checked every month.
pub fn proposed() -> Value {
    let mut plan = Kind::Plan.model().clone();
    for (field, value) in [
        ("schedule", "0 3 * * *"),
        ("prune_schedule", "0 4 * * 0"),
        ("check_schedule", "0 5 1 * *"),
        ("check_subset", "*/12"),
        ("verify_schedule", "0 6 * * 0"),
    ] {
        plan[field] = json!(value);
    }
    plan
}

/// The command that makes a plan as this one, here or on another machine with the same storages. What is empty here and
/// is not in a new one is written too. Its secrets are not in it (secrets_of).
pub fn command_of(document: &Value, names: &Names) -> String {
    let anew = |looked_for: bool, value: &Value, new: &Value| value != new || (looked_for && !is_empty(value));
    let name = document["name"].as_str().unwrap_or_default();
    let mut words = vec![format!("sudo quickrest add-plan {}", quoted(name))];
    let lines = lines_of(&proposed(), document, names, &anew);
    words.extend(
        lines
            .into_iter()
            .filter(|line| !line.starts_with("name=") && line != "enabled=yes"),
    );
    words.join(" \\\n    ")
}

/// The secrets that a plan has and neither its command nor its file tells, by their fields: a key of its own, that of a
/// copy, the password of its database, the address it calls.
pub fn secrets_of(document: &Value) -> Vec<&'static str> {
    let own_key = |one: &Value| one["own_key"] == true;
    let mut copies = document["replicas"].as_array().into_iter().flatten();
    let there = [
        ("password", own_key(document) || copies.any(own_key)),
        ("db_password", document["db_password_set"] == true),
        ("healthcheck_url", document["healthcheck_set"] == true),
    ];
    there
        .into_iter()
        .filter(|(_, there)| *there)
        .map(|(field, _)| field)
        .collect()
}

/// A value as a command writes it: a storage by its name, a copy as STORAGE:FOLDER.
fn told(field: &str, value: &Value, names: &Names) -> String {
    match value {
        Value::Object(copy) if field == "replicas" => {
            let storage = copy.get("storage").and_then(Value::as_str).unwrap_or_default();
            let path = copy.get("path").and_then(Value::as_str).unwrap_or_default();
            format!("{}:{path}", names.name("storages", storage))
        }
        Value::Bool(yes) => if *yes { "yes" } else { "no" }.into(),
        Value::String(id) if ["storage", "source"].contains(&field) && !id.is_empty() => names.name("storages", id),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// A word as a shell takes it.
pub fn quoted(value: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_-./:,@%+=".contains(c);
    if value.chars().all(plain) {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

/// The fields of a document in the order they are looked for.
fn ordered(document: &Value) -> Vec<(&String, &Value)> {
    static NONE: LazyLock<Map<String, Value>> = LazyLock::new(Map::new);
    let rank = |name: &str| FIRST.iter().position(|first| *first == name).unwrap_or(FIRST.len());
    let mut all: Vec<_> = document.as_object().unwrap_or(&NONE).iter().collect();
    all.sort_by_key(|(name, _)| (rank(name), (*name).clone()));
    all
}

// ---------------------------
//   changes
// ---------------------------
/// What differs between two documents, a field a line, as a command writes them. The keys of a
/// server are told by their fingerprints: that is what a person compares.
pub fn changes(kind: Kind, before: &Value, after: &Value, names: &Names) -> Vec<String> {
    let by_field = |document: &Value| {
        let mut fields: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for line in written(kind, document, names, true) {
            if let Some((field, value)) = line.split_once('=').filter(|(field, _)| *field != SERVER_KEYS) {
                fields.entry(field.to_string()).or_default().push(value.to_string());
            }
        }
        fields
    };
    let certificates = before["ca_cert"] != after["ca_cert"];
    let server_keys = before["options"][hostkeys::OPTION] != after["options"][hostkeys::OPTION];
    let (were, are) = (by_field(before), by_field(after));
    let shown = |values: Option<&Vec<String>>| {
        let text = values.map(|values| values.join(" ")).unwrap_or_default();
        match text.char_indices().nth(SHOWN) {
            _ if text.is_empty() => "(none)".to_string(),
            Some((end, _)) => format!("{}…", &text[..end]),
            None => text,
        }
    };
    let mut lines: Vec<String> = were
        .keys()
        .chain(are.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|field| were.get(*field) != are.get(*field))
        .map(|field| format!("~ {field}: {} → {}", shown(were.get(field)), shown(are.get(field))))
        .collect();
    if certificates {
        let now = if after["ca_cert"] == "" { "removed" } else { "changed" };
        lines.push(format!("~ ca_cert: {now}"));
    }
    if server_keys {
        let keys = fingerprints(after);
        let now = if keys.is_empty() { "removed" } else { "changed to" };
        lines.push(format!("~ {SERVER_KEYS}: {now}{}", keys.concat()));
    }
    lines
}

/// The keys of a storage's server, each on a line of its own: its type and its fingerprint, as
/// ssh-keygen -l prints it.
pub fn fingerprints(storage: &Value) -> Vec<String> {
    let keys = storage["options"][hostkeys::OPTION].as_str().unwrap_or_default();
    let shown = |key: &hostkeys::KeyInfo| format!("\n    {} {}", key.kind, key.sha256);
    hostkeys::describe(keys).iter().map(shown).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A configuration with two storages, one of them with a colon in its name.
    fn names() -> Names {
        let storage = |id: &str, name: &str| json!({"id": id, "name": name});
        Names {
            config: json!({"storages": [storage("aaaa0001", "Backup disk"), storage("aaaa0002", "NAS: old")], "plans": []}),
        }
    }

    /// The fields of some words, the files they name read as "text of FILE".
    fn given(kind: Kind, words: &[&str]) -> Result<Vec<Given>, String> {
        let words: Vec<String> = words.iter().map(ToString::to_string).collect();
        read(kind, &words, &mut |from| Ok(format!("text of {from}")))
    }

    /// A document with some fields written in it, and what became of its secrets.
    fn with(kind: Kind, document: &Value, words: &[&str]) -> Result<(Value, Vec<String>), String> {
        let mut document = document.clone();
        let secrets = apply(kind, &mut document, &given(kind, words)?, &names())?;
        Ok((document, secrets))
    }

    /// The secrets that a plan has are named, that of a copy alone too: who copies its command is to give them.
    #[test]
    fn the_secrets_of_a_plan() {
        let of = |document: Value| secrets_of(&document);
        assert!(of(json!({"own_key": false, "replicas": [{"own_key": false}]})).is_empty());
        assert_eq!(of(json!({"own_key": true, "replicas": []})), ["password"]);
        assert_eq!(of(json!({"replicas": [{"own_key": false}, {"own_key": true}]})), ["password"]);
        let others = json!({"db_password_set": true, "healthcheck_set": true});
        assert_eq!(of(others), ["db_password", "healthcheck_url"]);
    }

    /// Every field of a plan and of a storage can be written, and is read as what it holds.
    #[test]
    fn every_field_can_be_written() {
        for kind in [Kind::Plan, Kind::Storage, Kind::Settings] {
            for name in super::names(kind) {
                let field = name.replace("NAME", "a_name");
                assert!(holds(kind, &field).is_ok(), "{field}");
            }
        }
        let as_written = [
            ("name", Holds::Text),
            ("enabled", Holds::Flag),
            ("retries", Holds::Number),
            ("paths", Holds::Texts),
            ("retention.keep_daily", Holds::Number),
            ("hooks.before", Holds::Text),
            ("storage", Holds::Storage),
            ("source", Holds::Storage),
            ("replicas", Holds::Copies),
            ("password", Holds::Secret),
            ("db_password", Holds::Secret),
            ("healthcheck_url", Holds::Secret),
        ];
        for (field, expected) in as_written {
            assert_eq!(holds(Kind::Plan, field), Ok(expected), "{field}");
        }
        for (field, expected) in [
            ("append_only", Holds::Flag),
            ("options.host", Holds::Text),
            ("options.host_keys", Holds::Keys),
            ("ca_cert", Holds::Long),
            ("secrets.pass", Holds::Secret),
            ("secrets.RESTIC_REST_PASSWORD", Holds::Secret),
            ("secrets.RESTIC_REST_USERNAME", Holds::Login),
        ] {
            assert_eq!(holds(Kind::Storage, field), Ok(expected), "{field}");
        }
        for (field, expected) in [
            ("instance_name", Holds::Text),
            ("max_concurrent", Holds::Number),
            ("email_to", Holds::Texts),
            ("notify_url", Holds::Secret),
            ("email_password", Holds::Secret),
        ] {
            assert_eq!(holds(Kind::Settings, field), Ok(expected), "{field}");
        }
    }

    /// A name badly written is told with the one it may be, and QuickRest's own are none.
    #[test]
    fn a_wrong_name_is_told_with_the_right_one() {
        for (kind, wrong, right) in [
            (Kind::Plan, "sheduel", "is it schedule?"),
            (Kind::Plan, "keep_daily", "is it retention.keep_daily?"),
            (Kind::Plan, "exclude", "is it excludes?"),
            (Kind::Plan, "id", "Its fields: name, enabled, paths"),
            (Kind::Plan, "rev", "a plan has no field \"rev\""),
            (Kind::Plan, "colour", "Its fields: name, enabled, paths"),
            (Kind::Storage, "secret_names", "Its fields: name, kind"),
            (Kind::Storage, "host_keys", "is it options.host_keys?"),
            (Kind::Storage, "key_pem", "is it secrets.key_pem?"),
            (Kind::Plan, "copies", "is it replicas?"),
            (Kind::Storage, "folder", "is it location?"),
            (
                Kind::Plan,
                "retention",
                "retention is more than one field: retention.keep_daily",
            ),
            (Kind::Storage, "options", "options has a name for each: options.NAME=VALUE"),
            (
                Kind::Settings,
                "notify_urls",
                "the settings have no field \"notify_urls\": is it notify_url?",
            ),
            (Kind::Settings, "email", "is it email_to?"),
            (Kind::Settings, "global_key_set", "Its fields: "),
        ] {
            let told = holds(kind, wrong).unwrap_err();
            assert!(told.contains(right), "{wrong}: {told}");
        }
        for (kind, _, name) in CALLED {
            assert!(holds(kind, name).is_ok(), "{name}");
        }
        assert_eq!(distance("sheduel", "schedule"), 2);
        assert_eq!(
            (distance("", "abc"), distance("abc", "abc"), distance("abc", "bca")),
            (3, 0, 2)
        );
    }

    /// What is wrong in a word is said before anything is asked.
    #[test]
    fn a_word_badly_written_is_refused() {
        for (kind, word, says) in [
            (Kind::Plan, "schedule", "\"schedule\" is not FIELD=VALUE: quickrest plan PLAN"),
            (
                Kind::Settings,
                "notify_on",
                "\"notify_on\" is not FIELD=VALUE: quickrest settings shows the fields",
            ),
            (Kind::Plan, "retries=many", "retries is a number, not \"many\""),
            (Kind::Plan, "forget=maybe", "forget is yes or no, not \"maybe\""),
            (Kind::Plan, "name+=x", "name is not a list: name=VALUE"),
            (Kind::Plan, "storage-=x", "storage is not a list"),
            (Kind::Storage, "kind=nfs", "kind is not \"nfs\". It is local"),
            (
                Kind::Storage,
                "rclone_type=nfs",
                "rclone_type is not \"nfs\". It is one of rclone's: ",
            ),
            (Kind::Storage, "rclone_type=local", "rclone_type is not \"local\""),
        ] {
            let told = given(kind, &[word]).unwrap_err();
            assert!(told.starts_with(says), "{word}: {told}");
        }
    }

    /// No secret is taken from the line of a command, wherever one could be written in it.
    #[test]
    fn a_secret_is_never_written_out() {
        for (kind, word) in [
            (Kind::Plan, "password=hunter2"),
            (Kind::Plan, "db_password=hunter2"),
            (Kind::Plan, "healthcheck_url=https://hc.example/hunter2"),
            (Kind::Settings, "notify_url=https://ntfy.example/hunter2"),
            (Kind::Settings, "email_password=hunter2"),
            (Kind::Storage, "secrets.pass=hunter2"),
            (Kind::Storage, "secrets.RESTIC_REST_PASSWORD=hunter2"),
            (Kind::Storage, "location=https://me:hunter2@nas.example/"),
            (Kind::Storage, "options.url=https://me:hunter2@nas.example/dav"),
            (Kind::Storage, "options.http_proxy=http://me:hunter2@proxy.example:3128"),
        ] {
            let told = given(kind, &[word]).unwrap_err();
            assert!(
                told.contains("every user of this machine") && !told.contains("hunter2"),
                "{word}: {told}"
            );
        }
        // Nor among the options that are not secret.
        let sftp = json!({"kind": "rclone", "rclone_type": "sftp", "options": {}});
        let told = with(Kind::Storage, &sftp, &["options.pass=hunter2"]).unwrap_err();
        assert!(told.contains("secrets.pass=@FILE") && !told.contains("hunter2"), "{told}");
        // An address without a password is one.
        for fine in [
            "location=https://me@nas.example/",
            "location=https://nas.example/a@b:c",
            "options.user=a@b:c",
        ] {
            assert!(given(Kind::Storage, &[fine]).is_ok(), "{fine}");
        }
        // From a file, and taken away with nothing.
        let (document, told) = with(Kind::Storage, &sftp, &["secrets.pass=@/root/p", "secrets.key_pem="]).unwrap();
        assert_eq!(document["secrets"], json!({"pass": "text of /root/p", "key_pem": ""}));
        assert_eq!(told, ["~ secrets.pass: changed", "~ secrets.key_pem: removed"]);
        // An @ is only a letter where no secret is.
        let (document, _) = with(Kind::Plan, &json!({}), &["excludes=@eaDir"]).unwrap();
        assert_eq!(document["excludes"], json!(["@eaDir"]));
        // The user of a server is none, and may be kept in a file with its password.
        for (word, user) in [("=me", "me"), ("=@/root/user", "text of /root/user")] {
            let word = format!("secrets.RESTIC_REST_USERNAME{word}");
            let (document, _) = with(Kind::Storage, &json!({"kind": "rest"}), &[&word]).unwrap();
            assert_eq!(document["secrets"], json!({"RESTIC_REST_USERNAME": user}));
        }
        let words = |word: &str| [word.to_string()];
        for taken in ["secrets.pass", "secrets.RESTIC_REST_USERNAME", "ca_cert", "options.host_keys"] {
            assert!(from_input(Kind::Storage, &words(&format!("{taken}=@-"))), "{taken}");
        }
        assert!(!from_input(Kind::Plan, &words("excludes=@-")) && !from_input(Kind::Plan, &words("password=@-x")));
    }

    /// A file with nothing in it, or a program that gave nothing, takes nothing away.
    #[test]
    fn nothing_read_is_not_a_removal() {
        for (word, from) in [
            ("secrets.pass=@/root/p", "/root/p"),
            ("secrets.pass=@-", "the standard input"),
            ("secrets.RESTIC_REST_USERNAME=@-", "the standard input"),
            ("options.host_keys=@/root/keys", "/root/keys"),
            ("ca_cert=@/root/ca", "/root/ca"),
        ] {
            let field = word.split('=').next().unwrap();
            for nothing in ["", " \n\n"] {
                let told = read(Kind::Storage, &[word.to_string()], &mut |_| Ok(nothing.into())).unwrap_err();
                assert_eq!(
                    told,
                    format!("{field}: there is nothing in {from}. To take away what is kept: {field}="),
                    "{nothing:?}"
                );
            }
            assert!(given(Kind::Storage, &[&format!("{field}=")]).is_ok(), "{field}");
        }
    }

    /// What ssh-keyscan prints of a server is taken as it is, and its keys kept as the page keeps them.
    #[test]
    fn the_keys_of_a_server_are_those_ssh_keyscan_prints() {
        let [rsa, key] = ["ssh-rsa", "ssh-ed25519"].map(hostkeys::tests::sample);
        let one = |key: &hostkeys::HostKey| hostkeys::to_option(std::slice::from_ref(key));
        let kept = hostkeys::to_option(&[rsa.clone(), key.clone()]);
        let banner = "# 127.0.0.1:2222 SSH-2.0-OpenSSH_10.0p2 Debian-7+deb13u4\n";
        let printed = format!(
            "{banner}[127.0.0.1]:2222 {}\n{banner}{banner}[127.0.0.1]:2222 {}\n",
            one(&rsa),
            one(&key)
        );
        let taken = |word: &str, text: &str| read(Kind::Storage, &[word.to_string()], &mut |_| Ok(one_text(text.into())));
        let sftp = json!({"kind": "rclone", "rclone_type": "sftp", "options": {"host": "nas"}});
        for (word, text) in [
            ("options.host_keys=@/root/nas.keys", printed.as_str()),
            (
                "options.host_keys=@-",
                &format!("{} root@nas\r\n{}\r\n", one(&rsa), one(&key)),
            ),
            (&format!("options.host_keys={kept}"), ""),
        ] {
            let mut document = sftp.clone();
            apply(Kind::Storage, &mut document, &taken(word, text).unwrap(), &names()).unwrap();
            assert_eq!(document["options"], json!({"host": "nas", "host_keys": kept}), "{word}");
        }
        // No key in it, or not whole: said here, with what is one.
        for text in [banner, "nas ssh-ed25519 AAAA", "a key", "@cert-authority * ssh-ed25519 AAAA"] {
            let told = taken("options.host_keys=@/root/nas.keys", text).unwrap_err();
            assert!(
                told.starts_with("options.host_keys: This is not a host key: "),
                "{text}: {told}"
            );
        }
        // Told by their fingerprints, which a person compares, and never cut.
        let with_keys = |keys: &str| json!({"kind": "rclone", "options": {"host": "nas", "host_keys": keys}});
        let told = |before: &Value, after: &Value| changes(Kind::Storage, before, after, &names());
        let shown = |key: &hostkeys::HostKey| format!("{} {}", key.kind, hostkeys::fingerprint(&key.blob));
        assert_eq!(
            told(&sftp, &with_keys(&kept)).last().unwrap(),
            &format!("~ options.host_keys: changed to\n    {}\n    {}", shown(&rsa), shown(&key))
        );
        assert_eq!(told(&with_keys(&kept), &with_keys("")), ["~ options.host_keys: removed"]);
        assert!(told(&with_keys(&kept), &with_keys(&kept)).is_empty());
        // So are its certificates, too long to be shown.
        let [with, without] = ["-----BEGIN", ""].map(|pem| json!({"kind": "rest", "ca_cert": pem}));
        assert_eq!(told(&without, &with), ["~ ca_cert: changed"]);
        assert_eq!(told(&with, &without), ["~ ca_cert: removed"]);
    }

    /// The line break that ends a file is no part of a secret; one before it is.
    #[test]
    fn a_file_is_read_without_its_last_line_break() {
        for (text, read) in [
            ("a", "a"),
            ("a\n", "a"),
            ("a\r\n", "a"),
            ("a\n\n", "a\n"),
            ("\n", ""),
            ("a\r", "a\r"),
            ("", ""),
        ] {
            assert_eq!(one_text(text.into()), read, "{text:?}");
        }
    }

    /// A list written from its start, with one more, with one less, and emptied.
    #[test]
    fn a_list_is_written_one_by_one() {
        let plan = json!({"paths": ["/a", "/b"], "excludes": ["*.iso"]});
        for (words, paths) in [
            (&["paths=/c"][..], json!(["/c"])),
            (&["paths=/c", "paths=/d"], json!(["/c", "/d"])),
            (&["paths+=/c", "paths-=/a"], json!(["/b", "/c"])),
            (&["paths+=/a"], json!(["/a", "/b"])),
            (&["paths="], json!([])),
            (&["paths=", "paths+=/c"], json!(["/c"])),
        ] {
            let (document, _) = with(Kind::Plan, &plan, words).unwrap();
            assert_eq!(
                (&document["paths"], &document["excludes"]),
                (&paths, &plan["excludes"]),
                "{words:?}"
            );
        }
        let told = with(Kind::Plan, &plan, &["paths-=/c"]).unwrap_err();
        assert_eq!(told, "paths does not have \"/c\"");
    }

    /// A copy is on a storage, in the plan's folder or another; one that was there is kept as it is.
    #[test]
    fn copies_are_named_by_their_storage() {
        let there = json!({"id": "rrrr0001", "storage": "aaaa0002", "path": "docs", "own_key": true});
        let plan = json!({"path": "docs", "replicas": [there]});
        let new = |storage: &str, path: &str| json!({"storage": storage, "path": path, "own_key": false});
        let far = json!([there, new("aaaa0002", "far/away")]);
        for (from, words, copies) in [
            (
                &plan["replicas"],
                &["replicas+=backup DISK"][..],
                json!([there, new("aaaa0001", "docs")]),
            ),
            (&plan["replicas"], &["replicas+=NAS: old"], json!([there])),
            (&plan["replicas"], &["replicas+=NAS: old:/far/away/"], far.clone()),
            (
                &plan["replicas"],
                &["replicas=Backup disk", "replicas=NAS: old"],
                json!([new("aaaa0001", "docs"), there]),
            ),
            (
                &plan["replicas"],
                &["path=papers", "replicas+=aaaa0001"],
                json!([there, new("aaaa0001", "papers")]),
            ),
            (&far, &["replicas-=NAS: old:docs"], json!([new("aaaa0002", "far/away")])),
            (&plan["replicas"], &["replicas-=NAS: old"], json!([])),
            (&plan["replicas"], &["replicas="], json!([])),
        ] {
            let mut from_plan = plan.clone();
            from_plan["replicas"] = from.clone();
            let (document, _) = with(Kind::Plan, &from_plan, words).unwrap();
            assert_eq!(document["replicas"], copies, "{words:?}");
        }
        let mut two = plan.clone();
        two["replicas"] = far;
        for (from, word, says) in [
            (
                &plan,
                "replicas+=Tape",
                "replicas: there is no storage \"Tape\".\n  aaaa0001  Backup disk",
            ),
            (
                &plan,
                "replicas-=Backup disk",
                "replicas: the plan has no copy on \"Backup disk\"",
            ),
            (&two, "replicas-=NAS: old", "replicas: the plan has more than one copy on"),
            (&plan, "storage=Tape", "storage: there is no storage \"Tape\""),
        ] {
            let told = with(Kind::Plan, from, &[word]).unwrap_err();
            assert!(told.starts_with(says), "{word}: {told}");
        }
        let (document, _) = with(Kind::Plan, &plan, &["storage=backup disk", "source="]).unwrap();
        assert_eq!((&document["storage"], &document["source"]), (&json!("aaaa0001"), &json!("")));
    }

    /// The kind of a storage is what is written, what its address says, or one of rclone's.
    #[test]
    fn the_kind_of_a_storage_is_understood() {
        let nothing = json!({});
        for (words, kind, rclone_type) in [
            (&["location=/srv/x"][..], json!("local"), Value::Null),
            (&["location=https://nas/"], json!("rest"), Value::Null),
            (&["location=http://nas/", "kind=rest"], json!("rest"), Value::Null),
            (&["options.account=x", "kind=b2"], json!("rclone"), json!("b2")),
            (&["rclone_type=b2"], json!("rclone"), json!("b2")),
            (&["kind=rclone", "rclone_type=b2"], json!("rclone"), json!("b2")),
            (&["location=ftp://nas/"], Value::Null, Value::Null),
        ] {
            let (document, _) = with(Kind::Storage, &nothing, words).unwrap();
            assert_eq!(
                (&document["kind"], &document["rclone_type"]),
                (&kind, &rclone_type),
                "{words:?}"
            );
        }
        // An option without a value is not one.
        let sftp = json!({"kind": "rclone", "rclone_type": "sftp", "options": {"host": "a", "port": "22"}});
        let (document, _) = with(Kind::Storage, &sftp, &["options.port="]).unwrap();
        assert_eq!(document["options"], json!({"host": "a"}));
    }
}
