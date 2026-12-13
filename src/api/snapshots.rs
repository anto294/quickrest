//! The snapshots of a repository: their list, their files and changes, downloads,
//! restores, deletions, pins, the delayed deletions, maintenance with a login typed for it,
//! and finding a file by its name.

use super::{
    ADOPT, App, Arc, AsyncReadExt, Body, Bytes, CONFIG_TAG, CancellationToken, DOWNLOAD_CHUNK, EXIT_OK, FIND_BATCH,
    FIND_PATTERN_MAX, FIND_TIME, FORGET, FORGET_MAX, HEADER_USER, HashMap, HeaderMap, HeaderValue, IntoResponse, Json,
    LS_LIMIT, MAINTAIN, MAX_LOGIN_VALUE, NON_ALPHANUMERIC, PIN, PIN_TAG, PLAN_TAG_PREFIX, Parts, Path, Query, RESTORE,
    RESTORE_MAX_PATHS, Response, SNAPSHOT_LIST_MAX_AGE, SOURCE_AUDIT, SOURCE_QUICKREST, State, Value, append_only, clean_path,
    error, header, header_name, history, json, latest_filter, query, read_json, read_repo, repo_plan, repo_target,
    restic_error, snapshot_id, submit, utf8_percent_encode,
};

// ---------------------------
//   get_snapshots
// ---------------------------
/// The snapshots of a repository, newest first, as a list. With "?meta=1":
/// {"snapshots": [...], "at": when they were read from it, "cached": whether this is the
/// list kept in history.db}. The list is kept until an operation may change it, or
/// SNAPSHOT_LIST_MAX_AGE (for what changes it from outside); "?refresh=1" reads it from
/// the repository again.
pub(super) async fn get_snapshots(
    State(app): State<App>,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let parts = &app.parts;
    let meta = self::query(&query, "meta") == "1";
    // The list alone, or with when it was read and whether it is the kept one.
    let answer = |mut list: Value, cached: bool| {
        if !meta {
            return Json(list["snapshots"].take()).into_response();
        }
        list["cached"] = json!(cached);
        Json(list).into_response()
    };
    // A disk that is away: the list read when it was last there, however old.
    if parts.engine.waits_for_disk(&id).is_some()
        && let Some(kept) = parts.engine.cached_snapshot_list(&id).await
    {
        return answer(kept, true);
    }
    let target = match repo_target(parts, &id).await {
        Ok(target) => target,
        Err(response) => return response,
    };
    if self::query(&query, "refresh") != "1"
        && let Some(kept) = parts.engine.cached_snapshot_list(&id).await
        && kept["at"]
            .as_f64()
            .is_some_and(|at| history::now() - at < SNAPSHOT_LIST_MAX_AGE.as_secs_f64())
    {
        return answer(kept, true);
    }
    let generation = parts.engine.snapshot_list_generation();
    let at = history::now();
    let data = {
        let _shared = match read_repo(parts, &id).await {
            Ok(shared) => shared,
            Err(busy) => return busy,
        };
        parts.restic.json(&target, &["snapshots"], &CancellationToken::new()).await
    };
    let data = match data {
        Ok(data) => data,
        Err(err) => return restic_error(&err.code, &err.text),
    };
    let mut snapshots: Vec<Value> = data
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| item.is_object())
        // The configuration's own snapshots (recovery.rs) are not a plan's backups.
        .filter(|item| {
            !item
                .get("tags")
                .and_then(Value::as_array)
                .is_some_and(|tags| tags.iter().any(|t| t == CONFIG_TAG))
        })
        .map(snapshot_view)
        .collect();
    snapshots.sort_by_key(|s| std::cmp::Reverse(s["time"].as_str().unwrap_or_default().to_string()));
    let list = json!({"snapshots": snapshots, "at": at});
    parts.engine.keep_snapshot_list(&id, generation, list.clone()).await;
    answer(list, false)
}

// ---------------------------
//   snapshot_view
// ---------------------------
/// A snapshot as restic lists it, as the page shows it: the plan it belongs to (its tag)
/// and whether it is pinned (another tag of QuickRest's) apart from its other tags.
pub(super) fn snapshot_view(item: &Value) -> Value {
    let tags: Vec<&str> = item
        .get("tags")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let plan = tags.iter().find_map(|t| t.strip_prefix(PLAN_TAG_PREFIX));
    json!({
        "id": item.get("id"),
        "short_id": item.get("short_id"),
        "time": item.get("time"),
        "host": item.get("hostname"),
        "paths": item.get("paths").cloned().unwrap_or_else(|| json!([])),
        "tags": tags
            .iter()
            .filter(|t| !t.starts_with(PLAN_TAG_PREFIX) && **t != PIN_TAG)
            .collect::<Vec<_>>(),
        "plan": plan,
        "pinned": tags.contains(&PIN_TAG),
        "summary": item.get("summary"),
    })
}

// ---------------------------
//   snapshot_and_path
// ---------------------------
/// The snapshot ID and path of the query, checked.
pub(super) fn snapshot_and_path(query: &HashMap<String, String>) -> Result<(String, String), Response> {
    let snapshot = snapshot_id(query.get("snapshot").map(String::as_str)).ok_or_else(|| error(400, "snapshot_invalid"))?;
    let path = clean_path(query.get("path").map_or("/", String::as_str)).ok_or_else(|| error(400, "path_invalid"))?;
    Ok((snapshot, path))
}

// ---------------------------
//   get_ls
// ---------------------------
/// The entries of one folder of a snapshot (not deeper), at most LS_LIMIT.
pub(super) async fn get_ls(
    State(app): State<App>,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let parts = &app.parts;
    let target = match repo_target(parts, &id).await {
        Ok(target) => target,
        Err(response) => return response,
    };
    let (snapshot, path) = match snapshot_and_path(&query) {
        Ok(found) => found,
        Err(response) => return response,
    };
    let mut entries: Vec<Value> = Vec::new();
    let mut truncated = false;
    let mut on_json = |data: &Value| {
        if data.get("struct_type").and_then(Value::as_str) != Some("node") && data.get("type").is_none() {
            return;
        }
        let Some(node_path) = data.get("path").and_then(Value::as_str) else {
            return;
        };
        if node_path == path {
            return;
        }
        if entries.len() >= LS_LIMIT {
            truncated = true;
            return;
        }
        entries.push(json!({
            "name": data.get("name"),
            "path": node_path,
            "type": data.get("type"),
            "size": data.get("size"),
            "mtime": data.get("mtime"),
        }));
    };
    let mut args = vec!["ls".to_string(), "--json".into()];
    args.extend(latest_filter(&snapshot, &repo_plan(parts, &id)));
    args.extend(["--".into(), snapshot, path.clone()]);
    let result = {
        let _shared = match read_repo(parts, &id).await {
            Ok(shared) => shared,
            Err(busy) => return busy,
        };
        parts
            .restic
            .run(
                &target,
                &args,
                Some(&mut on_json),
                None,
                None,
                false,
                &CancellationToken::new(),
            )
            .await
    };
    match result {
        Ok(outcome) if outcome.exit_code == EXIT_OK => {}
        Ok(outcome) => return restic_error("restic_failed", &outcome.error_text()),
        Err(err) => return restic_error(&err.code, &err.text),
    }
    entries.sort_by_key(|e| (e["type"] != "dir", e["name"].as_str().unwrap_or_default().to_lowercase()));
    Json(json!({"path": path, "entries": entries, "truncated": truncated})).into_response()
}

// ---------------------------
//   get_diff
// ---------------------------
/// What changed from one snapshot to another (restic diff): each path added, removed or
/// modified, at most LS_LIMIT, and the counts and bytes added and removed.
pub(super) async fn get_diff(
    State(app): State<App>,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let parts = &app.parts;
    let target = match repo_target(parts, &id).await {
        Ok(target) => target,
        Err(response) => return response,
    };
    let (Some(from), Some(to)) = (
        snapshot_id(query.get("from").map(String::as_str)).filter(|s| s != "latest"),
        snapshot_id(query.get("to").map(String::as_str)).filter(|s| s != "latest"),
    ) else {
        return error(400, "snapshot_invalid");
    };
    let mut changes: Vec<Value> = Vec::new();
    let mut stats = Value::Null;
    let mut truncated = false;
    let mut on_json = |data: &Value| match data.get("message_type").and_then(Value::as_str) {
        Some("change") => {
            if changes.len() >= LS_LIMIT {
                truncated = true;
                return;
            }
            changes.push(json!({"path": data.get("path"), "modifier": data.get("modifier")}));
        }
        Some("statistics") => {
            stats = json!({
                "changed_files": data.get("changed_files"),
                "added": data.get("added"),
                "removed": data.get("removed"),
            });
        }
        _ => {}
    };
    let args = ["diff".to_string(), "--json".into(), "--".into(), from, to];
    let result = {
        let _shared = match read_repo(parts, &id).await {
            Ok(shared) => shared,
            Err(busy) => return busy,
        };
        parts
            .restic
            .run(
                &target,
                &args,
                Some(&mut on_json),
                None,
                None,
                false,
                &CancellationToken::new(),
            )
            .await
    };
    match result {
        Ok(outcome) if outcome.exit_code == EXIT_OK => {}
        Ok(outcome) => return restic_error("restic_failed", &outcome.error_text()),
        Err(err) => return restic_error(&err.code, &err.text),
    }
    Json(json!({"changes": changes, "truncated": truncated, "stats": stats})).into_response()
}

// ---------------------------
//   download_name
// ---------------------------
/// The file name of a download: the last part of path, in safe characters.
pub(super) fn download_name(path: &str, archive: &str) -> String {
    let last = path.rsplit('/').find(|p| !p.is_empty()).unwrap_or("snapshot");
    let base: String = last
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._-".contains(c) {
                c
            } else {
                '_'
            }
        })
        .take(100)
        .collect();
    if archive.is_empty() {
        base
    } else {
        format!("{base}.{archive}")
    }
}

// ---------------------------
//   get_download
// ---------------------------
/// Stream a file of a snapshot, or a folder as a zip or tar archive (restic dump).
///
/// A dump that fails once started ends the answer with an error: the browser sees a broken
/// download, never a complete-looking one. A client that goes away stops restic.
pub(super) async fn get_download(
    State(app): State<App>,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let parts = &app.parts;
    let target = match repo_target(parts, &id).await {
        Ok(target) => target,
        Err(response) => return response,
    };
    let (snapshot, path) = match snapshot_and_path(&query) {
        Ok(found) => found,
        Err(response) => return response,
    };
    let archive = self::query(&query, "archive").to_string();
    if !["", "zip", "tar"].contains(&archive.as_str()) {
        return error(400, "archive_invalid");
    }
    let mut args = vec!["dump".to_string()];
    if !archive.is_empty() {
        args.push(format!("--archive={archive}"));
    }
    args.extend(latest_filter(&snapshot, &repo_plan(parts, &id)));
    args.extend(["--".to_string(), snapshot, path.clone()]);
    let shared = match read_repo(parts, &id).await {
        Ok(shared) => shared,
        Err(busy) => return busy,
    };
    let Ok((mut running, redact)) = parts.restic.spawn(&target, &args, None) else {
        return error(502, "restic_missing");
    };
    let (Some(mut stdout), Some(mut stderr)) = (running.child().stdout.take(), running.child().stderr.take()) else {
        return error(500, "internal_error");
    };
    // stderr is read to its end so restic never blocks on it; its end is kept.
    let errors = tokio::spawn(async move {
        let mut kept = Vec::new();
        let mut buffer = [0u8; 8192];
        while let Ok(read) = stderr.read(&mut buffer).await {
            if read == 0 {
                break;
            }
            kept.extend_from_slice(&buffer[..read]);
            let excess = kept.len().saturating_sub(64 * 1024);
            kept.drain(..excess);
        }
        kept
    });
    let mut first = vec![0u8; DOWNLOAD_CHUNK];
    let read = stdout.read(&mut first).await.unwrap_or(0);
    first.truncate(read);
    if first.is_empty() {
        let code = running.wait().await.ok().and_then(|s| s.code()).unwrap_or(-1);
        if code != EXIT_OK {
            let text = redact.apply(&String::from_utf8_lossy(&errors.await.unwrap_or_default()));
            return restic_error("restic_failed", &text);
        }
    }
    let stream = futures_util::stream::unfold(
        (Some(Bytes::from(first)), stdout, running, shared),
        |(first, mut stdout, mut running, shared)| async move {
            if let Some(first) = first.filter(|f| !f.is_empty()) {
                return Some((Ok(first), (None, stdout, running, shared)));
            }
            let mut chunk = vec![0u8; DOWNLOAD_CHUNK];
            match stdout.read(&mut chunk).await {
                Ok(0) => {
                    let code = running.wait().await.ok().and_then(|s| s.code()).unwrap_or(-1);
                    drop(shared);
                    if code == EXIT_OK {
                        None
                    } else {
                        // Never a complete-looking file: the connection breaks.
                        Some((
                            Err(std::io::Error::other("restic dump failed")),
                            (None, stdout, running, shared_none()),
                        ))
                    }
                }
                Ok(read) => {
                    chunk.truncate(read);
                    Some((Ok(Bytes::from(chunk)), (None, stdout, running, shared)))
                }
                Err(err) => Some((Err(err), (None, stdout, running, shared))),
            }
        },
    );
    let name = download_name(&path, &archive);
    let disposition = format!(
        "attachment; filename=\"{name}\"; filename*=UTF-8''{}",
        utf8_percent_encode(&name, NON_ALPHANUMERIC)
    );
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    if let Ok(value) = HeaderValue::from_str(&disposition) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    (headers, Body::from_stream(stream)).into_response()
}

/// A lock guard that holds nothing, for the end of a failed download.
pub(super) fn shared_none() -> tokio::sync::OwnedRwLockReadGuard<()> {
    Arc::new(tokio::sync::RwLock::new(()))
        .try_read_owned()
        .expect("a new lock is free")
}

// ---------------------------
//   post_restore
// ---------------------------
/// Queue a restore of paths of a snapshot into a new folder (root of RESTORE_ROOTS, name).
pub(super) async fn post_restore(State(app): State<App>, Path(id): Path<String>, body: Bytes) -> Response {
    let parts = &app.parts;
    if parts.store.config().repo(&id).is_none() {
        return error(404, "not_found");
    }
    let data = match read_json(&body) {
        Ok(data) if data.is_object() => data,
        Ok(_) => return error(400, "invalid_document"),
        Err(response) => return response,
    };
    let Some(snapshot) = snapshot_id(data.get("snapshot").and_then(Value::as_str)) else {
        return error(400, "snapshot_invalid");
    };
    let raw = data.get("paths").and_then(Value::as_array).cloned().unwrap_or_default();
    if raw.is_empty() || raw.len() > RESTORE_MAX_PATHS {
        return error(400, "restore_paths_invalid");
    }
    let paths: Option<Vec<String>> = raw.iter().map(|p| p.as_str().and_then(clean_path)).collect();
    let Some(paths) = paths else {
        return error(400, "path_invalid");
    };
    let (Some(root), Some(name)) = (
        data.get("root").and_then(Value::as_str),
        data.get("name").and_then(Value::as_str),
    ) else {
        return error(400, "invalid_document");
    };
    if !parts.store.roots.restore.iter().any(|r| r == root) {
        return error(400, "restore_outside_roots");
    }
    // Refused here and now; the engine checks it again where it makes the folder.
    if !crate::paths::restore_name(name.trim()) {
        return error(400, "restore_name_invalid");
    }
    let params = json!({"snapshot": snapshot, "paths": paths, "root": root, "name": name.trim()});
    submit(parts, RESTORE, &id, None, params).await
}

// ---------------------------
//   post_forget_snapshots
// ---------------------------
/// Queue the removal of snapshots chosen in the page (refused with PROTECT_SNAPSHOTS); with a
/// delay of deletions, write it down instead, due then, and say so ({delayed, due}).
pub(super) async fn post_forget_snapshots(
    State(app): State<App>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let parts = &app.parts;
    if parts.store.config().repo(&id).is_none() {
        return error(404, "not_found");
    }
    if parts.protect {
        return error(403, "snapshots_protected");
    }
    if append_only(&parts.store.config(), &id) {
        return error(409, "storage_append_only");
    }
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let ids = data.get("snapshots").and_then(Value::as_array).cloned().unwrap_or_default();
    if ids.is_empty() || ids.len() > FORGET_MAX {
        return error(400, "snapshots_invalid");
    }
    let checked: Option<Vec<String>> = ids
        .iter()
        .map(|i| snapshot_id(i.as_str()).filter(|s| s != "latest"))
        .collect();
    let Some(checked) = checked else {
        return error(400, "snapshot_invalid");
    };
    let delay = parts.engine.delete_delay();
    if delay == 0 {
        return submit(parts, FORGET, &id, None, json!({"snapshots": checked})).await;
    }
    let who = header_name(&headers, HEADER_USER);
    match parts
        .engine
        .deletions
        .ask(&id, &checked, &who, crate::deletions::now(), delay)
        .await
    {
        Ok((added, due)) => {
            let repo = parts.store.config().repo(&id).cloned();
            if let Some(repo) = repo.filter(|_| added > 0) {
                parts.logs.add(
                    SOURCE_AUDIT,
                    &format!(
                        "Deletion of {added} snapshots of {} by {who:?} waits until {}",
                        repo.name,
                        crate::deletions::local_time(due)
                    ),
                );
                parts.engine.delayed(&repo, added, due);
            }
            Json(json!({"delayed": added, "due": due})).into_response()
        }
        Err(failure) => {
            parts.logs.add(
                SOURCE_QUICKREST,
                &format!("ERROR: deletions not written down: {}", failure.text),
            );
            error(if failure.code == "deletions_full" { 409 } else { 500 }, failure.code)
        }
    }
}

// ---------------------------
//   post_pin_snapshot
// ---------------------------
/// Queue the pinning of a snapshot ({snapshot}): no retention removes it and it is not
/// deleted by hand, in every repository of its plan, until it is unpinned. It keeps more,
/// never less: for whoever may run the plan's operations.
pub(super) async fn post_pin_snapshot(
    State(app): State<App>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    set_pin(&app.parts, &id, &headers, &body, true).await
}

// ---------------------------
//   post_unpin_snapshot
// ---------------------------
/// Queue the unpinning of a snapshot ({snapshot}): the retention may remove it at its next
/// run. Its path is in REAUTH_PATHS, as every change that lets snapshots go.
pub(super) async fn post_unpin_snapshot(
    State(app): State<App>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    set_pin(&app.parts, &id, &headers, &body, false).await
}

// ---------------------------
//   set_pin
// ---------------------------
/// Queue a snapshot's pin or unpin, noted in the audit log. Refused with PROTECT_SNAPSHOTS
/// and on a storage that refuses deletions: nothing is forgotten there, and restic writes
/// a snapshot with another tag as a new one, removing the old.
pub(super) async fn set_pin(parts: &Parts, id: &str, headers: &HeaderMap, body: &Bytes, pinned: bool) -> Response {
    let Some(repo) = parts.store.config().repo(id).cloned() else {
        return error(404, "not_found");
    };
    if parts.protect {
        return error(403, "snapshots_protected");
    }
    if append_only(&parts.store.config(), id) {
        return error(409, "storage_append_only");
    }
    let data = match read_json(body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let Some(snapshot) = snapshot_id(data.get("snapshot").and_then(Value::as_str)).filter(|s| s != "latest") else {
        return error(400, "snapshot_invalid");
    };
    let who = header_name(headers, HEADER_USER);
    parts.logs.add(
        SOURCE_AUDIT,
        &format!(
            "Snapshot {snapshot} of {} {} by {who:?}",
            repo.name,
            if pinned { "pinned" } else { "unpinned" }
        ),
    );
    submit(parts, PIN, id, None, json!({"snapshot": snapshot, "pinned": pinned})).await
}

// ---------------------------
//   post_adopt_snapshots
// ---------------------------
/// Queue the adoption of the snapshots a plan did not make (an imported repository's):
/// they become the plan's, so its retention counts them, and may remove them. Its path is
/// in REAUTH_PATHS, as every change that lets snapshots go; noted in the audit log.
pub(super) async fn post_adopt_snapshots(State(app): State<App>, Path(id): Path<String>, headers: HeaderMap) -> Response {
    let parts = &app.parts;
    let Some(repo) = parts.store.config().repo(&id).cloned() else {
        return error(404, "not_found");
    };
    if parts.protect {
        return error(403, "snapshots_protected");
    }
    if append_only(&parts.store.config(), &id) {
        return error(409, "storage_append_only");
    }
    let who = header_name(&headers, HEADER_USER);
    parts.logs.add(
        SOURCE_AUDIT,
        &format!("Snapshots of {} not made by its plan made the plan's by {who:?}", repo.name),
    );
    submit(parts, ADOPT, &id, None, Value::Null).await
}

// ---------------------------
//   deletions_waiting
// ---------------------------
/// For the status: how many deletions wait, and when the first is due.
pub(super) fn deletions_waiting(parts: &Parts) -> Value {
    let (waiting, next) = parts.engine.deletions.waiting();
    json!({"waiting": waiting, "next": next})
}

// ---------------------------
//   get_deletions
// ---------------------------
/// The deletions that wait ({delay, forced, deletions: [...]}), the first due first. A
/// token kept to some plans is refused (roles::in_scope): the list is of every plan.
pub(super) async fn get_deletions(State(app): State<App>) -> Response {
    let parts = &app.parts;
    let list = parts.engine.deletions.list();
    Json(json!({
        "delay": parts.engine.delete_delay(),
        "forced": parts.engine.delete_delay_forced().is_some(),
        "deletions": list,
    }))
    .into_response()
}

// ---------------------------
//   post_keep_deletions
// ---------------------------
/// Keep the snapshots of some deletions that wait ({ids}): written to the audit log, one
/// line each. How many were kept; not_found when none was waiting.
pub(super) async fn post_keep_deletions(State(app): State<App>, headers: HeaderMap, body: Bytes) -> Response {
    let parts = &app.parts;
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let ids: Vec<String> = data
        .get("ids")
        .and_then(Value::as_array)
        .map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    if ids.is_empty() || ids.len() > crate::deletions::MAX_DELETIONS {
        return error(400, "deletions_invalid");
    }
    let who = header_name(&headers, HEADER_USER);
    match parts.engine.deletions.keep(&ids, &who).await {
        Ok(kept) if kept.is_empty() => error(404, "not_found"),
        Ok(kept) => {
            let config = parts.store.config();
            for (repo, snapshot) in &kept {
                let name = config.repo(repo).map_or(repo.as_str(), |r| r.name.as_str());
                parts.logs.add(
                    SOURCE_AUDIT,
                    &format!("Snapshot {snapshot} of {name} kept by {who:?}: not deleted"),
                );
            }
            Json(json!({"kept": kept.len()})).into_response()
        }
        Err(err) => {
            parts.logs.add(
                SOURCE_QUICKREST,
                &format!("ERROR: the list of deletions was not saved: {err}"),
            );
            error(500, "save_failed")
        }
    }
}

// ---------------------------
//   post_maintain
// ---------------------------
/// Queue the maintenance of a repository on an append-only storage ({login: {name: value},
/// address, retention, prune}): the login is typed now and kept in memory only. Its path is
/// in REAUTH_PATHS, and it goes to the audit log (never the login).
pub(super) async fn post_maintain(State(app): State<App>, Path(id): Path<String>, body: Bytes) -> Response {
    let parts = &app.parts;
    let config = parts.store.config();
    if config.repo(&id).is_none() {
        return error(404, "not_found");
    }
    if parts.protect {
        return error(403, "snapshots_protected");
    }
    if !append_only(&config, &id) {
        return error(409, "not_append_only");
    }
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let mut login = serde_json::Map::new();
    for (name, value) in data.get("login").and_then(Value::as_object).into_iter().flatten() {
        let Some(value) = value.as_str() else {
            return error(400, "login_invalid");
        };
        let named = name.len() <= 64
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        if !named || value.len() > MAX_LOGIN_VALUE || !crate::text::printable(value) {
            return error(400, "login_invalid");
        }
        login.insert(name.clone(), json!(value));
    }
    let address = data
        .get("address")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if !address.is_empty() && crate::config::maintenance_address_problem(&address).is_some() {
        return error(400, "location_invalid");
    }
    let flag = |key: &str| data.get(key).and_then(Value::as_bool).unwrap_or(false);
    let (retention, prune) = (flag("retention"), flag("prune"));
    if !retention && !prune {
        return error(400, "maintenance_empty");
    }
    parts.logs.add(
        SOURCE_AUDIT,
        &format!("Maintenance of {id} queued (retention: {retention}, prune: {prune})"),
    );
    let params = json!({"login": login, "address": address, "retention": retention, "prune": prune});
    submit(parts, MAINTAIN, &id, None, params).await
}

// ---------------------------
//   find_pattern
// ---------------------------
/// The pattern restic find gets for what was typed: a name part becomes *part*, a glob stays; None when unusable.
pub(super) fn find_pattern(typed: &str) -> Option<String> {
    let typed = typed.trim();
    if typed.is_empty()
        || typed.chars().count() > FIND_PATTERN_MAX
        || typed.starts_with('-')
        || typed.chars().any(char::is_control)
    {
        return None;
    }
    Some(if typed.contains(['*', '?', '[']) {
        typed.to_string()
    } else {
        format!("*{typed}*")
    })
}

// ---------------------------
//   name_matches
// ---------------------------
/// Whether name matches a glob, in any case, as restic matches a pattern on one name (Go's
/// filepath.Match): `*`, `?`, `[set]` with ranges, `[^set]` (only `^` negates: `!` is a
/// character), and a backslash taking the next character as it is. A broken pattern
/// (an open `[`, a `\` at the end) matches nothing: restic refuses it.
///
/// One pass with a single point to go back to (the last *): time in O(pattern × name),
/// whatever the pattern, so no search can be made to spin.
pub(super) fn name_matches(pattern: &str, name: &str) -> bool {
    /// One character of a set at k, escaped or not, and where the next starts; None
    /// where Go's pattern is broken (a bare `-` or `]`, or nothing left).
    fn one(p: &[char], k: usize) -> Option<(char, usize)> {
        match *p.get(k)? {
            '\\' => p.get(k + 1).map(|c| (*c, k + 2)),
            '-' | ']' => None,
            c => Some((c, k + 1)),
        }
    }
    /// The length of the item at the start of p, and whether it takes c (one char); None
    /// when the pattern is broken there.
    fn item(p: &[char], c: char) -> Option<(usize, bool)> {
        match p[0] {
            '?' => Some((1, true)),
            '\\' => p.get(1).map(|e| (2, *e == c)),
            '[' => {
                let negated = p.get(1) == Some(&'^');
                let mut k = if negated { 2 } else { 1 };
                let mut hit = false;
                let mut first = true;
                loop {
                    if !first && *p.get(k)? == ']' {
                        return Some((k + 1, hit != negated));
                    }
                    first = false;
                    let (low, next) = one(p, k)?;
                    let (high, next) = if p.get(next) == Some(&'-') {
                        one(p, next + 1)?
                    } else {
                        (low, next)
                    };
                    hit |= (low..=high).contains(&c);
                    k = next;
                }
            }
            x => Some((1, x == c)),
        }
    }
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let n: Vec<char> = name.to_lowercase().chars().collect();
    let (mut pi, mut ni) = (0, 0);
    let mut back: Option<(usize, usize)> = None;
    while ni < n.len() {
        if pi < p.len() && p[pi] == '*' {
            pi += 1;
            back = Some((pi, ni));
            continue;
        }
        if pi < p.len() {
            let Some((len, takes)) = item(&p[pi..], n[ni]) else {
                return false;
            };
            if takes {
                pi += len;
                ni += 1;
                continue;
            }
        }
        match back {
            Some((star_p, star_n)) => {
                pi = star_p;
                ni = star_n + 1;
                back = Some((star_p, star_n + 1));
            }
            None => return false,
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

// ---------------------------
//   get_find
// ---------------------------
/// The files and folders whose name matches pattern (any case) in the snapshots of a
/// repository, newest first, at most LS_LIMIT; truncated when the search stopped early.
///
/// restic find is asked FIND_BATCH snapshots at a time, so a broad pattern stops once it
/// has enough (or after FIND_TIME) instead of reading every snapshot. restic also matches
/// a pattern without / against every folder of a path (all of ~/Documents for "doc"):
/// only the entries whose own name matches are kept. Each: {path, type, size, mtime,
/// snapshot}; the configuration's own snapshots are left out.
pub(super) async fn get_find(
    State(app): State<App>,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let parts = &app.parts;
    let target = match repo_target(parts, &id).await {
        Ok(target) => target,
        Err(response) => return response,
    };
    let Some(pattern) = find_pattern(self::query(&query, "pattern")) else {
        return error(400, "pattern_invalid");
    };
    // The whole search keeps to FIND_TIME, the wait for the repository and its list included.
    let deadline = tokio::time::Instant::now() + FIND_TIME;
    let _shared = match read_repo(parts, &id).await {
        Ok(shared) => shared,
        Err(busy) => return busy,
    };
    let cancel = CancellationToken::new();
    let listed = match tokio::time::timeout_at(deadline, parts.restic.json(&target, &["snapshots"], &cancel)).await {
        Ok(Ok(listed)) => listed,
        Ok(Err(err)) => return restic_error(&err.code, &err.text),
        Err(_) => {
            cancel.cancel();
            return Json(json!({"found": [], "snapshots": [], "truncated": true})).into_response();
        }
    };
    let mut snapshots: Vec<(String, String)> = listed
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| !s["tags"].as_array().is_some_and(|tags| tags.iter().any(|t| t == CONFIG_TAG)))
        .filter_map(|s| Some((s["time"].as_str()?.to_string(), s["id"].as_str()?.to_string())))
        .collect();
    snapshots.sort_unstable_by(|a, b| b.cmp(a));
    let own_name = !pattern.contains('/');
    let mut found = Vec::new();
    let mut truncated = false;
    'batches: for batch in snapshots.chunks(FIND_BATCH) {
        let mut args = vec!["find".to_string(), "--ignore-case".to_string()];
        args.extend(batch.iter().map(|(_, id)| format!("--snapshot={id}")));
        args.extend(["--".to_string(), pattern.clone()]);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let data = match tokio::time::timeout_at(deadline, parts.restic.json(&target, &args, &cancel)).await {
            Ok(Ok(data)) => data,
            // Too many matches in these snapshots, or no time left: what was found so far.
            Ok(Err(err)) if err.code == "restic_output_too_large" => {
                truncated = true;
                break;
            }
            Ok(Err(err)) => return restic_error(&err.code, &err.text),
            Err(_) => {
                cancel.cancel();
                truncated = true;
                break;
            }
        };
        // restic answers per snapshot, in its own order: newest first, as the batch is.
        let mut answers: Vec<&Value> = data.as_array().into_iter().flatten().collect();
        let rank = |answer: &Value| {
            let id = answer["snapshot"].as_str().unwrap_or_default();
            batch
                .iter()
                .position(|(_, full)| full.starts_with(id) || id.starts_with(full.as_str()))
        };
        answers.sort_by_key(|answer| rank(answer));
        for snapshot in answers {
            // Its full ID, as the list gives it, whichever form restic answered with.
            let Some(full) = rank(snapshot).map(|at| batch[at].1.clone()) else {
                continue;
            };
            for item in snapshot.get("matches").and_then(Value::as_array).into_iter().flatten() {
                let path = item.get("path").and_then(Value::as_str).unwrap_or_default();
                if own_name && !name_matches(&pattern, path.rsplit('/').next().unwrap_or(path)) {
                    continue;
                }
                if found.len() >= LS_LIMIT {
                    truncated = true;
                    break 'batches;
                }
                found.push(json!({
                    "path": item.get("path"),
                    "type": item.get("type"),
                    "size": item.get("size"),
                    "mtime": item.get("mtime"),
                    "snapshot": full,
                }));
            }
        }
    }
    // The snapshots the matches are in, newest first, as the list of snapshots gives them:
    // read now, with the search, never an older kept list that would miss the newest.
    let mut seen: Vec<&str> = found.iter().filter_map(|f| f["snapshot"].as_str()).collect();
    seen.sort_unstable();
    seen.dedup();
    let mut matched: Vec<Value> = listed
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["id"].as_str().is_some_and(|id| seen.binary_search(&id).is_ok()))
        .map(snapshot_view)
        .collect();
    matched.sort_by_key(|s| std::cmp::Reverse(s["time"].as_str().unwrap_or_default().to_string()));
    Json(json!({"found": found, "snapshots": matched, "truncated": truncated})).into_response()
}
