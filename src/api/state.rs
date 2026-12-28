//! The state of the install: its sealed export and import, and its local copies.

use super::{
    App, Arc, Bytes, History, Hold, IntoResponse, Json, Parts, Path, Response, SOURCE_AUDIT, STATE_SEAL, SealError, State,
    StatusCode, Value, blocking, error, error_with, json, keys, read_json, recovery, selfbackup, store_error,
};

// ---------------------------
//   State: export, import, copies
// ---------------------------
/// Hold the engine while the state is replaced: no operation is queued until the hold is
/// dropped. 409 while one is queued or running: the state must not change under it.
pub(super) async fn hold_engine(parts: &Parts) -> Result<Hold, Response> {
    parts.engine.hold().await.ok_or_else(|| error(409, "operations_running"))
}

/// The passphrase of a sealed state in data: at least as long as a key; else the answer.
pub(super) fn passphrase_of(data: &Value) -> Result<String, Response> {
    let given = data.get("passphrase").and_then(Value::as_str).unwrap_or_default();
    match keys::new_key(Some(given)) {
        Ok(passphrase) if !given.is_empty() => Ok(passphrase),
        _ => Err(error_with(
            400,
            "passphrase_too_short",
            &json!([{"field": "passphrase", "code": "key_too_short", "params": null}]),
        )),
    }
}

/// A copy of the state of now, made for reason; None when the state cannot be read (an
/// empty state is not worth a copy: the unreadable files are kept aside by the restore).
/// A failure is in the audit log as failure.
pub(super) async fn copy_before(
    parts: &Arc<Parts>,
    reason: &'static str,
    failure: &'static str,
    spare: Option<String>,
) -> Result<Option<String>, Response> {
    if parts.store.broken().is_some() {
        return Ok(None);
    }
    let (store, history, host) = (Arc::clone(&parts.store), Arc::clone(&parts.history), parts.host.clone());
    match blocking(move || selfbackup::copy_state(&store, &history, &host, reason, None, spare.as_deref())).await? {
        Ok((name, _)) => Ok(Some(name)),
        Err(err) => {
            parts.logs.add(SOURCE_AUDIT, &format!("ERROR: {failure}: {err}"));
            Err(error(500, "state_copy_failed"))
        }
    }
}

/// Where the state before a change is: its copy, or the files kept aside.
pub(super) fn before_text(before: Option<&String>) -> String {
    before.map_or_else(
        || "the files that could not be read are kept as config.json.broken and secrets.json.broken".to_string(),
        |name| format!("the state before it is in copy {name}"),
    )
}

// ---------------------------
//   post_state_export
// ---------------------------
/// The state (now, or of a copy) sealed with the passphrase given, as a file to take away.
pub(super) async fn post_state_export(State(app): State<App>, body: Bytes) -> Response {
    let parts = Arc::clone(&app.parts);
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let passphrase = match passphrase_of(&data) {
        Ok(passphrase) => passphrase,
        Err(response) => return response,
    };
    let copy = data.get("copy").and_then(Value::as_str).map(str::to_string);
    // The state of a broken install is an empty one: sealed, it would empty an install it is brought to.
    if copy.is_none() && parts.store.broken().is_some() {
        return error(409, "config_broken");
    }
    let (store, host) = (Arc::clone(&parts.store), parts.host.clone());
    let what = copy.clone();
    let sealed = blocking(move || {
        let document = match &what {
            Some(name) => store.copies().read(name)?,
            None => store.state_document(&host, "export"),
        };
        Ok::<_, &'static str>(recovery::seal_as(&STATE_SEAL, &document, &passphrase))
    })
    .await;
    match sealed {
        Ok(Ok(sealed)) => {
            let from = copy.map_or_else(String::new, |name| format!(" (copy {name})"));
            parts.logs.add(SOURCE_AUDIT, &format!("State exported{from}"));
            Json(sealed).into_response()
        }
        Ok(Err(code)) => error(if code == "copy_unknown" { 404 } else { 409 }, code),
        Err(response) => response,
    }
}

// ---------------------------
//   post_state_import
// ---------------------------
/// Replace the whole state by a sealed one (its file, and its passphrase), after a copy of
/// the state of now. Never while an operation runs.
pub(super) async fn post_state_import(State(app): State<App>, body: Bytes) -> Response {
    let parts = Arc::clone(&app.parts);
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let Some(file) = data.get("file").filter(|f| f.is_object()).map(Value::to_string) else {
        return error(400, "state_invalid");
    };
    let passphrase = data.get("passphrase").and_then(Value::as_str).unwrap_or_default().to_string();
    if passphrase.is_empty() {
        return error(400, "passphrase_required");
    }
    let _hold = match hold_engine(&parts).await {
        Ok(hold) => hold,
        Err(busy) => return busy,
    };
    let opened = blocking(move || recovery::unseal_as(&STATE_SEAL, file.as_bytes(), &passphrase)).await;
    let document = match opened {
        Ok(Ok(document)) => document,
        Ok(Err(SealError::WrongKey)) => return error(409, "passphrase_wrong"),
        Ok(Err(SealError::Format)) => return error(409, "state_invalid"),
        Err(response) => return response,
    };
    if let Err(code) = selfbackup::read_document(&document) {
        return error(409, code);
    }
    let before = match copy_before(&parts, "before-import", "cannot copy the state before the import", None).await {
        Ok(name) => name,
        Err(response) => return response,
    };
    match parts.store.replace_state(&document).await {
        Ok(mut summary) => {
            parts.engine.resize();
            parts.engine.drop_all_snapshot_lists().await;
            let host = document["host"].as_str().unwrap_or("?");
            parts.logs.add(
                SOURCE_AUDIT,
                &format!("State imported (made on {host}); {}", before_text(before.as_ref())),
            );
            summary["before"] = json!(before);
            Json(summary).into_response()
        }
        Err(err) => store_error(&parts, err),
    }
}

// ---------------------------
//   get_state_copies
// ---------------------------
/// The copies of the state, newest first, and where they are.
pub(super) async fn get_state_copies(State(app): State<App>) -> Response {
    let copies = app.parts.store.copies();
    let dir = copies.dir().display().to_string();
    match blocking(move || copies.list()).await {
        Ok(list) => Json(json!({"dir": dir, "copies": list})).into_response(),
        Err(response) => response,
    }
}

// ---------------------------
//   post_state_copy
// ---------------------------
/// Make a copy of the state now.
pub(super) async fn post_state_copy(State(app): State<App>) -> Response {
    let parts = Arc::clone(&app.parts);
    if parts.store.broken().is_some() {
        return error(409, "config_broken");
    }
    // An import or a restore is replacing the state: a copy now would catch it halfway.
    if parts.engine.is_held() {
        return error(409, "state_changing");
    }
    match copy_before(&parts, "manual", "cannot copy the state", None).await {
        Ok(Some(name)) => {
            parts.logs.add(SOURCE_AUDIT, &format!("State copied: {name}"));
            (StatusCode::CREATED, Json(json!({"name": name}))).into_response()
        }
        Ok(None) => error(409, "config_broken"),
        Err(response) => response,
    }
}

// ---------------------------
//   delete_state_copy
// ---------------------------
/// Remove a copy of the state.
pub(super) async fn delete_state_copy(State(app): State<App>, Path(name): Path<String>) -> Response {
    let parts = Arc::clone(&app.parts);
    let copies = parts.store.copies();
    let target = name.clone();
    match blocking(move || copies.remove(&target)).await {
        Ok(Ok(true)) => {
            parts.logs.add(SOURCE_AUDIT, &format!("State copy removed: {name}"));
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(Ok(false)) => error(404, "copy_unknown"),
        Ok(Err(_)) => error(500, "state_copy_failed"),
        Err(response) => response,
    }
}

// ---------------------------
//   post_state_copy_restore
// ---------------------------
/// Bring a copy of the state back (with its history when asked), after a copy of the
/// state of now. Never while an operation runs.
pub(super) async fn post_state_copy_restore(State(app): State<App>, Path(name): Path<String>, body: Bytes) -> Response {
    let parts = Arc::clone(&app.parts);
    let data = if body.is_empty() {
        json!({})
    } else {
        match read_json(&body) {
            Ok(data) => data,
            Err(response) => return response,
        }
    };
    let with_history = data.get("history").and_then(Value::as_bool).unwrap_or(false);
    let _hold = match hold_engine(&parts).await {
        Ok(hold) => hold,
        Err(busy) => return busy,
    };
    let copies = parts.store.copies();
    let (reader, target) = (copies.clone(), name.clone());
    let document = match blocking(move || reader.read(&target)).await {
        Ok(Ok(document)) => document,
        Ok(Err(code)) => return error(if code == "copy_unknown" { 404 } else { 409 }, code),
        Err(response) => return response,
    };
    let history_file = copies.history_path(&name);
    if with_history && history_file.is_none() {
        return error(409, "copy_has_no_history");
    }
    // The history is taken aside and checked first: a copy removed meanwhile, or a
    // database that does not open, stops the restore before anything is replaced.
    let taken = match history_file.filter(|_| with_history) {
        Some(file) => {
            let dir = copies.dir().to_path_buf();
            match blocking(move || {
                let taken = tempfile::Builder::new().prefix(".restore-").suffix(".db").tempfile_in(&dir)?;
                std::fs::copy(&file, taken.path())?;
                History::check_file(taken.path()).map_err(std::io::Error::other)?;
                Ok::<_, std::io::Error>(taken)
            })
            .await
            {
                Ok(Ok(taken)) => Some(taken),
                Ok(Err(_)) => return error(409, "copy_history_invalid"),
                Err(response) => return response,
            }
        }
        None => None,
    };
    let before = match copy_before(
        &parts,
        "before-restore",
        "cannot copy the state before the restore",
        Some(name.clone()),
    )
    .await
    {
        Ok(before) => before,
        Err(response) => return response,
    };
    let mut summary = match parts.store.replace_state(&document).await {
        Ok(summary) => summary,
        Err(err) => return store_error(&parts, err),
    };
    parts.engine.resize();
    parts.engine.drop_all_snapshot_lists().await;
    if let Some(taken) = taken {
        let history = Arc::clone(&parts.history);
        match blocking(move || history.restore_from(taken.path())).await {
            // The history brought back holds the lists kept on its day, and nothing of what was done since.
            Ok(Ok(())) => {
                parts.engine.history_replaced().await;
                parts.engine.drop_all_snapshot_lists().await;
            }
            Ok(Err(err)) => {
                // The state is the copy's already: say so, with what failed.
                parts.logs.add(
                    SOURCE_AUDIT,
                    &format!(
                        "State brought back from copy {name}, but not its history: {err}; {}",
                        before_text(before.as_ref())
                    ),
                );
                return error(500, "history_restore_failed");
            }
            Err(response) => return response,
        }
    }
    let history_note = if with_history { " with its history" } else { "" };
    parts.logs.add(
        SOURCE_AUDIT,
        &format!(
            "State brought back from copy {name}{history_note}; {}",
            before_text(before.as_ref())
        ),
    );
    summary["before"] = json!(before);
    Json(summary).into_response()
}
