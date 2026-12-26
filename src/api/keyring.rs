//! The keys: the global key, a repository's own, revealing one, and the recovery kit and
//! what it brings back.

use crate::store::KeyMissing;

use super::{
    App, Arc, BTreeMap, Bytes, CONFIG_TAG, CancellationToken, DUMP, EXIT_OK, IntoResponse, Json, KEY_ANSWER, KeyChangeError,
    Parts, Path, Response, SOURCE_AUDIT, State, StatusCode, Target, Value, blocking, check_local_repo, check_repo_path, error,
    history, json, keys, read_json, recovery, restic_error, run_error, store_error,
};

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
    let mut missing = KeyMissing { own: false };
    let key = if repo_id.is_empty() {
        vault.global_password().to_string()
    } else {
        let Some(repo) = config.repo(repo_id) else {
            return error(404, "not_found");
        };
        missing.own = repo.own_key;
        vault.key_of(&repo.id, repo.own_key).to_string()
    };
    if key.is_empty() {
        return error(404, missing.code());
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
/// plans: {storage (one set up here), path, key (the global key), keys (own keys, from the kit),
/// paused (true: every plan comes back with its schedule off)}.
pub(super) async fn post_recovery_restore(State(app): State<App>, body: Bytes) -> Response {
    let parts = &app.parts;
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    if !parts.store.config().plans.is_empty() {
        return error(409, "config_not_empty");
    }
    let key = data.get("key").and_then(Value::as_str).unwrap_or_default().to_string();
    let own_keys: Option<BTreeMap<String, String>> = match data.get("keys") {
        None | Some(Value::Null) => Some(BTreeMap::new()),
        Some(Value::Object(map)) => map
            .iter()
            .map(|(id, k)| k.as_str().map(|k| (id.clone(), k.to_string())))
            .collect(),
        Some(_) => None,
    };
    let Some(own_keys) = own_keys else {
        return error(400, "keys_invalid");
    };
    if key.is_empty() {
        return error(400, "key_required");
    }
    let paused = match data.get("paused") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(paused)) => *paused,
        Some(_) => return error(400, "invalid_json"),
    };
    let Some(storage) = data
        .get("storage")
        .and_then(Value::as_str)
        .and_then(|id| parts.store.config().storage(id).cloned())
    else {
        return error(404, "storage_unknown");
    };
    let path = match check_repo_path(data.get("path").and_then(Value::as_str).unwrap_or_default()) {
        Ok(path) => path,
        Err(code) => return error(400, code),
    };
    let target = Target {
        url: storage.repo_url(&path),
        password: key.clone(),
        env: parts.store.vault().storage_secrets(&storage.id, &storage.env_names()),
        options: Vec::new(),
        limit_upload: storage.limit_upload,
        limit_download: storage.limit_download,
        pack_size: 0,
        bwlimit: String::new(),
        ca_cert: parts.store.ca_file(&storage),
        low_priority: false,
        asked: true,
    };
    let (url, roots) = (target.url.clone(), parts.store.roots.repo.clone());
    match blocking(move || check_local_repo(&url, &roots)).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => return error(409, err.code),
        Err(response) => return response,
    }
    // Read without a lock: the machine that is no more may have left its own, and there is no
    // plan here yet to unlock the repository from.
    let cancel = CancellationToken::new();
    let tag = format!("--tag={CONFIG_TAG}");
    let find = ["snapshots", &tag, "--latest=1", "--no-lock"];
    let found = parts.restic.json(&target, &find, &cancel).await;
    let snapshot = match found {
        Ok(list) => list
            .as_array()
            .and_then(|l| l.last())
            .and_then(|s| s.get("id"))
            .and_then(Value::as_str)
            .map(str::to_string),
        Err(err) => return restic_error(&err.code, &err.text),
    };
    let Some(snapshot) = snapshot else {
        return error(404, "config_backup_missing");
    };
    let file = format!("/{}", recovery::BUNDLE_FILE);
    let mut args = DUMP.map(String::from).to_vec();
    args.extend(["--no-lock".into(), snapshot, file]);
    let dumped = match parts.restic.run(&target, &args, None, None, None, true, &cancel).await {
        Ok(outcome) if outcome.exit_code == EXIT_OK => outcome.stdout,
        Ok(outcome) => return run_error(&outcome),
        Err(err) => return restic_error(&err.code, &err.text),
    };
    let opened = blocking(move || recovery::unseal(&dumped, &key).map(|bundle| (bundle, key))).await;
    let (bundle, key) = match opened {
        Ok(Ok(found)) => found,
        Ok(Err(recovery::SealError::WrongKey)) => return error(409, "config_key_wrong"),
        Ok(Err(recovery::SealError::Format)) => return error(409, "config_backup_invalid"),
        Err(response) => return response,
    };
    match parts.store.restore_bundle(&bundle, &key, &own_keys, paused).await {
        Ok(summary) => {
            parts.engine.resize();
            parts.logs.add(
                SOURCE_AUDIT,
                &format!(
                    "Configuration restored from {} ({path}){}",
                    storage.name,
                    if paused { ", its schedules paused" } else { "" }
                ),
            );
            Json(summary).into_response()
        }
        Err(err) => store_error(parts, err),
    }
}
