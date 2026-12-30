//! The storages: their tests, saving and deleting them, signing in to a provider (a login token,
//! or a person through a browser), their certificates, the repositories already in them and
//! their folders.

use std::collections::BTreeMap;

use super::{
    App, Arc, Bytes, CONFIG_TAG, CancellationToken, FOLDER_LIMIT, Failure, HashMap, ID, IntoResponse, JOTTACLOUD, Json,
    LOGIN_TOKEN, PLAN_TAG_PREFIX, PROBE_NAMES, Parts, Path, Query, Redactor, Response, SOURCE_RCLONE, State, StatusCode,
    TEST_TIMEOUT, Target, Value, blocking, check_local_repo, check_repo_path, error, error_with, heard, heard_all, json,
    paths, query, read_json, restic_error, store_error,
};

use crate::config::{Config, Remote, Repo, Storage};
use crate::engine::ahead::made_at;
use crate::proxy;
use crate::rclone::{NOT_SHOWN, RcloneError};
use crate::reach::{self, Server};
use crate::signin::{Outcome, SignIn};

/// The codes of a server that cannot be reached, straight or through a proxy.
const UNREACHED: [&str; 6] = [
    reach::HOST_UNKNOWN,
    reach::REFUSED,
    reach::NO_ANSWER,
    proxy::UNREACHABLE,
    proxy::REFUSED,
    proxy::LOGIN,
];

/// The codes of a service that lets the login in nowhere, whatever is asked of it.
const CLOSED: [&str; 5] = [
    "storage_auth",
    "sign_in_again",
    "drive_api_off",
    "host_key_unknown",
    "host_key_changed",
];

/// The code of a test that went well of a folder that is not there yet.
pub const IS_NEW: &str = "storage_new";

// ---------------------------
//   test_storage_now
// ---------------------------
/// Reach a storage; record and return the outcome.
///
/// local: the folder exists, inside REPO_ROOTS as a real path; or does not yet, and the first plan
/// there makes it (IS_NEW, which is no failure). rest: the server answers a
/// TCP connection, and at an https address a TLS handshake (its certificate trusted, by the
/// system or by the storage's own). rclone: rclone lists its top, or where the login is not shown
/// it a folder that a plan uses there (list_storage).
pub(super) async fn test_storage_now(parts: &Arc<Parts>, storage_id: &str) -> Value {
    let config = parts.store.config();
    let Some(storage) = config.storage(storage_id).cloned() else {
        return json!({"state": "failed", "code": "not_found"});
    };
    // A disk that is away is not tested (its folder would be empty, or mount it in vain).
    if !parts.disks.present(&storage) {
        let mut state = parts.store.tested("storage", storage_id);
        if let Value::Object(map) = &mut state {
            map.insert("waiting".into(), json!("disk_absent"));
        }
        return state;
    }
    let fingerprint = parts.store.fingerprint("storage", storage_id);
    // The values of the failure's code (the address that did not answer), when it has some.
    let mut params = Value::Null;
    let mut is_new = false;
    let result: Result<(), (String, String)> = match storage.kind.as_str() {
        // Plugged in but not mounted: the folder is not the disk.
        _ if parts.disks.not_mounted(&storage).await => Err(("disk_not_mounted".into(), storage.location.clone())),
        "local" => {
            if let Err(silent) = heard(&storage.location, &parts.store.roots.repo).await {
                params = silent.params;
                Err((silent.code, storage.location.clone()))
            } else {
                let used = config.repos.iter().any(|repo| repo.storage == storage.id);
                folder_is_new(parts, &storage, used).await.map(|new| is_new = new)
            }
        }
        // At an https address, a handshake: the server's certificate is trusted, for its name.
        // Then whether it refuses deletions, as the storage says.
        "rest" => {
            let reached = if storage.location.starts_with("https://") {
                crate::certs::check(&storage.location, &storage.ca_cert).await
            } else {
                answers(&storage.location).await
            };
            let result = match reached {
                Ok(()) => append_only_agrees(parts, &storage).await,
                failed => failed,
            };
            if let (Err((code, _)), Some(server)) = (&result, Server::at(&storage.location)) {
                params = server.params(code);
            }
            result
        }
        _ => match config.remote(&storage.id) {
            Some(remote) => list_storage(parts, &config, &storage, remote).await.map_err(|failure| {
                let failure = failure.told();
                params = failure.params;
                (failure.code, failure.text)
            }),
            None => Err(("not_found".into(), String::new())),
        },
    };
    let (ok, code) = match result {
        Ok(()) => (true, if is_new { IS_NEW.to_string() } else { String::new() }),
        Err((code, text)) => {
            parts
                .logs
                .add(SOURCE_RCLONE, &format!("Test of {} failed: {code} {text}", storage.name));
            (false, code)
        }
    };
    let (store, id) = (Arc::clone(&parts.store), storage_id.to_string());
    blocking(move || {
        store.record_test("storage", &id, ok, &code, &params, Some(fingerprint));
        store.tested("storage", &id)
    })
    .await
    .unwrap_or_default()
}

// ---------------------------
//   folder_is_new
// ---------------------------
/// Whether the folder of a storage on this machine is still to be made, by the first plan there: one that a plan uses is
/// lost when it is not there. Else the code of what is wrong, and the text for the log.
async fn folder_is_new(parts: &Parts, storage: &Storage, used: bool) -> Result<bool, (String, String)> {
    let (location, roots) = (storage.location.clone(), parts.store.roots.repo.clone());
    let look = move || {
        check_local_repo(&location, &roots).map_err(|err| err.code.to_string())?;
        if paths::is_folder(&location) {
            return Ok(false);
        }
        // Its own root alone: another one may be on a share whose server is off, where nobody ever answers.
        let its = |root: &&String| crate::config::within(&location, std::slice::from_ref(*root));
        if !used && roots.iter().filter(its).any(|root| paths::is_folder(root)) {
            Ok(true)
        } else {
            Err("storage_missing".to_string())
        }
    };
    match blocking(look).await {
        Ok(found) => found.map_err(|code| (code, storage.location.clone())),
        Err(_) => Err(("internal_error".into(), String::new())),
    }
}

// ---------------------------
//   list_folder
// ---------------------------
/// List a folder of an rclone storage, "" for its top (Rclone::test).
async fn list_folder(parts: &Parts, storage: &Storage, remote: &Remote, folder: &str) -> Result<(), Failure> {
    let listed = parts.rclone.test(remote, folder).await;
    listed.map_err(|err| said_by_rclone(parts, storage, err))
}

// ---------------------------
//   said_by_rclone
// ---------------------------
/// What rclone said of a storage, without its secrets.
fn said_by_rclone(parts: &Parts, storage: &Storage, err: RcloneError) -> Failure {
    let secrets = parts.store.vault().storage_secrets(&storage.id, &storage.secret_names);
    Failure {
        code: err.code.into(),
        params: err.params,
        text: Redactor::new(secrets.into_values()).apply(&err.text),
    }
}

// ---------------------------
//   list_storage
// ---------------------------
/// List the top of an rclone storage. A login may be let in and not be shown it: a key that is made for
/// one bucket cannot list all of them, and works. Then a folder that a plan uses there tells.
async fn list_storage(parts: &Parts, config: &Config, storage: &Storage, remote: &Remote) -> Result<(), Failure> {
    let Err(failure) = list_folder(parts, storage, remote, "").await else {
        return Ok(());
    };
    if [NOT_SHOWN, "rclone_failed"].contains(&failure.code.as_str()) {
        for folder in used_folders(config, &storage.id).iter().take(FOLDERS_TRIED) {
            if list_folder(parts, storage, remote, folder).await.is_ok() {
                return Ok(());
            }
        }
    }
    Err(failure)
}

/// How many of the folders in use on a storage are looked at, when its top is not shown.
const FOLDERS_TRIED: usize = 3;

// ---------------------------
//   used_folders
// ---------------------------
/// The first folders, on an rclone storage, of what the plans have there: their repositories, the
/// copies, the folders they back up from it; each once.
fn used_folders(config: &Config, storage_id: &str) -> Vec<String> {
    let repos = config.repos.iter().filter(|repo| repo.storage == storage_id);
    let sources = config.plans.iter().filter(|plan| plan.source == storage_id);
    let paths = repos
        .filter_map(path_there)
        .chain(sources.map(|plan| plan.source_path.as_str()));
    let mut found: Vec<String> = Vec::new();
    for first in paths.filter_map(|path| path.split('/').next()) {
        if !first.is_empty() && !found.iter().any(|one| one == first) {
            found.push(first.to_string());
        }
    }
    found
}

/// Where in its rclone storage a repository is; None when it is on one of another kind.
fn path_there(repo: &Repo) -> Option<&str> {
    repo.url.strip_prefix("rclone:")?.split_once(':').map(|(_, path)| path)
}

// ---------------------------
//   First
// ---------------------------
/// What is known of the first folder of a repository, that on some storages has to be a bucket, a container
/// or a share (first_of).
pub(super) enum First {
    /// It is not there, so nothing can be made in it: bucket_missing, container_missing, share_missing.
    Missing(Failure),
    /// It is there; with the variable that has rclone take it as it is, for the kinds that have one.
    There(Option<String>),
    /// Nobody can tell, or any folder will do.
    Unknown,
}

// ---------------------------
//   first_of
// ---------------------------
/// Look at the first folder of a repository, on a storage where it has to be one of those that are there.
pub(super) async fn first_of(parts: &Parts, repo: &Repo) -> First {
    let config = parts.store.config();
    let first = path_there(repo).and_then(|path| path.split('/').next());
    let (Some(storage), Some(remote), Some(first)) = (config.storage(&repo.storage), config.remote(&repo.storage), first)
    else {
        return First::Unknown;
    };
    let what = storage.first_folder();
    if what.is_empty() {
        return First::Unknown;
    }
    match list_folder(parts, storage, remote, first).await {
        Ok(()) => {
            let option = crate::providers::find(&storage.rclone_type).and_then(crate::providers::Provider::there_already);
            First::There(option.map(|option| storage.rclone_variable(option)))
        }
        Err(failure) if failure.code == "storage_missing" => First::Missing(Failure {
            code: format!("{what}_missing"),
            params: json!({"name": first}),
            text: failure.text,
        }),
        Err(_) => First::Unknown,
    }
}

// ---------------------------
//   unreached
// ---------------------------
/// Why the server of a repository cannot be reached, within reach::CONNECT_TIMEOUT: its name is
/// not found, it refuses the connection or it does not answer; or why nothing can be done there: it
/// refuses the login (CLOSED), the bucket or the share is not there (First). None when it can, and for
/// any other failure (a listing refused at the top says nothing of a folder below); None for a folder of
/// this machine.
pub(super) async fn unreached(parts: &Parts, repo: &Repo) -> Option<Failure> {
    let config = parts.store.config();
    let storage = config.storage(&repo.storage)?;
    let failure = match config.remote(&repo.storage) {
        Some(remote) => match list_folder(parts, storage, remote, "").await {
            Err(failure) if CLOSED.contains(&failure.code.as_str()) => return Some(failure),
            Err(failure) if UNREACHED.contains(&failure.code.as_str()) => failure,
            _ => {
                return match first_of(parts, repo).await {
                    First::Missing(failure) => Some(failure),
                    First::There(_) | First::Unknown => None,
                };
            }
        },
        None if storage.kind == "rest" => {
            let server = Server::at(&storage.location)?;
            let (code, text) = server.connect().await.err()?;
            let params = server.params(&code);
            Failure { code, params, text }
        }
        None => return None,
    };
    UNREACHED.contains(&failure.code.as_str()).then_some(failure)
}

// ---------------------------
//   append_only_agrees
// ---------------------------
/// Whether a REST server refuses deletions as its storage says: append_only_refuted when it
/// is marked append-only and deletes, append_only_unmarked when it refuses them unmarked
/// (each retention would fail). A server that refuses the login fails the test whatever the
/// mark (nothing else here asks it for one: no repository may exist yet), and so does a proxy
/// that does not lead there; one that does not tell is the storage's failure only when marked.
pub(super) async fn append_only_agrees(parts: &Arc<Parts>, storage: &Storage) -> Result<(), (String, String)> {
    let secrets = parts.store.vault().storage_secrets(&storage.id, &storage.secret_names);
    let login = crate::appendonly::Login {
        user: secrets.get(crate::config::REST_ENV[0]).cloned().unwrap_or_default(),
        password: secrets.get(crate::config::REST_ENV[1]).cloned().unwrap_or_default(),
    };
    match crate::appendonly::probe(&storage.location, &storage.ca_cert, &login).await {
        Ok(true) if !storage.append_only => Err(("append_only_unmarked".into(), String::new())),
        Ok(false) if storage.append_only => Err(("append_only_refuted".into(), String::new())),
        Err(failure) if storage.append_only || failure.0 == "storage_auth" || UNREACHED.contains(&failure.0.as_str()) => {
            Err(failure)
        }
        _ => Ok(()),
    }
}

// ---------------------------
//   answers
// ---------------------------
/// Open a connection to the server of an http(s) address (reach::Server::connect).
pub(super) async fn answers(address: &str) -> Result<(), (String, String)> {
    let server = Server::at(address).ok_or_else(|| ("location_invalid".to_string(), String::new()))?;
    server.connect().await.map(drop)
}

// ---------------------------
//   save_new_storage
// ---------------------------
/// Add a storage.
pub(super) async fn save_new_storage(State(app): State<App>, body: Bytes) -> Response {
    write_storage(&app, None, &body).await
}

// ---------------------------
//   save_storage
// ---------------------------
/// Change a storage.
pub(super) async fn save_storage(State(app): State<App>, Path(id): Path<String>, body: Bytes) -> Response {
    if !ID.is_match(&id) {
        return error(404, "not_found");
    }
    write_storage(&app, Some(&id), &body).await
}

// ---------------------------
//   write_storage
// ---------------------------
/// Add or change a storage, then test it.
pub(super) async fn write_storage(app: &App, id: Option<&str>, body: &Bytes) -> Response {
    let data = match read_json(body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let named = |name: &str| app.parts.declared.names("storages", name);
    let current = id.and_then(|id| app.parts.store.config().storage(id).map(|s| s.name.clone()));
    if current.as_deref().is_some_and(named) || data.get("name").and_then(Value::as_str).is_some_and(named) {
        return error(409, "managed_by_file");
    }
    let data = match sign_in(&app.parts, data).await {
        Ok(data) => data,
        Err(response) => return response,
    };
    let (data, signed_in) = match signed_in(&app.parts, data) {
        Ok(found) => found,
        Err(code) => {
            return error_with(
                400,
                "invalid_config",
                &json!([{"field": "sign_in", "code": code, "params": {}}]),
            );
        }
    };
    // A disk's storage is where the disk is mounted: a folder inside that place would
    // count as not mounted for ever. Said now, with where the disk is.
    let text = |name: &str| data.get(name).and_then(Value::as_str).unwrap_or_default().to_string();
    let (uuid, folder, disks) = (text("disk_uuid"), text("location"), Arc::clone(&app.parts.disks));
    if !uuid.is_empty() {
        let inside = blocking(move || {
            disks
                .disks()
                .and_then(|found| crate::disks::folder_inside(&found, &uuid, &folder))
        })
        .await
        .ok()
        .flatten();
        if let Some(point) = inside {
            let problem = crate::config::Problem::new("location", "disk_folder_inside", json!({"point": point}));
            return error_with(400, "invalid_config", &json!([problem]));
        }
    }
    let storage = match app.parts.store.save_storage(id, &data).await {
        Ok(storage) => storage,
        Err(err) => return store_error(&app.parts, err),
    };
    if let Some(one) = signed_in {
        app.parts.sign_ins.forget(&one);
        let told = format!("{}: somebody signed in to its service", storage.name);
        app.parts.logs.add(SOURCE_RCLONE, &told);
    }
    let tested = storage_saved(&app.parts, &storage).await;
    let status = if id.is_none() { StatusCode::CREATED } else { StatusCode::OK };
    (status, Json(json!({"storage": storage, "tested": tested}))).into_response()
}

// ---------------------------
//   storage_saved
// ---------------------------
/// After a storage is saved (from the page or the file): its repositories' snapshots read
/// again (they may be somewhere else now), and the storage tested: the test's result. When it answers, the
/// backups there that wait for their next try are made again.
pub async fn storage_saved(parts: &Arc<Parts>, storage: &Storage) -> Value {
    let config = parts.store.config();
    let here = config.repos.iter().filter(|repo| repo.storage == storage.id);
    parts
        .engine
        .drop_snapshot_lists(here.map(|repo| repo.id.clone()).collect())
        .await;
    let tested = test_storage_now(parts, &storage.id).await;
    parts.engine.follow_places().await;
    if tested["state"] == "ok" {
        // Those that write to it, and those that read their files from it.
        let uses = |plan: &&crate::config::Plan| plan.enabled && [&plan.storage, &plan.source].contains(&&storage.id);
        let plans: Vec<String> = config.plans.iter().filter(uses).map(|plan| plan.id.clone()).collect();
        parts.engine.try_again_now(&plans).await;
    }
    tested
}

// ---------------------------
//   sign_in
// ---------------------------
/// A Jottacloud storage sent with a personal login token: the token exchanged for the OAuth
/// token rclone needs, which goes into its secrets (client_id into its options). The login
/// token itself is never kept, for any storage.
pub(super) async fn sign_in(parts: &Parts, mut data: Value) -> Result<Value, Response> {
    let jottacloud = data.get("kind").and_then(Value::as_str) == Some("rclone")
        && data.get("rclone_type").and_then(Value::as_str) == Some(JOTTACLOUD);
    let login = data
        .get_mut("secrets")
        .and_then(Value::as_object_mut)
        .and_then(|secrets| secrets.remove(LOGIN_TOKEN));
    let login = match login {
        Some(Value::String(login)) if jottacloud && !login.trim().is_empty() => login,
        _ => return Ok(data),
    };
    match parts.store.rclone.jottacloud_login(&login).await {
        Ok(found) => {
            for (key, value) in found {
                let place = if key == "client_id" { "options" } else { "secrets" };
                if !data.get(place).is_some_and(Value::is_object) {
                    data[place] = json!({});
                }
                data[place][key] = Value::String(value);
            }
            parts
                .logs
                .add(SOURCE_RCLONE, "Jottacloud: signed in with a personal login token");
            Ok(data)
        }
        Err(err) => {
            let text = Redactor::new([login.as_str()]).apply(&err.text);
            parts
                .logs
                .add(SOURCE_RCLONE, &format!("ERROR: Jottacloud sign-in failed: {text}"));
            Err(error_with(
                400,
                err.code,
                &json!([{"field": format!("secrets.{LOGIN_TOKEN}"), "code": err.code, "params": {}}]),
            ))
        }
    }
}

// ---------------------------
//   signed_in
// ---------------------------
/// A storage sent with the ID of a sign-in (sign_in): with the token that waits for it, and
/// what goes with that; and the ID, to forget it once saved.
fn signed_in(parts: &Parts, mut data: Value) -> Result<(Value, Option<String>), &'static str> {
    let Some(id) = data.as_object_mut().and_then(|storage| storage.remove("sign_in")) else {
        return Ok((data, None));
    };
    let one = id.as_str().and_then(|id| parts.sign_ins.find(id)).ok_or("sign_in_over")?;
    let kind = data
        .get("rclone_type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let provider = crate::providers::find(&kind).ok_or("sign_in_changed")?;
    let sent = data.get("options").and_then(Value::as_object);
    let sent = sent.into_iter().flatten();
    let options = sent.filter_map(|(name, value)| Some((name.clone(), value.as_str()?.trim().to_string())));
    for (name, value) in one.options(&kind, &options.collect())? {
        let place = match provider.options.get(&name) {
            Some(option) if option.secret => "secrets",
            Some(_) => "options",
            None => continue,
        };
        if !data.get(place).is_some_and(Value::is_object) {
            data[place] = json!({});
        }
        data[place][name] = Value::String(value);
    }
    Ok((data, Some(one.id.clone())))
}

// ---------------------------
//   post_sign_in
// ---------------------------
/// Begin to sign in to the service of a storage (the document that would be saved; "storage" is the ID of the
/// one it changes): the page of the service to open, and where the browser comes back to.
pub(super) async fn post_sign_in(State(app): State<App>, body: Bytes) -> Response {
    let parts = &app.parts;
    let mut data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let storage = data.as_object_mut().and_then(|data| data.remove("storage"));
    let id = storage.as_ref().and_then(Value::as_str);
    let (kind, options) = match parts.store.sign_in_options(id, &data) {
        Ok(found) => found,
        Err(err) => return store_error(parts, err),
    };
    let Some(provider) = crate::providers::find(&kind).filter(|provider| provider.sign_in) else {
        return error(400, "sign_in_elsewhere");
    };
    match parts.sign_ins.begin(&parts.rclone, &kind, &options).await {
        Ok(one) => Json(json!({"id": one.id, "address": one.address, "back": one.back})).into_response(),
        Err(err) => {
            let secrets = options.iter().filter(|(name, _)| provider.secrets().contains(&name.as_str()));
            let text = Redactor::new(secrets.map(|(_, value)| value)).apply(&err.text);
            parts
                .logs
                .add(SOURCE_RCLONE, &format!("ERROR: sign-in to {kind} failed: {text}"));
            let problem = json!([{"field": "", "code": err.code, "params": {"text": text}}]);
            error_with(502, err.code, &problem)
        }
    }
}

// ---------------------------
//   the_sign_in
// ---------------------------
/// The sign-in with an ID, or the answer that it is over.
fn the_sign_in(parts: &Parts, id: &str) -> Result<Arc<SignIn>, Response> {
    parts.sign_ins.find(id).ok_or_else(|| error(404, "sign_in_over"))
}

// ---------------------------
//   get_sign_in
// ---------------------------
/// How a sign-in goes: a browser on this very machine ends it by itself.
pub(super) async fn get_sign_in(State(app): State<App>, Path(id): Path<String>) -> Response {
    match the_sign_in(&app.parts, &id) {
        Ok(one) => Json(one.now().shown()).into_response(),
        Err(over) => over,
    }
}

// ---------------------------
//   post_sign_in_answer
// ---------------------------
/// The address that the browser came back to ("address"), and what came of it.
pub(super) async fn post_sign_in_answer(State(app): State<App>, Path(id): Path<String>, body: Bytes) -> Response {
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let one = match the_sign_in(&app.parts, &id) {
        Ok(one) => one,
        Err(over) => return over,
    };
    let pasted = data.get("address").and_then(Value::as_str).unwrap_or_default();
    match one.answer(pasted).await {
        Ok(outcome) => {
            if let Outcome::Failed(code, text) = &outcome {
                app.parts
                    .logs
                    .add(SOURCE_RCLONE, &format!("ERROR: a sign-in failed: {code} {text}"));
            }
            Json(outcome.shown()).into_response()
        }
        Err(code) => error_with(400, code, &json!([{"field": "", "code": code, "params": {"back": one.back}}])),
    }
}

// ---------------------------
//   delete_sign_in
// ---------------------------
/// Give up a sign-in.
pub(super) async fn delete_sign_in(State(app): State<App>, Path(id): Path<String>) -> Response {
    app.parts.sign_ins.forget(&id);
    Json(json!({})).into_response()
}

// ---------------------------
//   test_storage
// ---------------------------
/// Test a storage now.
pub(super) async fn test_storage(State(app): State<App>, Path(id): Path<String>) -> Response {
    if app.parts.store.config().storage(&id).is_none() {
        return error(404, "not_found");
    }
    Json(test_storage_now(&app.parts, &id).await).into_response()
}

// ---------------------------
//   server_failed
// ---------------------------
/// The 502 of a server that showed nothing to trust: the code of why, its values (the address it was
/// for: the page's texts of a failed connection name it) and what the system said.
fn server_failed(code: &str, text: &str, params: Option<Value>) -> Response {
    let mut params = params.filter(Value::is_object).unwrap_or_else(|| json!({}));
    params["text"] = json!(text);
    let problems = json!([{"field": "", "code": code, "params": params}]);
    let answer = json!({"error": code, "params": params, "problems": problems});
    (StatusCode::BAD_GATEWAY, Json(answer)).into_response()
}

// ---------------------------
//   post_certificates
// ---------------------------
/// Certificates for a storage to trust, before it is saved: those of "pem" (pasted or read
/// from a file) written again, or those an https server at "address" shows, for the user to
/// compare their fingerprints before trusting them. Each with its subject, issuer, end and
/// SHA-256.
pub(super) async fn post_certificates(body: Bytes) -> Response {
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let pem = match (
        data.get("pem").and_then(Value::as_str),
        data.get("address").and_then(Value::as_str),
    ) {
        (Some(pem), None) => match crate::certs::parse(pem) {
            Ok(certs) => crate::certs::to_pem(&certs),
            Err(code) => return error_with(400, code, &json!([{"field": "ca_cert", "code": code}])),
        },
        (None, Some(address)) => match crate::certs::fetch(address.trim()).await {
            Ok(pem) => pem,
            Err((code, text)) => {
                let params = Server::at(address.trim()).map(|server| server.params(&code));
                return server_failed(&code, &text, params);
            }
        },
        _ => return error(400, "invalid_json"),
    };
    let certs = crate::certs::describe(&pem);
    Json(json!({"pem": pem, "certs": certs})).into_response()
}

// ---------------------------
//   post_host_keys
// ---------------------------
/// The host keys of an SFTP storage, before it is saved: those of "text" (lines of a
/// known_hosts or .pub file, pasted) written again, or the key the SSH server at "host" and
/// "port" shows, for the user to compare its fingerprint before trusting it. Each with its
/// type and its fingerprint, and "keys" as the storage's host_keys option takes them.
pub(super) async fn post_host_keys(body: Bytes) -> Response {
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let keys = match (
        data.get("text").and_then(Value::as_str),
        data.get("host").and_then(Value::as_str).map(str::trim),
    ) {
        (Some(text), None) => match crate::hostkeys::parse(text) {
            Ok(keys) => keys,
            Err(code) => return error_with(400, code, &json!([{"field": "options.host_keys", "code": code}])),
        },
        (None, Some(host)) => {
            // The port as the storage's form has it: text, 22 when empty.
            let port = match data.get("port") {
                None | Some(Value::Null) => Some(22),
                Some(Value::String(port)) if port.trim().is_empty() => Some(22),
                Some(Value::String(port)) => port.trim().parse::<u16>().ok().filter(|port| *port != 0),
                Some(port) => port
                    .as_u64()
                    .and_then(|port| u16::try_from(port).ok())
                    .filter(|port| *port != 0),
            };
            let named = !host.is_empty() && host.len() <= 253 && !host.chars().any(|c| c.is_whitespace() || c.is_control());
            let (Some(port), true) = (port, named) else {
                return error_with(
                    400,
                    "location_invalid",
                    &json!([{"field": "options.host", "code": "location_invalid"}]),
                );
            };
            let host = host.trim_matches(['[', ']']);
            match crate::hostkeys::fetch(host, port).await {
                Ok(key) => vec![key],
                Err((code, text)) => return server_failed(&code, &text, Some(crate::reach::params(&code, host, port))),
            }
        }
        _ => return error(400, "invalid_json"),
    };
    let text = crate::hostkeys::to_option(&keys);
    Json(json!({"keys": text, "list": crate::hostkeys::describe(&text)})).into_response()
}

// ---------------------------
//   post_probe_repository
// ---------------------------
/// What a repository that is already in a storage holds, opened with the password typed
/// ({path, password}), before it is imported as a plan: {snapshots, first, last, hosts,
/// paths and excludes of the newest, plans (those made by a QuickRest plan), config
/// (whether it holds a QuickRest configuration)}.
///
/// Nothing is saved and nothing is written: restic lists the snapshots without a lock of
/// its own (--no-lock), so a repository that only lets itself be read answers too. The
/// password travels as a plan's own key does, and is kept nowhere.
pub(super) async fn post_probe_repository(State(app): State<App>, Path(id): Path<String>, body: Bytes) -> Response {
    let parts = &app.parts;
    let config = parts.store.config();
    let Some(storage) = config.storage(&id).cloned() else {
        return error(404, "not_found");
    };
    if !parts.disks.present(&storage) {
        return error(409, "disk_absent");
    }
    if parts.disks.not_mounted(&storage).await {
        return error(409, "disk_not_mounted");
    }
    let data = match read_json(&body) {
        Ok(data) if data.is_object() => data,
        Ok(_) => return error(400, "invalid_document"),
        Err(response) => return response,
    };
    let path = match check_repo_path(data.get("path").and_then(Value::as_str).unwrap_or_default()) {
        Ok(path) => path,
        Err(code) => return error_with(400, "invalid_config", &json!([{"field": "path", "code": code, "params": {}}])),
    };
    let password = data.get("password").and_then(Value::as_str).unwrap_or_default();
    if password.is_empty() || !crate::config::check_secret(password) {
        let problem = if password.is_empty() {
            crate::config::Problem::new("password", "required", Value::Null)
        } else {
            crate::config::secret_problem("password", Some(password), crate::config::MAX_SECRET)
        };
        return error_with(400, "invalid_config", &json!([problem]));
    }
    let url = storage.repo_url(&path);
    // A folder that is a plan's repository already is not imported twice.
    if config.repos.iter().any(|r| r.url == url) {
        return error_with(
            409,
            "invalid_config",
            &json!([{"field": "path", "code": "repo_path_taken", "params": {}}]),
        );
    }
    let target = Target {
        url,
        password: password.to_string(),
        env: parts.store.vault().storage_secrets(&storage.id, &storage.env_names()),
        plain: BTreeMap::new(),
        options: Vec::new(),
        limit_upload: storage.limit_upload,
        limit_download: storage.limit_download,
        pack_size: 0,
        bwlimit: String::new(),
        ca_cert: parts.store.ca_file(&storage),
        low_priority: false,
        asked: true,
        unlocked: false,
        hides: storage.hides(),
    };
    let (address, roots) = (target.url.clone(), parts.store.roots.repo.clone());
    if let Err(silent) = heard_all(std::slice::from_ref(&address), &roots).await {
        return silent;
    }
    match blocking(move || check_local_repo(&address, &roots)).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => return error(409, err.code),
        Err(response) => return response,
    }
    let cancel = CancellationToken::new();
    let listed =
        match tokio::time::timeout(TEST_TIMEOUT, parts.restic.json(&target, &["snapshots", "--no-lock"], &cancel)).await {
            Ok(Ok(listed)) => listed,
            Ok(Err(err)) => return restic_error(&err.code, &err.text),
            Err(_) => {
                cancel.cancel();
                return error(504, "test_timeout");
            }
        };
    Json(repository_summary(&listed)).into_response()
}

// ---------------------------
//   repository_summary
// ---------------------------
/// What the snapshots of a repository say of it, for an import: how many there are (the
/// configuration's own left out), the first and the last time, the hosts (at most
/// PROBE_NAMES), the folders and the patterns left out of the newest, how many were made by
/// a QuickRest plan, and whether a QuickRest configuration is there.
pub(super) fn repository_summary(listed: &Value) -> Value {
    let has = |snapshot: &Value, wanted: &dyn Fn(&str) -> bool| {
        snapshot["tags"]
            .as_array()
            .is_some_and(|tags| tags.iter().filter_map(Value::as_str).any(wanted))
    };
    let all: Vec<&Value> = listed.as_array().into_iter().flatten().collect();
    let config = all.iter().any(|s| has(s, &|t| t == CONFIG_TAG));
    let mut snapshots: Vec<&Value> = all.into_iter().filter(|s| !has(s, &|t| t == CONFIG_TAG)).collect();
    snapshots.sort_by_cached_key(|s| made_at(s));
    let mut hosts: Vec<&str> = snapshots.iter().filter_map(|s| s["hostname"].as_str()).collect();
    hosts.sort_unstable();
    hosts.dedup();
    hosts.truncate(PROBE_NAMES);
    let texts = |value: &Value| -> Vec<String> {
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .take(PROBE_NAMES)
            .map(str::to_string)
            .collect()
    };
    let newest = snapshots.last();
    json!({
        "snapshots": snapshots.len(),
        "first": snapshots.first().map(|s| s["time"].clone()),
        "last": newest.map(|s| s["time"].clone()),
        "hosts": hosts,
        "paths": newest.map(|s| texts(&s["paths"])).unwrap_or_default(),
        "excludes": newest.map(|s| texts(&s["excludes"])).unwrap_or_default(),
        "plans": snapshots.iter().filter(|s| has(s, &|t| t.starts_with(PLAN_TAG_PREFIX))).count(),
        "config": config,
    })
}

// ---------------------------
//   get_storage_folders
// ---------------------------
/// The folders directly in a path of a storage ("" for its top), for the plan's path picker,
/// and whether that path already holds a restic repository. A REST server cannot be listed.
pub(super) async fn get_storage_folders(
    State(app): State<App>,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let config = app.parts.store.config();
    let Some(storage) = config.storage(&id).cloned() else {
        return error(404, "not_found");
    };
    if !app.parts.disks.present(&storage) {
        return error(409, "disk_absent");
    }
    if app.parts.disks.not_mounted(&storage).await {
        return error(409, "disk_not_mounted");
    }
    let path = match self::query(&query, "path") {
        "" => String::new(),
        wanted => match check_repo_path(wanted) {
            Ok(clean) => clean,
            Err(code) => return error(400, code),
        },
    };
    let listed = match storage.kind.as_str() {
        "local" => {
            if let Err(silent) = heard_all(std::slice::from_ref(&storage.location), &app.parts.store.roots.repo).await {
                return silent;
            }
            let (location, roots, wanted) = (storage.location.clone(), app.parts.store.roots.repo.clone(), path.clone());
            match blocking(move || paths::list_folder(&location, &wanted, &roots, FOLDER_LIMIT)).await {
                Ok(found) => found.map_err(|err| Failure::coded(err.code)),
                Err(response) => return response,
            }
        }
        "rclone" => match config.remote(&storage.id) {
            Some(remote) => app.parts.rclone.list(remote, &path, FOLDER_LIMIT).await.map_err(|err| {
                let failure = said_by_rclone(&app.parts, &storage, err);
                app.parts.logs.add(
                    SOURCE_RCLONE,
                    &format!("Listing {} of {} failed: {}", path, storage.name, failure.text),
                );
                failure.told()
            }),
            None => Err(Failure::coded("not_found")),
        },
        _ => Err(Failure::coded("browse_unsupported")),
    };
    match listed {
        Ok((entries, more)) => {
            let repo =
                entries.iter().any(|(n, dir)| n == "config" && !dir) && entries.iter().any(|(n, dir)| n == "keys" && *dir);
            let folders: Vec<&String> = entries.iter().filter(|(_, dir)| *dir).map(|(n, _)| n).collect();
            Json(json!({"path": path, "folders": folders, "truncated": more, "repo": repo})).into_response()
        }
        Err(failure) if failure.params.is_null() => error(400, &failure.code),
        Err(Failure { code, params, .. }) => error_with(400, &code, &json!([{"field": "", "code": code, "params": params}])),
    }
}

// ---------------------------
//   delete_storage
// ---------------------------
/// Remove a storage; its data stays.
pub(super) async fn delete_storage(State(app): State<App>, Path(id): Path<String>) -> Response {
    if let Some(storage) = app.parts.store.config().storage(&id)
        && app.parts.declared.names("storages", &storage.name)
    {
        return error(409, "managed_by_file");
    }
    match app.parts.store.delete_storage(&id).await {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(err) => store_error(&app.parts, err),
    }
}
