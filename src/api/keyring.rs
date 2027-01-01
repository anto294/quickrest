//! The keys: the global key, a repository's own, revealing one, and the recovery kit and
//! what it brings back.

use futures_util::StreamExt as _;
use tokio::time::Instant;

use crate::config::{OF_LOGIN, Storage};
use crate::engine::ahead::newest_first;
use crate::rclone::TOKEN;
use crate::recovery::{Keys, KitStorage, RepoKeys};
use crate::store::KeyMissing;

use super::storages::{IS_NEW, test_storage_now};
use super::{
    App, Arc, Bytes, CONFIG_TAG, CancellationToken, DUMP, Duration, EXIT_OK, IntoResponse, Json, KEY_ANSWER, KeyChangeError,
    Parts, Path, Response, ResticError, SOURCE_AUDIT, SOURCE_RESTIC, State, StatusCode, StoreError, Target, Value, blocking,
    check_local_repo, check_repo_path, error, error_tail, error_with, heard, history, json, keys, read_json, recovery,
    restic_error, store_error,
};

/// The code of a repository in which no configuration was saved.
const NOT_SAVED: &str = "config_backup_missing";
/// The code of a storage in a folder that root does not let QuickRest use on this machine.
const OUTSIDE: &str = "repo_outside_roots";
/// The code of a storage or a repository that did not answer in time.
const TOO_LONG: &str = "test_timeout";
/// How many repositories of a storage of a kit are looked into at once.
const KIT_AT_ONCE: usize = 3;
/// How long the storages of a kit are looked into: a server that does not answer must not keep the
/// configuration that another has.
const KIT_TIME: Duration = Duration::from_secs(if cfg!(test) { 13 } else { 80 });
/// How long a configuration that was found may take to be read: restic reads the whole index first, which of
/// a large repository, over a slow line, takes minutes.
const READ_TIME: Duration = Duration::from_secs(600);

// ---------------------------
//   key_error
// ---------------------------
/// The answer for a key change that failed.
pub(super) fn key_error(parts: &Parts, err: KeyChangeError) -> Response {
    match err {
        KeyChangeError::Code(code) => {
            let status = match code {
                "not_found" => 404,
                "key_changing" | "state_changing" => 409,
                _ => 400,
            };
            error(status, code)
        }
        KeyChangeError::Store(err) => store_error(parts, err),
    }
}

// ---------------------------
//   key_answer
// ---------------------------
/// The answer for a key change: its report once it ended. It runs in a task of its own, which
/// nothing stops halfway: one that takes longer than KEY_ANSWER goes on, and the answer says
/// so (202, {"running": true}); its operations are in Activity, and the key can be shown.
async fn key_answer(parts: &Parts, change: impl Future<Output = Result<Value, KeyChangeError>> + Send + 'static) -> Response {
    match tokio::time::timeout(KEY_ANSWER, tokio::spawn(change)).await {
        Ok(Ok(Ok(report))) => Json(report).into_response(),
        Ok(Ok(Err(err))) => key_error(parts, err),
        Ok(Err(_)) => error(500, "internal_error"),
        Err(_) => (StatusCode::ACCEPTED, Json(json!({"running": true}))).into_response(),
    }
}

// ---------------------------
//   post_key
// ---------------------------
/// Change the global key (re-authenticated); a generated key is in the answer, shown once.
pub(super) async fn post_key(State(app): State<App>, body: Bytes) -> Response {
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let given = data.get("new").and_then(Value::as_str).map(str::to_string);
    if data.get("new").is_some_and(|v| !v.is_null() && !v.is_string()) {
        return error(400, "key_too_short");
    }
    // Changing a global key that exists touches every repository on it: the phrase must be typed.
    let changing = !app.parts.store.vault().global_password().is_empty();
    if changing && data.get("confirm").and_then(Value::as_str) != Some(keys::CHANGE_PHRASE) {
        return error(400, "confirm_phrase");
    }
    let engine = Arc::clone(&app.parts.engine);
    key_answer(
        &app.parts,
        async move { keys::change_global(&engine, given.as_deref()).await },
    )
    .await
}

// ---------------------------
//   post_repo_key
// ---------------------------
/// Give a repository its own new key, or the global one (re-authenticated).
pub(super) async fn post_repo_key(State(app): State<App>, Path(id): Path<String>, body: Bytes) -> Response {
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let use_global = match data.get("use_global") {
        None => false,
        Some(Value::Bool(flag)) => *flag,
        Some(_) => return error(400, "invalid_document"),
    };
    if !data.is_object() || data.get("new").is_some_and(|v| !v.is_null() && !v.is_string()) {
        return error(400, "invalid_document");
    }
    let given = data.get("new").and_then(Value::as_str).map(str::to_string);
    let engine = Arc::clone(&app.parts.engine);
    let change = async move { keys::change_repo(&engine, &id, use_global, given.as_deref()).await };
    key_answer(&app.parts, change).await
}

// ---------------------------
//   post_key_reveal
// ---------------------------
/// Show the global key, or a repository's key (re-authenticated): the only way a key leaves the core.
pub(super) async fn post_key_reveal(State(app): State<App>, body: Bytes) -> Response {
    let parts = &app.parts;
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let repo_id = data.get("repo").and_then(Value::as_str).unwrap_or_default();
    let (config, vault) = parts.store.config_and_vault();
    let mut own = false;
    let key = if repo_id.is_empty() {
        vault.global_password().to_string()
    } else {
        let Some(repo) = config.repo(repo_id) else {
            return error(404, "not_found");
        };
        own = repo.own_key;
        vault.key_of(&repo.id, repo.own_key).to_string()
    };
    if key.is_empty() {
        return error(404, KeyMissing::of(&vault, own).code());
    }
    let which = if repo_id.is_empty() {
        "global".to_string()
    } else {
        format!("repository {repo_id}")
    };
    parts.logs.add(SOURCE_AUDIT, &format!("Encryption key shown ({which})"));
    Json(json!({"key": key})).into_response()
}

// ---------------------------
//   post_recovery_kit
// ---------------------------
/// The recovery kit (re-authenticated), dated now.
pub(super) async fn post_recovery_kit(State(app): State<App>) -> Response {
    let parts = &app.parts;
    if parts.store.vault().global_password().is_empty() {
        return error(409, "global_key_unset");
    }
    let mut kit = recovery::kit(&parts.store.config(), &parts.store.vault(), &parts.host);
    kit["created"] = json!(history::now());
    parts.logs.add(SOURCE_AUDIT, "Recovery kit shown");
    Json(kit).into_response()
}

// ---------------------------
//   post_recovery_kit_saved
// ---------------------------
/// Note that the kit was saved: its fingerprint must be the current kit's.
pub(super) async fn post_recovery_kit_saved(State(app): State<App>, body: Bytes) -> Response {
    let parts = &app.parts;
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let given = data.get("fingerprint").and_then(Value::as_str).unwrap_or_default();
    let current = recovery::kit(&parts.store.config(), &parts.store.vault(), &parts.host);
    if given.is_empty() || !recovery::is_of(given, &current) {
        return error(409, "kit_changed");
    }
    if let Err(err) = parts.store.set_kit_saved(given).await {
        return store_error(parts, err);
    }
    parts.logs.add(SOURCE_AUDIT, "Recovery kit saved");
    Json(recovery::state(&parts.store.config(), &parts.store.vault(), &parts.host)).into_response()
}

// ---------------------------
//   post_recovery_restore
// ---------------------------
/// Bring back the configuration saved in a repository (re-authenticated), on an install without
/// plans: {storage (one set up here), path, key (the global key), keys (own keys, from the kit)},
/// or {kit: the whole recovery kit, which says where to look and opens what it finds}; and with
/// either {paused (true: every plan comes back with its schedule off)}. What came back, and from:
/// where it was, and when it was saved.
///
/// The work runs in a task of its own, to its end: one that takes longer than KEY_ANSWER goes on,
/// and the answer says so (202, {"running": true}).
pub(super) async fn post_recovery_restore(State(app): State<App>, body: Bytes) -> Response {
    let parts = Arc::clone(&app.parts);
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    if !parts.store.config().plans.is_empty() {
        return error(409, "config_not_empty");
    }
    let paused = match data.get("paused") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(paused)) => *paused,
        Some(_) => return error(400, "invalid_json"),
    };
    let work = async move {
        let back = match data.get("kit") {
            None | Some(Value::Null) => from_repository(&parts, &data, paused).await,
            Some(kit) => from_kit(&parts, kit, paused).await,
        };
        back.unwrap_or_else(|refused| refused)
    };
    match tokio::time::timeout(KEY_ANSWER, tokio::spawn(work)).await {
        Ok(Ok(answer)) => answer,
        Ok(Err(_)) => error(500, "internal_error"),
        Err(_) => (StatusCode::ACCEPTED, Json(json!({"running": true}))).into_response(),
    }
}

// ---------------------------
//   from_repository
// ---------------------------
/// Bring the configuration back from the repository that a request names, else why not.
async fn from_repository(parts: &Arc<Parts>, data: &Value, paused: bool) -> Result<Response, Response> {
    let typed = |(id, key): (&String, &Value)| {
        Some(RepoKeys {
            id: id.clone(),
            own: key.as_str()?.to_string(),
            ..RepoKeys::default()
        })
    };
    let repos = match data.get("keys") {
        None | Some(Value::Null) => Some(Vec::new()),
        Some(Value::Object(map)) => map.iter().map(typed).collect(),
        Some(_) => None,
    };
    let keys = Keys {
        global: data.get("key").and_then(Value::as_str).unwrap_or_default().to_string(),
        repos: repos.ok_or_else(|| error(400, "keys_invalid"))?,
    };
    if keys.global.is_empty() {
        return Err(error(400, "key_required"));
    }
    let config = parts.store.config();
    let storage = data.get("storage").and_then(Value::as_str).and_then(|id| config.storage(id));
    let storage = storage.ok_or_else(|| error(404, "storage_unknown"))?;
    let path =
        check_repo_path(data.get("path").and_then(Value::as_str).unwrap_or_default()).map_err(|code| error(400, code))?;
    let place = format!("{}/{path}", storage.name);
    let refused = |why: Unread| {
        why.log(parts, &place);
        why.answer()
    };
    let saved = last_saved(parts, storage, path, &keys.global, &CancellationToken::new()).await;
    let saved = saved.map_err(refused)?;
    let bundle = read_saved(parts, &saved, &keys.global).await.map_err(refused)?;
    let summary = bring_back(parts, &saved, &bundle, (&keys, paused), &[storage]).await?;
    Ok(Json(summary).into_response())
}

// ---------------------------
//   Unread
// ---------------------------
/// Why the configuration is not read from a repository.
struct Unread {
    /// The HTTP status of the answer that says so.
    status: u16,
    /// The page's code.
    code: String,
    /// What restic said, or the folder that does not answer; "" when the code tells all.
    text: String,
}

impl Unread {
    /// One that is not restic's.
    fn coded(status: u16, code: &str) -> Self {
        Self {
            status,
            code: code.to_string(),
            text: String::new(),
        }
    }

    /// Say in the log which place it is of: who asked may be gone when it is known.
    fn log(&self, parts: &Parts, place: &str) {
        let line = format!("Looking for the configuration in {place} failed: {} {}", self.code, self.text);
        parts.logs.add(SOURCE_RESTIC, line.trim_end());
    }

    /// The problem of a place of a kit that could not be read.
    fn of(&self, parts: &Parts, place: &str) -> Value {
        self.log(parts, place);
        let said = (!self.text.is_empty()).then(|| json!({"text": error_tail(&self.text)}));
        not_read(place, &self.code, said.unwrap_or_default())
    }

    /// The answer for it.
    fn answer(&self) -> Response {
        if self.text.is_empty() {
            error(self.status, &self.code)
        } else {
            restic_error(&self.code, &self.text)
        }
    }
}

impl From<ResticError> for Unread {
    fn from(err: ResticError) -> Self {
        Self {
            status: 502,
            code: err.code,
            text: err.text,
        }
    }
}

/// The problem of a storage, or of one of its repositories, that could not be read.
fn not_read(place: &str, code: &str, params: Value) -> Value {
    let params = if params.is_object() { params } else { json!({}) };
    json!({"field": place, "code": code, "params": params})
}

// ---------------------------
//   Saved
// ---------------------------
/// The configuration that was saved last in a repository.
struct Saved {
    /// The name of its storage.
    storage: String,
    /// The ID of that.
    storage_id: String,
    /// The folder of the repository.
    path: String,
    /// The repository.
    target: Target,
    /// The snapshot, as restic lists it.
    snapshot: Value,
}

/// Find the configuration saved last in a repository: once more when it was not found, and folders of it were there twice
/// (engine/twins.rs).
async fn last_saved(
    parts: &Parts,
    storage: &Storage,
    path: String,
    key: &str,
    cancel: &CancellationToken,
) -> Result<Saved, Unread> {
    let found = last_shown(parts, storage, &path, key, cancel).await;
    if found.is_err() && parts.engine.join_twins_in(&storage.id, &path, cancel).await {
        return last_shown(parts, storage, &path, key, cancel).await;
    }
    found
}

/// The configuration saved last in a repository, as it is shown now.
///
/// Read without a lock: the machine that is no more may have left its own there, and no plan is
/// here yet to unlock the repository from.
async fn last_shown(
    parts: &Parts,
    storage: &Storage,
    path: &str,
    key: &str,
    cancel: &CancellationToken,
) -> Result<Saved, Unread> {
    let target = parts.store.target_in(storage, storage.repo_url(path), key);
    let (url, roots) = (target.url.clone(), parts.store.roots.repo.clone());
    heard(&url, &roots).await.map_err(|silent| Unread {
        text: url.clone(),
        ..Unread::coded(502, &silent.code)
    })?;
    let checked = blocking(move || check_local_repo(&url, &roots)).await;
    checked
        .map_err(|_| Unread::coded(500, "internal_error"))?
        .map_err(|err| Unread::coded(409, err.code))?;
    let tag = format!("--tag={CONFIG_TAG}");
    let mut found = parts.restic.json(&target, &["snapshots", &tag, "--no-lock"], cancel).await?;
    let all = found.as_array_mut().map(std::mem::take).unwrap_or_default().into_iter();
    let snapshot = all
        .filter(|snapshot| snapshot["id"].is_string())
        .min_by_key(newest_first)
        .ok_or_else(|| Unread::coded(404, NOT_SAVED))?;
    Ok(Saved {
        storage: storage.name.clone(),
        storage_id: storage.id.clone(),
        path: path.to_string(),
        target,
        snapshot,
    })
}

/// Read a configuration that was found, and open it with the global key: once more when it could not be read, and folders of
/// the repository were there twice.
async fn read_saved(parts: &Parts, saved: &Saved, key: &str) -> Result<Value, Unread> {
    let read = read_shown(parts, saved, key).await;
    let cancel = CancellationToken::new();
    if read.is_err() && parts.engine.join_twins_in(&saved.storage_id, &saved.path, &cancel).await {
        return read_shown(parts, saved, key).await;
    }
    read
}

/// Read it, and open it, as the repository is now.
async fn read_shown(parts: &Parts, saved: &Saved, key: &str) -> Result<Value, Unread> {
    let id = saved.snapshot["id"].as_str().unwrap_or_default().to_string();
    let mut args = DUMP.map(String::from).to_vec();
    args.extend(["--no-lock".into(), id, format!("/{}", recovery::BUNDLE_FILE)]);
    let cancel = CancellationToken::new();
    let read = parts.restic.run(&saved.target, &args, None, None, None, true, &cancel);
    let Ok(outcome) = tokio::time::timeout(READ_TIME, read).await else {
        cancel.cancel();
        return Err(Unread::coded(504, TOO_LONG));
    };
    let outcome = outcome?;
    if outcome.exit_code != EXIT_OK {
        return Err(ResticError::exited(&outcome.error_text(), outcome.exit_code, "restic_failed").into());
    }
    let key = key.to_string();
    match blocking(move || recovery::unseal(&outcome.stdout, &key)).await {
        Ok(Ok(bundle)) => Ok(bundle),
        Ok(Err(recovery::SealError::WrongKey)) => Err(Unread::coded(409, "config_key_wrong")),
        Ok(Err(recovery::SealError::Format)) => Err(Unread::coded(409, "config_backup_invalid")),
        Err(_) => Err(Unread::coded(500, "internal_error")),
    }
}

/// Put a configuration that was read in force: what came back, with where it was and when it was saved. used are the
/// storages here in which a repository was opened now: those of the configuration at the same places go on with their
/// logins.
async fn bring_back(
    parts: &Parts,
    saved: &Saved,
    bundle: &Value,
    (keys, paused): (&Keys, bool),
    used: &[&Storage],
) -> Result<Value, Response> {
    let logins = logins_of_now(used, &bundle["config"]["storages"]);
    let restored = parts.store.restore_bundle(bundle, keys, paused, &logins).await;
    let mut summary = restored.map_err(|err| store_error(parts, err))?;
    parts.engine.resize();
    parts.logs.add(
        SOURCE_AUDIT,
        &format!(
            "Configuration restored from {} ({}){}",
            saved.storage,
            saved.path,
            if paused { ", its schedules paused" } else { "" }
        ),
    );
    summary["from"] = json!({
        "storage": saved.storage,
        "path": saved.path,
        "time": saved.snapshot["time"],
        "host": bundle["host"],
    });
    Ok(summary)
}

// ---------------------------
//   logins_of_now
// ---------------------------
/// Which of the storages of a configuration that comes back (documents) take the login of one that is here and lets one in
/// now (used): each with its ID and that of the one here.
///
/// The login that was saved may be of long ago: a password that was changed since, the sign-in to a cloud that takes each
/// but once. With it the storage that the configuration has just been read from would let nobody in any more. Of more than
/// one at the same place it is the one with that same user, and none when none is.
pub(super) fn logins_of_now(used: &[&Storage], documents: &Value) -> Vec<(String, String)> {
    let all = documents.as_array().map_or(&[][..], Vec::as_slice);
    let of = |here: &&Storage| {
        let there: Vec<&Value> = all.iter().filter(|one| same_place(here, one, false)).collect();
        let same = there.iter().find(|one| same_place(here, one, true));
        let one = same.or(there.first().filter(|_| there.len() == 1))?;
        Some((one["id"].as_str()?.to_string(), here.id.clone()))
    };
    used.iter().filter_map(of).collect()
}

// ---------------------------
//   from_kit
// ---------------------------
/// Bring the configuration back with the whole recovery kit, else why not: it is looked for in each
/// repository that the global key opens (no other holds it), and the one saved last is taken.
///
/// The storages of the kit are added here for it, as somebody would in the page; the configuration
/// that comes back takes their place, and when none does they are taken away again. A storage that
/// is here already at the same place is used too (same_place): with a login, a host key or a
/// certificate that changed after the kit was saved, it is the way to bring the configuration back.
async fn from_kit(parts: &Arc<Parts>, kit: &Value, paused: bool) -> Result<Response, Response> {
    let (keys, storages) = recovery::read_kit(kit).ok_or_else(|| error(400, "kit_invalid"))?;
    if keys.global.is_empty() || storages.is_empty() {
        return Err(error(409, "kit_without_config"));
    }
    let mut added = Vec::new();
    let mut unread = Vec::new();
    let mut here = Vec::new();
    for wanted in &storages {
        let name = wanted.document["name"].as_str().unwrap_or_default();
        match have_storage(parts, wanted, &mut added).await {
            Ok(storages) => here.push((storages, wanted)),
            Err(StoreError::Invalid(_, code, problems)) => {
                let problem = problems.into_iter().next();
                let (code, params) =
                    problem.map_or_else(|| (code.to_string(), Value::Null), |it| (it.code, Value::Object(it.params)));
                Unread::coded(409, &code).log(parts, name);
                let mut problem = not_read(name, &code, params);
                // The folder that is closed on this machine, for who can open it.
                if code == OUTSIDE {
                    problem["params"]["path"] = wanted.document["location"].clone();
                }
                unread.push(problem);
            }
            Err(err) => {
                take_away(parts, &added).await;
                return Err(store_error(parts, err));
            }
        }
    }
    // Each on its own: a server that does not answer takes nothing from the time of the others.
    let until = Instant::now() + KIT_TIME;
    let looks = here
        .iter()
        .map(|(storages, wanted)| look_into(parts, storages, wanted, &keys.global, until));
    let (mut found, mut used) = (Vec::new(), Vec::new());
    for (storage, looked) in futures_util::future::join_all(looks).await {
        // Of the logins of the kit, which is as old as the configuration or older, the one that changes as it is used.
        let of_now =
            |storage: &&Storage| !added.contains(&storage.id) || storage.secret_names.iter().any(|name| name == TOKEN);
        used.extend(storage.filter(of_now));
        for one in looked {
            match one {
                Ok(saved) => found.push(saved),
                Err(problem) => unread.push(problem),
            }
        }
    }
    found.sort_by_cached_key(|saved| newest_first(&saved.snapshot));
    for saved in &found {
        let bundle = match read_saved(parts, saved, &keys.global).await {
            Ok(bundle) => bundle,
            Err(why) => {
                unread.push(why.of(parts, &format!("{}/{}", saved.storage, saved.path)));
                continue;
            }
        };
        let summary = bring_back(parts, saved, &bundle, (&keys, paused), &used).await;
        if summary.is_err() {
            take_away(parts, &added).await;
        }
        let mut summary = summary?;
        // The kit was put away, or it would not have been here. Whether it is still the current one
        // is told as for any other.
        let _ = parts.store.set_kit_saved(&recovery::fingerprint(kit)).await;
        // A repository without a configuration was looked into: what counts is where a newer one may be.
        unread.retain(|problem| problem["code"] != NOT_SAVED);
        summary["unread"] = json!(unread);
        return Ok(Json(summary).into_response());
    }
    take_away(parts, &added).await;
    Err(error_with(409, "kit_leads_nowhere", &json!(unread)))
}

/// Whether a storage is where one of a kit or of a configuration was (its document): equal to it but for its login
/// (OF_LOGIN), and in all with whole. Its secrets and its certificates are its own.
fn same_place(storage: &Storage, document: &Value, whole: bool) -> bool {
    let of_place = |options: &Value| {
        let mut options = options.as_object().cloned().unwrap_or_default();
        options.retain(|name, _| whole || !OF_LOGIN.contains(&name.as_str()));
        options
    };
    let storage = json!(storage);
    ["kind", "location", "rclone_type"]
        .iter()
        .all(|field| storage[*field] == document[*field])
        && of_place(&storage["options"]) == of_place(&document["options"])
}

/// A storage of a kit here, as the ones to try in their order: the one that is here and equal to it, with the
/// password of now; the kit's own, which is added (and noted in added), also for when the other was left by an
/// attempt that a power cut stopped; then those at the same place with another login.
async fn have_storage(parts: &Parts, wanted: &KitStorage, added: &mut Vec<String>) -> Result<Vec<Storage>, StoreError> {
    let (mut storages, others): (Vec<Storage>, Vec<Storage>) = parts
        .store
        .config()
        .storages
        .iter()
        .filter(|storage| same_place(storage, &wanted.document, false))
        .cloned()
        .partition(|storage| same_place(storage, &wanted.document, true));
    let own = parts.store.save_storage(None, &wanted.document).await?;
    added.push(own.id.clone());
    storages.push(own);
    storages.extend(others);
    Ok(storages)
}

/// Remove the storages that were added for a kit.
async fn take_away(parts: &Parts, added: &[String]) {
    for id in added {
        let _ = parts.store.delete_storage(id).await;
    }
}

/// Look for the configuration in the repositories of a storage of a kit, until a time, in the first of storages
/// (have_storage) that can be used: that one, when a repository was opened in it, and what was found in each of them, or
/// the problem of a place that could not be read. A cloud that lets one in may show nothing of what is there: to another
/// access than the one that made it, as Google does.
async fn look_into<'a>(
    parts: &Arc<Parts>,
    storages: &'a [Storage],
    wanted: &KitStorage,
    key: &str,
    until: Instant,
) -> (Option<&'a Storage>, Vec<Result<Saved, Value>>) {
    let mut problems = Vec::new();
    let mut usable = None;
    for storage in storages {
        let Some(problem) = why_not(parts, storage, until).await else {
            usable = Some(storage);
            break;
        };
        // Where the disk of the one that is here would be there is only its empty folder.
        let away = problem["code"] == "disk_absent";
        problems.push(problem);
        if away {
            break;
        }
    }
    let Some(storage) = usable else {
        // What the kit says is wrong with is told, once.
        problems.truncate(1);
        return (None, problems.into_iter().map(Err).collect());
    };
    let cancel = CancellationToken::new();
    let looks: Vec<_> = wanted
        .folders(storage)
        .into_iter()
        .map(|path| {
            let place = format!("{}/{path}", storage.name);
            let look = tokio::time::timeout_at(until, last_saved(parts, storage, path, key, &cancel));
            async move {
                let saved = look.await.unwrap_or_else(|_| Err(Unread::coded(504, TOO_LONG)));
                saved.map_err(|why| why.of(parts, &place))
            }
        })
        .collect();
    let looked: Vec<Result<Saved, Value>> = futures_util::stream::iter(looks)
        .buffer_unordered(KIT_AT_ONCE)
        .collect()
        .await;
    cancel.cancel();
    let is_open = |one: &Result<Saved, Value>| one.as_ref().err().is_none_or(|problem| problem["code"] == NOT_SAVED);
    (looked.iter().any(is_open).then_some(storage), looked)
}

/// Test a storage, until a time: the problem of one that cannot be used.
async fn why_not(parts: &Arc<Parts>, storage: &Storage, until: Instant) -> Option<Value> {
    let tested = tokio::time::timeout_at(until, test_storage_now(parts, &storage.id)).await;
    let tested = tested.unwrap_or_else(|_| json!({"code": TOO_LONG}));
    let code = match (&tested["waiting"], tested["code"].as_str().unwrap_or_default()) {
        (Value::String(waiting), _) => waiting,
        // The kit does not say that a storage refuses deletions: nothing is deleted here.
        (_, "append_only_unmarked") => "",
        // Where a repository should be, a folder that is not there is not one to make.
        (_, IS_NEW) => "storage_missing",
        (_, code) => code,
    };
    if code.is_empty() {
        return None;
    }
    Unread::coded(409, code).log(parts, &storage.name);
    Some(not_read(&storage.name, code, tested["params"].clone()))
}
