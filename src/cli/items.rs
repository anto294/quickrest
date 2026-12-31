//! Plans and storages from the terminal: one seen whole, made, changed and deleted. The requests
//! are the page's own (api::command_may lets a command make them), so a plan is checked, saved
//! and tested here as there.

use std::fmt::Write as _;

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::fields::{self, Given, Kind};
use super::show::{self, Names, clean};
use super::table::{ACCESS, AS_COMMAND, AS_YAML, Asked, EVERY, JSON, KEY, NO_COPY, PASSWORD, SIGN_IN, YES};
use super::{Console, EXIT_OK, EXIT_WARNING, Halt, Service, Step, escaped, item, names, people, person, protected, signin};
use crate::config::within;
use crate::declared::MAX_SECRET_FILE;
use crate::providers;

/// What the API adds to a plan or a storage it gives: how it is, not what it is.
const STATE: [&str; 11] = [
    "problems",
    "tested",
    "secret_set",
    "ca_certs",
    "host_key_list",
    "offsite",
    "first_folder",
    "repositories",
    "plans",
    "healthcheck_set",
    "db_password_set",
];
/// What is said to who makes a storage and does not say where it is.
const WHERE: &str = "where is it? location=/a/folder of this machine, location=https://... for a REST server, or kind=... for one of \
                     rclone's: quickrest help add-storage";
/// What is said while a plan or a storage is saved.
const SAVING: &str = "Saving and testing...";
/// The fields of a plan that say what a backup holds: those a dry run counts with
/// (config::sources_from_json).
const COUNTED: [&str; 6] = [
    "paths",
    "excludes",
    "iexcludes",
    "exclude_caches",
    "exclude_larger_than",
    "one_file_system",
];
/// The field that says what an access to Google Drive sees.
const SCOPE: &str = "options.scope";
/// The most letters of a folder made from a plan's name (editor.js, pathOfName).
const FOLDER_MAX: usize = 60;

// ---------------------------
//   one
// ---------------------------
/// A plan or a storage with its fields, as change-plan and change-storage take them.
pub(super) async fn one(kind: Kind, asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    let names = names(service).await?;
    let (id, document) = found(kind, asked, &names)?;
    if asked.has(&AS_COMMAND) || asked.has(&AS_YAML) {
        let written = service.ask("GET", &format!("/api/v1/plans/{id}/written"), None).await?;
        let form = if asked.has(&AS_COMMAND) { "command" } else { "yaml" };
        console.say(&format!("{}\n", written[form].as_str().unwrap_or_default().trim_end()));
        // Beside it, for what is sent to a file to be the command alone.
        let secrets: Vec<&str> = written["secrets"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if !secrets.is_empty() {
            console.note(&format!(
                "Its secrets are not in it: {}. Add them where it is made.",
                secrets.join(", ")
            ));
        }
        return Ok(EXIT_OK);
    }
    if asked.has(&JSON) {
        console.say_json(&document);
    } else {
        console.say(&show::one(kind, &document, &names, asked.has(&EVERY)));
    }
    Ok(EXIT_OK)
}

/// The plan or the storage that the first word names: its ID, and what the API says of it.
fn found(kind: Kind, asked: &Asked, names: &Names) -> Step<(String, Value)> {
    let id = item(names, kind.list(), asked.word(0))?;
    let all = names.config[kind.list()].as_array();
    let document = all.and_then(|all| all.iter().find(|one| one["id"] == *id)).cloned();
    Ok((id, document.unwrap_or_default()))
}

// ---------------------------
//   given
// ---------------------------
/// The fields written in some words, with the files they name read.
pub(super) async fn given(kind: Kind, words: &[String], console: &Console<'_>) -> Step<Vec<Given>> {
    let mut input = if fields::from_input(kind, words) {
        Some(console.read_input(MAX_SECRET_FILE).await.map_err(Halt::Usage)?)
    } else {
        None
    };
    let mut file = |from: &str| match from {
        "-" => input
            .take()
            .ok_or_else(|| "the standard input can be read once: put the others in files".to_string()),
        path => read_file(path),
    };
    fields::read(kind, words, &mut file).map_err(Halt::Usage)
}

/// The text of a file, without its last line break.
pub(super) fn read_file(path: &str) -> Result<String, String> {
    use std::io::Read as _;
    let mut text = String::new();
    let read = std::fs::File::open(path).and_then(|file| file.take(MAX_SECRET_FILE + 1).read_to_string(&mut text));
    match read {
        Err(err) => Err(format!("cannot read {path}: {err}")),
        Ok(_) if text.len() as u64 > MAX_SECRET_FILE => Err(format!("{path} is too large")),
        Ok(_) => Ok(fields::one_text(text)),
    }
}

// ---------------------------
//   add
// ---------------------------
/// Make a plan or a storage of the name and the fields written. The rest is as the page proposes it.
pub(super) async fn add(
    kind: Kind,
    asked: &Asked,
    service: &Service,
    console: &mut Console<'_>,
    stop: &CancellationToken,
) -> Step<u8> {
    let given = given(kind, asked.words.get(1..).unwrap_or_default(), console).await?;
    let (one, name) = (kind.word(), asked.word(0));
    if fields::has(&given, "name") {
        return Err(Halt::Usage(format!(
            "the name of the new {one} is the first word, without name="
        )));
    }
    let names = names(service).await?;
    let same = |(_, other): &(String, String)| other.to_lowercase() == name.to_lowercase();
    if let Some((id, name)) = names.list(kind.list()).into_iter().find(same) {
        return Err(Halt::Failed(format!(
            "there is a {one} named {:?} already ({id}): quickrest change-{one} changes it",
            clean(&name)
        )));
    }
    let mut document = match kind {
        Kind::Plan => new_plan(name, &names),
        Kind::Storage | Kind::Settings => json!({"name": name, "secrets": {}}),
    };
    fields::apply(kind, &mut document, &given, &names).map_err(Halt::Failed)?;
    let taken = take_containers(&mut document, &given, service, &names).await?;
    // What is asked of a person first, and the service would say in the words of a form.
    let missing = match kind {
        Kind::Plan if document["storage"] == "" => Some(show::which_storage(&names)),
        Kind::Storage if document["kind"].is_null() => Some(WHERE.to_string()),
        _ => None,
    };
    if let Some(missing) = missing {
        return Err(Halt::Failed(missing));
    }
    match kind {
        Kind::Plan => put_in_first(&mut document, &given, service, &names).await?,
        Kind::Storage | Kind::Settings => start_as_proposed(&mut document),
    }
    // Nothing but databases was chosen, or containers that keep nothing.
    if kind == Kind::Plan && !taken.is_empty() && document["paths"].as_array().is_none_or(Vec::is_empty) {
        return Err(Halt::Failed(taken.join("\n")));
    }
    if kind == Kind::Storage {
        signin::with_access(&mut document, None, fields::has(&given, SCOPE), asked)?;
        signin::signed_in(None, &mut document, asked, &names, service, console, stop).await?;
    }
    let path = format!("/api/v1/{}", kind.list());
    match save(asked, service, "POST", &path, &document, SAVING, console, stop).await? {
        (201, answer) => {
            let code = saved(kind, None, &answer, names, asked, service, console).await;
            for line in &taken {
                console.note(line);
            }
            code
        }
        (_, data) => {
            signin::given_up(&document["sign_in"], service).await;
            Err(Halt::Failed(show::not_saved(&data, &names)))
        }
    }
}

// ---------------------------
//   start_as_proposed
// ---------------------------
/// Give a new storage the options that the page starts it with (Provider::presets), but for those written.
fn start_as_proposed(document: &mut Value) {
    let Some(provider) = document["rclone_type"].as_str().and_then(providers::find) else {
        return;
    };
    for (name, value) in &provider.presets {
        if document["options"][name].is_null() {
            document["options"][name] = json!(value);
        }
    }
}

// ---------------------------
//   put_in_first
// ---------------------------
/// Put the folders that a new plan is given by its name in a bucket, a container or a share, on the
/// storages where the first folder is one (first_folder): in that of the plan made last there, else in
/// the only one there is. With more of them, or none to be seen, the command has to say which. A folder
/// that was written stays as it is.
async fn put_in_first(document: &mut Value, given: &[Given], service: &Service, names: &Names) -> Step<()> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
    let (written, whole) = (fields::has(given, "path"), text(&document["path"]));
    // The plan's own, without the bucket that was written before it.
    let own = match whole.split_once('/') {
        Some((_, own)) if written && !first_folder(names, &document["storage"]).is_empty() => own.to_string(),
        _ => whole.clone(),
    };
    if !written && let Some(first) = first_there("path=", &document["storage"], &own, service, names).await? {
        document["path"] = json!(format!("{first}/{own}"));
    }
    for copy in document["replicas"].as_array_mut().into_iter().flatten() {
        // One written without a folder has the plan's.
        if copy["path"] != whole.as_str() {
            continue;
        }
        let field = format!("replicas={}:", names.name("storages", &text(&copy["storage"])));
        if let Some(first) = first_there(&field, &copy["storage"], &own, service, names).await? {
            copy["path"] = json!(format!("{first}/{own}"));
        }
    }
    Ok(())
}

/// What the first folder of a path on a storage is, "" where any will do (config::Storage::first_folder).
fn first_folder(names: &Names, storage: &Value) -> String {
    let storages = names.config["storages"].as_array();
    let one = storages.and_then(|all| all.iter().find(|one| one["id"] == *storage));
    let what = one.and_then(|one| one["first_folder"].as_str());
    what.unwrap_or_default().to_string()
}

/// The bucket, the container or the share of a storage that the folder own of a new plan goes in; None
/// where any folder will do. field is how the command says which, before the folder.
async fn first_there(field: &str, storage: &Value, own: &str, service: &Service, names: &Names) -> Step<Option<String>> {
    let what = first_folder(names, storage);
    if what.is_empty() {
        return Ok(None);
    }
    let plans = names.config["plans"].as_array().map_or(&[][..], Vec::as_slice);
    let copies = |plan: &'_ Value| plan["replicas"].as_array().cloned().unwrap_or_default();
    let places = plans
        .iter()
        .flat_map(|plan| std::iter::once(plan.clone()).chain(copies(plan)));
    let used = places
        .filter(|place| place["storage"] == *storage)
        .filter_map(|place| place["path"].as_str()?.split_once('/').map(|(first, _)| first.to_string()))
        .next_back();
    if used.is_some() {
        return Ok(used);
    }
    let storage = storage.as_str().unwrap_or_default();
    let listed = service
        .ask("GET", &format!("/api/v1/storages/{storage}/folders?path="), None)
        .await;
    let there: Vec<String> = listed
        .ok()
        .and_then(|told| told["folders"].as_array().cloned())
        .into_iter()
        .flatten()
        .filter_map(|name| name.as_str().map(str::to_string))
        .collect();
    if let [only] = there.as_slice() {
        return Ok(Some(only.clone()));
    }
    let storage = names.name("storages", storage);
    Err(Halt::Failed(show::which_first(&what, &storage, field, own, &there)))
}

// ---------------------------
//   take_containers
// ---------------------------
/// Take into a plan the folders of the containers that a command names, as the page does: what they
/// keep now, and what they were made from. Nothing is taken when the command says what to back up
/// (paths). What is said of what was not: a folder that may not be backed up, a database, whose
/// dump takes a plan of its own.
async fn take_containers(document: &mut Value, given: &[Given], service: &Service, names: &Names) -> Step<Vec<String>> {
    let added = fields::put_in(given, "containers");
    if added.is_empty() || fields::has(given, "paths") {
        return Ok(Vec::new());
    }
    let told = service.ask("GET", "/api/v1/containers", None).await?;
    let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
    let all = told["containers"].as_array().map_or(&[][..], Vec::as_slice);
    let storage = names.name("storages", document["storage"].as_str().unwrap_or_default());
    let mut paths: Vec<String> = document["paths"].as_array().into_iter().flatten().map(text).collect();
    let mut said = Vec::new();
    for wanted in added {
        let its = |one: &&Value| {
            let [runtime, name, project] = ["runtime", "name", "project"].map(|key| text(&one[key]));
            crate::containers::is_named(wanted, &runtime, &name, &project)
        };
        let found: Vec<&Value> = all.iter().filter(its).collect();
        if found.is_empty() {
            let mut why = vec![format!(
                "there is no container {}: quickrest containers lists those there are",
                clean(wanted)
            )];
            if told["runtimes"][wanted.split(':').next().unwrap_or_default()]["state"] != "ok" {
                why.extend(show::silent_runtimes(&told));
            }
            return Err(Halt::Failed(why.join("\n")));
        }
        for one in &found {
            // Of a whole project, that one of them keeps nothing is no matter.
            let alone = found.len() == 1;
            let held =
                |paths: &[String], folder: &Value| holds(paths, folder, document["one_file_system"] == true, &told["leads"]);
            said.extend(take_folders(one, &mut paths, alone, &held));
            if one["database"]["plans"].as_array().is_some_and(Vec::is_empty) {
                said.push(format!(
                    "{} runs a database: its dump is what to back up, in a plan of its own. To make it:\n  {}",
                    clean(&text(&one["name"])),
                    show::dump_command(one, &storage)
                ));
            }
        }
    }
    document["paths"] = json!(paths);
    Ok(said)
}

/// Whether a backup of paths has a folder of a container, as the service tells it: in one of them
/// where it really is (leads), and from the filesystem it is on when it stays on one (stays); as
/// the page looks at it (containers.js, holdsFolder).
pub(super) fn holds(paths: &[String], folder: &Value, stays: bool, leads: &Value) -> bool {
    let text = |key: &str| folder[key].as_str().unwrap_or_default();
    paths.iter().any(|written| {
        let real = leads[written].as_str().unwrap_or(written);
        !real.is_empty() && within(text("path"), &[real]) && (!stays || within(real, &[text("filesystem")]))
    })
}

/// Take into paths what a container keeps, and with it what it was made from, which alone is no
/// backup of it; what is said of the rest, and alone also that it keeps nothing. held tells whether
/// the paths there are have a folder already.
fn take_folders(one: &Value, paths: &mut Vec<String>, alone: bool, held: &dyn Fn(&[String], &Value) -> bool) -> Vec<String> {
    fn text(value: &Value) -> &str {
        value.as_str().unwrap_or_default()
    }
    let name = clean(text(&one["name"]));
    let folders = one["folders"].as_array().map_or(&[][..], Vec::as_slice);
    let of = |holds: &str| folders.iter().filter(|folder| folder["holds"] == holds).collect::<Vec<_>>();
    let (data, recipe) = (of("data"), of("recipe"));
    if data.is_empty() && one["database"].is_null() && alone {
        return vec![format!("{name} {}", show::text("containers.nothing", &[]))];
    }
    let recipe = if data.iter().any(|folder| folder["problem"] == "") {
        recipe
    } else {
        Vec::new()
    };
    let mut said = Vec::new();
    for folder in data.into_iter().chain(recipe) {
        let (path, problem) = (text(&folder["path"]), text(&folder["problem"]));
        if !problem.is_empty() {
            let why = show::text(&format!("containers.short_{problem}"), &[]);
            said.push(format!("{name} keeps data in {}, which is not backed up: {why}", clean(path)));
        } else if !held(paths, folder) {
            paths.push(path.to_string());
        }
    }
    said
}

/// A new plan as the page proposes it (fields::proposed), on the storage there is, when there is one alone.
fn new_plan(name: &str, names: &Names) -> Value {
    let storages = names.list("storages");
    let storage = if let [(id, _)] = storages.as_slice() {
        id.as_str()
    } else {
        ""
    };
    let mut plan = fields::proposed();
    for (field, value) in [
        ("name", json!(name)),
        ("path", json!(folder_of(name))),
        ("storage", json!(storage)),
        ("paths", json!([])),
    ] {
        plan[field] = value;
    }
    plan
}

/// The folder of a new plan's repository, from its name: letters, digits and a few signs, a "-"
/// for the spaces.
fn folder_of(name: &str) -> String {
    let kept: String = name
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace() || "_.-".contains(*c))
        .collect();
    let words: Vec<&str> = kept.split_whitespace().collect();
    words
        .join("-")
        .trim_start_matches(['.', '-'])
        .chars()
        .take(FOLDER_MAX)
        .collect()
}

// ---------------------------
//   change
// ---------------------------
/// Change the fields written of a plan or a storage, and nothing else of it.
pub(super) async fn change(
    kind: Kind,
    asked: &Asked,
    service: &Service,
    console: &mut Console<'_>,
    stop: &CancellationToken,
) -> Step<u8> {
    let given = given(kind, asked.words.get(1..).unwrap_or_default(), console).await?;
    // The service would leave it as it is without a word: the repository is made with its key.
    if kind == Kind::Plan && fields::has(&given, "password") {
        return Err(Halt::Usage(
            "password is the key of a new plan. That of one there is, is changed in the page: it asks for the password".into(),
        ));
    }
    if given.is_empty() && !asked.has(&SIGN_IN) && !asked.has(&ACCESS) {
        return Err(Halt::Usage(format!(
            "what is to change? quickrest {} STORAGE --all shows its fields",
            kind.word()
        )));
    }
    let mut again = false;
    // Once, also when the storage is read again.
    let mut sign_in = Value::Null;
    loop {
        let names = names(service).await?;
        let (id, before) = found(kind, asked, &names)?;
        let mut document = before.clone();
        if let Some(fields) = document.as_object_mut() {
            fields.retain(|name, _| !STATE.contains(&name.as_str()));
        }
        if kind == Kind::Storage {
            document["secrets"] = kept_secrets(&before);
        }
        let mut secrets = fields::apply(kind, &mut document, &given, &names).map_err(Halt::Failed)?;
        let taken = take_containers(&mut document, &given, service, &names).await?;
        // The secrets of a kind of storage are not those of another.
        if ["kind", "rclone_type"].iter().any(|field| before[*field] != document[*field])
            && let Some(secrets) = document["secrets"].as_object_mut()
        {
            secrets.retain(|_, value| !value.is_null());
        }
        if kind == Kind::Storage {
            if signin::with_access(&mut document, Some(&before), fields::has(&given, SCOPE), asked)? {
                secrets.push("~ secrets.client_secret: changed".into());
            }
            if sign_in.is_null() {
                signin::signed_in(Some(&id), &mut document, asked, &names, service, console, stop).await?;
                sign_in = document["sign_in"].clone();
            } else {
                document["sign_in"] = sign_in.clone();
            }
            if !sign_in.is_null() {
                secrets.push("~ secrets.token: changed".into());
            }
        }
        let nothing = secrets.is_empty() && fields::changes(kind, &before, &document, &names).is_empty();
        let (status, answer) = if nothing {
            (200, json!({kind.word(): before}))
        } else {
            let path = format!("/api/v1/{}/{id}", kind.list());
            save(asked, service, "PUT", &path, &document, SAVING, console, stop).await?
        };
        if status == 200 {
            // What it is now, as the service keeps it.
            let mut changes = fields::changes(kind, &before, &answer[kind.word()], &names);
            changes.extend(secrets);
            if kind == Kind::Plan
                && ["storage", "path"]
                    .iter()
                    .any(|field| before[*field] != answer["plan"][*field])
            {
                changes.push(show::left_behind(&before, &names));
            }
            if kind == Kind::Plan {
                changes.extend(show::no_more(&before, &answer["plan"], &names));
                changes.extend(show::copies_left(&before, &answer["plan"], &names));
            }
            let code = saved(kind, Some(changes), &answer, names, asked, service, console).await;
            for line in &taken {
                console.note(line);
            }
            return code;
        }
        // Changed by somebody else between the two requests: what was written holds for it too.
        if answer["error"] != "changed_elsewhere" || std::mem::replace(&mut again, true) {
            signin::given_up(&sign_in, service).await;
            return Err(Halt::Failed(show::not_saved(&answer, &names)));
        }
    }
}

/// The secrets a storage has, each kept as it is unless a field changes it.
fn kept_secrets(storage: &Value) -> Value {
    let set = storage["secret_set"].as_array().into_iter().flatten();
    set.filter_map(Value::as_str)
        .map(|name| (name.to_string(), Value::Null))
        .collect()
}

// ---------------------------
//   save
// ---------------------------
/// Send a document to be saved, and a plan or a storage tested, which takes as long as a server
/// that does not answer. Ctrl+C leaves it to the service, which goes on with what it has begun.
#[allow(clippy::too_many_arguments)]
pub(super) async fn save(
    asked: &Asked,
    service: &Service,
    method: &str,
    path: &str,
    document: &Value,
    doing: &str,
    console: &mut Console<'_>,
    stop: &CancellationToken,
) -> Step<(u16, Value)> {
    console.progress(doing);
    let (status, data) = tokio::select! {
        biased;
        answer = service.send(method, path, Some(document)) => answer?,
        () = stop.cancelled() => return Err(left(console)),
    };
    if data["error"] != "reauth_required" || !asked.takes(&PASSWORD) {
        return Ok((status, data));
    }
    let person = person::ask(asked, service, console, protected::why(asked)).await?;
    console.progress(doing);
    tokio::select! {
        biased;
        answer = person::send_for(&person, service, method, path, Some(document)) => answer,
        () = stop.cancelled() => Err(left(console)),
    }
}

/// Ctrl+C while it saves.
fn left(console: &mut Console<'_>) -> Halt {
    console.note("The service goes on with it. What came of it: quickrest log --source audit");
    Halt::Left
}

// ---------------------------
//   saved
// ---------------------------
/// Say what became of a plan or a storage just saved: its changes (None for a new one), what
/// cannot be used now, the folders that are links or are not there, and when a plan runs next. A warning when
/// something cannot be used, would be backed up as a link, or not at all.
/// names are those of before: it is saved, whatever becomes of the questions asked after it.
async fn saved(
    kind: Kind,
    changes: Option<Vec<String>>,
    answer: &Value,
    before: Names,
    asked: &Asked,
    service: &Service,
    console: &mut Console<'_>,
) -> Step<u8> {
    let failing = failing(kind, answer);
    let folders = show::missing(answer) + &show::links(answer);
    let code = if failing.is_empty() && folders.is_empty() {
        EXIT_OK
    } else {
        EXIT_WARNING
    };
    if asked.has(&JSON) {
        console.say_json(answer);
        return Ok(code);
    }
    let names = names(service).await.unwrap_or(before);
    let one = &answer[kind.word()];
    let next = if kind == Kind::Plan {
        let status = service.ask("GET", "/api/v1/status", None).await.unwrap_or_default();
        let plans = status["plans"].as_array().cloned().unwrap_or_default();
        plans
            .iter()
            .find(|plan| plan["id"] == one["id"])
            .map_or(Value::Null, |plan| plan["next"].clone())
    } else {
        Value::Null
    };
    let mut told = show::saved(kind, one, changes.as_deref(), &answer["tested"], &next, &names);
    let unmade = kind == Kind::Plan && !failing.is_empty();
    for (repo, tested) in failing {
        let name = if repo.is_empty() {
            show::name(one)
        } else {
            names.name("repos", &repo)
        };
        told.push_str(&show::unusable(&name, tested));
        if let Some(how) = signin::how_to(one, tested) {
            let _ = writeln!(told, "{how}");
        }
    }
    if unmade {
        told.push_str(show::CREATE_LATER);
    }
    told.push_str(&folders);
    console.say(&told);
    Ok(code)
}

/// The tests of a save that failed: a plan's repositories by their IDs, a storage by "". One on a
/// disk that is not plugged in is tested when it is.
pub(super) fn failing(kind: Kind, answer: &Value) -> Vec<(String, &Value)> {
    let tested = &answer["tested"];
    let all: Vec<(String, &Value)> = match kind {
        Kind::Storage | Kind::Settings => vec![(String::new(), tested)],
        Kind::Plan => tested
            .as_object()
            .into_iter()
            .flatten()
            .map(|(repo, one)| (repo.clone(), one))
            .collect(),
    };
    let failed = |one: &Value| one["state"] == "failed" && one["waiting"].is_null();
    all.into_iter().filter(|(_, one)| failed(one)).collect()
}

// ---------------------------
//   use_copy
// ---------------------------
/// Let the copy of a plan on a storage take the place of its repository, as when the storage of that one
/// is lost. A warning when a repository of the plan cannot be used now: that of before, more often than not.
pub(super) async fn use_copy(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    let names = names(service).await?;
    let (id, before) = found(Kind::Plan, asked, &names)?;
    let copy = super::copy_on(&names, &id, asked.word(1))?;
    let keep = !asked.has(&NO_COPY);
    console.progress("Looking at the copy...");
    let path = format!("/api/v1/repos/{copy}/use");
    let answer = service.ask("POST", &path, Some(&json!({"keep": keep}))).await?;
    let failing = failing(Kind::Plan, &answer);
    let code = if failing.is_empty() { EXIT_OK } else { EXIT_WARNING };
    if asked.has(&JSON) {
        console.say_json(&answer);
        return Ok(code);
    }
    // Each repository has another name now.
    let names = self::names(service).await.unwrap_or(names);
    let mut told = show::copy_used(&answer["plan"], &before, keep, &names);
    for (repo, tested) in failing {
        told.push_str(&show::unusable(&names.name("repos", &repo), tested));
    }
    console.say(&told);
    Ok(code)
}

// ---------------------------
//   delete
// ---------------------------
/// Delete a plan or a storage: with --yes, else say what would go and what would stay.
pub(super) async fn delete(kind: Kind, asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    let names = names(service).await?;
    let (id, document) = found(kind, asked, &names)?;
    let name = names.name(kind.list(), &id);
    let users = if kind == Kind::Storage {
        show::users(&id, &names)
    } else {
        Vec::new()
    };
    if !users.is_empty() {
        return Err(Halt::Failed(format!(
            "plans use the storage {:?}, which cannot be deleted: {}",
            clean(&name),
            users.join(", ")
        )));
    }
    let stays = show::stays(kind, &document, &names);
    if !asked.has(&YES) {
        return Err(Halt::Usage(format!(
            "this deletes the {} {:?} from QuickRest. {stays}\nTo do it: quickrest {} {} --yes",
            kind.word(),
            clean(&name),
            asked.command.name,
            fields::quoted(asked.word(0)),
        )));
    }
    let answer = service.ask("DELETE", &format!("/api/v1/{}/{id}", kind.list()), None).await?;
    if asked.has(&JSON) {
        console.say_json(&answer);
    } else {
        console.say(&format!(
            "{} {stays}\n",
            show::text("plan.deleted", &[("name", clean(&name))])
        ));
    }
    Ok(EXIT_OK)
}

// ---------------------------
//   dry_run
// ---------------------------
/// Count what a backup of a plan would hold, as it is or with some fields changed: nothing is
/// saved, and no file is read. A warning when a backup would end with one, or the count was cut.
pub(super) async fn dry_run(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    let kind = Kind::Plan;
    let given = given(kind, asked.words.get(1..).unwrap_or_default(), console).await?;
    if let Some(field) = fields::other_than(&given, &COUNTED) {
        return Err(Halt::Usage(format!(
            "{field} does not change what a backup holds. These do: {}",
            COUNTED.join(", ")
        )));
    }
    let names = names(service).await?;
    let (_, mut document) = found(kind, asked, &names)?;
    fields::apply(kind, &mut document, &given, &names).map_err(Halt::Failed)?;
    console.progress("Counting...");
    let counted = match service.send("POST", "/api/v1/plans/dry-run", Some(&document)).await? {
        (200, counted) => counted,
        (_, data) => return Err(Halt::Failed(show::not_saved(&data, &names))),
    };
    let look = [&counted["missing"], &counted["links"], &counted["unreadable"]]
        .iter()
        .any(|list| list.as_array().is_some_and(|list| !list.is_empty()));
    let code = if look || counted["errors"] != 0 || counted["truncated"] == true {
        EXIT_WARNING
    } else {
        EXIT_OK
    };
    if asked.has(&JSON) {
        console.say_json(&counted);
    } else {
        let changed: Vec<String> = asked.words.iter().map(|word| fields::quoted(word)).collect();
        let keep = (!given.is_empty()).then(|| changed.join(" "));
        console.say(&show::dry_run(&show::name(&document), &counted, keep.as_deref(), &names));
    }
    Ok(code)
}

// ---------------------------
//   folders
// ---------------------------
/// The folders of a storage, in a path of it or at its top.
pub(super) async fn folders(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    let names = names(service).await?;
    let id = item(&names, "storages", asked.word(0))?;
    let path = format!("/api/v1/storages/{id}/folders?path={}", escaped(asked.word(1)));
    console.progress("Looking...");
    let found = service.ask("GET", &path, None).await?;
    if asked.has(&JSON) {
        console.say_json(&found);
    } else {
        console.say(&show::folders(&found));
    }
    Ok(EXIT_OK)
}

// ---------------------------
//   repository
// ---------------------------
/// What a repository that is already in a storage holds, opened with its key, and the command that
/// makes a plan of it. Nothing is written.
pub(super) async fn repository(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    let names = names(service).await?;
    let id = item(&names, "storages", asked.word(0))?;
    let key = match people::secret_of("key", asked.choice(&KEY), console).await? {
        Some(key) => key,
        None => console.ask("Key of the repository: ".into()).await.map_err(|no| {
            Halt::Failed(format!(
                "nothing was done: the repository opens with its key, and {no}. In a script: --key @FILE"
            ))
        })?,
    };
    console.progress("Looking...");
    let body = json!({"path": asked.word(1), "password": key});
    let path = format!("/api/v1/storages/{id}/repository");
    let found = service.ask("POST", &path, Some(&body)).await?;
    if asked.has(&JSON) {
        console.say_json(&found);
    } else {
        console.say(&show::repository(&found, asked.word(0), asked.word(1)));
    }
    Ok(EXIT_OK)
}
